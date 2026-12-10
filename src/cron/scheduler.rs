//! Background cron polling loop, fenced lease renewal driver, and outbound channel announcements.

use crate::channels::{Channel, DiscordChannel, MattermostChannel, SendMessage};
use crate::channels::{SignalChannel, SlackChannel, TelegramChannel};
use crate::config::Config;
#[cfg(test)] // test-session-target
use crate::cron::SessionTarget;
use crate::cron::{CronClaim, CronJob, DeliveryConfig, JobType, Schedule};
use crate::cron::{claim_job_if_current, due_jobs, finish_claimed_run};
use crate::cron::{finish_claimed_run_preserving_schedule, job_claim_is_current, next_run_for_schedule};
use crate::cron::{record_claim_lost, record_delivery_withheld, record_terminal_manual_run, renew_job_claim};
use crate::runtime::shell_process::{ShellProcessAdapter, ShellProcessError, ShellProcessRequest};
use crate::security::SecurityPolicy;
use crate::security::policy::ApprovalGrant;
use anyhow::Result;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

const FLOOR_POLL_INTERVAL_SECS: u64 = 5;
const HEALTH_COMPONENT_ID: &str = "scheduler";
const FIVE_MINUTES_MS: u64 = 5 * 60 * 1_000;
const MIN_RETRY_BACKOFF_MS: u64 = 200;
const MAX_RETRY_BACKOFF_MS: u64 = 30_000;
const JITTER_MODULUS_MS: u32 = 250;

tokio::task_local! {
    static CONFIG_GENERATION: Arc<crate::config::ConfigGeneration>;
    static CONFIG_MANAGER: crate::config::SharedConfig;
}

#[derive(Debug)]
struct SchedulerRuntimeIdentity {
    worker_id: String,
}

impl SchedulerRuntimeIdentity {
    fn new() -> Self {
        Self {
            worker_id: format!("cron-scheduler-{}", uuid::Uuid::new_v4()),
        }
    }
}

/// Start the resident cron polling loop using `cfg`.
pub async fn run(cfg: Config) -> anyhow::Result<()> {
    run_loop(cfg).await
}

pub async fn run_with_config_generation(
    config: Config,
    generation: Arc<crate::config::ConfigGeneration>,
) -> Result<()> {
    anyhow::ensure!(
        config.workspace_dir == generation.effective.workspace_dir
            && config.config_path == generation.effective.config_path
            && serde_json::to_value(&config)? == serde_json::to_value(generation.effective.as_ref())?,
        "scheduler configuration differs from its supplied generation"
    );
    let manager = Arc::new(crate::config::ConfigGenerationManager::from_pinned_generation(
        Arc::clone(&generation),
    )?);
    run_with_config_generation_manager(config, generation, manager).await
}

pub async fn run_with_config_generation_manager(
    config: Config,
    generation: Arc<crate::config::ConfigGeneration>,
    manager: crate::config::SharedConfig,
) -> Result<()> {
    CONFIG_MANAGER
        .scope(manager, CONFIG_GENERATION.scope(generation, run_loop(config)))
        .await
}

async fn run_loop(cfg: Config) -> Result<()> {
    let cadence_secs = cfg.reliability.scheduler_poll_secs.max(FLOOR_POLL_INTERVAL_SECS);
    let mut ticker = time::interval(Duration::from_secs(cadence_secs));
    ticker.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let policy = crate::runtime::bootstrap::build_security_policy(&cfg);
    let runtime_id = SchedulerRuntimeIdentity::new();

    crate::health::mark_component_ok(HEALTH_COMPONENT_ID);
    wait_for_generation_activation().await;

    #[allow(clippy::infinite_loop)]
    while {
        ticker.tick().await;
        true
    } {
        crate::health::mark_component_ok(HEALTH_COMPONENT_ID);

        match due_jobs(&cfg, Utc::now()) {
            Ok(due_batch) => {
                let launched = spawn_due_jobs(&cfg, &policy, due_batch, HEALTH_COMPONENT_ID, &runtime_id.worker_id);
                if !launched.is_empty() {
                    tokio::spawn(report_job_outcomes(launched));
                }
            }
            Err(query_err) => {
                crate::health::mark_component_error(HEALTH_COMPONENT_ID, format!("{query_err:#}"));
                tracing::warn!("Cron due-job poll failed: {query_err}");
            }
        }
    }
    Ok(())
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

/// Immediately execute `target_job` without an external runtime approval grant.
pub async fn execute_job_now(cfg: &'_ Config, target_job: &'_ CronJob) -> (bool, String) {
    execute_job_now_with_runtime_approval(cfg, target_job, false).await
}

pub async fn execute_job_now_with_runtime_approval(
    config: &Config,
    job: &CronJob,
    runtime_approval_granted: bool,
) -> (bool, String) {
    execute_job_now_with_runtime_approval_for_tool(
        config,
        job,
        "cron_run",
        runtime_approval_granted.then(|| ApprovalGrant::for_command("cron_run", &job.command, "runtime", None)),
    )
    .await
}

pub async fn execute_job_now_with_runtime_approval_for_tool(
    config: &Config,
    job: &CronJob,
    _tool_name: &str,
    approval_grant: Option<ApprovalGrant>,
) -> (bool, String) {
    use crate::observability::awareness::ScheduleRunStatus;
    let security = SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir)
        .with_audit_config(config.security.audit.clone());
    let started = std::time::Instant::now();
    publish_cron_schedule_awareness(
        config,
        &job.id,
        ScheduleRunStatus::Running,
        None,
        Some(job.next_run.timestamp_millis()),
        None,
    );
    let (success, output) = execute_job_with_retry(config, &security, job, approval_grant.as_ref()).await;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).ok();
    publish_cron_schedule_awareness(
        config,
        &job.id,
        if success {
            ScheduleRunStatus::Completed
        } else {
            ScheduleRunStatus::Failed
        },
        duration_ms,
        Some(job.next_run.timestamp_millis()),
        (!success).then(|| "cron_job_failed".to_owned()),
    );
    (success, output)
}

