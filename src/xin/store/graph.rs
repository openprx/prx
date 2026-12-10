//! The dependency graph of a goal's steps: key and edge validation with the
//! cycle check, readiness, retry backoff, the goal roll-up and its final
//! output.

use super::goals::emit_goal_event_with_payload;
use super::rows::stored_task_output;
use crate::config::Config;
use crate::xin::types::{GoalStatus, NewXinStep, StepStatus, XinStep};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet, VecDeque};
use uuid::Uuid;

/// The longest step key (`^[a-z0-9][a-z0-9_-]{0,63}$`).
const MAX_KEY_LEN: usize = 64;

/// SQL predicate, over the outer `xin_steps` row, that the step's goal accepts
/// claims (enabled, pending or running) and every dependency is satisfied
/// (`completed` or `skipped`). The listing of ready steps and the claim CAS
/// share it, so a retry or a pause racing a claim makes the claim fail.
pub(super) const GOAL_OPEN_AND_DEPENDENCIES_SATISFIED: &str = "EXISTS (SELECT 1 FROM xin_goals AS g
              WHERE g.id = xin_steps.goal_id AND g.enabled = 1 AND g.status IN ('pending', 'running'))
       AND NOT EXISTS (SELECT 1 FROM xin_step_deps AS d JOIN xin_steps AS p ON p.id = d.depends_on
              WHERE d.step_id = xin_steps.id AND p.status NOT IN ('completed', 'skipped'))";

/// A rejected step graph. The message starts with the stable error code.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum StepGraphError {
    #[error("xin_step_dependency_unknown: {0}")]
    DependencyUnknown(String),
    #[error("xin_step_dependency_self: {0}")]
    DependencySelf(String),
    #[error("xin_step_dependency_cycle: {0}")]
    DependencyCycle(String),
    #[error("xin_step_key_duplicate: {0}")]
    KeyDuplicate(String),
    #[error("xin_step_key_invalid: {0}")]
    KeyInvalid(String),
}

/// One stored step as the graph sees it.
#[derive(Debug, Clone)]
pub(super) struct GraphNode {
    pub(super) id: String,
    pub(super) key: String,
    pub(super) position: u32,
    pub(super) status: StepStatus,
    pub(super) last_output: Option<String>,
}

/// A new step with its store-assigned id, key, position and dependency ids.
#[derive(Debug, Clone)]
pub(super) struct PlannedStep {
    pub(super) id: String,
    pub(super) key: String,
    pub(super) position: u32,
    pub(super) depends_on: Vec<String>,
    pub(super) depends_on_keys: Vec<String>,
}

fn validate_key(key: &str) -> Result<(), StepGraphError> {
    let mut chars = key.chars();
    let valid_first = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let valid_rest = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if valid_first && valid_rest && key.len() <= MAX_KEY_LEN {
        Ok(())
    } else {
        Err(StepGraphError::KeyInvalid(key.to_owned()))
    }
}

