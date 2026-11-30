//! What the chat transcript shows of a context switch, an in-place compaction
//! and a provider retry. Display only: nothing here changes the history sent
//! to the model or what is stored.

use crate::agent::compaction::{MANUAL_COMPACT_TRIGGER, is_context_handoff_turn, parse_context_handoff_note};
use serde_json::Value;
use std::fmt::Write;

/// Column at which long text of a handoff block (the summary) is wrapped,
/// before its indent.
const WRAP_COLUMNS: usize = 84;

/// Width the switch divider is padded to with `-`.
const DIVIDER_COLUMNS: usize = 80;

/// Known handoff note fields in display order, with their labels. Fields not
/// listed follow them under their own key, so no field is ever hidden.
const HANDOFF_FIELD_LABELS: [(&str, &str); 21] = [
    ("trigger", "trigger"),
    ("from_generation", "from generation"),
    ("to_generation", "to generation"),
    ("created_at", "created at"),
    ("summary_status", "summary status"),
    ("summary", "summary"),
    ("skills_in_use", "skills in use"),
    ("source_message_count", "moved messages"),
    ("source_token_estimate", "moved tokens (estimate)"),
    ("retained_recent_message_count", "kept recent messages"),
    ("unpersisted_companion_count", "unpersisted companions"),
    ("folded_tool_roundtrips", "folded tool round-trips"),
    ("folded_tool_roundtrips_notice", "folded tool round-trips notice"),
    ("provenance_status", "provenance"),
    ("source_event_range", "source event range"),
    ("lookup", "lookup"),
    ("handoff_event_id", "handoff id"),
    ("parent_handoff_event_id", "parent handoff id"),
    ("kind", "kind"),
    ("strategy", "strategy"),
    ("schema_version", "schema version"),
];

/// The readable block shown in place of a stored context-handoff turn: a
/// title line (`Context handoff`, plus the generation when the note has one)
/// and every field of the note as a labelled line. `None` when the turn is no
/// handoff or its note does not parse; the turn is then shown as stored.
pub(crate) fn handoff_display_text(role: &str, content: &str) -> Option<String> {
    if !is_context_handoff_turn(role, content) {
        return None;
    }
    let note = parse_context_handoff_note(content)?;
    let fields = note.as_object()?;
    let mut text = fields.get("to_generation").and_then(Value::as_u64).map_or_else(
        || "Context handoff".to_owned(),
        |generation| format!("Context handoff (generation {generation})"),
    );
    for (key, label) in HANDOFF_FIELD_LABELS {
        if let Some(value) = fields.get(key) {
            push_field(&mut text, 1, label, value);
        }
    }
    for (key, value) in fields {
        if !HANDOFF_FIELD_LABELS.iter().any(|(known, _)| known == key) {
            push_field(&mut text, 1, key, value);
        }
    }
    Some(text)
}

fn push_field(text: &mut String, depth: usize, label: &str, value: &Value) {
    let indent = "  ".repeat(depth);
    match value {
        Value::Object(map) if map.is_empty() => {
            let _ = write!(text, "\n{indent}{label}: (none)");
        }
        Value::Object(map) => {
            let _ = write!(text, "\n{indent}{label}:");
            for (key, nested) in map {
                push_field(text, depth.saturating_add(1), key, nested);
            }
        }
        Value::Array(items) if items.is_empty() => {
            let _ = write!(text, "\n{indent}{label}: (none)");
        }
        Value::Array(items) => {
            let _ = write!(text, "\n{indent}{label}:");
            for item in items {
                push_field(text, depth.saturating_add(1), "-", item);
            }
        }
        Value::String(body) if body.contains('\n') || body.chars().count() > WRAP_COLUMNS => {
            let _ = write!(text, "\n{indent}{label}:");
            push_wrapped(text, &"  ".repeat(depth.saturating_add(1)), body);
        }
        Value::String(body) => {
            let _ = write!(text, "\n{indent}{label}: {body}");
        }
        Value::Null => {
            let _ = write!(text, "\n{indent}{label}: none");
        }
        Value::Bool(_) | Value::Number(_) => {
            let _ = write!(text, "\n{indent}{label}: {value}");
        }
    }
}