fn publish_cron_schedule_awareness(
    config: &Config,
    job_id: &str,
    status: crate::observability::awareness::ScheduleRunStatus,
    duration_ms: Option<u64>,
    next_run_at_ms: Option<i64>,
    error_code: Option<String>,
) {
    use crate::observability::awareness::{
        AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, RedactedOperationalState, ScheduleEngine,
        ScheduleStateSnapshot,
    };
    let workspace_id: Arc<str> = Arc::from(config.workspace_id().into_owned());
    let snap = ScheduleStateSnapshot {
        engine: ScheduleEngine::Cron,
        job_or_task_id: Arc::from(job_id),
        status,
        duration_ms,
        next_run_at_ms,
        error_code,
    };
    AwarenessHub::global().publish(
        AwarenessPublishInput::new(
            "cron",
            format!("schedule:cron:{job_id}"),
            AwarenessEntityScope::system_global(Some(workspace_id)),
            RedactedOperationalState::Schedule(snap),
        )
        .without_coalesce(),
    );
}

async fn execute_job_with_retry(
    cfg: &'_ Config,
    policy: &'_ SecurityPolicy,
    target_job: &'_ CronJob,
    _grant: Option<&'_ ApprovalGrant>,
) -> (bool, String) {
    execute_job_with_retry_internal(cfg, policy, target_job, Option::None).await
}

async fn execute_job_with_retry_internal(
    cfg: &'_ Config,
    policy: &'_ SecurityPolicy,
    target_job: &'_ CronJob,
    lease: Option<&'_ CronClaim>,
) -> (bool, String) {
    let mut latest_text = String::new();
    let max_retries = cfg.reliability.scheduler_retries;
    let mut delay_ms = cfg.reliability.provider_backoff_ms.max(MIN_RETRY_BACKOFF_MS);

    for try_idx in 0..=max_retries {
        let (ok, run_text, can_retry) = match target_job.job_type {
            JobType::Shell => {
                let (ok, out) = match job_run_level(cfg, target_job) {
                    Ok(level) => crate::tools::effective_autonomy::scope(level, run_job_command(cfg, target_job)).await,
                    Err(refusal) => (false, refusal),
                };
                (ok, out, true)
            }
            JobType::Agent => {
                let origin = crate::agent::scheduled_source::ScheduledAgentOrigin::from_cron(target_job, lease);
                let boundary = origin.retry_boundary();
                let (ok, out) = run_agent_job_with_origin(cfg, policy, target_job, lease, origin).await;
                (ok, out, boundary.may_retry_startup())
            }
        };
        latest_text = run_text;

        if ok {
            return (true, latest_text);
        }
        if !can_retry {
            tracing::warn!("Scheduler Agent retry withheld after decision admission or unconfirmed cleanup");
            return (false, latest_text);
        }
        if latest_text.starts_with("blocked by security policy:") {
            return (false, latest_text);
        }
        if try_idx < max_retries {
            let jitter = u64::from(Utc::now().timestamp_subsec_millis() % JITTER_MODULUS_MS);
            time::sleep(Duration::from_millis(delay_ms.saturating_add(jitter))).await;
            delay_ms = delay_ms.saturating_mul(2).min(MAX_RETRY_BACKOFF_MS);
        }
    }

    return (false, latest_text);
}

#[cfg(test)] // test-poll-driver
async fn process_due_jobs(config: &Config, security: &Arc<SecurityPolicy>, jobs: Vec<CronJob>, component: &str) {
    let worker_id = format!("cron-scheduler-{}", uuid::Uuid::new_v4());
    let started = spawn_due_jobs(config, security, jobs, component, &worker_id);
    report_job_outcomes(started).await;
}

/// How one spawned cron job left its poll cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JobCycleOutcome {
    /// The job ran to completion; the flag carries its success.
    Finished(bool),
    /// An operator ended the job through `prx tasks kill`.
    Killed,
}

#[inline(never)]
fn boxed_scheduled_job_work(
    work: impl std::future::Future<Output = anyhow::Result<(String, JobCycleOutcome)>> + Send + 'static,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<(String, JobCycleOutcome)>> + Send>> {
    Box::pin(work)
}

