//! Persistent project task dependency DAG and crash-recovery reconciliation (`AUTO-01`).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::super::connection::{authoritative_now, with_immediate_connection};
use super::{
    ProjectCoordTask, SELECT_COORD_COLS, base_xin_status_for_coord, load_coord_task, load_task_deps, map_coord_row,
    notices,
};
use crate::config::Config;

/// Approved ordinary task registration item (`AUTO-01`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterProjectTaskSpec {
    pub task_id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default)]
    pub assignee_session_key: Option<String>,
    #[serde(default)]
    pub owner_id: Option<String>,
    #[serde(default)]
    pub acceptance_criteria: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub resource_pool: Option<String>,
    #[serde(default)]
    pub qa_mode_required: Option<String>,
    #[serde(default = "default_true")]
    pub cancellable: bool,
    #[serde(default)]
    pub notify_session_key: Option<String>,
}

const fn default_priority() -> i32 {
    1
}

const fn default_true() -> bool {
    true
}

/// Summary returned by `register_project_tasks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterTasksReport {
    pub registered: Vec<ProjectCoordTask>,
    pub blocked_tasks: Vec<String>,
}

/// Summary returned by `reconcile_project_tasks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub project_id: String,
    pub total_tasks: usize,
    pub blocked_tasks: Vec<String>,
    pub pending_verification_tasks: Vec<String>,
    pub ready_tasks: Vec<String>,
    pub pending_notices: usize,
}

fn detect_cycle(adj: &BTreeMap<String, Vec<String>>) -> Option<String> {
    let mut state: BTreeMap<String, u8> = BTreeMap::new();
    for node in adj.keys() {
        if state.get(node.as_str()).copied().unwrap_or(0) == 0
            && let Some(cycle_node) = dfs_cycle(node, adj, &mut state)
        {
            return Some(cycle_node);
        }
    }
    None
}

