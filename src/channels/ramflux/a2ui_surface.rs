//! Projection of declarative `render_ui` A2UI descriptors onto ramflux `reply.surface` frames.
//!
//! Every projected surface uses only the default allowlisted block types, carries a
//! complete human-readable `fallback_text` and top-level `actions` when interactive
//! options exist, and is pre-validated with [`super::surface_schema::validate`] so
//! schema rejections log a warning and skip cleanly without failing the turn.

use super::Inner;
use super::outbound;
use super::surface_schema;
use crate::channels::rich::{RichReply, SurfaceAction, SurfaceBlock, SurfaceOp, SurfaceReply, TextReply};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

const MAX_ACTIONS: usize = 8;
const MAX_ACTION_ID_CHARS: usize = 40;
const MAX_SURFACE_ID_CHARS: usize = 64;
const MAX_PROGRESS_ITEMS: usize = 32;
const MAX_METRIC_ITEMS: usize = 24;
const MAX_TABLE_COLUMNS: usize = 16;
const MAX_TABLE_ROWS: usize = 50;
const MAX_FORM_FIELDS: usize = 32;
const MAX_CARD_FIELDS: usize = 24;

/// Project and emit a `render_ui` A2UI descriptor on the ramflux bridge.
///
/// Pre-validates against `surface_limits` and `allowed_block_types` so a
/// rejected surface logs a warning and returns `Ok(())` without failing the turn.
pub(super) async fn emit_a2ui_surface(
    inner: &Inner,
    conversation_id: &str,
    turn_id: &str,
    call_id: &str,
    raw_json: &str,
) -> anyhow::Result<()> {
    let Some(surface) = project_render_ui_surface(conversation_id, turn_id, call_id, raw_json) else {
        tracing::warn!(
            conversation_id = %conversation_id,
            turn_id = %turn_id,
            call_id = %call_id,
            "ramflux a2ui surface could not be projected; skipping"
        );
        return Ok(());
    };
    if let Err(error) = surface_schema::validate(
        &surface,
        &inner.config.surface_limits,
        &inner.config.allowed_block_types,
    ) {
        tracing::warn!(
            conversation_id = %conversation_id,
            turn_id = %turn_id,
            call_id = %call_id,
            surface_id = %surface.surface_id,
            error = %error,
            "ramflux a2ui surface rejected by pre-validation; skipping"
        );
        return Ok(());
    }
    if inner.is_group_conversation(conversation_id) {
        let Some(fallback) = outbound::surface_fallback_text(&surface) else {
            return Ok(());
        };
        tracing::debug!(
            conversation_id = %conversation_id,
            turn_id = %turn_id,
            call_id = %call_id,
            surface_id = %surface.surface_id,
            "ramflux group a2ui surface suppressed; sending fallback reply.text"
        );
        return outbound::send_reply(
            inner,
            &RichReply::Text(TextReply {
                conversation_id: conversation_id.to_owned(),
                turn_id: turn_id.to_owned(),
                text: fallback,
                is_final: false,
                reply_target: None,
            }),
        )
        .await;
    }
    outbound::send_reply(inner, &RichReply::Surface(surface)).await
}