/// Start every due job on an independent task and return its join handle.
pub(super) fn spawn_due_jobs(
    cfg: &'_ Config,
    policy: &'_ Arc<SecurityPolicy>,
    due_list: Vec<CronJob>,
    health_name: &'_ str,
    worker_id: &'_ str,
) -> Vec<JoinHandle<(String, JobCycleOutcome)>> {
    crate::health::mark_component_ok(health_name);

    let mut started = Vec::with_capacity(due_list.len());
    for job in due_list {
        let owned_cfg = cfg.clone();
        let owned_policy = Arc::clone(policy);
        let owned_health = health_name.to_owned();
        let worker_id = worker_id.to_owned();
        let job_id = job.id.clone();
        let label = job.name.as_deref().map_or_else(
            || format!("cron {}", job.id),
            |name| format!("cron {name} ({})", job.id),
        );
        let cancel = CancellationToken::new();
        let parent_cleanup = crate::runtime::turn_cleanup::current_tracker();
        let cleanup = match crate::runtime::turn_cleanup::CleanupScope::new(parent_cleanup.as_ref(), cancel.clone()) {
            Ok(cleanup) => cleanup,
            Err(error) => {
                tracing::warn!(%error, "Scheduler is draining; job admission refused");
                continue;
            }
        };
        let guard = crate::runtime::registry::register_sub_agent(
            &label,
            &job.id,
            crate::runtime::registry::current_work_id(),
            None,
            Some(cancel.clone()),
        );
        let work_id = guard.id();
        let generation = CONFIG_GENERATION.try_with(Arc::clone).ok();
        let manager = CONFIG_MANAGER.try_with(Arc::clone).ok();
        let cleanup_job_id = job_id.clone();
        let execution = async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    crate::runtime::registry::mark_run_terminal_status(
                        &job_id,
                        crate::observability::awareness::WorkerLifecycleStatus::Cancelled,
                    );
                    publish_cron_schedule_awareness(
                        &owned_cfg,
                        &job_id,
                        crate::observability::awareness::ScheduleRunStatus::Cancelled,
                        None,
                        None,
                        Some("killed".to_owned()),
                    );
                    (job_id, JobCycleOutcome::Killed)
                }
                (job_id, success) = claim_and_execute_job(&owned_cfg, owned_policy.as_ref(), &job, &owned_health, &worker_id) => {
                    crate::runtime::registry::mark_run_terminal_status(
                        &job_id,
                        if success {
                            crate::observability::awareness::WorkerLifecycleStatus::Completed
                        } else {
                            crate::observability::awareness::WorkerLifecycleStatus::Failed
                        },
                    );
                    (job_id, JobCycleOutcome::Finished(success))
                }
            }
        };
        let configured = async move {
            if let Some(generation) = generation {
                CONFIG_GENERATION.scope(generation, execution).await
            } else {
                execution.await
            }
        };
        let task = tokio::spawn(crate::runtime::registry::scoped(guard, async move {
            let work = boxed_scheduled_job_work(async move {
                Ok(if let Some(manager) = manager {
                    CONFIG_MANAGER.scope(manager, configured).await
                } else {
                    configured.await
                })
            });
            match cleanup.run(work).await {
                Ok(outcome) => outcome,
                Err(error) => {
                    tracing::warn!(%error, "Scheduler job or terminal cleanup did not complete");
                    (cleanup_job_id, JobCycleOutcome::Finished(false))
                }
            }
        }));
        crate::runtime::registry::attach_abort_handle(work_id, task.abort_handle());
        started.push(task);
    }
    started
}

/// Log how each started job ended, as it ends.
pub(super) async fn report_job_outcomes(started: Vec<JoinHandle<(String, JobCycleOutcome)>>) {
    let mut pending: FuturesUnordered<_> = started.into_iter().collect();
    while let Some(joined) = pending.next().await {
        match joined {
            Ok((_, JobCycleOutcome::Finished(true))) => {}
            Ok((failed_id, JobCycleOutcome::Finished(false))) => {
                tracing::warn!(job_id = %failed_id, "Scheduled cron job execution failed");
            }
            Ok((job_id, JobCycleOutcome::Killed)) => {
                tracing::warn!("Scheduler job '{job_id}' was killed; its claim is released when the lease expires");
            }
            Err(error) if error.is_cancelled() => {
                tracing::warn!("A scheduler job task was aborted: {error}");
            }
            Err(error) => {
                tracing::error!("A scheduler job task ended abnormally: {error}");
            }
        }
    }
}

async fn claim_and_execute_job(
    cfg: &'_ Config,
    policy: &'_ SecurityPolicy,
    target_job: &'_ CronJob,
    health_name: &'_ str,
    worker_id: &'_ str,
) -> (std::string::String, bool) {
    let lease_duration = ChronoDuration::seconds(cfg.scheduler.claim_lease_secs as i64);
    let claim = match claim_job_if_current(cfg, target_job, worker_id, Utc::now(), lease_duration) {
        Ok(Some(claim)) => {
            publish_cron_schedule_awareness(
                cfg,
                &target_job.id,
                crate::observability::awareness::ScheduleRunStatus::Claimed,
                None,
                Some(target_job.next_run.timestamp_millis()),
                None,
            );
            claim
        }
        Ok(None) => {
            tracing::debug!(job_id = %target_job.id, "cron job already claimed, skipping");
            publish_cron_schedule_awareness(
                cfg,
                &target_job.id,
                crate::observability::awareness::ScheduleRunStatus::Skipped,
                Some(0),
                Some(target_job.next_run.timestamp_millis()),
                None,
            );
            return (target_job.id.clone(), true);
        }
        Err(e) => {
            tracing::warn!(job_id = %target_job.id, "failed to claim cron job: {e}");
            publish_cron_schedule_awareness(
                cfg,
                &target_job.id,
                crate::observability::awareness::ScheduleRunStatus::Failed,
                Some(0),
                Some(target_job.next_run.timestamp_millis()),
                Some("claim_failed".to_owned()),
            );
            return (target_job.id.clone(), false);
        }
    };

    crate::health::mark_component_ok(health_name);
    emit_frequency_warning_if_rapid(target_job);

    let (ok, _) = run_claimed_job(cfg, policy, target_job, claim, ClaimedRunMode::AdvanceSchedule).await;
    (target_job.id.clone(), ok)
}

