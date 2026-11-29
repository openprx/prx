//! Renderings of Xin tasks, runs, events, goals and steps for the tool's output:
//! text lines for tasks and goal lists, JSON objects for goals and steps.

use crate::xin::store;
use crate::xin::types::{XinGoal, XinRun, XinStep, XinTask, XinTaskEvent};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(super) fn format_task_line(task: &XinTask) -> String {
    let enabled_marker = if task.enabled { "●" } else { "○" };
    format!(
        "{enabled_marker} {} | {} | {} | prio={} | mode={} | runs={} fails={}",
        task.id,
        task.name,
        task.status.as_str(),
        task.priority.as_i32(),
        task.execution_mode.as_str(),
        task.run_count,
        task.fail_count,
    )
}

pub(super) fn format_task_detail(task: &XinTask) -> String {
    let mut lines = Vec::new();
    lines.push(format!("ID:          {}", task.id));
    if let Some(owner_id) = &task.owner_id {
        lines.push(format!("Owner:       {owner_id}"));
    }
    if let Some(topic_id) = &task.topic_id {
        lines.push(format!("Topic:       {topic_id}"));
    }
    if let Some(parent_task_id) = &task.parent_task_id {
        lines.push(format!("Parent Task: {parent_task_id}"));
    }
    if let Some(source_event_id) = &task.source_message_event_id {
        lines.push(format!("Source Msg:  {source_event_id}"));
    }
    lines.push(format!("Name:        {}", task.name));
    if let Some(ref desc) = task.description {
        lines.push(format!("Description: {desc}"));
    }
    lines.push(format!("Kind:        {}", task.kind.as_str()));
    lines.push(format!("Status:      {}", task.status.as_str()));
    lines.push(format!("Priority:    {}", task.priority.as_i32()));
    lines.push(format!("Mode:        {}", task.execution_mode.as_str()));
    lines.push(format!("Payload:     {}", task.payload));
    lines.push(format!("Recurring:   {}", task.recurring));
    if task.recurring {
        lines.push(format!("Interval:    {}s", task.interval_secs));
    }
    lines.push(format!("Context:     {}", task.context.as_str()));
    lines.push(format!("Deliver:     {}", task.deliver.as_str()));
    lines.push(format!("Enabled:     {}", task.enabled));
    lines.push(format!("Runs:        {}", task.run_count));
    lines.push(format!("Failures:    {}", task.fail_count));
    lines.push("Failure Cap: none".to_string());
    lines.push(format!("Next Run:    {}", task.next_run_at.to_rfc3339()));
    if let Some(last) = &task.last_run_at {
        lines.push(format!("Last Run:    {}", last.to_rfc3339()));
    }
    if let Some(status) = &task.last_status {
        lines.push(format!("Last Status: {status}"));
    }
    if let Some(output) = &task.last_output {
        let truncated = if output.len() > 500 {
            // Find a valid UTF-8 char boundary at or before 500 bytes
            let mut cutoff = 500;
            while cutoff > 0 && !output.is_char_boundary(cutoff) {
                cutoff -= 1;
            }
            format!("{}...", output.get(..cutoff).unwrap_or_default())
        } else {
            output.clone()
        };
        lines.push(format!("Last Output: {truncated}"));
    }
    lines.join("\n")
}

pub(super) fn format_task_event(event: &XinTaskEvent) -> String {
    let mut parts = vec![
        event.created_at.to_rfc3339(),
        event.event_type.clone(),
        format!("status={}", event.status.as_deref().unwrap_or("-")),
    ];
    if let Some(owner_id) = &event.owner_id {
        parts.push(format!("owner={owner_id}"));
    }
    if let Some(topic_id) = &event.topic_id {
        parts.push(format!("topic={topic_id}"));
    }
    if let Some(parent_task_id) = &event.parent_task_id {
        parts.push(format!("parent={parent_task_id}"));
    }
    parts.join(" | ")
}

pub(super) fn format_run(run: &XinRun) -> String {
    let output = run.output.as_deref().unwrap_or("-");
    let output = if output.chars().count() > 500 {
        format!("{}...", output.chars().take(500).collect::<String>())
    } else {
        output.to_string()
    };
    format!(
        "{} | {} | {}ms | {}",
        run.started_at.to_rfc3339(),
        run.status,
        run.duration_ms,
        output
    )
}

pub(super) fn format_goal(goal: &XinGoal) -> String {
    format!(
        "{} | {} | {} | steps={}/{} | enabled={}",
        goal.id,
        goal.name,
        goal.status.as_str(),
        goal.steps_completed,
        goal.steps_total,
        goal.enabled
    )
}

/// The goal object of the tool's JSON results.
pub(super) fn goal_view(goal: &XinGoal) -> Value {
    json!({
        "id": goal.id,
        "name": goal.name,
        "status": goal.status,
        "enabled": goal.enabled,
        "priority": goal.priority,
        "deliver": goal.deliver.as_str(),
        "steps_total": goal.steps_total,
        "steps_completed": goal.steps_completed,
        "steps_failed": goal.steps_failed,
        "default_provider": goal.default_provider,
        "default_model": goal.default_model,
        "origin_session_key": goal.origin_session_key,
        "origin_run_id": goal.origin_run_id,
        "created_at": goal.created_at,
        "completed_at": goal.completed_at,
        "final_output": goal.final_output,
    })
}

/// Step objects for every step of one goal, in position order: dependencies
/// by key and `blocked` (waiting on a terminally failed step) derived from
/// the whole goal.
pub(super) fn step_views(steps: &[XinStep]) -> Vec<Value> {
    let keys: HashMap<&str, &str> = steps.iter().map(|step| (step.id.as_str(), step.key.as_str())).collect();
    let blocked = store::blocked_step_ids(steps);
    steps.iter().map(|step| step_view(step, &keys, &blocked)).collect()
}

/// The object of one step, read against its goal's other steps.
pub(super) fn single_step_view(steps: &[XinStep], step: &XinStep) -> Value {
    let keys: HashMap<&str, &str> = steps
        .iter()
        .map(|other| (other.id.as_str(), other.key.as_str()))
        .collect();
    let mut view = step_view(step, &keys, &store::blocked_step_ids(steps));
    if let Some(object) = view.as_object_mut() {
        object.insert("goal_id".to_string(), json!(step.goal_id));
        object.insert("description".to_string(), json!(step.description));
        object.insert("execution_mode".to_string(), json!(step.execution_mode));
        object.insert("payload".to_string(), json!(step.payload));
        object.insert("retry_backoff_secs".to_string(), json!(step.retry_backoff_secs));
        object.insert("started_at".to_string(), json!(step.started_at));
        object.insert("completed_at".to_string(), json!(step.completed_at));
        object.insert("last_output".to_string(), json!(step.last_output));
    }
    view
}

fn step_view(step: &XinStep, keys: &HashMap<&str, &str>, blocked: &HashSet<String>) -> Value {
    let depends_on: Vec<&str> = step
        .depends_on
        .iter()
        .map(|id| keys.get(id.as_str()).copied().unwrap_or(id.as_str()))
        .collect();
    json!({
        "id": step.id,
        "key": step.key,
        "position": step.position,
        "name": step.name,
        "status": step.status,
        "blocked": blocked.contains(&step.id),
        "depends_on": depends_on,
        "attempts": step.attempts,
        "max_attempts": step.max_attempts,
        "not_before": step.not_before,
        "provider": step.provider,
        "model": step.model,
    })
}
