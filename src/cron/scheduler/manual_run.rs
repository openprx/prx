//! A manually claimed run ("run now") on a task of its own.
//!
//! The scheduler starts every due job on its own task (`spawn_due_jobs`); a
//! gateway "run now" takes the same shape, so the run is the same work in
//! both: the same claimed-run path (attribution, level, commit, delivery),
//! registered for `prx tasks` and owned by a cleanup scope. Tokio task-locals
//! do not cross `tokio::spawn`, so the two the run reads (the pinned config
//! generation and manager, when the caller has them) are captured here and
//! installed again inside the task. The caller awaits the result; dropping
//! the caller does not cancel the run, so its commit and its delivery each
//! happen once.
use super::{CONFIG_GENERATION, CONFIG_MANAGER, execute_claimed_job_preauthorized_for_tool};
use crate::config::Config;
use crate::cron::{CronClaim, CronJob, abandon_job_claim};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Execute `job` under its manual `claim` on a task of its own and return
/// whether it succeeded, with its output.
pub(crate) async fn execute_claimed_job_on_own_task(
    config: &Config,
    job: &CronJob,
    claim: CronClaim,
) -> (bool, String) {
    let cancel = CancellationToken::new();
    let parent_cleanup = crate::runtime::turn_cleanup::current_tracker();
    let cleanup = match crate::runtime::turn_cleanup::CleanupScope::new(parent_cleanup.as_ref(), cancel.clone()) {
        Ok(cleanup) => cleanup,
        Err(error) => {
            tracing::warn!(%error, "Cron manual run not started: the cleanup owner is draining");
            if let Err(error) = abandon_job_claim(config, &job.id, &claim, job.last_status.as_deref(), "draining") {
                tracing::warn!(job_id = %job.id, "failed to release the cron manual claim: {error}");
            }
            return (false, "cron run not started: the runtime is shutting down".to_string());
        }
    };
    let label = job.name.as_deref().map_or_else(
        || format!("cron {}", job.id),
        |name| format!("cron {name} ({})", job.id),
    );
    let guard = crate::runtime::registry::register_sub_agent(
        &label,
        &job.id,
        crate::runtime::registry::current_work_id(),
        // A manual run is not part of any fan-out.
        None,
        Some(cancel.clone()),
    );
    let work_id = guard.id();
    let generation = CONFIG_GENERATION.try_with(Arc::clone).ok();
    let manager = CONFIG_MANAGER.try_with(Arc::clone).ok();
    let config = config.clone();
    let job = job.clone();
    let execution = async move {
        tokio::select! {
            biased;
            () = cancel.cancelled() => (false, "cron run was killed".to_string()),
            result = execute_claimed_job_preauthorized_for_tool(&config, &job, claim, "cron") => result,
        }
    };
    let configured = async move {
        match generation {
            Some(generation) => CONFIG_GENERATION.scope(generation, execution).await,
            None => execution.await,
        }
    };
    // Boxed where it is built, so the task's frames hold a pointer.
    let work = Box::pin(async move {
        Ok::<_, anyhow::Error>(match manager {
            Some(manager) => CONFIG_MANAGER.scope(manager, configured).await,
            None => configured.await,
        })
    });
    let task = tokio::spawn(crate::runtime::registry::scoped(guard, async move {
        cleanup.run(work).await
    }));
    crate::runtime::registry::attach_abort_handle(work_id, task.abort_handle());
    match task.await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => {
            tracing::warn!(%error, "Cron manual run or its terminal cleanup did not complete");
            (false, format!("cron run did not complete: {error}"))
        }
        Err(error) => {
            tracing::warn!("A cron manual run task ended abnormally: {error}");
            (false, "cron run task ended abnormally".to_string())
        }
    }
}
