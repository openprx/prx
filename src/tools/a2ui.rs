//! Built-in declarative A2UI & AG-UI client-action tools (`render_ui`, `ui_action`).
//!
//! Both tools are strictly declarative and side-effect-free on the host: they validate
//! caller-provided payloads and emit canonical JSON descriptors that the Web Console
//! projects into interactive A2UI surfaces or allowlisted client-side UI actions.

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use anyhow::Context;
use async_trait::async_trait;
use serde_json::{Map, Value, json};

pub const RENDER_UI_TOOL_NAME: &str = "render_ui";
pub const UI_ACTION_TOOL_NAME: &str = "ui_action";

const A2UI_VERSION: &str = "1.0";

const RENDER_UI_KINDS: &[&str] = &[
    "form", "choices", "confirm", "table", "chart", "metrics", "progress", "card",
];

const CHART_TYPES: &[&str] = &["bar", "line", "pie"];

const UI_ACTIONS: &[&str] = &[
    "open_drawer",
    "open_artifact",
    "navigate",
    "toast",
    "set_draft",
    "copy_text",
    "set_detail_mode",
];

const DRAWER_TABS: &[&str] = &["files", "changes", "terminal", "plugins", "browser"];

const DETAIL_MODES: &[&str] = &["compact", "standard", "detailed"];

const ALLOWED_NAVIGATE_ROUTES: &[&str] = &[
    "/chat",
    "/overview",
    "/agents",
    "/skills",
    "/prompts",
    "/cron",
    "/approvals",
    "/logs",
    "/cost",
    "/settings",
    "/market",
    "/diy",
    "/memory",
    "/channels",
    "/mcp",
];

fn tool_error(message: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(message.into()),
    }
}

fn generate_surface_id() -> String {
    let short: String = uuid::Uuid::new_v4().simple().to_string().chars().take(8).collect();
    format!("a2ui-{short}")
}

fn optional_trimmed_string(args: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

fn has_non_empty_array(data: &Map<String, Value>, key: &str) -> bool {
    data.get(key)
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
}

fn has_non_empty_string(data: &Map<String, Value>, key: &str) -> bool {
    data.get(key)
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
}

fn validate_render_ui_data(kind: &str, title: Option<&str>, data: &Map<String, Value>) -> Result<(), String> {
    match kind {
        "form" => {
            if !has_non_empty_array(data, "fields") {
                return Err("`render_ui` kind `form` requires a non-empty `data.fields` array".to_owned());
            }
        }
        "choices" | "confirm" => {
            if !has_non_empty_array(data, "options") {
                return Err(format!(
                    "`render_ui` kind `{kind}` requires a non-empty `data.options` array"
                ));
            }
        }
        "table" => {
            if !has_non_empty_array(data, "columns") {
                return Err("`render_ui` kind `table` requires a non-empty `data.columns` array".to_owned());
            }
            if !data.get("rows").is_some_and(Value::is_array) {
                return Err("`render_ui` kind `table` requires a `data.rows` array".to_owned());
            }
        }
        "chart" => {
            let chart_type = data.get("chart_type").and_then(Value::as_str);
            if !chart_type.is_some_and(|ct| CHART_TYPES.contains(&ct)) {
                return Err(
                    "`render_ui` kind `chart` requires `data.chart_type` to be one of: bar, line, pie".to_owned(),
                );
            }
            if !has_non_empty_array(data, "labels") {
                return Err("`render_ui` kind `chart` requires a non-empty `data.labels` array".to_owned());
            }
            if !has_non_empty_array(data, "series") {
                return Err("`render_ui` kind `chart` requires a non-empty `data.series` array".to_owned());
            }
        }
        "metrics" => {
            if !has_non_empty_array(data, "items") {
                return Err("`render_ui` kind `metrics` requires a non-empty `data.items` array".to_owned());
            }
        }
        "progress" => {
            if !has_non_empty_array(data, "items") {
                return Err("`render_ui` kind `progress` requires a non-empty `data.items` array".to_owned());
            }
        }
        "card" => {
            let has_top_title = title.is_some_and(|t| !t.trim().is_empty());
            if !has_non_empty_string(data, "body") && !has_non_empty_string(data, "title") && !has_top_title {
                return Err("`render_ui` kind `card` requires a non-empty `data.body` string or `title`".to_owned());
            }
        }
        _ => {
            return Err(format!("Unsupported `render_ui` kind `{kind}`"));
        }
    }
    Ok(())
}

fn validate_navigate_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') {
        return Err("`ui_action` `navigate` requires `params.path` starting with `/`".to_owned());
    }
    if path.contains("..")
        || path.contains("//")
        || path.contains('\\')
        || path.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err("`ui_action` `navigate` rejected unsafe characters in `params.path`".to_owned());
    }
    let route = path.split(['?', '#']).next().unwrap_or("");
    if !ALLOWED_NAVIGATE_ROUTES.contains(&route) {
        return Err(format!(
            "`ui_action` `navigate` route `{route}` is not in the allowlisted Console routes"
        ));
    }
    Ok(())
}

