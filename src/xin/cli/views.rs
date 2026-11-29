//! Renderings of goals, steps and step runs for `prx xin`: the JSON objects
//! mirror the `xin` tool's results, and the human output is a compact table.

use crate::config::Config;
use crate::xin::store;
use crate::xin::types::{XinGoal, XinStep, XinStepRun};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(super) fn print_json(value: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// Left-aligned columns separated by two spaces; no trailing padding.
fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(column, header)| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(|cell| cell.chars().count())
                .chain(std::iter::once(header.chars().count()))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let render = |cells: Vec<&str>| {
        let line = cells
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join("  ");
        line.trim_end().to_string()
    };
    let mut lines = vec![render(headers.to_vec())];
    lines.extend(rows.iter().map(|row| render(row.iter().map(String::as_str).collect())));
    lines.join("\n")
}

/// One line of text for an optional output, cut at 80 characters.
fn one_line(text: Option<&str>) -> String {
    let text = text.unwrap_or("-").replace(['\n', '\r'], " ");
    if text.chars().count() > 80 {
        format!("{}...", text.chars().take(80).collect::<String>())
    } else {
        text
    }
}

pub(super) fn goals_table(goals: &[XinGoal]) -> String {
    let rows: Vec<Vec<String>> = goals
        .iter()
        .map(|goal| {
            vec![
                goal.id.clone(),
                goal.name.clone(),
                goal.status.as_str().to_string(),
                format!("{}/{}", goal.steps_completed, goal.steps_total),
                goal.enabled.to_string(),
            ]
        })
        .collect();
    table(&["ID", "NAME", "STATUS", "STEPS", "ENABLED"], &rows)
}

pub(super) fn goal_header(goal: &XinGoal) -> String {
    format!(
        "Goal {} ({})\n  status={} enabled={} priority={} deliver={} steps={}/{} failed={}",
        goal.id,
        goal.name,
        goal.status.as_str(),
        goal.enabled,
        goal.priority.as_i32(),
        goal.deliver.as_str(),
        goal.steps_completed,
        goal.steps_total,
        goal.steps_failed,
    )
}

/// Steps in position order: key, status (`blocked` marks a step waiting on a
/// terminally failed step), dependency keys, attempts and the retry wait.
pub(super) fn steps_table(steps: &[XinStep]) -> String {
    if steps.is_empty() {
        return "No steps.".to_string();
    }
    let keys = key_by_id(steps);
    let blocked = store::blocked_step_ids(steps);
    let rows: Vec<Vec<String>> = steps
        .iter()
        .map(|step| {
            let status = if blocked.contains(&step.id) {
                format!("{} (blocked)", step.status.as_str())
            } else {
                step.status.as_str().to_string()
            };
            let depends = step
                .depends_on
                .iter()
                .map(|id| keys.get(id.as_str()).copied().unwrap_or(id.as_str()))
                .collect::<Vec<_>>()
                .join(",");
            vec![
                step.position.to_string(),
                step.key.clone(),
                status,
                if depends.is_empty() { "-".to_string() } else { depends },
                match step.max_attempts {
                    Some(max) => format!("{}/{max}", step.attempts),
                    None => step.attempts.to_string(),
                },
                step.not_before.map_or_else(|| "-".to_string(), |at| at.to_rfc3339()),
                step.id.clone(),
                step.name.clone(),
            ]
        })
        .collect();
    table(
        &[
            "POS",
            "KEY",
            "STATUS",
            "DEPENDS",
            "ATTEMPTS",
            "NOT_BEFORE",
            "ID",
            "NAME",
        ],
        &rows,
    )
}

pub(super) fn runs_table(runs: &[XinStepRun]) -> String {
    if runs.is_empty() {
        return "No step runs.".to_string();
    }
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|run| {
            vec![
                run.id.to_string(),
                run.step_id.clone(),
                run.lease_epoch.to_string(),
                run.started_at.to_rfc3339(),
                run.status.clone(),
                run.duration_ms.map_or_else(|| "-".to_string(), |ms| format!("{ms}ms")),
                one_line(run.output_excerpt.as_deref()),
            ]
        })
        .collect();
    table(
        &["RUN", "STEP", "EPOCH", "STARTED", "STATUS", "DURATION", "OUTPUT"],
        &rows,
    )
}

fn key_by_id(steps: &[XinStep]) -> HashMap<&str, &str> {
    steps.iter().map(|step| (step.id.as_str(), step.key.as_str())).collect()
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

/// Step objects for every step of one goal, in position order.
pub(super) fn step_views(steps: &[XinStep]) -> Vec<Value> {
    let keys = key_by_id(steps);
    let blocked = store::blocked_step_ids(steps);
    steps.iter().map(|step| step_view(step, &keys, &blocked)).collect()
}

/// `{"goal": ..., "steps": [...]}` for one goal.
pub(super) fn goal_with_steps(config: &Config, goal: &XinGoal) -> Result<Value> {
    let steps = store::list_steps(config, &goal.id)?;
    Ok(json!({ "goal": goal_view(goal), "steps": step_views(&steps) }))
}

/// One step's object, read against the other steps of its goal.
pub(super) fn step_in_goal(config: &Config, step: &XinStep) -> Result<Value> {
    let steps = store::list_steps(config, &step.goal_id)?;
    let keys = key_by_id(&steps);
    let mut view = step_view(step, &keys, &store::blocked_step_ids(&steps));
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
    Ok(view)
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