/// Assign ids, keys and positions to `new` steps of a goal that already holds
/// `existing` steps and `existing_edges` (`(step_id, depends_on_id)`), resolve
/// their dependencies and reject the whole set when it is invalid.
///
/// A step without a key gets `s{position}`. A step without `depends_on`
/// depends on the step created just before it (the previous element, or for
/// the first new step the goal's highest position); `depends_on: []` means
/// none. A key repeated in one `depends_on` counts once.
pub(super) fn plan_steps(
    existing: &[GraphNode],
    existing_edges: &[(String, String)],
    new: &[NewXinStep],
) -> Result<Vec<PlannedStep>, StepGraphError> {
    let mut key_to_id: HashMap<String, String> = existing
        .iter()
        .map(|node| (node.key.clone(), node.id.clone()))
        .collect();
    let last_existing = existing.iter().max_by_key(|node| node.position);
    let mut position = last_existing.map_or(0, |node| node.position);

    let mut planned: Vec<PlannedStep> = Vec::with_capacity(new.len());
    for step in new {
        position = position.saturating_add(1);
        let key = match step.key.as_deref() {
            Some(key) => {
                validate_key(key)?;
                key.to_owned()
            }
            None => format!("s{position}"),
        };
        if key_to_id.contains_key(&key) {
            return Err(StepGraphError::KeyDuplicate(key));
        }
        let id = Uuid::new_v4().to_string();
        key_to_id.insert(key.clone(), id.clone());
        planned.push(PlannedStep {
            id,
            key,
            position,
            depends_on: Vec::new(),
            depends_on_keys: Vec::new(),
        });
    }

    let mut previous_key = last_existing.map(|node| node.key.clone());
    for (step, plan) in new.iter().zip(planned.iter_mut()) {
        let keys: Vec<String> = match step.depends_on.as_deref() {
            None => previous_key.iter().cloned().collect(),
            Some(list) => {
                let mut seen = HashSet::new();
                let mut keys = Vec::new();
                for key in list {
                    if *key == plan.key {
                        return Err(StepGraphError::DependencySelf(key.clone()));
                    }
                    if !key_to_id.contains_key(key) {
                        return Err(StepGraphError::DependencyUnknown(key.clone()));
                    }
                    if seen.insert(key.as_str()) {
                        keys.push(key.clone());
                    }
                }
                keys
            }
        };
        plan.depends_on = keys.iter().filter_map(|key| key_to_id.get(key).cloned()).collect();
        plan.depends_on_keys = keys;
        previous_key = Some(plan.key.clone());
    }

    let mut order: Vec<(String, String)> = existing
        .iter()
        .map(|node| (node.id.clone(), node.key.clone()))
        .collect();
    order.extend(planned.iter().map(|plan| (plan.id.clone(), plan.key.clone())));
    let mut edges = existing_edges.to_vec();
    for plan in &planned {
        edges.extend(plan.depends_on.iter().map(|dep| (plan.id.clone(), dep.clone())));
    }
    if let Some(cycle) = find_cycle(&order, &edges) {
        return Err(StepGraphError::DependencyCycle(cycle.join(" -> ")));
    }
    Ok(planned)
}

/// Kahn's algorithm over `nodes` (`(id, key)` in position order) and `edges`
/// (`(step_id, depends_on_id)`). Returns one cycle as keys in run order
/// (each key runs after the one before it), closed by repeating the first.
fn find_cycle(nodes: &[(String, String)], edges: &[(String, String)]) -> Option<Vec<String>> {
    let mut deps: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for (step, dep) in edges {
        deps.entry(step.as_str()).or_default().push(dep.as_str());
        dependents.entry(dep.as_str()).or_default().push(step.as_str());
    }
    let mut open: HashMap<&str, usize> = nodes
        .iter()
        .map(|(id, _)| (id.as_str(), deps.get(id.as_str()).map_or(0, Vec::len)))
        .collect();
    let mut queue: VecDeque<&str> = open
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(id, _)| *id)
        .collect();
    while let Some(done) = queue.pop_front() {
        for dependent in dependents.get(done).into_iter().flatten() {
            if let Some(count) = open.get_mut(dependent) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    queue.push_back(dependent);
                }
            }
        }
    }
    let remains = |id: &str| open.get(id).is_some_and(|count| *count > 0);
    let order: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(index, (id, _))| (id.as_str(), index))
        .collect();
    let start = nodes.iter().map(|(id, _)| id.as_str()).find(|id| remains(id))?;

    // Every remaining node still waits on a remaining dependency, so walking
    // dependencies from one of them must come back to a node already seen.
    let mut path: Vec<&str> = Vec::new();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut current = start;
    let mut cycle: Vec<&str> = loop {
        if let Some(index) = seen.get(current) {
            break path.get(*index..).map(<[&str]>::to_vec).unwrap_or_default();
        }
        seen.insert(current, path.len());
        path.push(current);
        current = deps.get(current)?.iter().copied().find(|dep| remains(dep))?;
    };
    cycle.reverse();
    let first = cycle
        .iter()
        .enumerate()
        .min_by_key(|(_, id)| order.get(**id).copied().unwrap_or(usize::MAX))
        .map_or(0, |(index, _)| index);
    cycle.rotate_left(first);
    let keys: HashMap<&str, &str> = nodes.iter().map(|(id, key)| (id.as_str(), key.as_str())).collect();
    let mut named: Vec<String> = cycle
        .iter()
        .map(|id| keys.get(id).copied().unwrap_or(*id).to_owned())
        .collect();
    if let Some(head) = named.first().cloned() {
        named.push(head);
    }
    Some(named)
}

