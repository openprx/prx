//! The dispatch loop and one dispatch pass.
//!
//! A pass makes short store calls only: it expires lapsed leases, claims every
//! ready goal step and every due task, and starts the result delivery of every
//! finished goal; each claimed unit is spawned as its own run. Nothing is
//! capped, queued or refused: everything ready in a pass starts in that pass,
//! in claim order (goal priority, goal age, step position).
use super::maintenance::{self, register_builtin_tasks, task_enabled_for_runtime};
use super::spawn::{Handoff, RunSet};
use super::workers::{HEARTBEAT_EVERY, Registration};
use super::{RunContext, XIN_COMPONENT, goal_result, step_run, task_run, wait_for_generation_activation, worker_id};
use crate::config::Config;
use crate::heartbeat::engine::HeartbeatEngine;
use crate::xin::builtin::BuiltinRegistry;
use crate::xin::store::{self, WorkerKind, WorkerRelease};
use crate::xin::types::XinGoal;
use anyhow::Result;
use chrono::{Timelike, Utc};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

/// The longest a pass waits for a wake: writes made by another process (the
/// CLI, a second scheduler) are seen within this delay.
const FALLBACK_PASS: Duration = Duration::from_secs(1);

/// Run the dispatcher until `shutdown` fires. On the way out it stops
/// claiming, aborts every run it started (their commits fail the lease fence
/// from then on) and releases the work this process still held, so the next
/// dispatcher of the store claims it at once; the release is returned.
pub(super) async fn run(
    config: Config,
    kind: WorkerKind,
    announce: bool,
    shutdown: CancellationToken,
) -> Result<WorkerRelease> {
    // FIX-P1-31: honour the configured `security.audit` block on the gate audit path.
    let security = crate::runtime::bootstrap::build_security_policy(&config);
    register_builtin_tasks(&config);
    let heartbeat_engine = HeartbeatEngine::new(config.heartbeat.clone(), config.workspace_dir.clone());
    if let Err(error) = maintenance::reconcile_heartbeat_tasks(&config, &heartbeat_engine).await {
        crate::health::mark_component_error("heartbeat", format!("{error:#}"));
        return Err(error);
    }
    let maintenance_minutes = super::runner_interval_minutes(&config);
    let notifier = crate::xin::wake::notifier(&store::xin_db_path(&config));
    crate::health::mark_component_ok(XIN_COMPONENT);
    tracing::info!(target: "xin", maintenance_minutes, kind = kind.as_str(), "xin dispatcher started");
    wait_for_generation_activation().await;

    // Declared before the run set, so a dropped dispatcher aborts its runs
    // before the registration releases their work.
    let registration = Registration::register(&config, kind);
    let mut role = Role::new(kind, announce);
    let ctx = Arc::new(RunContext {
        config,
        security,
        registry: BuiltinRegistry::new(),
        result_warnings: goal_result::WarningThrottle::default(),
    });
    let mut runs = RunSet::capture(shutdown.clone());
    let mut handoff = Handoff::register(&store::xin_db_path(&ctx.config));
    let mut maintenance_timer = time::interval(Duration::from_secs(u64::from(maintenance_minutes) * 60));
    maintenance_timer.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    // The timer's first tick is immediate; the start-up reconcile already ran.
    maintenance_timer.tick().await;
    let mut heartbeat = time::interval(HEARTBEAT_EVERY);
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    // The first tick is immediate; the registration just wrote the row.
    heartbeat.tick().await;

    loop {
        // The first pass runs before any wait, so work left ready by a crash
        // (dependents of a committed step, expired leases) starts at once.
        let dispatching = registration.dispatches();
        role.observe(&ctx.config, dispatching);
        if dispatching {
            registration.release_dead();
            dispatch_pass(&ctx, &mut runs);
        }
        crate::health::mark_component_ok(XIN_COMPONENT);
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            // Ahead of the wake arm, so a stream of store writes never delays
            // the heartbeat that keeps this process counted as live.
            _ = heartbeat.tick() => registration.renew(),
            Some(joined) = runs.join_next(), if !runs.is_empty() => {
                if let Err(error) = joined {
                    tracing::warn!(target: "xin", error = %crate::agent::diagnostics::error_class(&error), "xin run ended abnormally");
                }
            }
            Some((key, run)) = handoff.recv() => {
                // A run claimed outside the pass; it joins this dispatcher's runs.
                if let Some(scope) = runs.reserve() {
                    runs.spawn(scope, key, run);
                }
            }
            () = notifier.notified() => {}
            _ = maintenance_timer.tick(), if dispatching => maintenance::run(&ctx.config, &heartbeat_engine).await,
            () = time::sleep(FALLBACK_PASS) => {}
        }
    }
    let aborted = runs.len();
    drop(handoff);
    drop(runs);
    let released = registration.release();
    tracing::info!(target: "xin", aborted, steps = released.steps, tasks = released.tasks, "xin dispatcher stopped");
    Ok(released)
}