/// `body` word-wrapped at [`WRAP_COLUMNS`], each line after `indent`; the
/// line breaks of `body` are kept.
fn push_wrapped(text: &mut String, indent: &str, body: &str) {
    for source_line in body.lines() {
        let _ = write!(text, "\n{indent}");
        let mut line_len = 0_usize;
        for word in source_line.split_whitespace() {
            let word_len = word.chars().count();
            if line_len > 0 && line_len.saturating_add(1).saturating_add(word_len) > WRAP_COLUMNS {
                let _ = write!(text, "\n{indent}");
                line_len = 0;
            }
            if line_len > 0 {
                text.push(' ');
                line_len = line_len.saturating_add(1);
            }
            text.push_str(word);
            line_len = line_len.saturating_add(word_len);
        }
    }
}

/// The divider inserted into the transcript where a compaction was adopted.
/// `new_handoff` is the handoff message this compaction wrote, if any (a
/// context switch); without one it is an in-place compaction. The trigger and
/// the generations come from the handoff note; without a note only a manual
/// `/compact` (`manual`) names its trigger.
pub(crate) fn switch_divider(new_handoff: Option<&str>, manual: bool) -> String {
    let note = new_handoff.and_then(parse_context_handoff_note);
    let mut parts = vec![if new_handoff.is_some() {
        "Context switch".to_owned()
    } else {
        "Context compaction".to_owned()
    }];
    match note
        .as_ref()
        .and_then(|note| note.get("trigger"))
        .and_then(Value::as_str)
    {
        Some(trigger) => parts.push(format!("trigger: {}", trigger_label(trigger))),
        None if manual => parts.push("trigger: manual command".to_owned()),
        None => {}
    }
    let generation = |key: &str| note.as_ref().and_then(|note| note.get(key)).and_then(Value::as_u64);
    match (generation("from_generation"), generation("to_generation")) {
        (Some(from), Some(to)) => parts.push(format!("generation {from} -> {to}")),
        (None, Some(to)) => parts.push(format!("generation {to}")),
        _ => {}
    }
    let mut divider = format!("-- {} ", parts.join(" | "));
    let padding = DIVIDER_COLUMNS.saturating_sub(divider.chars().count());
    divider.extend(std::iter::repeat_n('-', padding));
    divider
}

/// A trigger name of a handoff note with the point it names, e.g.
/// `between turns (chat_preflight)`; an unknown name is shown as it is.
fn trigger_label(trigger: &str) -> String {
    let point = if trigger == MANUAL_COMPACT_TRIGGER || trigger.contains("manual") {
        Some("manual command")
    } else if trigger.contains("overflow") {
        Some("provider overflow")
    } else if trigger == "after_tools" {
        Some("inside a tool round")
    } else if trigger == "pre_provider_call" {
        Some("before a provider call")
    } else if trigger.contains("preflight") {
        Some("between turns")
    } else {
        None
    };
    point.map_or_else(|| trigger.to_owned(), |point| format!("{point} ({trigger})"))
}

/// The status line of a provider retry: `attempt` counts the retries from
/// 1, `class` names the failure, `wait_ms` the wait before the next attempt
/// when the producer knows it and `retry_at` when that wait ends (shown in
/// UTC and local time).
pub(crate) fn retry_notice(
    attempt: u32,
    class: crate::providers::retry_notice::ProviderRetryClass,
    wait_ms: Option<u64>,
    retry_at: Option<chrono::DateTime<chrono::Utc>>,
) -> String {
    let label = class.label();
    let until = retry_at.map_or_else(String::new, |retry_at| {
        format!(
            ", until {} UTC ({} local)",
            retry_at.format("%Y-%m-%d %H:%M:%S"),
            retry_at.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S")
        )
    });
    wait_ms.map_or_else(
        || format!("Provider retry {attempt} ({label}); retrying{until}."),
        |wait_ms| {
            format!(
                "Provider retry {attempt} ({label}); retrying in {}{until}.",
                format_wait(wait_ms)
            )
        },
    )
}

/// A wait in seconds, with one decimal below ten seconds (`0.5 s`, `6 s`).
fn format_wait(wait_ms: u64) -> String {
    let (seconds, tenths) = (wait_ms / 1_000, (wait_ms % 1_000) / 100);
    if seconds < 10 && tenths > 0 {
        format!("{seconds}.{tenths} s")
    } else {
        format!("{seconds} s")
    }
}

/// The status line of a provider fallback to `next` (`provider/model`).
pub(crate) fn fallback_notice(next: &str) -> String {
    format!("Provider fallback: trying {next} next.")
}
