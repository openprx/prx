//! Event-driven dispatcher of the xin autonomous task engine.
//!
//! The dispatcher wakes on every committed Xin store write in this process
//! (`xin::wake`) and otherwise once a second. Each pass claims every ready
//! goal step and every due task under its lease and spawns its run; it never
//! awaits a run. Readiness is read from the store alone, so a crash between a
//! step's completion and the start of its dependents is recovered by the first
//! pass after restart.

use crate::config::Config;
use crate::security::SecurityPolicy;
use crate::xin::builtin::BuiltinRegistry;
use crate::xin::store;
use anyhow::Result;
use std::sync::Arc;
use tokio::time::Duration;
use tokio_util::sync::CancellationToken;

mod dispatch;
mod execute;
mod goal_result;
mod host;
mod lease_watch;
mod maintenance;
mod origin_wait;
mod own_task;
mod spawn;
mod step_run;
mod task_run;
mod workers;

pub(crate) use host::chat_host_notices;
pub use host::{XinChatHost, XinHostReport};
pub(crate) use origin_wait::wait_for_origin_work;

const XIN_COMPONENT: &str = "xin";

#[derive(Debug, Clone)]
pub struct XinManualRun {
    pub task_id: String,
    pub success: bool,
    pub output: String,
    pub state: XinManualRunState,
}

/// What a manual run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XinManualRunState {
    /// The run was claimed and executed here; `success` and `output` are its.
    Ran,
    /// The task was already claimed (by the scheduler or another manual run)
    /// and runs there; its result is recorded in its runs. Nothing ran here.
    AlreadyRunning,
}

impl XinManualRun {
    fn already_running(task_id: String) -> Self {
        Self {
            task_id,
            success: true,
            output: ALREADY_RUNNING_REASON.to_owned(),
            state: XinManualRunState::AlreadyRunning,
        }
    }
}

/// The reason a manual run of a task that already runs reports.
pub const ALREADY_RUNNING_REASON: &str = "already claimed by the scheduler; its result is recorded in its runs";

tokio::task_local! {
    pub(super) static CONFIG_GENERATION: Arc<crate::config::ConfigGeneration>;
    static CONFIG_MANAGER: crate::config::SharedConfig;
}

/// Stable per-process worker identity used for lease ownership and the
/// `xin_workers` row: `prx:{pid}:{host_hash}:{instance}`. The random instance
/// part keeps a reused pid from aliasing the row of a dead process.
fn worker_id() -> String {
    static WORKER_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    WORKER_ID
        .get_or_init(|| {
            let pid = std::process::id();
            let host = hostname_hash();
            let instance = uuid::Uuid::new_v4().simple().to_string();
            let instance = instance.get(..8).unwrap_or(instance.as_str());
            format!("prx:{pid}:{host}:{instance}")
        })
        .clone()
}

/// Short, stable hash of the host name (avoids leaking the raw hostname).
fn hostname_hash() -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match std::env::var("HOSTNAME") {
        Ok(name) => name.as_str().hash(&mut hasher),
        Err(_) => "unknown".hash(&mut hasher),
    }
    format!("{:08x}", hasher.finish() & 0xffff_ffff)
}

/// What every spawned run shares: the dispatcher's config snapshot, its
/// security policy and the built-in handler registry.
pub(super) struct RunContext {
    pub(super) config: Config,
    pub(super) security: Arc<SecurityPolicy>,
    pub(super) registry: BuiltinRegistry,
    /// When each goal whose result cannot be written yet was last warned about.
    result_warnings: goal_result::WarningThrottle,
}

/// Run the xin dispatcher under the daemon's config generation and manager.
/// Called by the daemon supervisor; `shutdown` stops it and aborts its runs.
pub async fn run_with_config_generation_manager(
    config: Config,
    generation: Arc<crate::config::ConfigGeneration>,
    manager: crate::config::SharedConfig,
    shutdown: CancellationToken,
) -> Result<()> {
    CONFIG_MANAGER
        .scope(
            manager,
            CONFIG_GENERATION.scope(
                generation,
                run_dispatcher(config, store::WorkerKind::Daemon, false, shutdown),
            ),
        )
        .await
        .map(drop)
}

