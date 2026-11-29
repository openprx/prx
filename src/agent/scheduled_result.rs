//! The `schedule.result.recorded` row of a scheduled agent run.
//!
//! One row is written per scheduled run, at its end, in the run's own session
//! and agent partition, so the agent erasure and purge passes cover it. A
//! failure to write it is logged by its error class and never fails the run.
use crate::agent::diagnostics::error_class;
use crate::agent::scheduled_delivery::{deliver_message, deliver_reply};
use crate::config::Config;
use crate::cron::ScheduledDeliver;
use crate::memory::{Memory, MemoryFabric};
use crate::runtime::envelope::RuntimeEnvelope;
use std::sync::Arc;

/// The event type of a scheduled run's result row.
pub(crate) const SCHEDULE_RESULT_EVENT_TYPE: &str = "schedule.result.recorded";
const SCHEMA_VERSION: u32 = 1;
/// Characters of the reply kept in the row, after redaction.
const EXCERPT_CHARS: usize = 400;

/// Writes the result row of the scheduled invocation this call runs inside.
///
/// Nothing is written outside a scheduled invocation or for a job or task whose
/// deliver mode is `none`. The owner is chosen from the task's stored owner: a
/// task with an owner writes under the run's envelope scope. A task with no
/// owner writes only when the local operator created it: its row goes to the
/// terminal owner's Main partition, so `prx chat` shows it. The row carries the
/// reply excerpt on success and only the error class on failure. A run whose
/// input admission was refused writes nothing.
pub(crate) async fn record(
    memory: &Arc<dyn Memory>,
    config: &Config,
    envelope: &RuntimeEnvelope,
    input_event_id: Option<&str>,
    outcome: &anyhow::Result<String>,
) {
    // A run whose input admission was refused executed nothing. Its session
    // may have been erased, and the row would name it again, so it writes
    // nothing.
    if outcome.as_ref().is_err_and(admission_refused) {
        return;
    }
    // A nested run that inherits the scope has another task id; it writes nothing.
    let Some(meta) = super::scheduled_source::current_result_meta(envelope.task_id.as_deref()) else {
        return;
    };
    if meta.deliver == ScheduledDeliver::None {
        return;
    }
    let mut scope = if meta.has_owner {
        envelope.message_scope()
    } else if meta.local_operator {
        terminal_result_envelope(envelope).message_scope()
    } else {
        return;
    };
    // The run's admission input event is the row's causation; the result envelope
    // is captured before the input is bound, so it carries none of its own.
    if let Some(input_event_id) = input_event_id {
        scope.causation_event_id = Some(input_event_id.to_owned());
    }
    // The job's creating message is the row's correlation, so deleting that
    // message finds the results the job produced.
    scope.correlation_id.clone_from(&meta.source_event_id);
    let (status, excerpt, failure) = match outcome {
        Ok(reply) => ("ok", Some(excerpt(reply)), None),
        Err(error) => ("error", None, Some(error_class(error).to_string())),
    };
    // Only a successful reply of a `message` job is sent; an error stays a note.
    let delivered = match outcome {
        Ok(reply) if meta.deliver == ScheduledDeliver::Message => {
            deliver_message(memory, config, envelope, &meta, reply).await.is_sent()
        }
        _ => false,
    };
    let mut payload = serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "kind": envelope.source.as_str(),
        "id": meta.task_id,
        "name": meta.name,
        "status": status,
        "finished_at": meta.finished_at,
        "excerpt": excerpt,
        "transcript_session": envelope.session_key,
        "error_class": failure,
        "deliver": meta.deliver.as_str(),
        "delivered": delivered,
    });
    crate::runtime::workflow_lineage::insert_payload_keys(&mut payload, &scope);
    let fabric = MemoryFabric::new(Arc::clone(memory), envelope.workspace_id.clone())
        .with_event_recording(config.memory.event_recording_config());
    if let Err(error) = fabric
        .record_tool_round_event(
            scope,
            SCHEDULE_RESULT_EVENT_TYPE,
            "scheduled run result",
            Some(payload.to_string()),
        )
        .await
    {
        tracing::warn!(error = %error_class(&error), "Failed to record scheduled run result");
    }
}

