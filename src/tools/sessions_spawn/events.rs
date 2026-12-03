use super::delegation;
use super::{SpawnLineage, SpawnScope, SubAgentStatus};
use crate::memory::{MemoryFabric, MessageEventScope};
use crate::runtime::envelope::RuntimeEnvelope;
use anyhow::Context as _;
use serde_json::json;
use std::sync::Arc;

pub(super) fn spawn_event_scope(
    workspace_id: &str,
    run_id: &str,
    session_scope_key: &str,
    parent_run_id: Option<&str>,
    agent_name: Option<&str>,
    scope: Option<&SpawnScope>,
) -> MessageEventScope {
    let mut envelope = RuntimeEnvelope::sessions_spawn(workspace_id, session_scope_key, run_id)
        .with_channel(scope.map_or("sessions_spawn", |scope| scope.channel.as_str()));
    if let Some(parent_run_id) = parent_run_id {
        envelope = envelope.with_parent_run_id(parent_run_id);
    }
    if let Some(agent_name) = agent_name {
        envelope = envelope.with_agent_id(agent_name);
    }
    if let Some(scope) = scope {
        envelope = envelope
            .with_sender(scope.sender.as_str())
            .with_recipient(scope.chat_id.as_str());
        envelope.config_generation_id = scope.config_generation_id;
        envelope.config_source_revision = scope.config_source_revision.clone();
    }
    let mut event_scope = envelope.message_scope();
    if let Some(owner_id) = scope.and_then(|scope| scope.owner_id.as_deref()) {
        event_scope.owner_id = Some(owner_id.to_string());
    }
    event_scope
}

/// The codes the `task.spawned` record states about the issued child.
pub(super) struct SpawnRecordCodes<'a> {
    /// Whether the child can spawn ([`crate::runtime::child_source::publication::ChildDelegation`]).
    pub(super) child_delegation: Option<&'a str>,
    /// The level the child runs at.
    pub(super) child_level: crate::security::AutonomyLevel,
    /// Parent tool-call operation id when spawned from a model tool call.
    pub(super) parent_operation_id: Option<&'a str>,
}

pub(super) async fn record_spawn_request_event(
    fabric: Option<&MemoryFabric>,
    scope: MessageEventScope,
    task: &str,
    mode: &str,
    selection: (&str, &str),
    lineage: &SpawnLineage,
    codes: SpawnRecordCodes<'_>,
) -> anyhow::Result<Option<Arc<crate::runtime::child_source::ChildInputReceipt>>> {
    let Some(fabric) = fabric else {
        return Ok(None);
    };
    // Durable records keep the endpoint, never a URL's `user:password@`.
    let provider_name = crate::providers::redact_endpoint_userinfo(selection.0);
    let task_event_scope = scope.clone();
    let task_id = task_event_scope
        .run_id
        .clone()
        .unwrap_or_else(|| "sessions_spawn:unknown".to_string());
    let mut metadata = json!({
        "mode": mode,
        "provider": provider_name, "model": selection.1,
        "owner_id": lineage.owner_id,
        "topic_id": lineage.topic_id,
        "parent_task_id": lineage.parent_task_id,
        "source_message_event_id": lineage.source_message_event_id
    });
    let run = scope
        .run_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("child run missing"))?;
    let session = scope
        .session_key
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("child session missing"))?;
    let parent = scope
        .parent_session_key
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("child parent session missing"))?;
    let continuation = super::continuation::current();
    let mut runs = continuation
        .as_ref()
        .map_or_else(Vec::new, |seed| seed.record.runs.clone());
    runs.push(run.to_owned());
    let parent_operation_id = codes
        .parent_operation_id
        .map(str::to_owned)
        .or_else(|| continuation.and_then(|seed| seed.record.parent_operation_id));
    let record = serde_json::to_value(crate::memory::child_sessions::ChildSessionRecord {
        workspace: fabric.workspace_id().to_owned(),
        owner: scope
            .owner_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("child owner missing"))?,
        session_key: session.to_owned(),
        parent_session: parent.to_owned(),
        parent_run: scope
            .parent_run_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("child parent run missing"))?,
        parent_operation_id,
        agent: scope.agent_id.clone().unwrap_or_else(|| "main".into()),
        mode: mode.to_owned(),
        provider: provider_name.into_owned(),
        model: selection.1.to_owned(),
        level: codes.child_level,
        created_at: chrono::Utc::now(),
        ended_at: None,
        status: "running".into(),
        runs,
        context_after: 0,
        context: Vec::new(),
        workflow: crate::runtime::workflow_lineage::WorkflowLineage::from_scope(&scope),
    })?;
    metadata
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("child metadata must be an object"))?
        .insert("child_session_record".into(), record);
    let receipt =
        crate::runtime::child_source::record_child_input(fabric, scope, task, None, Some(metadata.to_string())).await?;
    delegation::append_task(&mut metadata, task)?;
    // Only the task record states it. The child-input payload is read back
    // with `deny_unknown_fields` and owns the `delegation` key.
    if let Some(object) = metadata.as_object_mut() {
        if let Some(code) = codes.child_delegation {
            object.insert("child_delegation".to_owned(), serde_json::Value::from(code));
        }
        object.insert(
            "child_level".to_owned(),
            serde_json::Value::from(crate::security::agent_level::stored_level(codes.child_level)),
        );
    }
    if let Err(error) = fabric
        .record_task_event(task_event_scope, task_id, "task.spawned", Some(metadata.to_string()))
        .await
    {
        tracing::warn!("failed to record sessions_spawn task.spawned event: {error}");
    }
    Ok(receipt)
}