/// Parse a `render_ui` JSON descriptor and project it onto a [`SurfaceReply`].
///
/// Returns `None` when the JSON is malformed or uses an unsupported `kind`.
pub(super) fn project_render_ui_surface(
    conversation_id: &str,
    turn_id: &str,
    call_id: &str,
    raw_json: &str,
) -> Option<SurfaceReply> {
    let parsed: Value = serde_json::from_str(raw_json).ok()?;
    let root = parsed.as_object()?;
    if let Some(version) = root.get("a2ui_version")
        && !version.is_string()
    {
        return None;
    }
    let kind = root.get("kind").and_then(Value::as_str)?;
    let data = root.get("data").and_then(Value::as_object)?;

    let raw_surface_id = root
        .get("surface_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(call_id);
    let sanitized_id = sanitize_surface_id(raw_surface_id);
    let surface_id = format!("a2ui-{turn_id}-{sanitized_id}");

    let title = optional_clean_single_line(root.get("title"));
    let description = optional_clean_multiline(root.get("description"));

    let mut fallback_lines: Vec<String> = Vec::new();
    if let Some(ref heading) = title {
        fallback_lines.push(heading.clone());
    }
    if let Some(ref desc) = description {
        fallback_lines.push(desc.clone());
    }

    let projected = match kind {
        "progress" => project_progress(title.as_deref(), description.as_deref(), data, &mut fallback_lines),
        "choices" => project_choices(title.as_deref(), description.as_deref(), data, &mut fallback_lines),
        "confirm" => project_confirm(title.as_deref(), description.as_deref(), data, &mut fallback_lines),
        "metrics" => project_metrics(title.as_deref(), data, &mut fallback_lines),
        "table" => project_table(title.as_deref(), data, &mut fallback_lines),
        "chart" => project_chart(title.as_deref(), data, &mut fallback_lines),
        "form" => project_form(title.as_deref(), description.as_deref(), data, &mut fallback_lines),
        "card" => project_card(title.as_deref(), description.as_deref(), data, &mut fallback_lines),
        _ => return None,
    };

    let mut blocks = projected.blocks;
    if blocks.is_empty() {
        let text = title.or(description).unwrap_or_else(|| format!("Surface ({kind})"));
        blocks.push(SurfaceBlock {
            id: "summary".to_owned(),
            kind: "Text".to_owned(),
            data: json!({ "text": text }),
        });
    }

    let fallback_text = if fallback_lines.is_empty() {
        format!("[{kind}]")
    } else {
        fallback_lines.join("\n")
    };

    let actions = (!projected.actions.is_empty()).then_some(projected.actions);

    Some(SurfaceReply {
        conversation_id: conversation_id.to_owned(),
        turn_id: turn_id.to_owned(),
        op: SurfaceOp::Create,
        surface_id,
        version: 1,
        base_hash: None,
        blocks: Some(blocks),
        actions,
        ops: None,
        block_id: None,
        text_delta: None,
        is_final: Some(false),
        fallback_text: Some(fallback_text),
    })
}

struct ProjectedKind {
    blocks: Vec<SurfaceBlock>,
    actions: Vec<SurfaceAction>,
}

struct ActionBuilder {
    actions: Vec<SurfaceAction>,
    used_ids: HashSet<String>,
}

impl ActionBuilder {
    fn new() -> Self {
        Self {
            actions: Vec::new(),
            used_ids: HashSet::new(),
        }
    }

    /// Add one interactive action, deriving a concise human-readable `id`
    /// because current `rf-core` renders `SurfaceAction.id` as the button label.
    fn push(
        &mut self,
        raw_label: &str,
        fallback: &str,
        risk: Option<String>,
        disabled_reason: Option<String>,
    ) -> Option<String> {
        if self.actions.len() >= MAX_ACTIONS {
            return None;
        }
        let cleaned_label = clean_single_line(raw_label);
        let label = if cleaned_label.is_empty() {
            let cleaned_fallback = clean_single_line(fallback);
            if cleaned_fallback.is_empty() {
                "Action".to_owned()
            } else {
                cleaned_fallback
            }
        } else {
            cleaned_label
        };

        let base_id = truncate_chars(&collapse_whitespace(&label), MAX_ACTION_ID_CHARS);
        let id = self.deduplicate_id(&base_id);
        self.actions.push(SurfaceAction {
            id: id.clone(),
            label,
            risk,
            disabled_reason,
        });
        Some(id)
    }

    fn deduplicate_id(&mut self, base: &str) -> String {
        if self.used_ids.insert(base.to_owned()) {
            return base.to_owned();
        }
        let mut suffix: u32 = 2;
        loop {
            let tag = format!(" ({suffix})");
            let max_prefix = MAX_ACTION_ID_CHARS.saturating_sub(tag.chars().count());
            let prefix = truncate_chars(base, max_prefix);
            let candidate = format!("{prefix}{tag}");
            if self.used_ids.insert(candidate.clone()) {
                return candidate;
            }
            suffix = suffix.saturating_add(1);
        }
    }

    fn finish(self) -> Vec<SurfaceAction> {
        self.actions
    }
}

fn project_progress(
    title: Option<&str>,
    description: Option<&str>,
    data: &Map<String, Value>,
    fallback: &mut Vec<String>,
) -> ProjectedKind {
    let raw_items = data
        .get("items")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut normalized_items: Vec<Value> = Vec::new();
    let mut completed_count: usize = 0;

    for (index, item) in raw_items.iter().take(MAX_PROGRESS_ITEMS).enumerate() {
        let (label, status, detail) = match item {
            Value::String(text) => (clean_single_line(text), "pending", None),
            Value::Object(obj) => {
                let label = first_clean_single_line(obj, &["label", "title", "text", "name"])
                    .unwrap_or_else(|| format!("Step {}", index.saturating_add(1)));
                let status = normalize_progress_status(obj.get("status").and_then(Value::as_str));
                let detail = optional_clean_single_line(obj.get("detail"));
                (label, status, detail)
            }
            _ => continue,
        };
        if status == "completed" {
            completed_count = completed_count.saturating_add(1);
        }
        let mut entry = Map::new();
        entry.insert("id".to_owned(), json!(format!("step-{}", index.saturating_add(1))));
        entry.insert("label".to_owned(), json!(label));
        entry.insert("status".to_owned(), json!(status));
        if let Some(ref detail_text) = detail {
            entry.insert("detail".to_owned(), json!(detail_text));
        }
        normalized_items.push(Value::Object(entry));

        if let Some(detail_text) = detail {
            fallback.push(format!("- [{status}] {label}: {detail_text}"));
        } else {
            fallback.push(format!("- [{status}] {label}"));
        }
    }

    let percent = data.get("percent").and_then(value_as_percent).unwrap_or_else(|| {
        if normalized_items.is_empty() {
            0
        } else {
            let pct = completed_count
                .saturating_mul(100)
                .checked_div(normalized_items.len())
                .unwrap_or(0);
            u32::try_from(pct).unwrap_or(100).min(100)
        }
    });
    let overall_status = optional_clean_single_line(data.get("status"));

    let mut progress_summary = format!("Progress: {percent}%");
    if let Some(ref status_text) = overall_status {
        progress_summary.push_str(" (");
        progress_summary.push_str(status_text);
        progress_summary.push(')');
    }
    let insert_at = usize::from(title.is_some()).saturating_add(usize::from(description.is_some()));
    if insert_at <= fallback.len() {
        fallback.insert(insert_at, progress_summary);
    } else {
        fallback.push(progress_summary);
    }

    let mut block_data = Map::new();
    if let Some(heading) = title {
        block_data.insert("title".to_owned(), json!(heading));
    }
    block_data.insert("percent".to_owned(), json!(percent));
    if let Some(status_text) = overall_status {
        block_data.insert("status".to_owned(), json!(status_text));
    }
    block_data.insert("items".to_owned(), Value::Array(normalized_items));

    ProjectedKind {
        blocks: vec![SurfaceBlock {
            id: "progress".to_owned(),
            kind: "Progress".to_owned(),
            data: Value::Object(block_data),
        }],
        actions: Vec::new(),
    }
}

fn project_choices(
    title: Option<&str>,
    description: Option<&str>,
    data: &Map<String, Value>,
    fallback: &mut Vec<String>,
) -> ProjectedKind {
    let raw_options = data
        .get("options")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let multi = data.get("multi").and_then(Value::as_bool).unwrap_or(false);

    let mut action_builder = ActionBuilder::new();
    let mut select_options: Vec<Value> = Vec::new();

    for (index, raw_opt) in raw_options.iter().take(MAX_ACTIONS).enumerate() {
        let fallback_name = format!("Option {}", index.saturating_add(1));
        let (raw_label, opt_value, opt_desc, risk, disabled_reason) = parse_choice_option(raw_opt, &fallback_name);
        let Some(action_id) = action_builder.push(&raw_label, &fallback_name, risk, disabled_reason) else {
            continue;
        };
        let label = clean_single_line(&raw_label);
        let display_label = if label.is_empty() { action_id.clone() } else { label };

        let mut opt_map = Map::new();
        opt_map.insert("id".to_owned(), json!(action_id));
        opt_map.insert("label".to_owned(), json!(display_label));
        if let Some(value_str) = opt_value {
            opt_map.insert("value".to_owned(), json!(value_str));
        }
        if let Some(ref desc) = opt_desc {
            opt_map.insert("description".to_owned(), json!(desc));
        }
        select_options.push(Value::Object(opt_map));

        let num = index.saturating_add(1);
        if let Some(desc) = opt_desc {
            fallback.push(format!("{num}. {display_label} - {desc}"));
        } else {
            fallback.push(format!("{num}. {display_label}"));
        }
    }

    let mut block_data = Map::new();
    if let Some(heading) = title {
        block_data.insert("title".to_owned(), json!(heading));
    }
    if let Some(desc) = description {
        block_data.insert("description".to_owned(), json!(desc));
    }
    block_data.insert("multi".to_owned(), json!(multi));
    block_data.insert("options".to_owned(), Value::Array(select_options));

    ProjectedKind {
        blocks: vec![SurfaceBlock {
            id: "choices".to_owned(),
            kind: "Select".to_owned(),
            data: Value::Object(block_data),
        }],
        actions: action_builder.finish(),
    }
}

fn project_confirm(
    title: Option<&str>,
    description: Option<&str>,
    data: &Map<String, Value>,
    fallback: &mut Vec<String>,
) -> ProjectedKind {
    let raw_options = data
        .get("options")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut action_builder = ActionBuilder::new();
    let mut action_refs: Vec<Value> = Vec::new();
    let mut option_labels: Vec<String> = Vec::new();

    for (index, raw_opt) in raw_options.iter().take(MAX_ACTIONS).enumerate() {
        let fallback_name = if index == 0 {
            "Confirm".to_owned()
        } else if index == 1 {
            "Cancel".to_owned()
        } else {
            format!("Option {}", index.saturating_add(1))
        };
        let (raw_label, _, _, risk, disabled_reason) = parse_choice_option(raw_opt, &fallback_name);
        let Some(action_id) = action_builder.push(&raw_label, &fallback_name, risk, disabled_reason) else {
            continue;
        };
        let label = clean_single_line(&raw_label);
        let display_label = if label.is_empty() { action_id.clone() } else { label };
        action_refs.push(json!({ "id": action_id, "label": display_label }));
        option_labels.push(display_label);
    }

    if action_refs.is_empty() {
        if let Some(confirm_id) = action_builder.push("Confirm", "Confirm", None, None) {
            action_refs.push(json!({ "id": confirm_id, "label": "Confirm" }));
            option_labels.push("Confirm".to_owned());
        }
        if let Some(cancel_id) = action_builder.push("Cancel", "Cancel", None, None) {
            action_refs.push(json!({ "id": cancel_id, "label": "Cancel" }));
            option_labels.push("Cancel".to_owned());
        }
    }

    if !option_labels.is_empty() {
        fallback.push(format!("Actions: {}", option_labels.join(" / ")));
    }

    let prompt_text = description.or(title).unwrap_or("Please confirm how to proceed.");

    let mut warning_data = Map::new();
    if let Some(heading) = title {
        warning_data.insert("title".to_owned(), json!(heading));
    }
    warning_data.insert("text".to_owned(), json!(prompt_text));

    ProjectedKind {
        blocks: vec![
            SurfaceBlock {
                id: "confirm".to_owned(),
                kind: "Warning".to_owned(),
                data: Value::Object(warning_data),
            },
            SurfaceBlock {
                id: "confirm-actions".to_owned(),
                kind: "ActionGroup".to_owned(),
                data: json!({ "actions": action_refs }),
            },
        ],
        actions: action_builder.finish(),
    }
}

fn project_metrics(title: Option<&str>, data: &Map<String, Value>, fallback: &mut Vec<String>) -> ProjectedKind {
    let raw_items = data
        .get("items")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut blocks: Vec<SurfaceBlock> = Vec::new();

    for (index, item) in raw_items.iter().take(MAX_METRIC_ITEMS).enumerate() {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let label = first_clean_single_line(obj, &["label", "name", "title"])
            .unwrap_or_else(|| format!("Metric {}", index.saturating_add(1)));
        let value = obj
            .get("value")
            .map(value_to_clean_single_line)
            .filter(|val| !val.is_empty())
            .unwrap_or_else(|| "-".to_owned());
        let delta = optional_clean_single_line(obj.get("delta"));
        let trend = optional_clean_single_line(obj.get("trend"));
        let hint = optional_clean_single_line(obj.get("hint"));

        let mut metric_data = Map::new();
        metric_data.insert("label".to_owned(), json!(label));
        metric_data.insert("value".to_owned(), json!(value));
        if let Some(ref delta_text) = delta {
            metric_data.insert("delta".to_owned(), json!(delta_text));
        }
        if let Some(ref trend_text) = trend {
            metric_data.insert("trend".to_owned(), json!(trend_text));
        }
        if let Some(ref hint_text) = hint {
            metric_data.insert("hint".to_owned(), json!(hint_text));
        }

        blocks.push(SurfaceBlock {
            id: format!("metric-{}", index.saturating_add(1)),
            kind: "Metric".to_owned(),
            data: Value::Object(metric_data),
        });

        let mut line = format!("- {label}: {value}");
        if let Some(delta_text) = delta {
            line.push_str(" (");
            line.push_str(&delta_text);
            line.push(')');
        }
        fallback.push(line);
    }

    if blocks.is_empty()
        && let Some(heading) = title
    {
        blocks.push(SurfaceBlock {
            id: "metrics".to_owned(),
            kind: "Text".to_owned(),
            data: json!({ "text": heading }),
        });
    }

    ProjectedKind {
        blocks,
        actions: Vec::new(),
    }
}

fn project_table(title: Option<&str>, data: &Map<String, Value>, fallback: &mut Vec<String>) -> ProjectedKind {
    let raw_columns = data
        .get("columns")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut columns: Vec<(String, String)> = Vec::new();
    for (index, col) in raw_columns.iter().take(MAX_TABLE_COLUMNS).enumerate() {
        match col {
            Value::String(label) => {
                let cleaned = clean_single_line(label);
                if !cleaned.is_empty() {
                    columns.push((cleaned.clone(), cleaned));
                }
            }
            Value::Object(obj) => {
                let key = first_clean_single_line(obj, &["key", "name", "label"])
                    .unwrap_or_else(|| format!("col_{}", index.saturating_add(1)));
                let label = first_clean_single_line(obj, &["label", "title", "key"]).unwrap_or_else(|| key.clone());
                columns.push((key, label));
            }
            _ => {}
        }
    }

    let raw_rows = data
        .get("rows")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut rows: Vec<Vec<String>> = Vec::new();
    for raw_row in raw_rows.iter().take(MAX_TABLE_ROWS) {
        let cells: Vec<String> = match raw_row {
            Value::Array(items) => columns
                .iter()
                .enumerate()
                .map(|(col_idx, _)| items.get(col_idx).map(value_to_clean_single_line).unwrap_or_default())
                .collect(),
            Value::Object(obj) => columns
                .iter()
                .map(|(key, label)| {
                    obj.get(key)
                        .or_else(|| obj.get(label))
                        .map(value_to_clean_single_line)
                        .unwrap_or_default()
                })
                .collect(),
            _ => continue,
        };
        rows.push(cells);
    }

    let col_labels: Vec<String> = columns.iter().map(|(_, label)| label.clone()).collect();
    if !col_labels.is_empty() {
        fallback.push(col_labels.join(" | "));
    }
    if rows.is_empty() {
        let empty = optional_clean_single_line(data.get("empty_text")).unwrap_or_else(|| "(no rows)".to_owned());
        fallback.push(empty);
    } else {
        for row in &rows {
            fallback.push(row.join(" | "));
        }
    }

    let mut block_data = Map::new();
    if let Some(heading) = title {
        block_data.insert("title".to_owned(), json!(heading));
    }
    block_data.insert("columns".to_owned(), json!(col_labels));
    block_data.insert("rows".to_owned(), json!(rows));

    ProjectedKind {
        blocks: vec![SurfaceBlock {
            id: "table".to_owned(),
            kind: "TableFallback".to_owned(),
            data: Value::Object(block_data),
        }],
        actions: Vec::new(),
    }
}

fn project_chart(title: Option<&str>, data: &Map<String, Value>, fallback: &mut Vec<String>) -> ProjectedKind {
    let chart_type = optional_clean_single_line(data.get("chart_type")).unwrap_or_else(|| "bar".to_owned());
    let unit = optional_clean_single_line(data.get("unit"));
    let labels: Vec<String> = data
        .get("labels")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .take(MAX_TABLE_ROWS)
        .map(value_to_clean_single_line)
        .collect();
    let raw_series = data
        .get("series")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);

    let mut series_names: Vec<String> = Vec::new();
    let mut series_values: Vec<Vec<String>> = Vec::new();
    let mut scalar_series: Vec<String> = Vec::new();

    for (index, entry) in raw_series.iter().take(MAX_TABLE_COLUMNS).enumerate() {
        if let Some(obj) = entry.as_object() {
            let name = first_clean_single_line(obj, &["name", "label"])
                .unwrap_or_else(|| format!("Series {}", index.saturating_add(1)));
            let vals: Vec<String> = obj
                .get("values")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .take(MAX_TABLE_ROWS)
                .map(|val| format_chart_value(val, unit.as_deref()))
                .collect();
            series_names.push(name);
            series_values.push(vals);
        } else {
            scalar_series.push(format_chart_value(entry, unit.as_deref()));
        }
    }

    if series_names.is_empty() && !scalar_series.is_empty() {
        series_names.push("Value".to_owned());
        series_values.push(scalar_series);
    }

    let mut columns = Vec::with_capacity(series_names.len().saturating_add(1));
    columns.push("Label".to_owned());
    columns.extend(series_names.iter().cloned());

    let mut rows: Vec<Vec<String>> = Vec::new();
    fallback.push(format!("Chart ({chart_type})"));
    for (row_idx, label) in labels.iter().enumerate() {
        let mut row = Vec::with_capacity(columns.len());
        row.push(label.clone());
        let mut parts: Vec<String> = Vec::new();
        for (series_idx, name) in series_names.iter().enumerate() {
            let val = series_values
                .get(series_idx)
                .and_then(|vals| vals.get(row_idx))
                .cloned()
                .unwrap_or_else(|| "-".to_owned());
            parts.push(format!("{name}={val}"));
            row.push(val);
        }
        fallback.push(format!("- {label}: {}", parts.join(", ")));
        rows.push(row);
    }

    let mut block_data = Map::new();
    if let Some(heading) = title {
        block_data.insert("title".to_owned(), json!(heading));
    }
    block_data.insert("chart_type".to_owned(), json!(chart_type));
    if let Some(unit_text) = unit {
        block_data.insert("unit".to_owned(), json!(unit_text));
    }
    block_data.insert("columns".to_owned(), json!(columns));
    block_data.insert("rows".to_owned(), json!(rows));

    ProjectedKind {
        blocks: vec![SurfaceBlock {
            id: "chart".to_owned(),
            kind: "TableFallback".to_owned(),
            data: Value::Object(block_data),
        }],
        actions: Vec::new(),
    }
}

