use crate::channels::traits::{ChannelMessage, ChatKind};
use crate::chat::scheduled_input::ScheduledInputHandle;
use crate::tools::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_FOCUS_CHARS: usize = 1_000;

static NEXT_COMPACT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

pub struct ChatCompactTool {
    handle: ScheduledInputHandle,
}

impl ChatCompactTool {
    #[must_use]
    pub const fn new(handle: ScheduledInputHandle) -> Self {
        Self { handle }
    }

    fn execution_schema(&self) -> &'static Arc<serde_json::Value> {
        static SCHEMA: std::sync::LazyLock<Arc<serde_json::Value>> = std::sync::LazyLock::new(|| {
            Arc::new(json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "focus": {
                        "type": "string",
                        "maxLength": MAX_FOCUS_CHARS,
                        "description": "Optional focus note naming facts, decisions, or open tasks to preserve when compacting the session history."
                    }
                }
            }))
        });
        &SCHEMA
    }
}

#[async_trait]
impl Tool for ChatCompactTool {
    fn name(&self) -> &str {
        "chat_compact"
    }

    fn description(&self) -> &str {
        "Queue a priority context compaction pass (/compact) on the current PRX chat main session immediately after the active turn completes."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        crate::tools::schema::publish_flat_schema(self.execution_schema())
    }

    fn execution_parameters_schema(&self) -> Option<Arc<serde_json::Value>> {
        Some(Arc::clone(self.execution_schema()))
    }

    fn process_worker_compatible(&self) -> bool {
        false
    }

    async fn execute(&self, mut args: serde_json::Value) -> anyhow::Result<ToolResult> {
        crate::tools::schema::validate_execution_contract(self.name(), self.execution_schema(), &mut args)?;
        let Some(input_tx) = self.handle.input_sender() else {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("chat_compact is not ready: main input sender has not been attached.".to_string()),
            });
        };

        let focus = args
            .get("focus")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| truncate_focus(text, MAX_FOCUS_CHARS));

        let content = focus
            .as_deref()
            .map_or_else(|| "/now /compact".to_string(), |note| format!("/now /compact {note}"));
        let req_id = NEXT_COMPACT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        let msg = ChannelMessage {
            id: format!("chat-compact-{req_id}"),
            sender: "prx-compact".to_string(),
            reply_target: "terminal".to_string(),
            content,
            channel: "terminal".to_string(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs()),
            chat_kind: ChatKind::Dm,
            chat_title: Some("Context compaction request".to_string()),
            sender_display: Some("PRX Compactor".to_string()),
            thread_ts: None,
            mentioned_uuids: Vec::new(),
            mentioned: false,
            is_group_hint: false,
            sender_is_bot: true,
        };

        if input_tx.send(msg).await.is_err() {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("chat_compact failed: chat input queue is closed.".to_string()),
            });
        }

        let summary = focus.map_or_else(
            || "Queued priority /compact pass after current turn.".to_string(),
            |note| format!("Queued priority /compact pass after current turn (focus: {note})."),
        );
        Ok(ToolResult {
            success: true,
            output: summary,
            error: None,
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Automation]
    }
}

fn truncate_focus(raw: &str, max_chars: usize) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= max_chars {
        return single_line;
    }
    single_line.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn chat_compact_enqueues_priority_compact_command_with_optional_focus() {
        let handle = ScheduledInputHandle::default();
        let (tx, mut rx) = mpsc::channel(4);
        handle.set_input_sender(tx);
        let tool = ChatCompactTool::new(handle);

        assert!(
            crate::tools::schema::validate_tool_arguments(tool.execution_schema(), &json!({})).is_empty(),
            "empty object must satisfy chat_compact schema"
        );
        assert!(
            !crate::tools::schema::validate_tool_arguments(tool.execution_schema(), &json!({"unknown": 1})).is_empty(),
            "unknown properties must be rejected by chat_compact schema"
        );

        let plain = tool.execute(json!({})).await.expect("test: execute plain compact");
        assert!(plain.success, "{plain:?}");
        let msg1 = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("test: receive plain compact message")
            .expect("test: channel open");
        assert_eq!(msg1.content, "/now /compact");
        assert!(msg1.sender_is_bot);

        let focused = tool
            .execute(json!({"focus": "preserve migration schema\nand active task IDs"}))
            .await
            .expect("test: execute focused compact");
        assert!(focused.success, "{focused:?}");
        let msg2 = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("test: receive focused compact message")
            .expect("test: channel open");
        assert_eq!(
            msg2.content,
            "/now /compact preserve migration schema and active task IDs"
        );
    }

    #[tokio::test]
    async fn chat_compact_reports_error_when_sender_not_attached() {
        let tool = ChatCompactTool::new(ScheduledInputHandle::default());
        let res = tool.execute(json!({})).await.expect("test: execute unattached");
        assert!(!res.success, "unattached chat_compact must return ToolResult error");
        assert!(
            res.error.as_deref().is_some_and(|e| e.contains("not ready")),
            "unexpected error: {:?}",
            res.error
        );
    }
}
