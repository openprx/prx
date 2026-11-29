//! JSON views of Xin tasks, goals, steps, runs and events. Output text and
//! event payloads leave through the persisted-text redaction that delivery
//! uses; approval grants and payloads never leave.
use crate::{
    agent::terminal::{redact_persisted_json, redact_persisted_text},
    config::Config,
    cron::agent_jobs::{self, Kind},
    xin::{
        store,
        types::{XinGoal, XinRun, XinStep, XinStepRun, XinTask, XinTaskEvent},
    },
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Characters of a run's output shown in a run view.
const EXCERPT_CHARS: usize = 400;

fn timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn optional_timestamp(at: Option<DateTime<Utc>>) -> Option<String> {
    at.map(timestamp)
}

/// The redacted first [`EXCERPT_CHARS`] characters of `text`.
fn excerpt(text: Option<&str>) -> Option<String> {
    text.map(|text| {
        let redacted = redact_persisted_text(text);
        if redacted.chars().count() <= EXCERPT_CHARS {
            redacted
        } else {
            let mut cut: String = redacted.chars().take(EXCERPT_CHARS).collect();
            cut.push_str("...");
            cut
        }
    })
}

pub(super) fn task_view(config: &Config, task: &XinTask) -> anyhow::Result<Value> {
    let (creator, version) = agent_jobs::metadata(config, &task.id, Kind::XinTask)?;
    Ok(json!({
        "id": task.id,
        "kind": "xin_task",
        "creator_agent": agent_jobs::creator_name(&creator),
        "schedule": if task.recurring { Some(format!("every {}s", task.interval_secs)) } else { None },
        "next_run_at": timestamp(task.next_run_at),
        "enabled": task.enabled,
        "version": version,
        "context": task.context.as_str(),
        "deliver": task.deliver.as_str(),
        "name": task.name,
        "status": task.status.as_str(),
        "execution_mode": task.execution_mode.as_str(),
        "priority": task.priority,
        "origin_session_key": task.origin_session_key,
        "origin_run_id": task.origin_run_id,
    }))
}

pub(super) fn goal_view(config: &Config, goal: &XinGoal) -> anyhow::Result<Value> {
    let (creator, version) = agent_jobs::metadata(config, &goal.id, Kind::XinGoal)?;
    Ok(json!({
        "id": goal.id,
        "kind": "xin_goal",
        "creator_agent": agent_jobs::creator_name(&creator),
        "schedule": null,
        "next_run_at": null,
        "enabled": goal.enabled,
        "version": version,
        "name": goal.name,
        "status": goal.status.as_str(),
        "priority": goal.priority,
        "deliver": goal.deliver.as_str(),
        "steps_total": goal.steps_total,
        "steps_completed": goal.steps_completed,
        "steps_failed": goal.steps_failed,
        "origin_session_key": goal.origin_session_key,
        "origin_run_id": goal.origin_run_id,
        "created_at": timestamp(goal.created_at),
        "completed_at": optional_timestamp(goal.completed_at),
    }))
}

/// The views of all steps of one goal, in position order: `depends_on` as
/// keys, `blocked` derived from the goal's terminally failed steps.
pub(super) fn step_views(steps: &[XinStep]) -> Vec<Value> {
    let keys: HashMap<&str, &str> = steps.iter().map(|step| (step.id.as_str(), step.key.as_str())).collect();
    let blocked = store::blocked_step_ids(steps);
    steps.iter().map(|step| step_view(step, &keys, &blocked)).collect()
}

fn step_view(step: &XinStep, keys: &HashMap<&str, &str>, blocked: &HashSet<String>) -> Value {
    let depends_on: Vec<&str> = step
        .depends_on
        .iter()
        .filter_map(|id| keys.get(id.as_str()).copied())
        .collect();
    json!({
        "id": step.id,
        "goal_id": step.goal_id,
        "key": step.key,
        "position": step.position,
        "name": step.name,
        "status": step.status.as_str(),
        "blocked": blocked.contains(&step.id),
        "depends_on": depends_on,
        "execution_mode": step.execution_mode.as_str(),
        "attempts": step.attempts,
        "max_attempts": step.max_attempts,
        "retry_backoff_secs": step.retry_backoff_secs,
        "not_before": optional_timestamp(step.not_before),
        "provider": step.provider,
        "model": step.model,
        "started_at": optional_timestamp(step.started_at),
        "completed_at": optional_timestamp(step.completed_at),
        "last_output": excerpt(step.last_output.as_deref()),
    })
}

/// The view of one step, read beside its goal's other steps.
pub(super) fn step_in_goal(config: &Config, step_id: &str, goal_id: &str) -> anyhow::Result<Value> {
    let steps = store::list_steps(config, goal_id)?;
    step_views(&steps)
        .into_iter()
        .find(|view| view.get("id").and_then(Value::as_str) == Some(step_id))
        .ok_or_else(|| store::JobLookupError::Step(step_id.to_owned()).into())
}

/// A goal with all its steps.
pub(super) fn goal_object(config: &Config, goal: &XinGoal) -> anyhow::Result<Value> {
    let steps = store::list_steps(config, &goal.id)?;
    Ok(json!({ "goal": goal_view(config, goal)?, "steps": step_views(&steps) }))
}

pub(super) fn task_run_view(run: &XinRun) -> Value {
    json!({
        "id": run.id,
        "started_at": timestamp(run.started_at),
        "finished_at": timestamp(run.finished_at),
        "status": run.status,
        "duration_ms": run.duration_ms,
        "output_excerpt": excerpt(run.output.as_deref()),
    })
}

pub(super) fn step_run_view(run: &XinStepRun) -> Value {
    json!({
        "id": run.id,
        "step_id": run.step_id,
        "goal_id": run.goal_id,
        "lease_epoch": run.lease_epoch,
        "run_id": run.run_id,
        "session_key": run.session_key,
        "provider": run.provider,
        "model": run.model,
        "started_at": timestamp(run.started_at),
        "finished_at": optional_timestamp(run.finished_at),
        "status": run.status,
        "duration_ms": run.duration_ms,
        "output_excerpt": excerpt(run.output_excerpt.as_deref()),
    })
}

pub(super) fn event_view(event: &XinTaskEvent) -> Value {
    let payload = event
        .payload_json
        .as_deref()
        .map(|raw| match serde_json::from_str::<Value>(raw) {
            Ok(value) => redact_persisted_json(value),
            Err(_) => Value::String(redact_persisted_text(raw)),
        });
    json!({
        "id": event.id,
        "event_type": event.event_type,
        "status": event.status,
        "payload": payload,
        "created_at": timestamp(event.created_at),
    })
}