fn project_form(
    title: Option<&str>,
    description: Option<&str>,
    data: &Map<String, Value>,
    fallback: &mut Vec<String>,
) -> ProjectedKind {
    let raw_fields = data
        .get("fields")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let submit_label = optional_clean_single_line(data.get("submit_label")).unwrap_or_else(|| "Submit".to_owned());

    let mut fields: Vec<Value> = Vec::new();
    for (index, raw_field) in raw_fields.iter().take(MAX_FORM_FIELDS).enumerate() {
        let Some(obj) = raw_field.as_object() else {
            continue;
        };
        let name = first_clean_single_line(obj, &["name", "id"])
            .unwrap_or_else(|| format!("field_{}", index.saturating_add(1)));
        let label = first_clean_single_line(obj, &["label", "title"]).unwrap_or_else(|| name.clone());
        let field_type = optional_clean_single_line(obj.get("type")).unwrap_or_else(|| "text".to_owned());
        let required = obj.get("required").and_then(Value::as_bool).unwrap_or(false);
        let placeholder = optional_clean_single_line(obj.get("placeholder"));
        let help = optional_clean_single_line(obj.get("help"));

        let mut field_map = Map::new();
        field_map.insert("name".to_owned(), json!(name));
        field_map.insert("label".to_owned(), json!(label));
        field_map.insert("type".to_owned(), json!(field_type));
        field_map.insert("required".to_owned(), json!(required));
        if let Some(ref ph) = placeholder {
            field_map.insert("placeholder".to_owned(), json!(ph));
        }
        if let Some(ref help_text) = help {
            field_map.insert("help".to_owned(), json!(help_text));
        }
        if let Some(opts) = obj.get("options").and_then(Value::as_array) {
            let cleaned_opts: Vec<Value> = opts
                .iter()
                .take(MAX_FORM_FIELDS)
                .filter_map(|opt| match opt {
                    Value::String(text) => {
                        let s = clean_single_line(text);
                        (!s.is_empty()).then(|| json!({ "label": s, "value": s }))
                    }
                    Value::Object(opt_obj) => {
                        let opt_label = first_clean_single_line(opt_obj, &["label", "value"])?;
                        let opt_val =
                            first_clean_single_line(opt_obj, &["value", "label"]).unwrap_or_else(|| opt_label.clone());
                        Some(json!({ "label": opt_label, "value": opt_val }))
                    }
                    _ => None,
                })
                .collect();
            if !cleaned_opts.is_empty() {
                field_map.insert("options".to_owned(), Value::Array(cleaned_opts));
            }
        }
        fields.push(Value::Object(field_map));

        let req_marker = if required { ", required" } else { "" };
        fallback.push(format!("- {label} ({field_type}{req_marker})"));
    }

    let mut action_builder = ActionBuilder::new();
    let _ = action_builder.push(&submit_label, "Submit", None, None);
    fallback.push(format!("Action: {submit_label}"));

    let mut block_data = Map::new();
    if let Some(heading) = title {
        block_data.insert("title".to_owned(), json!(heading));
    }
    if let Some(desc) = description {
        block_data.insert("description".to_owned(), json!(desc));
    }
    block_data.insert("fields".to_owned(), Value::Array(fields));
    block_data.insert("submit_label".to_owned(), json!(submit_label));

    ProjectedKind {
        blocks: vec![SurfaceBlock {
            id: "form".to_owned(),
            kind: "Form".to_owned(),
            data: Value::Object(block_data),
        }],
        actions: action_builder.finish(),
    }
}