fn validate_ui_action_params(action: &str, params: &Map<String, Value>) -> Result<(), String> {
    match action {
        "open_drawer" => {
            if let Some(tab_val) = params.get("tab")
                && !tab_val.is_null()
            {
                let Some(tab) = tab_val.as_str() else {
                    return Err("`ui_action` `open_drawer` `params.tab` must be a string".to_owned());
                };
                if !DRAWER_TABS.contains(&tab) {
                    return Err(format!(
                        "`ui_action` `open_drawer` `params.tab` must be one of: {}",
                        DRAWER_TABS.join(", ")
                    ));
                }
            }
        }
        "open_artifact" => {
            if !has_non_empty_string(params, "content") {
                return Err("`ui_action` `open_artifact` requires a non-empty `params.content` string".to_owned());
            }
        }
        "navigate" => {
            let Some(path) = params.get("path").and_then(Value::as_str) else {
                return Err("`ui_action` `navigate` requires a `params.path` string".to_owned());
            };
            validate_navigate_path(path)?;
        }
        "toast" => {
            if !has_non_empty_string(params, "message") {
                return Err("`ui_action` `toast` requires a non-empty `params.message` string".to_owned());
            }
        }
        "set_draft" => {
            if params.get("text").and_then(Value::as_str).is_none() {
                return Err("`ui_action` `set_draft` requires a `params.text` string".to_owned());
            }
        }
        "copy_text" => {
            let valid = params
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if !valid {
                return Err("`ui_action` `copy_text` requires a non-empty `params.text` string".to_owned());
            }
        }
        "set_detail_mode" => {
            let mode = params.get("mode").and_then(Value::as_str);
            if !mode.is_some_and(|m| DETAIL_MODES.contains(&m)) {
                return Err(format!(
                    "`ui_action` `set_detail_mode` requires `params.mode` to be one of: {}",
                    DETAIL_MODES.join(", ")
                ));
            }
        }
        _ => return Err(format!("Unsupported `ui_action` action `{action}`")),
    }
    Ok(())
}

/// Built-in declarative A2UI surface rendering tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct RenderUiTool;

