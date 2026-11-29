//! Delivery of the one result of a finished goal (completed or failed).
//!
//! The dispatcher finds finished goals whose result is not recorded yet and
//! runs [`deliver`] for each. The row (and the mailbox message with `deliver =
//! message`) is written first and the goal's marker after it, so a crash in
//! between writes the result again on the next pass; the mailbox message id
//! is derived from the goal and its completion, so the message is sent once.
use crate::agent::scheduled_delivery::deliver_text;
use crate::agent::scheduled_result::{GoalResultMeta, record_goal};
use crate::agent::scheduled_source::ScheduledResultMeta;
use crate::config::Config;
use crate::memory::Memory;
use crate::runtime::envelope::RuntimeEnvelope;
use crate::xin::store;
use crate::xin::types::{GoalStatus, XinGoal, XinStep};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Shortest gap between two warnings about the same goal's unwritable result.
const WARNING_GAP: Duration = Duration::from_secs(60);

/// Rate of the "goal result memory unavailable" warning: the first failure of
/// a goal is logged, then at most once a minute. The delivery itself is retried
/// on every pass regardless.
#[derive(Default)]
pub(super) struct WarningThrottle(Mutex<HashMap<String, Instant>>);

impl WarningThrottle {
    /// Whether a warning about `goal_id` is due now; records it when it is.
    fn due(&self, goal_id: &str) -> bool {
        let now = Instant::now();
        let mut last = self.0.lock();
        match last.get(goal_id) {
            Some(at) if now.duration_since(*at) < WARNING_GAP => false,
            _ => {
                last.insert(goal_id.to_owned(), now);
                true
            }
        }
    }

    /// Forget `goal_id` once its result could be written.
    fn clear(&self, goal_id: &str) {
        self.0.lock().remove(goal_id);
    }
}

/// The workspace memory handle, opened through the factory the agent
/// runtime bootstrap uses.
fn open_memory(config: &Config) -> anyhow::Result<Arc<dyn Memory>> {
    Ok(Arc::from(
        crate::memory::create_memory_with_storage_and_routes_with_acl(
            &config.memory,
            &config.embedding_routes_with_references(),
            Some(&config.storage.provider.config),
            &config.workspace_dir,
            crate::memory::EmbeddingRootCredential::from_config(config),
            &config.identity_bindings,
            &config.user_policies,
        )?,
    ))
}

/// The envelope the goal result is written under: the goal's own Xin session
/// and lineage, with a run id per completion of the goal.
fn result_envelope(config: &Config, goal: &XinGoal, finished_at: &str) -> RuntimeEnvelope {
    goal_envelope(config, goal, format!("xin:goal:{}:result:{finished_at}", goal.id))
}

/// The goal's own Xin session and lineage under `run_id`.
fn goal_envelope(config: &Config, goal: &XinGoal, run_id: String) -> RuntimeEnvelope {
    let workspace = config.workspace_dir.to_string_lossy().to_string();
    let mut envelope = RuntimeEnvelope::xin(workspace, goal.id.clone(), 0).with_run_id(run_id);
    if let Some(owner_id) = goal.owner_id.as_deref() {
        envelope = envelope.with_owner_id(owner_id);
    }
    if let Some(topic_id) = goal.topic_id.as_deref() {
        envelope = envelope.with_topic_id(topic_id);
    }
    if let Some(source_message_event_id) = goal.source_message_event_id.as_deref() {
        envelope = envelope.with_source_message_event_id(source_message_event_id);
    }
    if goal.origin.is_owner_isolated() {
        envelope = envelope.with_owner_isolation();
    }
    envelope
}