fn project_card(
    title: Option<&str>,
    description: Option<&str>,
    data: &Map<String, Value>,
    fallback: &mut Vec<String>,
) -> ProjectedKind {
    let data_title = optional_clean_single_line(data.get("title"));
    let effective_title = title.map(str::to_owned).or(data_title);
    if title.is_none()
        && let Some(ref heading) = effective_title
    {
        fallback.push(heading.clone());
    }

    let badge = optional_clean_single_line(data.get("badge"));
    if let Some(ref badge_text) = badge {
        fallback.push(format!("[{badge_text}]"));
    }

    let body = optional_clean_multiline(data.get("body"));
    if let Some(ref body_text) = body {
        fallback.push(body_text.clone());
    }

    let raw_link = extract_link_field(data);
    let safe_link = raw_link.as_deref().filter(|url| is_safe_https_url(url));
    if let Some(ref link_text) = raw_link {
        fallback.push(format!("Link: {link_text}"));
    }

    let mut blocks: Vec<SurfaceBlock> = Vec::new();
    let card_markdown = build_card_markdown(
        effective_title.as_deref(),
        description,
        body.as_deref(),
        badge.as_deref(),
    );
    if !card_markdown.is_empty() || safe_link.is_some() {
        let mut body_data = Map::new();
        body_data.insert("text".to_owned(), json!(card_markdown));
        if let Some(url) = safe_link {
            body_data.insert("url".to_owned(), json!(url));
        }
        blocks.push(SurfaceBlock {
            id: "card-body".to_owned(),
            kind: "Markdown".to_owned(),
            data: Value::Object(body_data),
        });
    }

    if let Some(raw_fields) = data.get("fields").and_then(Value::as_array) {
        let mut kv_items: Vec<Value> = Vec::new();
        for raw_field in raw_fields.iter().take(MAX_CARD_FIELDS) {
            let Some(obj) = raw_field.as_object() else {
                continue;
            };
            let Some(label) = first_clean_single_line(obj, &["label", "key", "name"]) else {
                continue;
            };
            let value = obj.get("value").map(value_to_clean_single_line).unwrap_or_default();
            fallback.push(format!("- {label}: {value}"));
            let mut item = Map::new();
            item.insert("key".to_owned(), json!(label));
            item.insert("value".to_owned(), json!(value));
            if let Some(field_link) = extract_link_field(obj) {
                if is_safe_https_url(&field_link) {
                    item.insert("url".to_owned(), json!(field_link));
                } else {
                    fallback.push(format!("  Link: {field_link}"));
                }
            }
            kv_items.push(Value::Object(item));
        }
        if !kv_items.is_empty() {
            blocks.push(SurfaceBlock {
                id: "card-fields".to_owned(),
                kind: "KeyValue".to_owned(),
                data: json!({ "items": kv_items }),
            });
        }
    }

    let mut action_builder = ActionBuilder::new();
    let mut action_refs: Vec<Value> = Vec::new();
    if let Some(raw_actions) = data.get("actions").and_then(Value::as_array) {
        let mut labels_for_fallback: Vec<String> = Vec::new();
        for (index, raw_action) in raw_actions.iter().take(MAX_ACTIONS).enumerate() {
            let fallback_name = format!("Action {}", index.saturating_add(1));
            let (raw_label, _, _, risk, disabled_reason) = parse_choice_option(raw_action, &fallback_name);
            let Some(action_id) = action_builder.push(&raw_label, &fallback_name, risk, disabled_reason) else {
                continue;
            };
            let label = clean_single_line(&raw_label);
            let display_label = if label.is_empty() { action_id.clone() } else { label };
            let mut action_obj = Map::new();
            action_obj.insert("id".to_owned(), json!(action_id));
            action_obj.insert("label".to_owned(), json!(display_label));
            if let Some(obj) = raw_action.as_object()
                && let Some(action_link) = extract_link_field(obj)
            {
                if is_safe_https_url(&action_link) {
                    action_obj.insert("url".to_owned(), json!(action_link));
                } else {
                    fallback.push(format!("Link ({display_label}): {action_link}"));
                }
            }
            action_refs.push(Value::Object(action_obj));
            labels_for_fallback.push(display_label);
        }
        if !labels_for_fallback.is_empty() {
            fallback.push(format!("Actions: {}", labels_for_fallback.join(" / ")));
        }
        if !action_refs.is_empty() {
            blocks.push(SurfaceBlock {
                id: "card-actions".to_owned(),
                kind: "ActionGroup".to_owned(),
                data: json!({ "actions": action_refs }),
            });
        }
    }

    ProjectedKind {
        blocks,
        actions: action_builder.finish(),
    }
}