/// Run the xin dispatcher in the calling task until `shutdown` fires.
///
/// It needs no daemon state: a host without a config generation (an
/// interactive or one-shot `prx chat` process) calls it directly and its runs
/// use the plain `config`; a host with a turn-cleanup tracker in scope has
/// every run owned by that tracker. `kind` decides when it claims work (a
/// chat only while no live daemon serves the store); `announce` publishes the
/// chat notices of [`chat_host_notices`]. On return every run it started has
/// been aborted and the work this process held has been released for the
/// next dispatcher on the same store.
async fn run_dispatcher(
    config: Config,
    kind: store::WorkerKind,
    announce: bool,
    shutdown: CancellationToken,
) -> Result<store::WorkerRelease> {
    dispatch::run(config, kind, announce, shutdown).await
}

async fn wait_for_generation_activation() {
    let Ok(generation_id) = CONFIG_GENERATION.try_with(|generation| generation.id) else {
        return;
    };
    let Ok(manager) = CONFIG_MANAGER.try_with(Arc::clone) else {
        return;
    };
    while manager.active_generation_id() != generation_id {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Cadence of the maintenance timer (HEARTBEAT.md reconcile, cleanup of
/// finished one-shot tasks, goal progress log). Work never waits for it.
pub(crate) fn runner_interval_minutes(config: &Config) -> u32 {
    config
        .xin
        .interval_minutes
        .max(1)
        .min(config.heartbeat.interval_minutes.max(5))
}

/// Execute one task immediately through the same claim, heartbeat, security and
/// persistence path used by the dispatcher, on a task of its own
/// ([`own_task::run_on_own_task`]); the caller awaits the result.
pub async fn run_task_now(config: &Config, security: &SecurityPolicy, task_id: &str) -> Result<XinManualRun> {
    use crate::observability::awareness::ScheduleRunStatus;
    let task = store::get_task(config, task_id)?;
    if task.status == crate::xin::types::TaskStatus::Running {
        publish_xin_schedule_awareness(config, &task.id, ScheduleRunStatus::Skipped, None);
        return Ok(XinManualRun::already_running(task.id));
    }
    if task.status == crate::xin::types::TaskStatus::Cancelled {
        anyhow::bail!("Xin task '{task_id}' is cancelled; resume it before running");
    }
    let (success, output) = match task_run::claim(config, &task.id, true) {
        Ok(Some(lease)) => {
            publish_xin_schedule_awareness(config, &task.id, ScheduleRunStatus::Claimed, None);
            let run_config = config.clone();
            let run_security = security.clone();
            let run_task = task.clone();
            own_task::run_on_own_task(async move {
                let registry = BuiltinRegistry::new();
                task_run::run_claimed(&run_config, &run_security, &registry, &run_task, lease).await
            })
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(target: "xin", task_id = %task.id, "manual xin run did not complete: {error}");
                publish_xin_schedule_awareness(config, &task.id, ScheduleRunStatus::Failed, Some("xin_run_aborted"));
                (false, format!("xin run did not complete: {error}"))
            })
        }
        // Claimed by someone else between the read and the claim.
        Ok(None)
            if store::get_task(config, &task.id)
                .is_ok_and(|current| current.status == crate::xin::types::TaskStatus::Running) =>
        {
            publish_xin_schedule_awareness(config, &task.id, ScheduleRunStatus::Skipped, None);
            return Ok(XinManualRun::already_running(task.id));
        }
        Ok(None) => {
            publish_xin_schedule_awareness(config, &task.id, ScheduleRunStatus::Skipped, Some("not_claimable"));
            (false, "task is already running, disabled, or cancelled".to_string())
        }
        Err(e) => {
            tracing::warn!(target: "xin", task_id = %task.id, "failed to claim task: {e}");
            publish_xin_schedule_awareness(config, &task.id, ScheduleRunStatus::Failed, Some("claim_failed"));
            (false, format!("failed to claim task: {e}"))
        }
    };
    Ok(XinManualRun {
        task_id: task.id,
        success,
        output,
        state: XinManualRunState::Ran,
    })
}

fn publish_xin_schedule_awareness(
    config: &Config,
    task_id: &str,
    status: crate::observability::awareness::ScheduleRunStatus,
    error_code: Option<&str>,
) {
    use crate::observability::awareness::{
        AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, RedactedOperationalState, ScheduleEngine,
        ScheduleStateSnapshot,
    };
    let workspace_id: Arc<str> = Arc::from(config.workspace_id().into_owned());
    let snap = ScheduleStateSnapshot {
        engine: ScheduleEngine::Xin,
        job_or_task_id: Arc::from(task_id),
        status,
        duration_ms: None,
        next_run_at_ms: None,
        error_code: error_code.map(str::to_owned),
    };
    AwarenessHub::global().publish(
        AwarenessPublishInput::new(
            "xin",
            format!("schedule:xin:{task_id}"),
            AwarenessEntityScope::system_global(Some(workspace_id)),
            RedactedOperationalState::Schedule(snap),
        )
        .without_coalesce(),
    );
}

/// Claim `task_id` as a manual run, exactly as [`run_task_now`] does, and
/// start its execution in the background without waiting for it.
///
/// When a dispatcher runs in this process for the same store, the run joins
/// that dispatcher's runs and is stopped with it; otherwise it runs as its own
/// task under a root cleanup scope. Returns the claimed lease epoch, or `None`
/// (nothing claimed) when the task is already running, cancelled or disabled.
pub(crate) fn start_task_run(config: Config, security: Arc<SecurityPolicy>, task_id: &str) -> Result<Option<u64>> {
    // Fail before claiming when no runtime could execute the run.
    tokio::runtime::Handle::try_current()?;
    let task = store::get_task(&config, task_id)?;
    if matches!(
        task.status,
        crate::xin::types::TaskStatus::Running | crate::xin::types::TaskStatus::Cancelled
    ) {
        return Ok(None);
    }
    let Some(lease) = task_run::claim(&config, &task.id, true)? else {
        return Ok(None);
    };
    publish_xin_schedule_awareness(
        &config,
        &task.id,
        crate::observability::awareness::ScheduleRunStatus::Claimed,
        None,
    );
    let epoch = lease.epoch;
    let db_path = store::xin_db_path(&config);
    let key = dispatch::task_key(&task.id);
    let run: spawn::RunFuture = Box::pin(async move {
        let registry = BuiltinRegistry::new();
        let (success, _output) = task_run::run_claimed(&config, &security, &registry, &task, lease).await;
        if !success {
            tracing::warn!(target: "xin", task_id = %task.id, "task execution failed");
        }
    });
    spawn::start_handed(&db_path, key, run)?;
    Ok(Some(epoch))
}

#[derive(Clone)]
pub(super) enum XinRuntimeAuthority {
    Legacy(store::XinTaskLease),
    Step(store::XinStepLease),
}

impl XinRuntimeAuthority {
    pub(super) const fn epoch(&self) -> u64 {
        match self {
            Self::Legacy(lease) => lease.epoch,
            Self::Step(lease) => lease.epoch,
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) async fn drive_search_xin_entry(config: Config, input: &str) -> anyhow::Result<()> {
    use crate::cron::origin_test_support::{Surface, execute_as, surface_context};
    use anyhow::Context as _;
    let policy = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
    let created = execute_as(
        Box::new(crate::tools::XinTool::new(
            crate::config::new_shared(config.clone()),
            Arc::clone(&policy),
        )),
        surface_context(&config, Surface::AgentCli),
        serde_json::json!({
            "action":"add","name":"prx_search_probe","payload":input,"execution_mode":"agent_session",
        }),
    )
    .await;
    anyhow::ensure!(created.success, "xin creation failed: {created:?}");
    let task = store::list_tasks(&config)?
        .into_iter()
        .next()
        .context("created xin task")?;
    run_task_now(&config, &policy, &task.id).await?;
    Ok(())
}