/// Record the result of the finished `goal` and mark it recorded.
pub(super) async fn deliver(config: &Config, warnings: &WarningThrottle, goal: &XinGoal) {
    let finished_at = goal.completed_at.unwrap_or(goal.updated_at).to_rfc3339();
    let meta = GoalResultMeta {
        result: ScheduledResultMeta {
            task_id: goal.id.clone(),
            name: Some(goal.name.clone()),
            deliver: goal.deliver,
            local_operator: goal.origin.is_local_operator(),
            has_owner: goal.owner_id.as_deref().is_some_and(|owner| !owner.trim().is_empty()),
            source_event_id: goal.source_message_event_id.clone(),
            finished_at: finished_at.clone(),
        },
        completed: goal.status == GoalStatus::Completed,
        final_output: goal.final_output.clone().unwrap_or_default(),
        steps_completed: goal.steps_completed,
        steps_failed: goal.steps_failed,
        steps_total: goal.steps_total,
        origin_session_key: goal.origin_session_key.clone(),
    };
    let delivered = if goal.deliver == crate::cron::ScheduledDeliver::None {
        false
    } else {
        match open_memory(config) {
            Ok(memory) => {
                warnings.clear(&goal.id);
                let envelope = result_envelope(config, goal, &finished_at);
                record_goal(&memory, config, &envelope, &meta).await
            }
            Err(error) => {
                // The marker stays unset, so the next pass tries again.
                if warnings.due(&goal.id) {
                    tracing::warn!(
                        target: "xin",
                        goal_id = %goal.id,
                        error = %crate::agent::diagnostics::error_class(&error),
                        "goal result memory unavailable"
                    );
                }
                return;
            }
        }
    };
    match store::mark_goal_result_recorded(config, &goal.id, goal.deliver, delivered) {
        Ok(true) => tracing::info!(target: "xin", goal_id = %goal.id, delivered, "goal result recorded"),
        Ok(false) => {
            tracing::debug!(target: "xin", goal_id = %goal.id, "goal result already recorded or goal reopened")
        }
        Err(e) => tracing::warn!(target: "xin", goal_id = %goal.id, "failed to mark goal result recorded: {e}"),
    }
}

/// Report the terminal failure of `step` once. When its goal delivers by
/// message and still has live steps (the goal is not finished, so its own
/// result does not cover the failure yet), one mailbox message goes into the
/// session that created the goal; otherwise the `xin.step.failed` event is
/// the record. The step is then marked reported, as a goal result is whether
/// or not its message was accepted; only an unavailable memory store leaves
/// the mark unset for the next pass. The message id is derived from the step
/// and its attempt count, so a repeated report sends once.
pub(super) async fn report_step_failure(config: &Config, warnings: &WarningThrottle, step: &XinStep) {
    let goal = match store::get_goal(config, &step.goal_id) {
        Ok(goal) => goal,
        Err(e) => {
            tracing::debug!(target: "xin", step_id = %step.id, "failed step's goal unavailable: {e}");
            return;
        }
    };
    let live = matches!(goal.status, GoalStatus::Pending | GoalStatus::Running);
    if live && goal.deliver == crate::cron::ScheduledDeliver::Message {
        let memory = match open_memory(config) {
            Ok(memory) => {
                warnings.clear(&step.id);
                memory
            }
            Err(error) => {
                if warnings.due(&step.id) {
                    tracing::warn!(
                        target: "xin",
                        step_id = %step.id,
                        error = %crate::agent::diagnostics::error_class(&error),
                        "step failure report memory unavailable"
                    );
                }
                return;
            }
        };
        let finished_at = step.updated_at.to_rfc3339();
        let envelope = goal_envelope(
            config,
            &goal,
            format!("xin:goal:{}:step:{}:failed:{}", goal.id, step.id, step.attempts),
        );
        let meta = ScheduledResultMeta {
            task_id: step.id.clone(),
            name: Some(goal.name.clone()),
            deliver: goal.deliver,
            local_operator: goal.origin.is_local_operator(),
            has_owner: goal.owner_id.as_deref().is_some_and(|owner| !owner.trim().is_empty()),
            source_event_id: goal.source_message_event_id.clone(),
            finished_at,
        };
        let text = format!(
            "[Scheduled result] goal {}: step {} failed after {} attempts; other steps continue",
            goal.name, step.key, step.attempts
        );
        let delivered = deliver_text(
            &memory,
            config,
            &envelope,
            &meta,
            goal.origin_session_key.as_deref(),
            text,
        )
        .await;
        tracing::debug!(target: "xin", step_id = %step.id, sent = delivered.is_sent(), "step failure message");
    }
    match store::mark_step_failure_reported(config, &step.id, step.attempts) {
        Ok(true) => tracing::info!(target: "xin", step_id = %step.id, "step failure reported"),
        Ok(false) => tracing::debug!(target: "xin", step_id = %step.id, "step failure already reported or step reset"),
        Err(e) => tracing::warn!(target: "xin", step_id = %step.id, "failed to mark step failure reported: {e}"),
    }
}