fn build_card_markdown(
    title: Option<&str>,
    description: Option<&str>,
    body: Option<&str>,
    badge: Option<&str>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(heading) = title {
        if let Some(badge_text) = badge {
            parts.push(format!("**{heading}** [{badge_text}]"));
        } else {
            parts.push(format!("**{heading}**"));
        }
    } else if let Some(badge_text) = badge {
        parts.push(format!("[{badge_text}]"));
    }
    if let Some(desc) = description {
        parts.push(desc.to_owned());
    }
    if let Some(body_text) = body {
        parts.push(body_text.to_owned());
    }
    parts.join("\n\n")
}

fn parse_choice_option(
    raw_opt: &Value,
    fallback: &str,
) -> (String, Option<String>, Option<String>, Option<String>, Option<String>) {
    match raw_opt {
        Value::String(text) => (text.clone(), Some(clean_single_line(text)), None, None, None),
        Value::Object(obj) => {
            let label = first_raw_string(obj, &["label", "title", "name", "value", "id"])
                .unwrap_or_else(|| fallback.to_owned());
            let value = first_clean_single_line(obj, &["value", "id"]);
            let desc = optional_clean_single_line(obj.get("description"));
            let risk = obj
                .get("variant")
                .and_then(Value::as_str)
                .filter(|variant| variant.eq_ignore_ascii_case("danger"))
                .map(|_| "high".to_owned());
            let disabled_reason = obj
                .get("disabled")
                .and_then(Value::as_bool)
                .filter(|disabled| *disabled)
                .map(|_| "disabled".to_owned());
            (label, value, desc, risk, disabled_reason)
        }
        _ => (fallback.to_owned(), None, None, None, None),
    }
}