/// Whether the run's input was refused at admission: already accepted (an
/// erased or a previously admitted key) or no stable-key fence to decide it.
fn admission_refused(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.is::<crate::runtime::ingress_recovery::AlreadyAccepted>()
            || cause.is::<crate::memory::ingress_recovery::StableKeyFenceUnavailable>()
    })
}

/// The run's envelope bound to the terminal owner and its Main partition, the
/// owner and partition `prx chat` reads its scheduled-result note from.
fn terminal_result_envelope(envelope: &RuntimeEnvelope) -> RuntimeEnvelope {
    let owner_id = RuntimeEnvelope::terminal_owner_id(&envelope.workspace_id);
    let partition = crate::memory::AgentPartition {
        workspace_id: envelope.workspace_id.clone(),
        owner_id: owner_id.clone(),
        key: crate::memory::PartitionKey::Main,
    };
    envelope.clone().with_owner_id(owner_id).with_agent_partition(partition)
}

/// The first characters of the reply, after the persisted-text redaction.
fn excerpt(reply: &str) -> String {
    crate::agent::terminal::redact_persisted_text(reply)
        .chars()
        .take(EXCERPT_CHARS)
        .collect()
}

/// What the result row of a finished Xin goal needs: the goal's own result
/// metadata (`task_id` is the goal id), its outcome and its step counters.
pub(crate) struct GoalResultMeta {
    pub(crate) result: super::scheduled_source::ScheduledResultMeta,
    /// `true` when the goal completed, `false` when it failed.
    pub(crate) completed: bool,
    /// The goal's `final_output`, already cut to the stored output bound.
    pub(crate) final_output: String,
    pub(crate) steps_completed: u32,
    pub(crate) steps_failed: u32,
    pub(crate) steps_total: u32,
    /// The session whose turn created the goal (`origin_session_key`): the
    /// delivery target of owner-less goals of the local operator.
    pub(crate) origin_session_key: Option<String>,
}

/// Writes the one result row of a finished Xin goal, and with `deliver =
/// message` sends one mailbox message into the session that created the goal.
///
/// The owner rule is that of [`record`]: an owned goal writes in its own
/// scope, owner-less operator work goes to the terminal owner, and anything
/// else writes no row. Returns whether the message was delivered. A failure to
/// write the row is logged by its error class and is not retried, as for a
/// scheduled run.
pub(crate) async fn record_goal(
    memory: &Arc<dyn Memory>,
    config: &Config,
    envelope: &RuntimeEnvelope,
    meta: &GoalResultMeta,
) -> bool {
    let result = &meta.result;
    if result.deliver == ScheduledDeliver::None {
        return false;
    }
    let delivered = if result.deliver == ScheduledDeliver::Message {
        let status = if meta.completed { "completed" } else { "failed" };
        let reply = format!(
            "goal {status} ({}/{} steps, {} failed)\n\n{}",
            meta.steps_completed, meta.steps_total, meta.steps_failed, meta.final_output
        );
        deliver_reply(
            memory,
            config,
            envelope,
            result,
            meta.origin_session_key.as_deref(),
            &reply,
        )
        .await
        .is_sent()
    } else {
        false
    };
    let mut scope = if result.has_owner {
        envelope.message_scope()
    } else if result.local_operator {
        terminal_result_envelope(envelope).message_scope()
    } else {
        return delivered;
    };
    scope.correlation_id.clone_from(&result.source_event_id);
    let payload = serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "kind": "xin_goal",
        "id": result.task_id,
        "name": result.name,
        "status": if meta.completed { "ok" } else { "error" },
        "finished_at": result.finished_at,
        "excerpt": excerpt(&meta.final_output),
        "transcript_session": serde_json::Value::Null,
        "deliver": result.deliver.as_str(),
        "delivered": delivered,
        "steps_completed": meta.steps_completed,
        "steps_failed": meta.steps_failed,
        "steps_total": meta.steps_total,
        "workflow_id": result.task_id,
    });
    let fabric = MemoryFabric::new(Arc::clone(memory), envelope.workspace_id.clone())
        .with_event_recording(config.memory.event_recording_config());
    if let Err(error) = fabric
        .record_tool_round_event(
            scope,
            SCHEDULE_RESULT_EVENT_TYPE,
            "scheduled goal result",
            Some(payload.to_string()),
        )
        .await
    {
        tracing::warn!(error = %error_class(&error), "Failed to record scheduled goal result");
    }
    delivered
}
