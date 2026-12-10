//! Pure AG-UI event constructors, activity/progress projections, and A2UI
//! `CUSTOM` event helpers shared by [`super::ag_ui`].

use super::ag_ui::AgUiClientTool;
use super::trace::{ContextMeterSnapshot, TurnTrace};
use crate::tools::{BROWSER_REQUEST_TAKEOVER_TOOL_NAME, RENDER_UI_TOOL_NAME, UI_ACTION_TOOL_NAME};
use chrono::Utc;
use serde::Serialize;
use serde_json::{Map, Value, json};

const RAW_EVENT_SOURCE: &str = "prx-gateway";

#[derive(Debug, Clone, Serialize)]
pub(super) struct ActivityItem {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) duration_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub(super) struct ActivityPayload {
    pub(super) message_id: String,
    pub(super) activity_type: String,
    pub(super) title: String,
    pub(super) items: Vec<ActivityItem>,
}

pub(super) fn state_snapshot_event(
    session_id: &str,
    active: Option<&TurnTrace>,
    context: Option<&ContextMeterSnapshot>,
) -> Value {
    json!({
        "type": "STATE_SNAPSHOT",
        "snapshot": { "session_id": session_id, "active": active, "context": context },
        "timestamp": Utc::now().timestamp_millis(),
    })
}

pub(super) fn messages_snapshot_event(messages: Vec<Value>) -> Value {
    json!({
        "type": "MESSAGES_SNAPSHOT",
        "messages": messages,
        "timestamp": Utc::now().timestamp_millis(),
    })
}

pub(super) fn run_error_event(thread_id: &str, run_id: &str, message: &str, ts: i64) -> Value {
    json!({
        "type": "RUN_ERROR",
        "threadId": thread_id,
        "runId": run_id,
        "message": message,
        "timestamp": ts,
    })
}

pub(super) fn emit_tool_start(out: &mut Vec<Value>, call_id: &str, name: &str, args: &str, parent_id: &str, ts: i64) {
    out.push(json!({
        "type": "TOOL_CALL_START",
        "toolCallId": call_id,
        "toolCallName": name,
        "parentMessageId": parent_id,
        "timestamp": ts,
    }));
    if !args.is_empty() {
        out.push(json!({
            "type": "TOOL_CALL_ARGS",
            "toolCallId": call_id,
            "delta": args,
            "timestamp": ts,
        }));
    }
}

pub(super) fn emit_step_pair(out: &mut Vec<Value>, step_name: &str, metadata: &Value, ts: i64) {
    out.push(json!({ "type": "STEP_STARTED", "stepName": step_name, "metadata": metadata, "timestamp": ts }));
    out.push(json!({ "type": "STEP_FINISHED", "stepName": step_name, "metadata": metadata, "timestamp": ts }));
}

pub(super) fn emit_raw_event(out: &mut Vec<Value>, event: Value, ts: i64) {
    out.push(json!({
        "type": "RAW",
        "event": event,
        "source": RAW_EVENT_SOURCE,
        "timestamp": ts,
    }));
}

pub(super) fn compute_execution_percent(items: &[ActivityItem]) -> u8 {
    let total = items.len();
    if total == 0 {
        return 0;
    }
    let completed = items.iter().filter(|item| item.status != "running").count();
    u8::try_from(completed.saturating_mul(100) / total)
        .unwrap_or(100)
        .min(100)
}

fn compute_progress_percent(data: &Map<String, Value>) -> u8 {
    if let Some(percent) = data.get("percent").and_then(Value::as_u64) {
        return u8::try_from(percent.min(100)).unwrap_or(100);
    }
    let Some(items) = data.get("items").and_then(Value::as_array) else {
        return 0;
    };
    if items.is_empty() {
        return 0;
    }
    let completed = items
        .iter()
        .filter(|item| {
            item.get("done").and_then(Value::as_bool) == Some(true)
                || item
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| matches!(s, "done" | "completed" | "succeeded"))
        })
        .count();
    u8::try_from(completed.saturating_mul(100) / items.len())
        .unwrap_or(100)
        .min(100)
}

