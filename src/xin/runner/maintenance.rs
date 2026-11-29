//! Periodic Xin maintenance: HEARTBEAT.md reconcile, cleanup of finished
//! one-shot tasks and the goal progress log. None of it starts work; work is
//! started only by the dispatch pass.
use crate::config::Config;
use crate::heartbeat::engine::HeartbeatEngine;
use crate::xin::store;
use crate::xin::types::{GoalStatus, StepStatus, XinTask};
use anyhow::Result;

/// Register (or update) the built-in system tasks.
pub(super) fn register_builtin_tasks(config: &Config) {
    let definitions = crate::xin::builtin::builtin_task_definitions();
    for def in &definitions {
        if let Err(e) = store::ensure_system_task(config, def) {
            tracing::warn!(target: "xin", name = %def.name, "failed to register builtin task: {e}");
        }
    }
    tracing::info!(
        target: "xin",
        count = definitions.len(),
        "registered built-in system tasks"
    );
}

/// Materialize HEARTBEAT.md items into system tasks.
pub(super) async fn reconcile_heartbeat_tasks(config: &Config, engine: &HeartbeatEngine) -> Result<usize> {
    let materialized = engine.materialize_xin_tasks(config).await?;
    crate::health::mark_component_ok("heartbeat");
    Ok(materialized.len())
}

/// Whether a due task may start at `local_hour`: a HEARTBEAT.md item only
/// inside a configured active window (an empty window is always active), every
/// other task always.
pub(super) fn task_enabled_for_runtime(config: &Config, task: &XinTask, local_hour: u8) -> bool {
    if HeartbeatEngine::is_materialized_task(task) {
        HeartbeatEngine::is_within_active_hours(&config.heartbeat, local_hour)
    } else {
        true
    }
}

/// One maintenance round.
pub(super) async fn run(config: &Config, engine: &HeartbeatEngine) {
    if let Err(e) = reconcile_heartbeat_tasks(config, engine).await {
        crate::health::mark_component_error("heartbeat", format!("{e:#}"));
        tracing::warn!(target: "xin", "HEARTBEAT.md materialization failed: {e}");
    }
    match store::remove_completed(config) {
        Ok(removed) if removed > 0 => {
            tracing::info!(target: "xin", removed, "removed completed one-shot tasks");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(target: "xin", "failed to clean completed tasks: {e}"),
    }
    if let Err(e) = report_goal_progress(config) {
        tracing::warn!(target: "xin", "goal progress report failed: {e}");
    }
}

/// Log a compact progress snapshot for every active goal.
fn report_goal_progress(config: &Config) -> Result<()> {
    for goal in store::list_goals(config)? {
        if !matches!(goal.status, GoalStatus::Pending | GoalStatus::Running) {
            continue;
        }
        let running = store::list_steps(config, &goal.id)?
            .iter()
            .filter(|step| matches!(step.status, StepStatus::Claimed | StepStatus::Running))
            .count();
        tracing::info!(
            target: "xin",
            goal_id = %goal.id,
            status = goal.status.as_str(),
            completed = goal.steps_completed,
            failed = goal.steps_failed,
            total = goal.steps_total,
            running,
            "goal progress"
        );
    }
    Ok(())
}