/// Steps with a terminally `failed` step among their transitive dependencies.
fn downstream_of_failed<'a>(
    failed: impl Iterator<Item = &'a str>,
    edges: impl Iterator<Item = (&'a str, &'a str)>,
) -> HashSet<&'a str> {
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for (step, dep) in edges {
        dependents.entry(dep).or_default().push(step);
    }
    let mut reached = HashSet::new();
    let mut queue: VecDeque<&str> = failed.collect();
    while let Some(id) = queue.pop_front() {
        for dependent in dependents.get(id).into_iter().flatten() {
            if reached.insert(*dependent) {
                queue.push_back(dependent);
            }
        }
    }
    reached
}

const fn is_satisfied(status: &StepStatus) -> bool {
    matches!(status, StepStatus::Completed | StepStatus::Skipped)
}

/// Ids of the `pending`/`stale` steps that wait on a terminally failed step.
/// `blocked` is derived for views and never stored.
pub(crate) fn blocked_step_ids(steps: &[XinStep]) -> HashSet<String> {
    let failed = steps
        .iter()
        .filter(|step| step.status == StepStatus::Failed)
        .map(|step| step.id.as_str());
    let edges = steps
        .iter()
        .flat_map(|step| step.depends_on.iter().map(move |dep| (step.id.as_str(), dep.as_str())));
    let downstream = downstream_of_failed(failed, edges);
    steps
        .iter()
        .filter(|step| matches!(step.status, StepStatus::Pending | StepStatus::Stale))
        .filter(|step| downstream.contains(step.id.as_str()))
        .map(|step| step.id.clone())
        .collect()
}

/// Wait before the next attempt after `attempt` failed attempts:
/// `min(base * 2^(attempt-1), max)`, and 0 when `base` is 0.
pub(super) fn retry_backoff_secs(base: u64, max: u64, attempt: u32) -> u64 {
    if base == 0 {
        return 0;
    }
    let factor = 1u64.checked_shl(attempt.saturating_sub(1)).unwrap_or(u64::MAX);
    base.saturating_mul(factor).min(max)
}