/// Execute, deliver, and commit one manually claimed job under the renewable lease protocol.
pub async fn execute_claimed_job_with_runtime_approval_for_tool(
    config: &Config,
    job: &CronJob,
    claim: CronClaim,
    _tool_name: &str,
    _approval_grant: Option<ApprovalGrant>,
) -> (bool, String) {
    let security = SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir)
        .with_audit_config(config.security.audit.clone());
    let mode = if job.terminal_state.is_some() {
        ClaimedRunMode::TerminalRerun
    } else {
        ClaimedRunMode::PreserveSchedule
    };
    run_claimed_job(config, &security, job, claim, mode).await
}

/// Execute a manual claim after the tool entry has already authorized and accounted for the side effect.
pub(crate) async fn execute_claimed_job_preauthorized_for_tool(
    config: &Config,
    job: &CronJob,
    claim: CronClaim,
    _tool_name: &str,
) -> (bool, String) {
    let security = SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir)
        .with_audit_config(config.security.audit.clone());
    let mode = if job.terminal_state.is_some() {
        ClaimedRunMode::TerminalRerun
    } else {
        ClaimedRunMode::PreserveSchedule
    };
    run_claimed_job(config, &security, job, claim, mode).await
}

async fn run_claimed_job(
    cfg: &'_ Config,
    policy: &'_ SecurityPolicy,
    target_job: &'_ CronJob,
    claim: CronClaim,
    mode: ClaimedRunMode,
) -> (bool, String) {
    let begin_ts = Utc::now();
    let schedule_run = crate::hooks::ScheduleRun::start(
        cfg,
        "cron",
        &target_job.id,
        match target_job.job_type {
            JobType::Agent => "agent_session",
            JobType::Shell => "shell",
        },
        target_job.name.as_deref(),
    )
    .await;
    let delivery_level = delivery_level(cfg, target_job);
    let renew_every = Duration::from_secs((cfg.scheduler.claim_lease_secs / 3).max(1));
    let mut renewal = time::interval_at(time::Instant::now() + renew_every, renew_every);
    let claim_state = Arc::new(parking_lot::Mutex::new(claim));
    let workflow_claim = Arc::clone(&claim_state);
    let workflow_authority = claim_state.lock().clone();
    let run_id = format!("cron:{}:{}", target_job.id, workflow_authority.attempt_id);
    let mut workflow = Box::pin(async move {
        let (success, output) =
            execute_job_with_retry_internal(cfg, policy, target_job, Some(&workflow_authority)).await;
        let end_ts = Utc::now();
        let committed = commit_job_result(
            cfg,
            target_job,
            &workflow_claim,
            success,
            &output,
            begin_ts,
            end_ts,
            mode,
        );
        (committed, output)
    });
    renewal.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let drive_result = drive_claimed_workflow(&mut workflow, &claim_state, &mut renewal, |current, now| {
        match renew_job_claim(
            cfg,
            &target_job.id,
            current,
            now,
            ChronoDuration::seconds(cfg.scheduler.claim_lease_secs as i64),
        ) {
            Ok(Some(renewed)) => RenewalAttempt::Renewed(renewed),
            Ok(None) => RenewalAttempt::Rejected,
            Err(error) => {
                tracing::warn!(job_id = %target_job.id, attempt_id = %current.attempt_id, "cron claim renewal failed; retrying until lease deadline: {error}");
                RenewalAttempt::Retry
            }
        }
    })
    .await;
    match drive_result {
        LeaseDriveResult::Completed((committed, output)) => {
            let message_bridge = crate::agent::scheduled_delivery::take_cron_bridge_delivery(&run_id);
            let CommittedRun { committed, mut success } = committed;
            if !committed {
                schedule_run.finish("failed", &output).await;
                return (false, output);
            }
            super::delivery_log::emit_unrouted(target_job);
            match deliver_if_configured(
                cfg,
                policy,
                target_job,
                &output,
                delivery_level,
                message_bridge.as_ref(),
            )
            .await
            {
                Ok(DeliveryOutcome::Sent | DeliveryOutcome::Withheld) => {}
                Err(delivery_err) => {
                    let tolerate = target_job.delivery.best_effort;
                    if tolerate {
                        tracing::warn!("Best-effort cron announcement failed: {delivery_err}");
                    } else {
                        tracing::warn!("Required cron announcement failed: {delivery_err}");
                        success = false;
                    }
                }
            }
            schedule_run
                .finish(if success { "success" } else { "failed" }, &output)
                .await;
            (success, output)
        }
        LeaseDriveResult::Lost {
            claim,
            detected_at,
            reason,
        } => {
            drop(crate::agent::scheduled_delivery::take_cron_bridge_delivery(&run_id));
            let lost = after_workflow_drop(workflow, || {
                record_lost_claim_best_effort(cfg, target_job, &claim, detected_at, reason);
                tracing::warn!(job_id = %target_job.id, attempt_id = %claim.attempt_id, reason, "cron claim authority lost; cancelling workflow");
                (false, "cron claim authority was lost; execution cancelled".to_string())
            });
            schedule_run.finish("cancelled", &lost.1).await;
            lost
        }
    }
}