/// The terminal row of a process worker that ended without its own result
/// because its owner went away. It is written under its own key
/// ([`crate::session_worker::protocol::worker_owner_loss_key`]), never under
/// the run's result key, so a worker that is still alive can write its result
/// later. If the run's result row
/// ([`crate::session_worker::protocol::worker_result_key`]) already exists,
/// that row stays the outcome and this call writes nothing. Returns whether
/// this call created the marker.
///
/// A run whose rf attempt family was deleted writes neither row: the deleted
/// turn owes no outcome, and returns `Ok(false)`.
///
/// The marker owes exactly one `task.failed` row, stored under a fixed event id
/// ([`owner_loss_task_event_id`]) and stating the stored marker's reason. It is
/// written right after the marker by whichever call finds the marker, and by
/// restart recovery ([`complete_owner_loss_task_event`]) when the process ended
/// between the two writes.
pub(super) async fn record_owner_loss_terminal(
    fabric: &MemoryFabric,
    scope: MessageEventScope,
    workspace: &str,
    run_id: &str,
    reason: super::OwnerLossReason,
) -> anyhow::Result<bool> {
    if run_family_deleted(fabric, workspace, run_id).await {
        tracing::debug!(run_id = %run_id, "owner-loss terminal skipped: run family deleted");
        return Ok(false);
    }
    if result_row_exists(fabric, &scope, run_id).await? {
        return Ok(false);
    }
    let key = crate::session_worker::protocol::worker_owner_loss_key(run_id);
    let code = reason.code();
    let task_scope = scope.clone();
    let payload_value = json!({
        "success": false,
        "error": code,
        "reason": code,
        "unconfirmed": true,
    });
    let payload = payload_value.to_string();
    let event = fabric
        .record_worker_result_idempotent(
            scope,
            format!("Sub-agent process ended without a result: {code}; cleanup and provider usage remain unconfirmed"),
            Some(payload),
            key.clone(),
        )
        .await?;
    // A disabled event recorder returns a synthetic row (id 0): nothing durable.
    anyhow::ensure!(
        event.id == 0
            || (event.idempotency_key.as_deref() == Some(key.as_str()) && event.run_id.as_deref() == Some(run_id)),
        "process worker owner-loss row differs from its run"
    );
    // Compared as JSON values, not bytes: key order and spacing do not matter.
    let created = event.id > 0
        && event
            .raw_payload_json
            .as_deref()
            .and_then(|stored| serde_json::from_str::<serde_json::Value>(stored).ok())
            .is_some_and(|stored| stored == payload_value);
    if event.id > 0 {
        // Nobody requested this stop and no writer is left: the child ended
        // failed, and clients read that from the task event. Only when no
        // result row existed, so a result the worker wrote first (and the turn
        // terminal it came with) stays the outcome. A marker an earlier call
        // wrote keeps its own reason.
        let stored = stored_owner_loss_reason(&event).unwrap_or(reason);
        if let Err(error) = record_owner_loss_task_event(fabric, task_scope, run_id, stored).await {
            tracing::warn!("failed to record owner-loss task.failed event: {error}");
        }
    }
    Ok(created)
}

