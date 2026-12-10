//! Claim, heartbeat, execution and commit of one Xin task run.
use super::execute::{run_agent, run_internal, run_shell_with_cancellation};
use super::lease_watch::LeaseWatch;
use super::{XinRuntimeAuthority, worker_id};
use crate::config::Config;
use crate::security::SecurityPolicy;
use crate::xin::builtin::BuiltinRegistry;
use crate::xin::store;
use crate::xin::types::{ExecutionMode, XinTask};
use chrono::Utc;

/// Lease length of a task run: the configured stale timeout.
fn task_lease_ttl_secs(config: &Config) -> u64 {
    u64::from(config.xin.stale_timeout_minutes.max(1)).saturating_mul(60)
}

/// Claim `task_id` for this process. A manual run (tool or CLI `run`) may
/// claim a task that is not due yet; the dispatcher claims only due work.
/// `None` when the task is already running, disabled or cancelled.
pub(super) fn claim(config: &Config, task_id: &str, manual: bool) -> anyhow::Result<Option<store::XinTaskLease>> {
    let worker = worker_id();
    let ttl = task_lease_ttl_secs(config);
    if manual {
        store::claim_task_for_manual_run(config, task_id, &worker, ttl)
    } else {
        store::claim_task_with_lease(config, task_id, &worker, ttl)
    }
}

/// Execute a claimed task under its lease and commit the result. Returns
/// whether the run succeeded and committed, and its output.
pub(super) async fn run_claimed(
    config: &Config,
    security: &SecurityPolicy,
    registry: &BuiltinRegistry,
    task: &XinTask,
    lease: store::XinTaskLease,
) -> (bool, String) {
    let task_id = task.id.as_str();
    let started_at = Utc::now();
    let schedule_run = crate::hooks::ScheduleRun::start(
        config,
        "xin",
        task_id,
        match task.execution_mode {
            ExecutionMode::Internal => "internal",
            ExecutionMode::AgentSession => "agent_session",
            ExecutionMode::Shell => "shell",
        },
        Some(&task.name),
    )
    .await;
    let execution_authority = XinRuntimeAuthority::Legacy(lease.clone());
    let watch = LeaseWatch::start(config, task_id, lease, task_lease_ttl_secs(config));
    let lease_lost = watch.lost();

    let shell_cancellation = lease_lost.clone();
    let mut execution = Box::pin(async {
        match task.execution_mode {
            ExecutionMode::Internal => run_internal(config, registry, task).await,
            ExecutionMode::AgentSession => run_agent(config, security, task, None, execution_authority).await,
            ExecutionMode::Shell => run_shell_with_cancellation(config, task, Some(shell_cancellation)).await,
        }
    });
    let result = tokio::select! {
        biased;
        () = lease_lost.cancelled() => None,
        result = &mut execution => Some(result),
    };
    // Dropping the execution future is the authority boundary: a shell run is
    // killed through the adapter's Drop path, an agent turn is cancelled.
    drop(execution);
    let (authority_lost, lease) = watch.finish().await;
    let Some((success, output)) = result else {
        let finished_at = Utc::now();
        let output = "task cancelled after lease revocation".to_string();
        match store::commit_task_cancellation(config, task_id, started_at, finished_at, &output) {
            Ok(true) => {
                schedule_run.finish("cancelled", &output).await;
                return (false, output);
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(target: "xin", task_id = %task_id, "failed to persist cancelled task run: {error}");
            }
        }
        schedule_run.finish("cancelled", "task lost execution authority").await;
        return (false, "task lost execution authority".to_string());
    };
    if authority_lost {
        schedule_run.finish("cancelled", "task lost execution authority").await;
        return (false, "task lost execution authority".to_string());
    }

    let finished_at = Utc::now();
    let duration_ms = (finished_at - started_at).num_milliseconds();
    let committed = match store::commit_task_execution(
        config,
        task_id,
        &lease,
        success,
        &output,
        started_at,
        finished_at,
        duration_ms,
    ) {
        Ok(true) => true,
        Ok(false) => {
            tracing::warn!(target: "xin", task_id = %task_id, "task result lost its running-state commit authority");
            false
        }
        Err(e) => {
            tracing::warn!(target: "xin", task_id = %task_id, "failed to commit task result transaction: {e}");
            false
        }
    };

    schedule_run
        .finish(if success && committed { "success" } else { "failed" }, &output)
        .await;
    (success && committed, output)
}