fn after_workflow_drop<F, T>(workflow: std::pin::Pin<Box<F>>, after_drop: impl FnOnce() -> T) -> T
where
    F: std::future::Future,
{
    drop(workflow);
    after_drop()
}

#[derive(Clone, Copy)]
enum ClaimedRunMode {
    AdvanceSchedule,
    PreserveSchedule,
    TerminalRerun,
}

enum RenewalAttempt {
    Renewed(CronClaim),
    Rejected,
    Retry,
}

enum LeaseDriveResult<T> {
    Completed(T),
    Lost {
        claim: CronClaim,
        detected_at: DateTime<Utc>,
        reason: &'static str,
    },
}

async fn drive_claimed_workflow<F, T, R>(
    workflow: &mut std::pin::Pin<Box<F>>,
    claim_state: &parking_lot::Mutex<CronClaim>,
    renewal: &mut time::Interval,
    mut renew: R,
) -> LeaseDriveResult<T>
where
    F: std::future::Future<Output = T>,
    R: FnMut(&CronClaim, DateTime<Utc>) -> RenewalAttempt,
{
    loop {
        tokio::select! {
            biased;
            result = workflow.as_mut() => return LeaseDriveResult::Completed(result),
            _ = renewal.tick() => {
                let now = Utc::now();
                let current = claim_state.lock().clone();
                if now >= current.expires_at {
                    return LeaseDriveResult::Lost {
                        claim: current,
                        detected_at: now,
                        reason: "lease_deadline_elapsed",
                    };
                }
                match renew(&current, now) {
                    RenewalAttempt::Renewed(renewed) => *claim_state.lock() = renewed,
                    RenewalAttempt::Rejected => {
                        return LeaseDriveResult::Lost {
                            claim: current,
                            detected_at: now,
                            reason: "renewal_rejected",
                        };
                    }
                    RenewalAttempt::Retry => {}
                }
            }
        }
    }
}

fn record_lost_claim_best_effort(
    config: &Config,
    job: &CronJob,
    claim: &CronClaim,
    detected_at: DateTime<Utc>,
    reason: &str,
) {
    if let Err(error) = record_claim_lost(config, &job.id, claim, detected_at, reason) {
        tracing::warn!(job_id = %job.id, attempt_id = %claim.attempt_id, "failed to record lost cron claim: {error}");
    }
}

#[cfg(test)] // test-agent-runner
async fn run_agent_job(
    cfg: &'_ Config,
    policy: &'_ SecurityPolicy,
    target_job: &'_ CronJob,
    claim: Option<&'_ CronClaim>,
) -> (bool, String) {
    let origin = crate::agent::scheduled_source::ScheduledAgentOrigin::from_cron(target_job, claim);
    run_agent_job_with_origin(cfg, policy, target_job, claim, origin).await
}