/// Restart recovery of a run that ended unconfirmed: when its owner-loss
/// marker exists and no result row does, record the marker's `task.failed`
/// row, once (the owner may have exited between the marker and that row).
/// Returns whether a marker was found.
pub(super) async fn complete_owner_loss_task_event(
    fabric: &MemoryFabric,
    scope: MessageEventScope,
    run_id: &str,
) -> anyhow::Result<bool> {
    let Some(owner) = scope.owner_id.as_deref() else {
        return Ok(false);
    };
    if result_row_exists(fabric, &scope, run_id).await? {
        return Ok(false);
    }
    let key = crate::session_worker::protocol::worker_owner_loss_key(run_id);
    let Some(marker) = fabric
        .memory()
        .find_owned_message_event_by_idempotency_key(fabric.workspace_id(), owner, &key)
        .await?
    else {
        return Ok(false);
    };
    anyhow::ensure!(
        marker.id > 0
            && marker.workspace_id == fabric.workspace_id()
            && marker.owner_id.as_deref() == Some(owner)
            && marker.run_id.as_deref() == Some(run_id)
            && marker.role == "event"
            && marker.event_type == "worker.result.created"
            && marker.idempotency_key.as_deref() == Some(key.as_str()),
        "process worker owner-loss row differs from its run"
    );
    let reason = stored_owner_loss_reason(&marker).context("owner-loss marker reason unknown")?;
    record_owner_loss_task_event(fabric, scope, run_id, reason).await?;
    Ok(true)
}

/// Fixed event id of the `task.failed` row an owner-loss marker owes.
fn owner_loss_task_event_id(run_id: &str) -> String {
    format!(
        "{}:task.failed",
        crate::session_worker::protocol::worker_owner_loss_key(run_id)
    )
}

/// The reason a stored owner-loss marker states, if it is one of the closed set.
fn stored_owner_loss_reason(marker: &crate::memory::MessageEvent) -> Option<super::OwnerLossReason> {
    let payload: serde_json::Value = serde_json::from_str(marker.raw_payload_json.as_deref()?).ok()?;
    super::OwnerLossReason::from_code(payload.get("reason")?.as_str()?)
}

/// Whether the run's own result row exists; it then stays the outcome.
async fn result_row_exists(fabric: &MemoryFabric, scope: &MessageEventScope, run_id: &str) -> anyhow::Result<bool> {
    let Some(owner) = scope.owner_id.as_deref() else {
        return Ok(false);
    };
    let result_key = crate::session_worker::protocol::worker_result_key(run_id);
    Ok(fabric
        .memory()
        .find_owned_message_event_by_idempotency_key(fabric.workspace_id(), owner, &result_key)
        .await?
        .is_some())
}

/// The `task.failed` row of an owner-loss marker, under its fixed event id, so
/// a repeated call keeps the first row.
async fn record_owner_loss_task_event(
    fabric: &MemoryFabric,
    scope: MessageEventScope,
    run_id: &str,
    reason: super::OwnerLossReason,
) -> anyhow::Result<()> {
    let code = reason.code();
    let message = format!(
        "Sub-agent process ended without a result: its owner went away ({code}); cleanup and provider usage remain unconfirmed"
    );
    let task_payload = json!({
        "success": false,
        "error": message,
        "result_preview": message,
        "owner_id": scope.owner_id,
        "reason": code,
    })
    .to_string();
    fabric
        .record_task_event_once(
            scope,
            run_id.to_owned(),
            "task.failed",
            Some(task_payload),
            owner_loss_task_event_id(run_id),
        )
        .await?;
    Ok(())
}

/// The family check of `MailboxAnnouncement::family_deleted`: an open or
/// check failure answers `false`, so the owner-loss rows are written as today.
async fn run_family_deleted(fabric: &MemoryFabric, workspace: &str, run_id: &str) -> bool {
    let path = fabric
        .memory()
        .workspace_dir()
        .unwrap_or_else(|| std::path::PathBuf::from(workspace));
    let memory = match crate::runtime::blocking::spawn_blocking(move || crate::memory::SqliteMemory::new(&path)).await {
        Ok(Ok(memory)) => memory,
        Ok(Err(error)) => {
            tracing::debug!(run_id = %run_id, error = %crate::agent::diagnostics::error_class(&error), "owner-loss deleted-turn check unavailable");
            return false;
        }
        Err(error) => {
            tracing::debug!(run_id = %run_id, error = %crate::agent::diagnostics::error_class(&error), "owner-loss deleted-turn check unavailable");
            return false;
        }
    };
    match memory.rf_run_family_deleted(workspace, run_id).await {
        Ok(deleted) => deleted,
        Err(error) => {
            tracing::debug!(run_id = %run_id, error = %crate::agent::diagnostics::error_class(&error), "owner-loss deleted-turn check failed");
            false
        }
    }
}