fn normalize_progress_status(raw: Option<&str>) -> &'static str {
    let lower = raw.map_or_else(String::new, |value| value.trim().to_ascii_lowercase());
    match lower.as_str() {
        "completed" | "done" | "succeeded" | "success" => "completed",
        "in_progress" | "running" | "active" | "working" => "in_progress",
        "failed" | "error" | "denied" | "cancelled" => "failed",
        _ => "pending",
    }
}

fn value_as_percent(value: &Value) -> Option<u32> {
    if let Some(num) = value.as_u64() {
        return Some(u32::try_from(num).unwrap_or(100).min(100));
    }
    if let Some(num) = value.as_i64() {
        return Some(u32::try_from(num.clamp(0, 100)).unwrap_or(0));
    }
    if let Some(num) = value.as_f64()
        && num.is_finite()
    {
        let rounded = format!("{:.0}", num.clamp(0.0, 100.0));
        if let Ok(pct) = rounded.parse::<u32>() {
            return Some(pct.min(100));
        }
    }
    None
}

fn format_chart_value(value: &Value, unit: Option<&str>) -> String {
    let base = value_to_clean_single_line(value);
    if base.is_empty() {
        return "-".to_owned();
    }
    match unit {
        Some(unit_text) if !unit_text.is_empty() => format!("{base}{unit_text}"),
        _ => base,
    }
}