async fn run_agent_job_with_origin(
    cfg: &'_ Config,
    policy: &'_ SecurityPolicy,
    target_job: &'_ CronJob,
    claim: Option<&'_ CronClaim>,
    origin: crate::agent::scheduled_source::ScheduledAgentOrigin,
) -> (bool, String) {
    if !policy.can_act()
        && !crate::cron::job_creator(cfg, &target_job.id)
            .is_ok_and(|(_, creator)| creator.agent.as_deref().is_some_and(|agent| agent.starts_with("n:")))
    {
        return (false, "blocked by security policy: autonomy is read-only".to_string());
    }
    let level = match job_run_level(cfg, target_job) {
        Ok(level) => level,
        Err(output) => return (false, output),
    };
    if let Some(refusal) = crate::security::agent_level::scheduled_agent_refusal(
        level,
        target_job.origin.is_local_operator(),
        cfg.autonomy.level,
    ) {
        return (false, format!("blocked by security policy: {refusal}"));
    }
    let user_prompt = target_job.prompt.as_deref().unwrap_or_default().to_owned();
    let requested_model = target_job.model.clone();

    let attempt_id = claim.map_or_else(
        || format!("immediate-{}", uuid::Uuid::new_v4()),
        |lease| lease.attempt_id.clone(),
    );
    let mut runtime_envelope = crate::runtime::envelope::RuntimeEnvelope::cron(
        cfg.workspace_id().into_owned(),
        target_job.id.clone(),
        attempt_id,
    );
    if let Some(lease) = claim {
        let guard_config = cfg.clone();
        let guard_job_id = target_job.id.clone();
        let guard_claim = lease.clone();
        let authority_guard = crate::memory::RuntimeAuthorityGuard::new(
            format!("cron:{}:{}", target_job.id, lease.attempt_id),
            move || job_claim_is_current(&guard_config, &guard_job_id, &guard_claim, Utc::now()),
        );
        runtime_envelope = runtime_envelope.with_authority_guard(authority_guard);
    }
    if let Some(owner_id) = target_job.owner_id.as_deref() {
        runtime_envelope = runtime_envelope.with_owner_id(owner_id);
    }
    if let Some(topic_id) = target_job.topic_id.as_deref() {
        runtime_envelope = runtime_envelope.with_topic_id(topic_id);
    }
    if let Some(source_message_event_id) = target_job.source_message_event_id.as_deref() {
        runtime_envelope = runtime_envelope.with_source_message_event_id(source_message_event_id);
    }
    if let Ok(generation) = CONFIG_GENERATION.try_with(Arc::clone) {
        runtime_envelope = runtime_envelope.with_config_generation(&generation);
    }
    if target_job.origin.is_owner_isolated() {
        runtime_envelope = runtime_envelope.with_owner_isolation();
    }
    let scheduled_tool_scope = target_job
        .origin
        .scheduled_tool_scope(runtime_envelope.clone(), cfg, level);
    let runtime_cfg = match (
        CONFIG_GENERATION.try_with(Arc::clone),
        CONFIG_MANAGER.try_with(Arc::clone),
    ) {
        (Ok(generation), Ok(manager)) => crate::runtime::bootstrap::AgentRuntimeConfig::Pinned { generation, manager },
        _ => cfg.clone().into(),
    };
    let default_temp = cfg.default_temperature;
    let provider_hint: Option<String> = Option::None;
    let turn_outcome = origin
        .with_card(crate::agent::scheduled_card::for_cron_job(cfg, target_job))
        .scope(crate::agent::run_with_runtime_envelope(
            runtime_cfg,
            user_prompt,
            provider_hint,
            requested_model,
            default_temp,
            crate::runtime::shutdown::never_cancelled_shutdown(),
            Some(runtime_envelope),
            scheduled_tool_scope,
        ))
        .await;

    match turn_outcome {
        Ok(reply_text) => {
            let text = if reply_text.trim().is_empty() {
                String::from("agent job executed")
            } else {
                reply_text
            };
            (true, text)
        }
        Err(err) if err.is::<crate::runtime::agent_admission::AdmissionError>() => (false, err.to_string()),
        Err(err) => {
            let formatted = format!("agent job failed: {err}");
            (false, formatted)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CommittedRun {
    committed: bool,
    success: bool,
}

#[cfg_attr(all(), allow(clippy::too_many_arguments))]
fn commit_job_result(
    cfg: &'_ Config,
    target_job: &'_ CronJob,
    claim_state: &'_ parking_lot::Mutex<CronClaim>,
    ok: bool,
    run_output: &'_ str,
    begin_ts: DateTime<Utc>,
    end_ts: DateTime<Utc>,
    mode: ClaimedRunMode,
) -> CommittedRun {
    let elapsed_ms = (end_ts - begin_ts).num_milliseconds();
    let disable_after = !ok && should_disable_after_deterministic_failure(target_job, run_output);
    let claim = claim_state.lock().clone();
    let commit_now = Utc::now();
    let finish_result = match mode {
        ClaimedRunMode::AdvanceSchedule => finish_claimed_run(
            cfg,
            target_job,
            &claim,
            begin_ts,
            end_ts,
            commit_now,
            ok,
            run_output,
            elapsed_ms,
            disable_after,
        )
        .map(|_| ()),
        ClaimedRunMode::PreserveSchedule => finish_claimed_run_preserving_schedule(
            cfg,
            target_job,
            &claim,
            begin_ts,
            end_ts,
            commit_now,
            ok,
            run_output,
            elapsed_ms,
            disable_after,
        )
        .map(|_| ()),
        ClaimedRunMode::TerminalRerun => {
            record_terminal_manual_run(cfg, target_job, &claim, begin_ts, end_ts, ok, run_output, elapsed_ms)
        }
    };
    if let Err(e) = finish_result {
        tracing::warn!(job_id = %target_job.id, attempt_id = %claim.attempt_id, "Failed to persist fenced cron result: {e}");
        return CommittedRun {
            committed: false,
            success: false,
        };
    }

    CommittedRun {
        committed: true,
        success: ok,
    }
}

fn should_disable_after_deterministic_failure(target_job: &'_ CronJob, output: &'_ str) -> bool {
    if target_job.job_type != JobType::Agent {
        return false;
    }

    let normalized = output.to_ascii_lowercase();
    let permission_markers = [
        "read-only mode",
        "rate limit exceeded",
        "action budget exhausted",
        "sessions_spawn",
        "not allowed",
        "permission denied",
    ];
    if permission_markers.iter().any(|marker| normalized.contains(marker)) {
        return false;
    }

    let deterministic_markers = [
        "unknown provider",
        "requires a url",
        "requires a valid url",
        "requires an http:// or https:// url",
        "model not found",
        "model unavailable",
        "no api key",
        "missing api key",
        "api key is required",
    ];

    deterministic_markers.iter().any(|marker| normalized.contains(marker))
}

fn emit_frequency_warning_if_rapid(target_job: &'_ CronJob) {
    if target_job.job_type == JobType::Agent {
        let rapid = match &target_job.schedule {
            Schedule::Every { every_ms: period } => *period < FIVE_MINUTES_MS,
            Schedule::Cron { expr: _, tz: _ } => {
                let probe_now = Utc::now();
                next_run_for_schedule(&target_job.schedule, probe_now).is_ok_and(|first| {
                    next_run_for_schedule(&target_job.schedule, first)
                        .is_ok_and(|second| second - first < chrono::Duration::minutes(5))
                })
            }
            Schedule::At { at: _ } => false,
        };

        if rapid {
            let rapid_id = target_job.id.as_str();
            tracing::warn!(job_id = %rapid_id, "Agent cron job runs at sub-5-minute intervals");
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliveryOutcome {
    Sent,
    Withheld,
}

/// Outbound authorization check for a cron `announce` delivery.
///
/// MUTATION GUARD: every `Channel::send` in this module sits behind this check.
fn delivery_is_authorized(
    policy: &'_ SecurityPolicy,
    target_job: &'_ CronJob,
    level: crate::security::AutonomyLevel,
    dst_channel: &'_ str,
    dst_recipient: &'_ str,
) -> bool {
    let principal = &target_job.delivery_principal;
    policy.is_outbound_allowed(
        level,
        principal.sender(),
        principal.channel(),
        principal.chat_type(),
        dst_channel,
        dst_recipient,
    )
}

fn record_withheld_delivery(config: &Config, job: &CronJob, dst_channel: &str, dst_recipient: &str) {
    let destination_ref = crate::security::op_id::ref_for_channel_recipient(dst_channel, dst_recipient);
    let principal_channel = job.delivery_principal.channel();
    tracing::warn!(
        job_id = %job.id,
        dst_channel,
        destination = %destination_ref,
        src_channel = principal_channel,
        anonymous_principal = job.delivery_principal.is_anonymous(),
        "cron delivery withheld: the outbound scope rules do not permit this destination"
    );
    if let Err(error) = record_delivery_withheld(config, &job.id, dst_channel, &destination_ref, principal_channel) {
        tracing::warn!(job_id = %job.id, "failed to record the withheld cron delivery: {error}");
    }
}

async fn deliver_if_configured(
    cfg: &'_ Config,
    policy: &'_ SecurityPolicy,
    target_job: &'_ CronJob,
    raw_output: &'_ str,
    level: crate::security::AutonomyLevel,
    message_bridge: Option<&'_ crate::agent::scheduled_delivery::BridgeTarget>,
) -> Result<DeliveryOutcome> {
    const MAX_DELIVERY_BYTES: usize = 4096;
    let body: &str = if raw_output.len() > MAX_DELIVERY_BYTES {
        let mut end = MAX_DELIVERY_BYTES;
        while end > 0 && !raw_output.is_char_boundary(end) {
            end -= 1;
        }
        raw_output.get(..end).unwrap_or(raw_output)
    } else {
        raw_output
    };
    let announce_cfg: &DeliveryConfig = &target_job.delivery;
    if !announce_cfg.mode.eq_ignore_ascii_case("announce") {
        return Ok(DeliveryOutcome::Sent);
    }

    let Some(raw_channel) = announce_cfg.channel.as_deref() else {
        anyhow::bail!("announce delivery requires delivery.channel");
    };
    let Some(recipient) = announce_cfg.to.as_deref() else {
        anyhow::bail!("announce delivery requires delivery.to");
    };

    if message_bridge.is_some_and(|reached| reached.channel == raw_channel && reached.conversation_id == recipient) {
        tracing::info!(job_id = %target_job.id, "cron announce not sent: the run's message delivery reached the same conversation");
        return Ok(DeliveryOutcome::Sent);
    }
    let dst_channel = raw_channel.to_ascii_lowercase();
    if !delivery_is_authorized(policy, target_job, level, &dst_channel, recipient) {
        record_withheld_delivery(cfg, target_job, &dst_channel, recipient);
        return Ok(DeliveryOutcome::Withheld);
    }

    dispatch_channel_announcement(cfg, &dst_channel, recipient, body).await?;
    Ok(DeliveryOutcome::Sent)
}

async fn dispatch_channel_announcement(
    cfg: &'_ Config,
    dst_channel: &'_ str,
    recipient: &'_ str,
    body: &'_ str,
) -> Result<()> {
    let outbound_msg = SendMessage::new(body, recipient);
    let chans = &cfg.channels_config;
    if dst_channel == "telegram" {
        let Some(tg_cfg) = chans.telegram.as_ref() else {
            anyhow::bail!("telegram channel not configured");
        };
        let adapter = TelegramChannel::new(
            tg_cfg.bot_token.clone(),
            tg_cfg.allowed_users.clone(),
            tg_cfg.mention_only,
        );
        adapter.send(&outbound_msg).await?;
    } else if dst_channel == "discord" {
        let Some(dc_cfg) = chans.discord.as_ref() else {
            anyhow::bail!("discord channel not configured");
        };
        let adapter = DiscordChannel::new(
            dc_cfg.bot_token.clone(),
            dc_cfg.guild_id.clone(),
            dc_cfg.allowed_users.clone(),
            dc_cfg.listen_to_bots,
            dc_cfg.mention_only,
        );
        adapter.send(&outbound_msg).await?;
    } else if dst_channel == "slack" {
        let Some(sl_cfg) = chans.slack.as_ref() else {
            anyhow::bail!("slack channel not configured");
        };
        let adapter = SlackChannel::new(
            sl_cfg.bot_token.clone(),
            sl_cfg.channel_id.clone(),
            sl_cfg.allowed_users.clone(),
        );
        adapter.send(&outbound_msg).await?;
    } else if dst_channel == "mattermost" {
        let Some(mm_cfg) = chans.mattermost.as_ref() else {
            anyhow::bail!("mattermost channel not configured");
        };
        let adapter = MattermostChannel::new(
            mm_cfg.url.clone(),
            mm_cfg.bot_token.clone(),
            mm_cfg.channel_id.clone(),
            mm_cfg.allowed_users.clone(),
            mm_cfg.thread_replies.unwrap_or(true),
            mm_cfg.mention_only.unwrap_or(false),
        );
        adapter.send(&outbound_msg).await?;
    } else if dst_channel == "signal" {
        let Some(sg_cfg) = chans.signal.as_ref() else {
            anyhow::bail!("signal channel not configured");
        };
        let adapter = SignalChannel::new_with_mode(
            sg_cfg.effective_http_url(),
            sg_cfg.account.clone(),
            sg_cfg.group_id.clone(),
            sg_cfg.allowed_from.clone(),
            sg_cfg.ignore_attachments,
            sg_cfg.ignore_stories,
            cfg.media.clone(),
            sg_cfg.is_native_mode(),
            sg_cfg.data_dir.clone(),
            sg_cfg.storm_protection.clone(),
        )
        .with_artifact_owner(crate::media::MediaArtifactOwner::for_workspace(&cfg.workspace_dir));
        adapter.send(&outbound_msg).await?;
    } else if crate::channels::ramflux::is_bridge_channel(dst_channel) {
        let outcome =
            crate::channels::ramflux::start_unsolicited_turn(&cfg.workspace_dir, dst_channel, recipient, body, None);
        anyhow::ensure!(outcome.is_started(), "ramflux delivery not sent: {}", outcome.reason());
    } else {
        anyhow::bail!("unsupported delivery channel: {dst_channel}");
    }
    Ok(())
}

fn job_run_level(config: &Config, job: &CronJob) -> Result<crate::security::AutonomyLevel, String> {
    let (created_via, creator) = crate::cron::job_creator(config, &job.id).unwrap_or_else(|error| {
        tracing::warn!(job_id = %job.id, "cron job creator unreadable; the run uses Main's level: {error}");
        Default::default()
    });
    let operator = created_via == crate::cron::JobCreator::OperatorCli;
    crate::security::agent_level::scheduled_level(
        operator,
        &creator,
        config,
        crate::tools::effective_autonomy::current(),
    )
    .map_err(|error| format!("blocked by security policy: {error}"))
}

fn delivery_level(config: &Config, job: &CronJob) -> crate::security::AutonomyLevel {
    job_run_level(config, job).unwrap_or(crate::security::AutonomyLevel::Supervised)
}

async fn run_job_command(cfg: &'_ Config, target_job: &'_ CronJob) -> (bool, String) {
    let adapter = match ShellProcessAdapter::from_config_filtered(cfg) {
        Ok(adapter) => adapter,
        Err(error) => return (false, format!("runtime error: {error}")),
    };
    run_job_command_with_adapter(cfg, target_job, Option::None, &adapter).await
}

async fn run_job_command_with_adapter(
    cfg: &'_ Config,
    target_job: &'_ CronJob,
    deadline: Option<Duration>,
    adapter: &'_ ShellProcessAdapter,
) -> (bool, String) {
    let req = ShellProcessRequest {
        command: &target_job.command,
        workspace_dir: &cfg.workspace_dir,
        timeout: deadline,
        cancellation: Option::None,
    };
    match adapter.execute(req).await {
        Ok(proc_out) => {
            let exit_ok = proc_out.status.success();
            let exit_desc = proc_out.status;
            let trimmed_out = proc_out.stdout.trim();
            let trimmed_err = proc_out.stderr.trim();
            let report = format!("status={exit_desc}\nstdout:\n{trimmed_out}\nstderr:\n{trimmed_err}");
            (exit_ok, report)
        }
        Err(ShellProcessError::Timeout(limit)) => (false, format!("job timed out after {}s", limit.as_secs_f64())),
        Err(err) => (false, format!("spawn error: {err}")),
    }
}

mod manual_run; // dedicated-task-runner
pub(crate) use self::manual_run::execute_claimed_job_on_own_task;

#[cfg(test)] // cron-scheduler-tests
#[allow(clippy::indexing_slicing)]
mod tests; // scheduler-test-suite

#[cfg(test)] // search-cron-entry-fixture
pub(crate) async fn drive_search_cron_entry(config: Config, input: &str) -> anyhow::Result<()> {
    use crate::cron::origin_test_support::{Surface, execute_as, surface_context};
    use anyhow::Context as _;
    let policy = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
    let make_tool = || {
        Box::new(crate::tools::CronTool::new(
            crate::config::new_shared(config.clone()),
            Arc::clone(&policy),
        )) as Box<dyn crate::tools::Tool>
    };
    let created = execute_as(
        make_tool(),
        surface_context(&config, Surface::AgentCli),
        serde_json::json!({
            "action":"add","schedule":{"kind":"at","at":(Utc::now()+ChronoDuration::hours(1)).to_rfc3339()},
            "job_type":"agent","prompt":input,
        }),
    )
    .await;
    anyhow::ensure!(created.success, "cron creation failed: {created:?}");
    let job = crate::cron::list_jobs(&config)?
        .into_iter()
        .next()
        .context("created cron job")?;
    let run = execute_as(
        make_tool(),
        surface_context(&config, Surface::AgentCli),
        serde_json::json!({
            "action":"run","job_id":job.id,
        }),
    )
    .await;
    anyhow::ensure!(run.success, "actual manual cron claim/run failed: {run:?}");
    Ok(())
}