pub(super) async fn record_spawn_result_event(
    fabric: Option<&MemoryFabric>,
    scope: MessageEventScope,
    result_text: &str,
    status: &SubAgentStatus,
    lineage: &SpawnLineage,
    terminal_event_type: Option<&str>,
) {
    record_spawn_result_event_keyed(
        fabric,
        scope,
        result_text,
        status,
        lineage,
        terminal_event_type,
        None,
        None,
    )
    .await;
}

/// [`record_spawn_result_event`] with the result row under `result_key`. A
/// process-mode monitor passes its run's single result key, so its row and
/// the worker's own row collapse into one (the first writer wins), and the
/// run key as `seal_key`, so its row verifies at restart recovery like the
/// worker's own.
pub(super) async fn record_spawn_result_event_keyed(
    fabric: Option<&MemoryFabric>,
    scope: MessageEventScope,
    result_text: &str,
    status: &SubAgentStatus,
    lineage: &SpawnLineage,
    terminal_event_type: Option<&str>,
    result_key: Option<String>,
    seal_key: Option<&crate::security::runtime_key::DecisionKey>,
) {
    let Some(fabric) = fabric else {
        return;
    };
    let task_event_scope = scope.clone();
    let task_id = task_event_scope
        .run_id
        .clone()
        .unwrap_or_else(|| "sessions_spawn:unknown".to_string());
    let (success, error) = match status {
        SubAgentStatus::Completed(_) => (true, None),
        SubAgentStatus::Running => (false, Some("still running".to_string())),
        SubAgentStatus::AwaitingInput { prompt } => (false, Some(format!("awaiting approval: {prompt}"))),
        SubAgentStatus::Failed(error) | SubAgentStatus::Cancelled(error) => (false, Some(error.clone())),
    };
    // A cancelled status records as the cancellation it is when the caller
    // names no terminal event type.
    let terminal_event_type =
        terminal_event_type.or_else(|| matches!(status, SubAgentStatus::Cancelled(_)).then_some("task.cancelled"));
    // The result and task records carry the sub-agent's reply or error text:
    // redacted like the terminal commit (D-053).
    let content = crate::agent::terminal::redact_persisted_text(result_text);
    let mut result_payload = json!({
        "success": success,
        "error": error,
        "owner_id": lineage.owner_id,
        "topic_id": lineage.topic_id,
        "parent_task_id": lineage.parent_task_id,
        "source_message_event_id": lineage.source_message_event_id
    });
    // The same flag the worker's own result row carries, so a restart reads
    // either writer's row as cancelled.
    if terminal_event_type == Some("task.cancelled") {
        if let Some(object) = result_payload.as_object_mut() {
            object.insert("cancelled".to_owned(), json!(true));
        }
    }
    crate::runtime::workflow_lineage::insert_payload_keys(&mut result_payload, &scope);
    let mut result_payload = crate::agent::terminal::redact_persisted_json(result_payload);
    // Sealed after the cancelled flag and the redaction, over the stored content.
    if let (Some(key), Some(owner), Some(run)) = (seal_key, scope.owner_id.as_deref(), scope.run_id.as_deref()) {
        if let Err(error) =
            crate::session_worker::protocol::seal_worker_result_payload(key, owner, run, &content, &mut result_payload)
        {
            tracing::warn!(
                error = %crate::agent::diagnostics::error_class(&error),
                "sessions_spawn result row stays unsealed"
            );
        }
    }
    let payload = Some(result_payload.to_string());
    let recorded = match result_key {
        Some(key) => {
            fabric
                .record_worker_result_idempotent(scope, content, payload, key)
                .await
        }
        None => fabric.record_worker_result(scope, content, payload).await,
    };
    if let Err(error) = recorded {
        tracing::warn!("failed to record sessions_spawn result event: {error}");
    }
    let task_event_type = terminal_event_type.unwrap_or(if success { "task.completed" } else { "task.failed" });
    if let Err(error) = fabric
        .record_task_event(
            task_event_scope,
            task_id,
            task_event_type,
            Some(
                crate::agent::terminal::redact_persisted_json(json!({
                    "success": success,
                    "error": error,
                    "result_preview": result_text.chars().take(500).collect::<String>(),
                    "owner_id": lineage.owner_id,
                    "topic_id": lineage.topic_id,
                    "parent_task_id": lineage.parent_task_id,
                    "source_message_event_id": lineage.source_message_event_id
                }))
                .to_string(),
            ),
        )
        .await
    {
        tracing::warn!("failed to record sessions_spawn {task_event_type} event: {error}");
    }
}