/// Load a goal's steps (position order) and dependency edges.
pub(super) fn load_graph(conn: &Connection, goal_id: &str) -> Result<(Vec<GraphNode>, Vec<(String, String)>)> {
    let mut stmt = conn.prepare(
        "SELECT id, key, position, status, last_output FROM xin_steps WHERE goal_id = ?1 ORDER BY position ASC",
    )?;
    let nodes = stmt
        .query_map(params![goal_id], |row| {
            Ok(GraphNode {
                id: row.get(0)?,
                key: row.get(1)?,
                position: u32::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                status: StepStatus::from_str_lossy(&row.get::<_, String>(3)?),
                last_output: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    let mut stmt = conn.prepare("SELECT step_id, depends_on FROM xin_step_deps WHERE goal_id = ?1")?;
    let edges = stmt
        .query_map(params![goal_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((nodes, edges))
}

/// Output of a finished goal: the sink steps (no step depends on them) of a
/// completed goal, or the failed steps of a failed goal, in position order.
/// One step gives its output; several give `## {key}` sections.
fn final_output(nodes: &[GraphNode], edges: &[(String, String)], failed: bool) -> String {
    let depended: HashSet<&str> = edges.iter().map(|(_, dep)| dep.as_str()).collect();
    let picked: Vec<&GraphNode> = nodes
        .iter()
        .filter(|node| {
            if failed {
                node.status == StepStatus::Failed
            } else {
                !depended.contains(node.id.as_str())
            }
        })
        .collect();
    let text = match picked.as_slice() {
        [only] => only.last_output.clone().unwrap_or_default(),
        many => many.iter().fold(String::new(), |mut out, node| {
            out.push_str("## ");
            out.push_str(&node.key);
            out.push('\n');
            out.push_str(node.last_output.as_deref().unwrap_or_default());
            out.push_str("\n\n");
            out
        }),
    };
    stored_task_output(&text)
}

/// Recompute a goal's counters and status from its steps and edges, inside
/// the caller's transaction (section 2.6 of the workflow design).
///
/// `reason` names the mutation (`retry`, `skip`, `remove`, `add`) for the
/// `xin.goal.reopened` event when a finished goal has live work again.
pub(super) fn roll_up_goal(
    conn: &Connection,
    config: &Config,
    goal_id: &str,
    now: DateTime<Utc>,
    reason: &str,
) -> Result<()> {
    let Some(current) = conn
        .query_row("SELECT status FROM xin_goals WHERE id = ?1", params![goal_id], |row| {
            row.get::<_, String>(0)
        })
        .optional()?
        .map(|raw| GoalStatus::from_str_lossy(&raw))
    else {
        return Ok(());
    };
    let (nodes, edges) = load_graph(conn, goal_id)?;
    let total = nodes.len();
    let satisfied = nodes.iter().filter(|node| is_satisfied(&node.status)).count();
    let failed_ids: Vec<&str> = nodes
        .iter()
        .filter(|node| node.status == StepStatus::Failed)
        .map(|node| node.id.as_str())
        .collect();
    let downstream = downstream_of_failed(
        failed_ids.iter().copied(),
        edges.iter().map(|(step, dep)| (step.as_str(), dep.as_str())),
    );
    let live = nodes.iter().any(|node| match node.status {
        StepStatus::Claimed | StepStatus::Running => true,
        StepStatus::Pending | StepStatus::Stale => !downstream.contains(node.id.as_str()),
        StepStatus::Completed | StepStatus::Failed | StepStatus::Skipped => false,
    });

    let next = if current == GoalStatus::Cancelled {
        GoalStatus::Cancelled
    } else if total == 0 {
        GoalStatus::Pending
    } else if satisfied == total {
        GoalStatus::Completed
    } else if live {
        match current {
            GoalStatus::Pending | GoalStatus::Running => current.clone(),
            GoalStatus::Completed | GoalStatus::Failed | GoalStatus::Cancelled => {
                let ever_started: bool = conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM xin_step_runs WHERE goal_id = ?1)",
                    params![goal_id],
                    |row| row.get(0),
                )?;
                if ever_started {
                    GoalStatus::Running
                } else {
                    GoalStatus::Pending
                }
            }
        }
    } else if failed_ids.is_empty() {
        current.clone()
    } else {
        GoalStatus::Failed
    };

    let counters = (
        i64::try_from(satisfied).unwrap_or(i64::MAX),
        i64::try_from(failed_ids.len()).unwrap_or(i64::MAX),
        i64::try_from(total).unwrap_or(i64::MAX),
    );
    conn.execute(
        "UPDATE xin_goals SET steps_completed = ?1, steps_failed = ?2, steps_total = ?3, updated_at = ?4
         WHERE id = ?5",
        params![counters.0, counters.1, counters.2, now.to_rfc3339(), goal_id],
    )
    .context("Failed to update xin goal counters")?;
    if next == current {
        return Ok(());
    }

    match next {
        GoalStatus::Completed | GoalStatus::Failed => {
            let failed = next == GoalStatus::Failed;
            conn.execute(
                "UPDATE xin_goals SET status = ?1, completed_at = ?2, final_output = ?3, result_recorded_at = NULL
                 WHERE id = ?4",
                params![
                    next.as_str(),
                    now.to_rfc3339(),
                    final_output(&nodes, &edges, failed),
                    goal_id
                ],
            )
            .context("Failed to finish xin goal")?;
            let (event_type, payload) = if failed {
                (
                    "xin.goal.failed",
                    serde_json::json!({
                        "steps_completed": counters.0,
                        "steps_failed": counters.1,
                        "steps_total": counters.2,
                        "failed_step_ids": failed_ids,
                    }),
                )
            } else {
                (
                    "xin.goal.completed",
                    serde_json::json!({
                        "steps_completed": counters.0,
                        "steps_failed": counters.1,
                        "steps_total": counters.2,
                    }),
                )
            };
            emit_goal_event_with_payload(conn, config, goal_id, event_type, Some(next.as_str()), Some(&payload))?;
        }
        GoalStatus::Pending | GoalStatus::Running | GoalStatus::Cancelled => {
            conn.execute(
                "UPDATE xin_goals SET status = ?1, completed_at = NULL, final_output = NULL, result_recorded_at = NULL
                 WHERE id = ?2",
                params![next.as_str(), goal_id],
            )
            .context("Failed to reopen xin goal")?;
            if matches!(current, GoalStatus::Completed | GoalStatus::Failed) {
                emit_goal_event_with_payload(
                    conn,
                    config,
                    goal_id,
                    "xin.goal.reopened",
                    Some(next.as_str()),
                    Some(&serde_json::json!({ "reason": reason })),
                )?;
            }
        }
    }
    Ok(())
}