/// Whether this process dispatched in the last pass, and the chat notices of
/// a change.
struct Role {
    kind: WorkerKind,
    announce: bool,
    dispatching: Option<bool>,
}

impl Role {
    const fn new(kind: WorkerKind, announce: bool) -> Self {
        Self {
            kind,
            announce,
            dispatching: None,
        }
    }

    /// Record this pass's decision; a chat host that announces publishes one
    /// notice when it starts dispatching and one when a daemon takes over.
    fn observe(&mut self, config: &Config, dispatching: bool) {
        let previous = self.dispatching.replace(dispatching);
        if previous == Some(dispatching) || self.kind != WorkerKind::Chat {
            return;
        }
        tracing::info!(target: "xin", dispatching, "in-process xin dispatch changed");
        if !self.announce {
            return;
        }
        if dispatching {
            super::host::push_notice(config, "Xin: scheduling in this session (no daemon)");
        } else if previous == Some(true) {
            super::host::push_notice(config, "Xin: the daemon has taken over scheduling");
        }
    }
}

/// One dispatch pass.
fn dispatch_pass(ctx: &Arc<RunContext>, runs: &mut RunSet) {
    let config = &ctx.config;
    if let Err(e) = store::mark_stale(config, config.xin.stale_timeout_minutes) {
        tracing::warn!(target: "xin", "failed to mark stale tasks: {e}");
    }
    match store::mark_steps_stale(config, Utc::now()) {
        Ok(ids) if !ids.is_empty() => {
            tracing::info!(target: "xin", count = ids.len(), "reset expired-lease steps to stale");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(target: "xin", "failed to mark steps stale: {e}"),
    }
    start_ready_steps(ctx, runs);
    start_due_tasks(ctx, runs);
    start_goal_results(ctx, runs);
    start_step_failure_reports(ctx, runs);
}

fn start_ready_steps(ctx: &Arc<RunContext>, runs: &mut RunSet) {
    let config = &ctx.config;
    let ready: Vec<_> = match store::ready_steps(config, Utc::now()) {
        Ok(ready) => ready
            .into_iter()
            .filter(|step| !runs.contains(&step_key(&step.id)))
            .collect(),
        Err(e) => {
            crate::health::mark_component_error(XIN_COMPONENT, format!("{e:#}"));
            tracing::warn!(target: "xin", "ready steps query failed: {e}");
            return;
        }
    };
    if ready.is_empty() {
        return;
    }
    let goals: HashMap<String, XinGoal> = match store::list_goals(config) {
        Ok(goals) => goals.into_iter().map(|goal| (goal.id.clone(), goal)).collect(),
        Err(e) => {
            tracing::warn!(target: "xin", "goal list for ready steps failed: {e}");
            return;
        }
    };
    let worker = worker_id();
    let mut started = 0_usize;
    for step in ready {
        let Some(goal) = goals.get(&step.goal_id).cloned() else {
            continue;
        };
        let Some(scope) = runs.reserve() else {
            return;
        };
        let lease = match store::claim_step_with_lease(config, &step.id, &worker, step_run::lease_ttl_for(&step)) {
            Ok(Some(lease)) => lease,
            Ok(None) => {
                tracing::debug!(target: "xin", step_id = %step.id, "step already claimed by another worker");
                continue;
            }
            Err(e) => {
                tracing::warn!(target: "xin", step_id = %step.id, "failed to claim step: {e}");
                continue;
            }
        };
        let run_ctx = Arc::clone(ctx);
        runs.spawn(scope, step_key(&step.id), async move {
            step_run::run(&run_ctx, &step, &goal, lease).await;
        });
        started += 1;
    }
    if started > 0 {
        tracing::debug!(target: "xin", started, "started ready goal steps");
    }
}

fn start_due_tasks(ctx: &Arc<RunContext>, runs: &mut RunSet) {
    let config = &ctx.config;
    let mut tasks = match store::due_tasks(config, Utc::now()) {
        Ok(tasks) => tasks,
        Err(e) => {
            crate::health::mark_component_error(XIN_COMPONENT, format!("{e:#}"));
            tracing::warn!(target: "xin", "due_tasks query failed: {e}");
            return;
        }
    };
    let local_hour = u8::try_from(chrono::Local::now().hour()).unwrap_or(0);
    tasks.retain(|task| task_enabled_for_runtime(config, task, local_hour) && !runs.contains(&task_key(&task.id)));
    for task in tasks {
        let Some(scope) = runs.reserve() else {
            return;
        };
        let lease = match task_run::claim(config, &task.id, false) {
            Ok(Some(lease)) => lease,
            Ok(None) => {
                tracing::debug!(target: "xin", task_id = %task.id, "task already claimed or disabled, skipping");
                continue;
            }
            Err(e) => {
                tracing::warn!(target: "xin", task_id = %task.id, "failed to claim task: {e}");
                continue;
            }
        };
        let run_ctx = Arc::clone(ctx);
        runs.spawn(scope, task_key(&task.id), async move {
            let (success, _output) =
                task_run::run_claimed(&run_ctx.config, &run_ctx.security, &run_ctx.registry, &task, lease).await;
            if !success {
                tracing::warn!(target: "xin", task_id = %task.id, "task execution failed");
            }
        });
    }
}

fn start_goal_results(ctx: &Arc<RunContext>, runs: &mut RunSet) {
    let goals = match store::goals_with_pending_result(&ctx.config) {
        Ok(goals) => goals,
        Err(e) => {
            tracing::warn!(target: "xin", "pending goal results query failed: {e}");
            return;
        }
    };
    for goal in goals {
        let key = goal_result_key(&goal.id);
        if runs.contains(&key) {
            continue;
        }
        let Some(scope) = runs.reserve() else {
            return;
        };
        let run_ctx = Arc::clone(ctx);
        runs.spawn(scope, key, async move {
            goal_result::deliver(&run_ctx.config, &run_ctx.result_warnings, &goal).await;
        });
    }
}

/// Report each terminal step failure once (section 9, L5 decision 3): a goal
/// that delivers by message and still has live steps gets one message.
fn start_step_failure_reports(ctx: &Arc<RunContext>, runs: &mut RunSet) {
    let steps = match store::unreported_step_failures(&ctx.config) {
        Ok(steps) => steps,
        Err(e) => {
            tracing::warn!(target: "xin", "unreported step failures query failed: {e}");
            return;
        }
    };
    for step in steps {
        let key = format!("step-failure:{}", step.id);
        if runs.contains(&key) {
            continue;
        }
        let Some(scope) = runs.reserve() else {
            return;
        };
        let run_ctx = Arc::clone(ctx);
        runs.spawn(scope, key, async move {
            goal_result::report_step_failure(&run_ctx.config, &run_ctx.result_warnings, &step).await;
        });
    }
}

fn step_key(step_id: &str) -> String {
    format!("step:{step_id}")
}

pub(super) fn task_key(task_id: &str) -> String {
    format!("task:{task_id}")
}

fn goal_result_key(goal_id: &str) -> String {
    format!("goal-result:{goal_id}")
}