pub(super) fn emit_custom_tool_events(
    out: &mut Vec<Value>,
    call_id: &str,
    name: &str,
    status: &str,
    result: Option<&str>,
    ts: i64,
) {
    if status != "succeeded" {
        return;
    }
    let Some(raw_result) = result else {
        return;
    };
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(raw_result) else {
        return;
    };

    if name == RENDER_UI_TOOL_NAME && obj.contains_key("a2ui_version") {
        let progress_snapshot = if obj.get("kind").and_then(Value::as_str) == Some("progress") {
            let surface_id = obj
                .get("surface_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(call_id)
                .to_owned();
            let data_obj = obj.get("data").and_then(Value::as_object);
            let title = obj
                .get("title")
                .and_then(Value::as_str)
                .or_else(|| data_obj.and_then(|d| d.get("title").and_then(Value::as_str)))
                .unwrap_or("Plan")
                .to_owned();
            let percent = data_obj.map_or(0, compute_progress_percent);
            let items = data_obj
                .and_then(|d| d.get("items"))
                .cloned()
                .unwrap_or_else(|| json!([]));
            Some(json!({
                "type": "ACTIVITY_SNAPSHOT",
                "messageId": surface_id,
                "activityType": "PLAN",
                "content": { "title": title, "percent": percent, "items": items },
                "replace": true,
                "timestamp": ts,
            }))
        } else {
            None
        };

        obj.insert("tool_call_id".to_owned(), Value::String(call_id.to_owned()));
        out.push(json!({
            "type": "CUSTOM",
            "name": "a2ui.surface",
            "value": Value::Object(obj),
            "timestamp": ts,
        }));
        if let Some(snapshot) = progress_snapshot {
            out.push(snapshot);
        }
    } else if name == UI_ACTION_TOOL_NAME && obj.get("agui_client_action").and_then(Value::as_bool) == Some(true) {
        obj.insert("tool_call_id".to_owned(), Value::String(call_id.to_owned()));
        out.push(json!({
            "type": "CUSTOM",
            "name": "agui.client_action",
            "value": Value::Object(obj),
            "timestamp": ts,
        }));
    } else if name == BROWSER_REQUEST_TAKEOVER_TOOL_NAME && obj.get("ok").and_then(Value::as_bool) == Some(true) {
        let event_name = match obj.get("status").and_then(Value::as_str) {
            Some("released_by_human") => Some("browser.takeover_resolved"),
            Some("takeover_requested" | "timed_out") => Some("browser.takeover_requested"),
            _ => None,
        };
        if let Some(custom_name) = event_name {
            obj.insert("tool_call_id".to_owned(), Value::String(call_id.to_owned()));
            out.push(json!({
                "type": "CUSTOM",
                "name": custom_name,
                "value": Value::Object(obj),
                "timestamp": ts,
            }));
        }
    }
}

pub(super) fn turn_to_ag_ui_message(idx: usize, turn: crate::memory::ConversationTurn) -> Value {
    let id = turn
        .message_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| format!("msg-{}", idx.saturating_add(1)));
    json!({
        "id": id,
        "role": turn.role,
        "content": turn.content,
        "timestamp": turn.timestamp,
    })
}

pub(super) fn compose_ag_ui_turn_message(base_message: String, tools: &[AgUiClientTool]) -> String {
    if tools.is_empty() {
        return base_message;
    }
    let declared: Vec<String> = tools
        .iter()
        .filter_map(|tool| {
            let name = tool.name.trim();
            if name.is_empty() {
                return None;
            }
            let desc = tool.description.as_deref().map(str::trim).filter(|s| !s.is_empty());
            Some(desc.map_or_else(|| format!("- {name}"), |desc| format!("- {name}: {desc}")))
        })
        .collect();
    if declared.is_empty() {
        return base_message;
    }
    format!("{base_message}\n\n[ag-ui client tools]\n{}", declared.join("\n"))
}
