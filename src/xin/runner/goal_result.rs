//! Delivery of the one result of a finished goal (completed or failed).
//!
//! The dispatcher finds finished goals whose result is not recorded yet and
//! runs [`deliver`] for each. The row (and the mailbox message with `deliver =
//! message`) is written first and the goal's marker after it, so a crash in
//! between writes the result again on the next pass; the mailbox message id
//! is derived from the goal and its completion, so the message is sent once.
use crate::agent::scheduled_result::{GoalResultMeta, record_goal};
use crate::agent::scheduled_source::ScheduledResultMeta;
use crate::config::Config;
use crate::memory::Memory;
use crate::runtime::envelope::RuntimeEnvelope;
use crate::xin::store;
use crate::xin::types::{GoalStatus, XinGoal};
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
    let workspace = config.workspace_dir.to_string_lossy().to_string();
    let mut envelope = RuntimeEnvelope::xin(workspace, goal.id.clone(), 0)
        .with_run_id(format!("xin:goal:{}:result:{finished_at}", goal.id));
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
