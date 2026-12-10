//! Durable task and result events of one delegate run.
use super::DelegateScope;
use crate::memory::{MemoryFabric, MessageEventScope};
use crate::tools::traits::ToolResult;
use serde_json::json;

pub(super) async fn record_delegate_result_event(
    fabric: &MemoryFabric,
    scope: MessageEventScope,
    result: &anyhow::Result<ToolResult>,
) {
    let (success, content, error) = match result {
        Ok(result) => (
            result.success,
            if result.output.trim().is_empty() {
                result
                    .error
                    .clone()
                    .unwrap_or_else(|| "[delegate produced no output]".to_string())
            } else {
                result.output.clone()
            },
            result.error.clone(),
        ),
        Err(error) => (false, String::new(), Some(error.to_string())),
    };
    // The result record carries the delegate's reply or error text: redacted
    // like the terminal commit (D-053).
    let mut payload = json!({ "success": success, "error": error });
    crate::runtime::workflow_lineage::insert_payload_keys(&mut payload, &scope);
    if let Err(error) = fabric
        .record_worker_result(
            scope,
            crate::agent::terminal::redact_persisted_text(&content),
            Some(crate::agent::terminal::redact_persisted_json(payload).to_string()),
        )
        .await
    {
        tracing::warn!("failed to record delegate result event: {error}");
    }
}

pub(super) async fn record_delegate_task_event(
    fabric: &MemoryFabric,
    scope: MessageEventScope,
    event_type: &str,
    payload: serde_json::Value,
) {
    let task_id = scope.run_id.clone().unwrap_or_else(|| "delegate:unknown".to_string());
    // Task payloads carry the delegate's error and an output preview: redacted
    // like the terminal commit (D-053).
    let payload = crate::agent::terminal::redact_persisted_json(payload);
    if let Err(error) = fabric
        .record_task_event(scope, task_id, event_type.to_string(), Some(payload.to_string()))
        .await
    {
        tracing::warn!(event_type, "failed to record delegate task event: {error}");
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn record_delegate_terminal_task_event(
    fabric: &MemoryFabric,
    scope: MessageEventScope,
    agent_name: &str,
    provider: &str,
    model: &str,
    agentic: bool,
    delegate_scope: Option<&DelegateScope>,
    result: &anyhow::Result<ToolResult>,
) {
    let (success, error, output_preview) = match result {
        Ok(result) => (
            result.success,
            result.error.clone(),
            result.output.chars().take(500).collect::<String>(),
        ),
        Err(error) => (false, Some(error.to_string()), String::new()),
    };
    let event_type = if success {
        "delegate.task.completed"
    } else {
        "delegate.task.failed"
    };
    let payload = json!({
        "success": success,
        "error": error,
        "output_preview": output_preview,
        "agent": agent_name,
        "provider": provider,
        "model": model,
        "agentic": agentic,
        "owner_id": delegate_scope.and_then(|scope| scope.owner_id.as_deref()),
        "topic_id": delegate_scope.and_then(|scope| scope.topic_id.as_deref()),
        "parent_task_id": delegate_scope.and_then(|scope| scope.task_id.as_deref()),
        "parent_run_id": scope
            .parent_run_id
            .as_deref()
            .or_else(|| delegate_scope.and_then(|scope| scope.parent_run_id.as_deref())),
        "parent_session_key": scope
            .parent_session_key
            .as_deref()
            .or_else(|| delegate_scope.and_then(|scope| scope.parent_session_key.as_deref())),
        "parent_operation_id": delegate_scope.and_then(|scope| scope.parent_operation_id.as_deref()),
        "source_message_event_id": delegate_scope.and_then(|scope| scope.source_message_event_id.as_deref())
    });
    record_delegate_task_event(fabric, scope, event_type, payload).await;
}