fn extract_link_field(obj: &Map<String, Value>) -> Option<String> {
    for key in ["url", "href", "link"] {
        if let Some(val) = obj.get(key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(clean_single_line(trimmed));
            }
        }
    }
    None
}

/// Only allow `https://` URLs with a non-IP, non-localhost domain in structured link fields.
fn is_safe_https_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.is_empty() || bare.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    let lower = bare.to_ascii_lowercase();
    lower != "localhost" && !lower.ends_with(".localhost") && !lower.ends_with(".local")
}

fn sanitize_surface_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .take(MAX_SURFACE_ID_CHARS)
        .collect();
    if cleaned.is_empty() { "card".to_owned() } else { cleaned }
}

fn first_raw_string(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(text) = obj.get(*key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn first_clean_single_line(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(cleaned) = optional_clean_single_line(obj.get(*key)) {
            return Some(cleaned);
        }
    }
    None
}

fn optional_clean_single_line(value: Option<&Value>) -> Option<String> {
    let text = value.and_then(Value::as_str)?;
    let cleaned = clean_single_line(text);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn optional_clean_multiline(value: Option<&Value>) -> Option<String> {
    let text = value.and_then(Value::as_str)?;
    let cleaned = clean_multiline(text);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn value_to_clean_single_line(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(num) => num.to_string(),
        Value::String(text) => clean_single_line(text),
        Value::Array(_) | Value::Object(_) => clean_single_line(&value.to_string()),
    }
}

fn clean_single_line(raw: &str) -> String {
    let stripped = strip_benign_html_tags(raw);
    stripped
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn clean_multiline(raw: &str) -> String {
    let stripped = strip_benign_html_tags(raw);
    stripped
        .chars()
        .map(|ch| {
            if ch.is_control() && ch != '\n' && ch != '\t' {
                ' '
            } else {
                ch
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Returns `true` when `text` contains active markup tokens that `surface_schema::validate`
/// must reject (so they are never silently rewritten into an emitted surface).
fn contains_forbidden_markup(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("<script")
        || lower.contains("<iframe")
        || lower.contains("<html")
        || lower.contains("javascript:")
        || lower.contains("onerror=")
        || lower.contains("onclick=")
}

/// Strip benign raw HTML tags (such as `<b>`, `<div>`, `<span>`) while leaving
/// forbidden markup tokens intact so `surface_schema::validate` rejects the
/// surface cleanly with `SchemaError::Markup`.
fn strip_benign_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor: usize = 0;

    while let Some(rest) = input.get(cursor..) {
        let Some(rel_lt) = rest.find('<') else {
            out.push_str(rest);
            break;
        };
        let lt = cursor.saturating_add(rel_lt);
        if let Some(before) = input.get(cursor..lt) {
            out.push_str(before);
        }
        let after_lt = lt.saturating_add(1);
        let starts_tag = input
            .get(after_lt..)
            .and_then(|tail| tail.chars().next())
            .is_some_and(|ch| ch == '/' || ch.is_ascii_alphabetic());

        if starts_tag
            && let Some(tag_rest) = input.get(after_lt..)
            && let Some(rel_gt) = tag_rest.find('>')
        {
            let end = after_lt.saturating_add(rel_gt).saturating_add(1);
            if let Some(tag) = input.get(lt..end) {
                if contains_forbidden_markup(tag) {
                    out.push_str(tag);
                }
                cursor = end;
                continue;
            }
        }

        out.push('<');
        cursor = after_lt;
    }

    out
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_none() {
        return prefix;
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = prefix.chars().take(keep).collect();
    out.push('…');
    out
}
