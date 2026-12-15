//! Heartbeat, execution and commit of one claimed goal step attempt.
use super::execute::{run_agent, run_internal, run_shell_with_cancellation};
use super::lease_watch::LeaseWatch;
use super::{RunContext, XinRuntimeAuthority};
use crate::config::Config;
use crate::security::SecurityPolicy;
use crate::xin::builtin::BuiltinRegistry;
use crate::xin::store;
use crate::xin::types::{ExecutionMode, XinGoal, XinStep, XinTask, default_lease_ttl_secs};
use chrono::Utc;
use tokio_util::sync::CancellationToken;

pub(super) enum StepExecutionOutcome {
    Authorized {
        success: bool,
        output: String,
        lease: store::XinStepLease,
    },
    AuthorityLost,
}

/// Resolve the effective lease TTL for a step: honor the per-step override,
/// falling back to the per-execution-mode default.
pub(super) const fn lease_ttl_for(step: &XinStep) -> u64 {
    if step.lease_ttl_secs != 0 {
        step.lease_ttl_secs
    } else {
        default_lease_ttl_secs(&step.execution_mode)
    }
}

/// Run one attempt of `step`, which this process claimed under `lease`, and
/// commit its result. The commit wakes the dispatcher, which then starts the
/// dependents that became ready.
pub(super) async fn run(ctx: &RunContext, step: &XinStep, goal: &XinGoal, lease: store::XinStepLease) {
    let config = &ctx.config;
    match store::mark_step_running_with_lease(config, &step.id, &lease) {
        Ok(true) => {}
        Ok(false) => {
            tracing::debug!(target: "xin", step_id = %step.id, "step running transition lost the lease");
            return;
        }
        Err(e) => {
            tracing::warn!(target: "xin", step_id = %step.id, "failed to mark step running: {e}");
            return;
        }
    }
    // Re-read the freshly claimed step so the run uses the persisted lease and
    // checkpoint state rather than the pre-claim snapshot.
    let step = match store::get_step(config, &step.id) {
        Ok(step) => step,
        Err(e) => {
            tracing::warn!(target: "xin", step_id = %step.id, "claimed step unreadable: {e}");
            return;
        }
    };
    let outcome = execute_step_with_heartbeat(
        config,
        &ctx.security,
        &ctx.registry,
        &step,
        goal,
        lease,
        lease_ttl_for(&step),
    )
    .await;
    persist_step_execution_outcome(config, &step, outcome);
}

pub(super) fn persist_step_execution_outcome(config: &Config, step: &XinStep, outcome: StepExecutionOutcome) {
    match outcome {
        StepExecutionOutcome::AuthorityLost => {
            tracing::warn!(target: "xin", step_id = %step.id, "lease authority lost; skipping step persistence");
        }
        StepExecutionOutcome::Authorized {
            success: true,
            output,
            lease,
        } => match store::complete_step_with_lease(config, &step.id, &lease, &output) {
            Ok(true) => {}
            Ok(false) => tracing::warn!(target: "xin", step_id = %step.id, "completion fence lost lease authority"),
            Err(e) => tracing::warn!(target: "xin", step_id = %step.id, "failed to complete step: {e}"),
        },
        StepExecutionOutcome::Authorized {
            success: false,
            output,
            lease,
        } => match store::fail_step_with_lease(config, &step.id, &lease, &output) {
            Ok(true) => {}
            Ok(false) => tracing::warn!(target: "xin", step_id = %step.id, "failure fence lost lease authority"),
            Err(e) => tracing::warn!(target: "xin", step_id = %step.id, "failed to fail step: {e}"),
        },
    }
}

/// Execute a step while its lease is renewed in the background, so a long
/// run is never reaped by the stale sweep while it still works.
pub(super) async fn execute_step_with_heartbeat(
    config: &Config,
    security: &SecurityPolicy,
    registry: &BuiltinRegistry,
    step: &XinStep,
    goal: &XinGoal,
    initial_lease: store::XinStepLease,
    lease_ttl_secs: u64,
) -> StepExecutionOutcome {
    let execution_authority = XinRuntimeAuthority::Step(initial_lease.clone());
    let watch = LeaseWatch::start(config, &step.id, initial_lease, lease_ttl_secs);
    let lease_lost = watch.lost();
    let mut execution = Box::pin(execute_step_inner(
        config,
        security,
        registry,
        step,
        goal,
        execution_authority,
        Some(lease_lost.clone()),
    ));
    let result = tokio::select! {
        biased;
        () = lease_lost.cancelled() => None,
        result = &mut execution => Some(result),
    };
    // Dropping the whole execution future is the authority boundary. For Shell
    // this invokes the shared adapter's process-group kill/reap Drop path; for
    // AgentSession it cancels the in-flight agent future as well.
    drop(execution);
    let (authority_lost, lease) = watch.finish().await;
    let Some((success, output)) = result else {
        return StepExecutionOutcome::AuthorityLost;
    };
    if authority_lost || !save_step_checkpoint(config, step, &lease, success) {
        return StepExecutionOutcome::AuthorityLost;
    }
    StepExecutionOutcome::Authorized { success, output, lease }
}