fn dfs_cycle(node: &str, adj: &BTreeMap<String, Vec<String>>, state: &mut BTreeMap<String, u8>) -> Option<String> {
    state.insert(node.to_string(), 1);
    if let Some(neighbors) = adj.get(node) {
        for next in neighbors {
            match state.get(next.as_str()).copied().unwrap_or(0) {
                1 => return Some(format!("{node} -> {next}")),
                0 => {
                    if let Some(found) = dfs_cycle(next, adj, state) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
    }
    state.insert(node.to_string(), 2);
    None
}

/// Return unmet dependency IDs for `(project_id, task_id)` inside an active transaction.
///
/// Monotonic readiness rule (`AUTO-01` / `W2-D1`):
/// - A predecessor with an explicit `qa_mode_required` (`real_runtime` | `mock_allowed`) satisfies
///   downstream dependencies once accepted (`coord_status = 'completed'` or `lifecycle_stage = 'accepted'`).
/// - A predecessor without a mandatory `qa_mode_required` satisfies downstream dependencies monotonically
///   once it reaches `executed` (or `delivered` / `acknowledged` / `accepted`, including subsequent advisory
///   `pending_qa` / `qa_blocked` review states) and has not entered an execution `failed`, `cancelled`, or
///   `pending_verification` hold, so `task_deliver` or advisory QA never regresses an already-ready
///   downstream task back to `dependencies_unmet`.
pub(super) fn unmet_dependencies_in_tx(conn: &Connection, project_id: &str, task_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT d.depends_on
         FROM xin_coord_deps d
         LEFT JOIN xin_tasks t ON t.id = d.depends_on AND t.project_id = d.project_id
         WHERE d.project_id = ?1
           AND d.task_id = ?2
           AND (
               t.id IS NULL
               OR NOT (
                   COALESCE(t.coord_status, t.status) = 'completed'
                   OR COALESCE(t.lifecycle_stage, '') = 'accepted'
                   OR (
                       t.qa_mode_required IS NULL
                       AND COALESCE(t.lifecycle_stage, '') IN ('executed', 'delivered', 'acknowledged', 'accepted')
                       AND COALESCE(t.coord_status, t.status) IN ('completed', 'pending_qa', 'qa_blocked')
                   )
               )
           )
         ORDER BY d.depends_on ASC",
    )?;
    let rows = stmt.query_map(params![project_id, task_id], |row| row.get::<_, String>(0))?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}

pub(super) fn task_satisfies_dependents(task: &ProjectCoordTask) -> bool {
    task.status == "completed"
        || task.lifecycle_stage.as_deref() == Some("accepted")
        || (task.qa_mode_required.is_none()
            && matches!(
                task.lifecycle_stage.as_deref(),
                Some("executed" | "delivered" | "acknowledged" | "accepted")
            )
            && matches!(task.status.as_str(), "completed" | "pending_qa" | "qa_blocked"))
}

/// Register approved ordinary project tasks and their dependency edges (`AUTO-01`).
pub fn register_project_tasks(
    config: &Config,
    project_id: &str,
    specs: &[RegisterProjectTaskSpec],
) -> Result<RegisterTasksReport> {
    let clean_pid = project_id.trim();
    if clean_pid.is_empty() {
        anyhow::bail!("project_id must not be empty");
    }
    let mut seen_ids = BTreeSet::new();
    for spec in specs {
        let tid = spec.task_id.trim();
        if tid.is_empty() {
            anyhow::bail!("task_register: task_id must not be empty");
        }
        if !seen_ids.insert(tid.to_string()) {
            anyhow::bail!("task_register: duplicate task_id '{tid}' in batch");
        }
        for dep in &spec.depends_on {
            let dep_trimmed = dep.trim();
            if dep_trimmed.is_empty() {
                anyhow::bail!("task_register: empty dependency id on task '{tid}'");
            }
            if dep_trimmed == tid {
                anyhow::bail!("task_register: self-dependency rejected on task '{tid}'");
            }
        }
        if !(0..=3).contains(&spec.priority) {
            anyhow::bail!(
                "task_register: invalid priority {} on task '{tid}' (expected 0..=3)",
                spec.priority
            );
        }
        if let Some(ref qa_mode) = spec.qa_mode_required
            && !matches!(qa_mode.as_str(), "real_runtime" | "mock_allowed")
        {
            anyhow::bail!("task_register: unsupported qa_mode_required '{qa_mode}'");
        }
    }

    with_immediate_connection(config, |conn| {
        let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
        {
            let mut stmt = conn.prepare("SELECT task_id, depends_on FROM xin_coord_deps WHERE project_id = ?1")?;
            let existing_edges = stmt.query_map(params![clean_pid], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for edge in existing_edges {
                let (tid, dep) = edge?;
                adj.entry(tid).or_default().push(dep);
            }
        }
        for spec in specs {
            let tid = spec.task_id.trim().to_string();
            let clean_deps: Vec<String> = spec
                .depends_on
                .iter()
                .map(|d| d.trim().to_string())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            adj.insert(tid, clean_deps);
        }
        if let Some(cycle) = detect_cycle(&adj) {
            anyhow::bail!("task_register: dependency_cycle detected ({cycle})");
        }

        let now_str = authoritative_now(conn)?.to_rfc3339();
        let mut blocked_tasks = Vec::new();

        for spec in specs {
            let tid = spec.task_id.trim();
            let existing = load_coord_task(conn, tid)?;
            if let Some(ref ex) = existing
                && !ex.project_id.is_empty()
                && ex.project_id != clean_pid
            {
                anyhow::bail!(
                    "task_register: project_mismatch on task '{tid}' (belongs to '{}')",
                    ex.project_id
                );
            }
            let name = {
                let trimmed = spec.name.trim();
                if trimmed.is_empty() { tid } else { trimmed }
            };
            let priority = spec.priority.clamp(0, 3);
            let cancellable_flag = if spec.cancellable { 1_i64 } else { 0_i64 };
            let pool = spec.resource_pool.as_deref().map(str::trim).filter(|s| !s.is_empty());

            if let Some(ex) = existing {
                let state_conflict =
                    ex.status == "completed" && !spec.depends_on.is_empty() && ex.depends_on != spec.depends_on;
                let (next_coord_status, next_blocker) = if state_conflict {
                    blocked_tasks.push(tid.to_string());
                    ("blocked", Some("state_conflict"))
                } else {
                    (ex.status.as_str(), ex.blocker_class.as_deref())
                };
                let next_base = base_xin_status_for_coord(next_coord_status);
                conn.execute(
                    "UPDATE xin_tasks
                     SET version = version + 1,
                         project_id = ?1,
                         manual_claim = 1,
                         name = ?2,
                         description = COALESCE(?3, description),
                         priority = ?4,
                         assignee_session_key = COALESCE(?5, assignee_session_key),
                         acceptance_criteria = COALESCE(?6, acceptance_criteria),
                         resource_pool = COALESCE(?7, resource_pool),
                         qa_mode_required = COALESCE(?8, qa_mode_required),
                         cancellable = ?9,
                         notify_session_key = COALESCE(?10, notify_session_key),
                         status = ?11,
                         coord_status = ?12,
                         blocker_class = ?13,
                         updated_at = ?14
                     WHERE id = ?15",
                    params![
                        clean_pid,
                        name,
                        spec.description,
                        priority,
                        spec.assignee_session_key,
                        spec.acceptance_criteria,
                        pool,
                        spec.qa_mode_required,
                        cancellable_flag,
                        spec.notify_session_key,
                        next_base,
                        next_coord_status,
                        next_blocker,
                        now_str,
                        tid,
                    ],
                )?;
            } else {
                conn.execute(
                    "INSERT INTO xin_tasks (
                        id, owner_id, project_id, name, description, kind, status, coord_status, priority,
                        execution_mode, payload, recurring, interval_secs, created_at, updated_at,
                        next_run_at, enabled, manual_claim, assignee_session_key,
                        acceptance_criteria, resource_pool, qa_mode_required, cancellable,
                        notify_session_key, control_state, origin_session_key, context, deliver
                     ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, 'user', 'pending', 'pending', ?6,
                        'internal', '', 0, 0, ?7, ?7,
                        ?7, 1, 1, ?8,
                        ?9, ?10, ?11, ?12,
                        ?13, 'active', ?8, 'task', 'none'
                     )",
                    params![
                        tid,
                        spec.owner_id,
                        clean_pid,
                        name,
                        spec.description,
                        priority,
                        now_str,
                        spec.assignee_session_key,
                        spec.acceptance_criteria,
                        pool,
                        spec.qa_mode_required,
                        cancellable_flag,
                        spec.notify_session_key,
                    ],
                )
                .with_context(|| format!("Failed to register project task '{tid}'"))?;
            }

            conn.execute(
                "DELETE FROM xin_coord_deps WHERE project_id = ?1 AND task_id = ?2",
                params![clean_pid, tid],
            )?;
            let dedup_deps: BTreeSet<String> = spec.depends_on.iter().map(|d| d.trim().to_string()).collect();
            for dep in dedup_deps {
                conn.execute(
                    "INSERT INTO xin_coord_deps (project_id, task_id, depends_on, created_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![clean_pid, tid, dep, now_str],
                )?;
            }
        }

        for spec in specs {
            let tid = spec.task_id.trim();
            if blocked_tasks.iter().any(|b| b == tid) {
                continue;
            }
            let mut missing_dep: Option<String> = None;
            let mut conflict_dep: Option<String> = None;
            for dep in &spec.depends_on {
                let dep_id = dep.trim();
                let dep_status: Option<String> = conn
                    .query_row(
                        "SELECT COALESCE(coord_status, status) FROM xin_tasks WHERE id = ?1 AND project_id = ?2",
                        params![dep_id, clean_pid],
                        |row| row.get(0),
                    )
                    .optional()?;
                match dep_status.as_deref() {
                    None => {
                        missing_dep = Some(dep_id.to_string());
                        break;
                    }
                    Some("cancelled") => {
                        conflict_dep = Some(dep_id.to_string());
                        break;
                    }
                    _ => {}
                }
            }
            if let Some(missing) = missing_dep {
                let reason = format!("missing_dependency:{missing}");
                conn.execute(
                    "UPDATE xin_tasks
                     SET status = 'pending', coord_status = 'blocked',
                         blocker_class = 'dependency_missing', wait_reason = ?1, updated_at = ?2
                     WHERE id = ?3 AND project_id = ?4",
                    params![reason, now_str, tid, clean_pid],
                )?;
                blocked_tasks.push(tid.to_string());
            } else if let Some(cancelled_dep) = conflict_dep {
                let reason = format!("dependency_cancelled:{cancelled_dep}");
                conn.execute(
                    "UPDATE xin_tasks
                     SET status = 'pending', coord_status = 'blocked',
                         blocker_class = 'state_conflict', wait_reason = ?1, updated_at = ?2
                     WHERE id = ?3 AND project_id = ?4",
                    params![reason, now_str, tid, clean_pid],
                )?;
                blocked_tasks.push(tid.to_string());
            }
        }

        let mut registered = Vec::with_capacity(specs.len());
        for spec in specs {
            let tid = spec.task_id.trim();
            if let Some(task) = load_coord_task(conn, tid)? {
                registered.push(task);
            }
        }
        Ok(RegisterTasksReport {
            registered,
            blocked_tasks,
        })
    })
}

pub(super) fn reconcile_project_tasks_in_tx(conn: &Connection, project_id: &str) -> Result<ReconcileReport> {
    let now = authoritative_now(conn)?;
    let now_str = now.to_rfc3339();

    conn.execute(
        "UPDATE xin_tasks
         SET version = version + 1,
             status = 'stale',
             coord_status = 'pending_verification',
             lease_owner = NULL,
             lease_expires_at = NULL,
             wait_reason = 'interrupted_lease_expired',
             updated_at = ?1
         WHERE project_id = ?2
           AND manual_claim = 1
           AND COALESCE(coord_status, status) = 'running'
           AND (lease_expires_at IS NULL OR lease_expires_at <= ?1)",
        params![now_str, project_id],
    )?;

    let sql = format!(
        "{SELECT_COORD_COLS}
         WHERE manual_claim = 1 AND project_id = ?1
         ORDER BY priority DESC, created_at ASC, id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut tasks = stmt
        .query_map(params![project_id], map_coord_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    let known_status: BTreeMap<String, String> = tasks.iter().map(|t| (t.task_id.clone(), t.status.clone())).collect();

    for task in &mut tasks {
        task.depends_on = load_task_deps(conn, project_id, &task.task_id)?;
        if matches!(task.status.as_str(), "completed" | "cancelled") {
            continue;
        }
        let mut missing_dep: Option<String> = None;
        let mut cancelled_dep: Option<String> = None;
        for dep in &task.depends_on {
            match known_status.get(dep.as_str()).map(String::as_str) {
                None => {
                    missing_dep = Some(dep.clone());
                    break;
                }
                Some("cancelled") => {
                    cancelled_dep = Some(dep.clone());
                    break;
                }
                _ => {}
            }
        }
        if let Some(missing) = missing_dep {
            let reason = format!("missing_dependency:{missing}");
            if task.status != "blocked"
                || task.blocker_class.as_deref() != Some("dependency_missing")
                || task.wait_reason.as_deref() != Some(reason.as_str())
            {
                conn.execute(
                    "UPDATE xin_tasks
                     SET status = 'pending', coord_status = 'blocked',
                         blocker_class = 'dependency_missing', wait_reason = ?1, updated_at = ?2
                     WHERE id = ?3 AND project_id = ?4",
                    params![reason, now_str, task.task_id, project_id],
                )?;
            }
            task.status = "blocked".to_string();
            task.blocker_class = Some("dependency_missing".to_string());
        } else if let Some(cdep) = cancelled_dep {
            let reason = format!("dependency_cancelled:{cdep}");
            if task.status != "blocked"
                || task.blocker_class.as_deref() != Some("state_conflict")
                || task.wait_reason.as_deref() != Some(reason.as_str())
            {
                conn.execute(
                    "UPDATE xin_tasks
                     SET status = 'pending', coord_status = 'blocked',
                         blocker_class = 'state_conflict', wait_reason = ?1, updated_at = ?2
                     WHERE id = ?3 AND project_id = ?4",
                    params![reason, now_str, task.task_id, project_id],
                )?;
            }
            task.status = "blocked".to_string();
            task.blocker_class = Some("state_conflict".to_string());
        } else if task.status == "blocked" && task.blocker_class.as_deref() == Some("dependency_missing") {
            conn.execute(
                "UPDATE xin_tasks
                 SET status = 'pending', coord_status = 'pending',
                     blocker_class = NULL, wait_reason = NULL, updated_at = ?1
                 WHERE id = ?2 AND project_id = ?3",
                params![now_str, task.task_id, project_id],
            )?;
            task.status = "pending".to_string();
            task.blocker_class = None;
        }
    }

    for task in &tasks {
        if task_satisfies_dependents(task) {
            let _ =
                notices::evaluate_ready_dependents_in_tx(conn, project_id, &task.task_id, task.lease_epoch, &now_str)?;
        }
    }

    let mut blocked_tasks = Vec::new();
    let mut pending_verification_tasks = Vec::new();
    let mut ready_tasks = Vec::new();
    for task in &tasks {
        match task.status.as_str() {
            "blocked" | "qa_blocked" | "awaiting_human_decision" => blocked_tasks.push(task.task_id.clone()),
            "pending_verification" => pending_verification_tasks.push(task.task_id.clone()),
            "pending_qa" if task.qa_verdict.as_deref() == Some("uncertain") => {
                pending_verification_tasks.push(task.task_id.clone());
            }
            "pending" | "queued_resource" if unmet_dependencies_in_tx(conn, project_id, &task.task_id)?.is_empty() => {
                ready_tasks.push(task.task_id.clone());
            }
            _ => {}
        }
    }

    let pending_notices_i64: i64 = conn.query_row(
        "SELECT COUNT(*) FROM xin_coord_notices WHERE project_id = ?1 AND delivery_status = 'pending'",
        params![project_id],
        |row| row.get(0),
    )?;

    Ok(ReconcileReport {
        project_id: project_id.to_string(),
        total_tasks: tasks.len(),
        blocked_tasks,
        pending_verification_tasks,
        ready_tasks,
        pending_notices: usize::try_from(pending_notices_i64.max(0)).unwrap_or(0),
    })
}

/// Reconcile project tasks, leases, dependency consistency, and pending notices across recovery (`AUTO-01` & `AUTO-03`).
pub fn reconcile_project_tasks(config: &Config, project_id: &str) -> Result<ReconcileReport> {
    if !super::super::xin_db_path(config).exists() {
        return Ok(ReconcileReport {
            project_id: project_id.to_string(),
            total_tasks: 0,
            blocked_tasks: Vec::new(),
            pending_verification_tasks: Vec::new(),
            ready_tasks: Vec::new(),
            pending_notices: 0,
        });
    }
    with_immediate_connection(config, |conn| reconcile_project_tasks_in_tx(conn, project_id))
}