impl RenderUiTool {
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for RenderUiTool {
    fn name(&self) -> &str {
        RENDER_UI_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Render an interactive declarative A2UI surface directly inside the user's Web Console \
         conversation (form, choices/confirm, sortable table, SVG chart, KPI metrics, task \
         progress/checklist, or rich card). Strictly declarative and read-only: performs no \
         filesystem or network side effects."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "kind": {
                    "type": "string",
                    "enum": RENDER_UI_KINDS,
                    "description": "Declarative A2UI surface kind."
                },
                "surface_id": {
                    "type": "string",
                    "description": "Optional stable surface ID (auto-generated as a2ui-<short_uuid> when omitted or empty)."
                },
                "title": {
                    "type": "string",
                    "description": "Optional surface heading."
                },
                "description": {
                    "type": "string",
                    "description": "Optional helper text or subtitle."
                },
                "data": {
                    "type": "object",
                    "description": "Kind-specific structured payload for the A2UI surface."
                }
            },
            "required": ["kind", "data"]
        })
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let Some(obj) = args.as_object() else {
            return Ok(tool_error("`render_ui` arguments must be a JSON object"));
        };
        let Some(kind) = obj.get("kind").and_then(Value::as_str) else {
            return Ok(tool_error("`render_ui` requires a string `kind`"));
        };
        if !RENDER_UI_KINDS.contains(&kind) {
            return Ok(tool_error(format!(
                "`render_ui` `kind` must be one of: {}",
                RENDER_UI_KINDS.join(", ")
            )));
        }
        let surface_id = match optional_trimmed_string(obj, "surface_id") {
            Ok(Some(id)) => id,
            Ok(None) => generate_surface_id(),
            Err(err) => return Ok(tool_error(err)),
        };
        let title = match optional_trimmed_string(obj, "title") {
            Ok(val) => val,
            Err(err) => return Ok(tool_error(err)),
        };
        let description = match optional_trimmed_string(obj, "description") {
            Ok(val) => val,
            Err(err) => return Ok(tool_error(err)),
        };
        let Some(data) = obj.get("data").and_then(Value::as_object) else {
            return Ok(tool_error("`render_ui` requires a JSON object `data`"));
        };
        if let Err(err) = validate_render_ui_data(kind, title.as_deref(), data) {
            return Ok(tool_error(err));
        }

        let mut payload = Map::new();
        payload.insert("a2ui_version".to_owned(), json!(A2UI_VERSION));
        payload.insert("surface_id".to_owned(), json!(surface_id));
        payload.insert("kind".to_owned(), json!(kind));
        if let Some(title) = title {
            payload.insert("title".to_owned(), json!(title));
        }
        if let Some(description) = description {
            payload.insert("description".to_owned(), json!(description));
        }
        payload.insert("data".to_owned(), Value::Object(data.clone()));

        let output = serde_json::to_string(&Value::Object(payload)).context("serialize render_ui descriptor")?;
        Ok(ToolResult {
            success: true,
            output,
            error: None,
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Communication]
    }
}

/// Built-in safe allowlisted Web Console client-side UI action tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct UiActionTool;