/// Run a step's actual work, reusing the same execution backends as a task.
///
/// Typed `research.run.v1` envelopes carry `job_ref`, signed grant reference,
/// `lease_epoch`, cancellation token, and resource limits directly to the
/// research execution runner; skipped steps are explicitly non-admissible.
async fn execute_step_inner(
    config: &Config,
    security: &SecurityPolicy,
    registry: &BuiltinRegistry,
    step: &XinStep,
    goal: &XinGoal,
    authority: XinRuntimeAuthority,
    cancellation: Option<CancellationToken>,
) -> (bool, String) {
    if store::is_research_run_payload(&step.payload) {
        if step.status == crate::xin::types::StepStatus::Skipped {
            return (
                false,
                "SKIPPED_NOT_ADMISSIBLE: research.run.v1 step cannot be satisfied by skipped status".to_owned(),
            );
        }
        let live_epoch = authority.epoch();
        return crate::research::runner::dispatch_xin_research_step(config, &step.payload, live_epoch, cancellation)
            .await;
    }
    let bridge = step_as_task(step, goal);
    match step.execution_mode {
        ExecutionMode::Internal => run_internal(config, registry, &bridge).await,
        ExecutionMode::AgentSession => run_agent(config, security, &bridge, Some((step, goal)), authority).await,
        ExecutionMode::Shell => run_shell_with_cancellation(config, &bridge, cancellation).await,
    }
}

fn save_step_checkpoint(config: &Config, step: &XinStep, lease: &store::XinStepLease, succeeded: bool) -> bool {
    // Persist only while the heartbeat still confirms our authority. A lost
    // lease may already belong to another worker, whose checkpoint must win.
    let checkpoint = serde_json::json!({
        "position": step.position,
        "attempt": step.attempts.saturating_add(1),
        "lease_owner": lease.worker_id,
        "lease_epoch": lease.epoch,
        "succeeded": succeeded,
        "at": Utc::now().to_rfc3339(),
    })
    .to_string();
    match store::save_step_checkpoint_with_lease(config, &step.id, lease, &checkpoint) {
        Ok(saved) => saved,
        Err(e) => {
            tracing::warn!(target: "xin", step_id = %step.id, "failed to save step checkpoint: {e}");
            false
        }
    }
}

/// Adapt a `XinStep` into a `XinTask` view for the shared execution backends.
/// A step run records no result of its own (`deliver = none`): the goal's
/// result is recorded once, when the goal finishes.
pub(super) fn step_as_task(step: &XinStep, goal: &XinGoal) -> XinTask {
    XinTask {
        id: step.id.clone(),
        owner_id: goal.owner_id.clone(),
        topic_id: goal.topic_id.clone(),
        parent_task_id: goal.parent_task_id.clone().or_else(|| Some(step.goal_id.clone())),
        source_message_event_id: goal.source_message_event_id.clone(),
        origin_session_key: goal.origin_session_key.clone(),
        origin_run_id: goal.origin_run_id.clone(),
        name: step.name.clone(),
        description: step.description.clone(),
        kind: goal.kind.clone(),
        status: crate::xin::types::TaskStatus::Running,
        priority: goal.priority,
        execution_mode: step.execution_mode.clone(),
        payload: step.payload.clone(),
        recurring: false,
        interval_secs: 0,
        created_at: step.created_at,
        updated_at: step.updated_at,
        last_run_at: step.started_at,
        next_run_at: step.created_at,
        last_status: None,
        last_output: step.last_output.clone(),
        run_count: u64::from(step.attempts),
        fail_count: u64::from(step.attempts),
        enabled: true,
        approval_grant_json: step.approval_grant_json.clone(),
        origin: goal.origin.clone(),
        context: crate::cron::ScheduledContext::Task,
        deliver: crate::cron::ScheduledDeliver::None,
        // A step's fallback model is its goal's recorded default.
        origin_provider: None,
        origin_model: None,
    }
}