impl UiActionTool {
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for UiActionTool {
    fn name(&self) -> &str {
        UI_ACTION_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Trigger a safe allowlisted client-side UI action in the user's Web Console (open right \
         workspace drawer, open artifact canvas, show toast notification, prefill composer draft, \
         copy text, switch chat detail mode, or navigate to a Console view). Strictly declarative \
         and read-only: performs no server filesystem or network side effects."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "action": {
                    "type": "string",
                    "enum": UI_ACTIONS,
                    "description": "Allowlisted client-side Web Console UI action."
                },
                "params": {
                    "type": "object",
                    "description": "Action-specific parameter object (defaults to {})."
                }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let Some(obj) = args.as_object() else {
            return Ok(tool_error("`ui_action` arguments must be a JSON object"));
        };
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return Ok(tool_error("`ui_action` requires a string `action`"));
        };
        if !UI_ACTIONS.contains(&action) {
            return Ok(tool_error(format!(
                "`ui_action` `action` must be one of: {}",
                UI_ACTIONS.join(", ")
            )));
        }
        let params = match obj.get("params") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) => map.clone(),
            Some(_) => return Ok(tool_error("`ui_action` `params` must be a JSON object")),
        };
        if let Err(err) = validate_ui_action_params(action, &params) {
            return Ok(tool_error(err));
        }

        let payload = json!({
            "agui_client_action": true,
            "action": action,
            "params": Value::Object(params),
        });
        let output = serde_json::to_string(&payload).context("serialize ui_action descriptor")?;
        Ok(ToolResult {
            success: true,
            output,
            error: None,
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Communication]
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::indexing_slicing)]

    use super::*;

    #[test]
    fn metadata_and_policy_registration_are_read_only_and_strict() {
        let render_tool = RenderUiTool::new();
        let action_tool = UiActionTool::new();

        assert_eq!(render_tool.name(), "render_ui");
        assert_eq!(action_tool.name(), "ui_action");
        assert_ne!(render_tool.description(), "");
        assert_ne!(action_tool.description(), "");

        for schema in [render_tool.parameters_schema(), action_tool.parameters_schema()] {
            assert_eq!(schema.get("additionalProperties"), Some(&json!(false)));
        }

        for name in [render_tool.name(), action_tool.name()] {
            assert!(
                crate::security::policy::is_read_only_tool(name),
                "{name} must be registered in READ_ONLY_TOOLS"
            );
            assert!(
                !crate::tools::capability::policy::plan_intercepts_tool(name),
                "{name} must not be intercepted in Plan mode"
            );
        }
    }

    #[tokio::test]
    async fn render_ui_accepts_all_declared_kinds_and_generates_surface_id() {
        let tool = RenderUiTool::new();
        let cases = [
            (
                "form",
                json!({
                    "kind": "form",
                    "title": "Deploy config",
                    "description": "Configure target",
                    "data": { "fields": [{ "name": "env", "type": "text" }] }
                }),
            ),
            (
                "choices",
                json!({
                    "kind": "choices",
                    "surface_id": "choice-1",
                    "data": { "options": [{ "id": "a", "label": "Alpha" }] }
                }),
            ),
            (
                "confirm",
                json!({
                    "kind": "confirm",
                    "data": { "options": [{ "id": "yes", "label": "Confirm" }, { "id": "no", "label": "Cancel" }] }
                }),
            ),
            (
                "table",
                json!({
                    "kind": "table",
                    "data": { "columns": ["Name", "Latency"], "rows": [["api", "12ms"]] }
                }),
            ),
            (
                "chart",
                json!({
                    "kind": "chart",
                    "data": { "chart_type": "bar", "labels": ["Mon", "Tue"], "series": [{ "name": "Req", "values": [10, 20] }] }
                }),
            ),
            (
                "metrics",
                json!({
                    "kind": "metrics",
                    "data": { "items": [{ "label": "Uptime", "value": "99.99%" }] }
                }),
            ),
            (
                "progress",
                json!({
                    "kind": "progress",
                    "title": "Release plan",
                    "data": { "items": [{ "label": "Build", "status": "done" }, { "label": "Test", "status": "running" }] }
                }),
            ),
            (
                "card",
                json!({
                    "kind": "card",
                    "data": { "body": "All checks green." }
                }),
            ),
        ];

        for (expected_kind, args) in cases {
            let res = tool.execute(args).await.expect("test: execute render_ui");
            assert!(
                res.success,
                "expected success for kind {expected_kind}: {:?}",
                res.error
            );
            assert!(res.error.is_none());
            let parsed: Value = serde_json::from_str(&res.output).expect("test: valid JSON output");
            assert_eq!(parsed["a2ui_version"], "1.0");
            assert_eq!(parsed["kind"], expected_kind);
            let sid = parsed["surface_id"].as_str().expect("test: surface_id string");
            if expected_kind == "choices" {
                assert_eq!(sid, "choice-1");
            } else {
                assert!(sid.starts_with("a2ui-"), "unexpected generated surface_id: {sid}");
                assert_eq!(sid.len(), "a2ui-".len() + 8);
            }
            assert!(parsed["data"].is_object());
        }

        // Card with top-level title and empty body also passes.
        let card_title = tool
            .execute(json!({ "kind": "card", "title": "Summary", "data": {} }))
            .await
            .expect("test: execute card");
        assert!(card_title.success);

        // Chart line and pie variants pass.
        for chart_type in ["line", "pie"] {
            let res = tool
                .execute(json!({
                    "kind": "chart",
                    "data": { "chart_type": chart_type, "labels": ["A"], "series": [{ "name": "S", "values": [1] }] }
                }))
                .await
                .expect("test: chart variant");
            assert!(res.success, "expected chart_type {chart_type} to pass");
        }
    }

    #[tokio::test]
    async fn render_ui_rejects_malformed_payloads() {
        let tool = RenderUiTool::new();
        let invalid_cases = [
            json!({ "kind": "unknown", "data": {} }),
            json!({ "kind": "form", "data": { "fields": [] } }),
            json!({ "kind": "choices", "data": {} }),
            json!({ "kind": "confirm", "data": { "options": [] } }),
            json!({ "kind": "table", "data": { "columns": [], "rows": [] } }),
            json!({ "kind": "table", "data": { "columns": ["A"] } }),
            json!({ "kind": "chart", "data": { "chart_type": "radar", "labels": ["A"], "series": [1] } }),
            json!({ "kind": "chart", "data": { "chart_type": "bar", "labels": [], "series": [1] } }),
            json!({ "kind": "chart", "data": { "chart_type": "bar", "labels": ["A"], "series": [] } }),
            json!({ "kind": "metrics", "data": { "items": [] } }),
            json!({ "kind": "progress", "data": {} }),
            json!({ "kind": "card", "data": {} }),
            json!({ "kind": "card", "data": { "body": "   " } }),
            json!({ "kind": "card", "surface_id": 123, "data": { "body": "ok" } }),
        ];

        for args in invalid_cases {
            let res = tool
                .execute(args.clone())
                .await
                .expect("test: execute invalid render_ui");
            assert!(!res.success, "expected rejection for {args}");
            assert!(res.error.as_deref().is_some_and(|msg| !msg.is_empty()));
        }
    }

    #[tokio::test]
    async fn ui_action_accepts_all_allowlisted_actions() {
        let tool = UiActionTool::new();
        let cases = [
            ("open_drawer", json!({ "action": "open_drawer" })),
            (
                "open_drawer",
                json!({ "action": "open_drawer", "params": { "tab": "files" } }),
            ),
            (
                "open_drawer",
                json!({ "action": "open_drawer", "params": { "tab": "changes" } }),
            ),
            (
                "open_drawer",
                json!({ "action": "open_drawer", "params": { "tab": "terminal" } }),
            ),
            (
                "open_drawer",
                json!({ "action": "open_drawer", "params": { "tab": "plugins" } }),
            ),
            (
                "open_artifact",
                json!({ "action": "open_artifact", "params": { "title": "Spec", "content": "# Hello" } }),
            ),
            (
                "navigate",
                json!({ "action": "navigate", "params": { "path": "/overview" } }),
            ),
            (
                "navigate",
                json!({ "action": "navigate", "params": { "path": "/chat?session=s1" } }),
            ),
            (
                "navigate",
                json!({ "action": "navigate", "params": { "path": "/mcp" } }),
            ),
            (
                "toast",
                json!({ "action": "toast", "params": { "message": "Saved", "level": "info" } }),
            ),
            (
                "set_draft",
                json!({ "action": "set_draft", "params": { "text": "Run tests" } }),
            ),
            ("set_draft", json!({ "action": "set_draft", "params": { "text": "" } })),
            (
                "copy_text",
                json!({ "action": "copy_text", "params": { "text": "cargo check" } }),
            ),
            (
                "set_detail_mode",
                json!({ "action": "set_detail_mode", "params": { "mode": "detailed" } }),
            ),
        ];

        for (expected_action, args) in cases {
            let res = tool.execute(args).await.expect("test: execute ui_action");
            assert!(res.success, "expected success for {expected_action}: {:?}", res.error);
            let parsed: Value = serde_json::from_str(&res.output).expect("test: valid JSON");
            assert_eq!(parsed["agui_client_action"], true);
            assert_eq!(parsed["action"], expected_action);
            assert!(parsed["params"].is_object());
        }
    }

    #[tokio::test]
    async fn ui_action_rejects_disallowed_or_invalid_inputs() {
        let tool = UiActionTool::new();
        let invalid_cases = [
            json!({ "action": "exec_js", "params": {} }),
            json!({ "action": "open_drawer", "params": { "tab": "secrets" } }),
            json!({ "action": "open_drawer", "params": "bad" }),
            json!({ "action": "open_artifact", "params": { "content": "" } }),
            json!({ "action": "open_artifact", "params": {} }),
            json!({ "action": "navigate", "params": { "path": "https://evil.example" } }),
            json!({ "action": "navigate", "params": { "path": "//evil.example/chat" } }),
            json!({ "action": "navigate", "params": { "path": "/chat/../admin" } }),
            json!({ "action": "navigate", "params": { "path": "/admin" } }),
            json!({ "action": "toast", "params": { "message": "   " } }),
            json!({ "action": "set_draft", "params": {} }),
            json!({ "action": "copy_text", "params": { "text": "" } }),
            json!({ "action": "set_detail_mode", "params": { "mode": "verbose" } }),
        ];

        for args in invalid_cases {
            let res = tool
                .execute(args.clone())
                .await
                .expect("test: execute invalid ui_action");
            assert!(!res.success, "expected rejection for {args}");
            assert!(res.error.as_deref().is_some_and(|msg| !msg.is_empty()));
        }
    }
}
