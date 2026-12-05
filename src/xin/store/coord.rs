//! Project-scoped controller workboard backed by `xin_tasks` (`manual_claim = 1`)
//! with `lease_epoch` compare-and-swap fencing, heartbeats, handoffs, and completion.

use anyhow::{Context, Result};
use chrono::Duration;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::connection::{authoritative_now, with_connection, with_immediate_connection};
use super::rows::{insert_task_event, load_task_lineage, parse_rfc3339, stored_task_output, workspace_id};
use crate::config::Config;

const DEFAULT_MANUAL_LEASE_TTL_SECS: u64 = 900;
const MIN_MANUAL_LEASE_TTL_SECS: u64 = 15;
const MAX_MANUAL_LEASE_TTL_SECS: u64 = 86_400;

/// Persisted manual-claim controller task entry from `xin_tasks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectCoordTask {
    pub task_id: String,
    pub project_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub status: String,
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_session_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_owner: Option<String>,
    pub lease_epoch: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_output: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Input parameters for `claim_project_task`.
#[derive(Debug, Clone)]
pub struct ClaimProjectTaskInput {
    pub project_id: String,
    pub task_id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub priority: i32,
    pub controller_id: String,
    pub assignee_session_key: Option<String>,
    pub owner_id: Option<String>,
    pub lease_ttl_secs: Option<u64>,
    pub evidence_json: Option<String>,
    pub handoff_json: Option<String>,
}

/// Result of attempting to claim a project task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimProjectTaskOutcome {
    Claimed {
        task: ProjectCoordTask,
        created: bool,
    },
    Conflict {
        task_id: String,
        current_owner: Option<String>,
        assignee_session_key: Option<String>,
        lease_epoch: i64,
        lease_expires_at: Option<String>,
    },
    ProjectMismatch {
        task_id: String,
        stored_project_id: Option<String>,
    },
    AlreadyCompleted {
        task: ProjectCoordTask,
    },
}

/// Result of a `lease_epoch`-fenced heartbeat, handoff, or completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordMutationOutcome {
    Updated(Box<ProjectCoordTask>),
    NotFound,
    FenceMismatch {
        expected_epoch: i64,
        actual_epoch: i64,
        actual_status: String,
        actual_owner: Option<String>,
    },
}

const SELECT_COORD_COLS: &str = "SELECT id, COALESCE(project_id, ''), name, description, status, priority,
    assignee_session_key, lease_owner, lease_epoch, lease_expires_at, last_heartbeat_at,
    evidence_json, handoff_json, last_output, created_at, updated_at
 FROM xin_tasks";

fn map_coord_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectCoordTask> {
    Ok(ProjectCoordTask {
        task_id: row.get(0)?,
        project_id: row.get(1)?,
        name: row.get(2)?,
        description: row.get(3)?,
        status: row.get(4)?,
        priority: row.get(5)?,
        assignee_session_key: row.get(6)?,
        lease_owner: row.get(7)?,
        lease_epoch: row.get(8)?,
        lease_expires_at: row.get(9)?,
        last_heartbeat_at: row.get(10)?,
        evidence_json: row.get(11)?,
        handoff_json: row.get(12)?,
        last_output: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
    })
}

fn load_coord_task(conn: &Connection, task_id: &str) -> Result<Option<ProjectCoordTask>> {
    let sql = format!("{SELECT_COORD_COLS} WHERE id = ?1");
    conn.query_row(&sql, params![task_id], map_coord_row)
        .optional()
        .map_err(Into::into)
}

fn clamp_ttl_secs(ttl: Option<u64>) -> i64 {
    let bounded = ttl
        .unwrap_or(DEFAULT_MANUAL_LEASE_TTL_SECS)
        .clamp(MIN_MANUAL_LEASE_TTL_SECS, MAX_MANUAL_LEASE_TTL_SECS);
    i64::try_from(bounded).unwrap_or(900)
}

/// Atomically create-or-claim a manual controller task under `project_id` with a `lease_epoch` fence.
pub fn claim_project_task(config: &Config, input: ClaimProjectTaskInput) -> Result<ClaimProjectTaskOutcome> {
    let ttl_secs = clamp_ttl_secs(input.lease_ttl_secs);
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();
        let expires_str = (now + Duration::seconds(ttl_secs)).to_rfc3339();
        let target_id = input
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let raw = Uuid::new_v4().simple().to_string();
                let short = raw.get(..12).unwrap_or(&raw);
                format!("task-{short}")
            });

        let existing = load_coord_task(conn, &target_id)?;
        let Some(existing) = existing else {
            let name = input
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(target_id.as_str());
            let priority = input.priority.clamp(0, 3);
            conn.execute(
                "INSERT INTO xin_tasks (
                    id, owner_id, project_id, name, description, kind, status, priority,
                    execution_mode, payload, recurring, interval_secs, created_at, updated_at,
                    next_run_at, enabled, manual_claim, lease_owner, assignee_session_key,
                    lease_epoch, lease_expires_at, last_heartbeat_at, evidence_json, handoff_json,
                    origin_session_key, context, deliver
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, 'user', 'running', ?6,
                    'internal', '', 0, 0, ?7, ?7,
                    ?8, 1, 1, ?9, ?10,
                    1, ?8, ?7, ?11, ?12,
                    ?10, 'task', 'none'
                 )",
                params![
                    target_id,
                    input.owner_id,
                    input.project_id,
                    name,
                    input.description,
                    priority,
                    now_str,
                    expires_str,
                    input.controller_id,
                    input.assignee_session_key,
                    input.evidence_json,
                    input.handoff_json,
                ],
            )
            .context("Failed to insert manual controller task")?;

            if let Some(lineage) = load_task_lineage(conn, &target_id)? {
                insert_task_event(
                    conn,
                    &workspace_id(config),
                    &target_id,
                    lineage,
                    "xin.task.claimed",
                    Some("running"),
                    Some(
                        serde_json::json!({
                            "project_id": input.project_id,
                            "lease_owner": input.controller_id,
                            "assignee_session_key": input.assignee_session_key,
                            "lease_epoch": 1,
                            "lease_expires_at": expires_str,
                        })
                        .to_string(),
                    )
                    .as_deref(),
                )?;
            }

            let created = load_coord_task(conn, &target_id)?
                .ok_or_else(|| anyhow::anyhow!("Inserted project task '{target_id}' missing on readback"))?;
            return Ok(ClaimProjectTaskOutcome::Claimed {
                task: created,
                created: true,
            });
        };

        if !existing.project_id.is_empty() && existing.project_id != input.project_id {
            return Ok(ClaimProjectTaskOutcome::ProjectMismatch {
                task_id: target_id,
                stored_project_id: Some(existing.project_id),
            });
        }
        if existing.status == "completed" {
            return Ok(ClaimProjectTaskOutcome::AlreadyCompleted { task: existing });
        }

        let lease_still_active = existing.status == "running"
            && existing
                .lease_expires_at
                .as_deref()
                .and_then(|raw| parse_rfc3339(raw).ok())
                .is_some_and(|exp| exp > now);
        let same_owner = existing.lease_owner.as_deref() == Some(input.controller_id.as_str())
            || (input.assignee_session_key.is_some() && existing.assignee_session_key == input.assignee_session_key);

        if lease_still_active && !same_owner {
            return Ok(ClaimProjectTaskOutcome::Conflict {
                task_id: target_id,
                current_owner: existing.lease_owner,
                assignee_session_key: existing.assignee_session_key,
                lease_epoch: existing.lease_epoch,
                lease_expires_at: existing.lease_expires_at,
            });
        }

        let next_epoch = existing.lease_epoch.saturating_add(1);
        let changed = conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 project_id = ?1,
                 manual_claim = 1,
                 status = 'running',
                 enabled = 1,
                 name = COALESCE(?2, name),
                 description = COALESCE(?3, description),
                 lease_owner = ?4,
                 assignee_session_key = ?5,
                 lease_epoch = ?6,
                 lease_expires_at = ?7,
                 last_heartbeat_at = ?8,
                 evidence_json = COALESCE(?9, evidence_json),
                 handoff_json = COALESCE(?10, handoff_json),
                 updated_at = ?8
             WHERE id = ?11 AND lease_epoch = ?12",
            params![
                input.project_id,
                input.name.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                input.description,
                input.controller_id,
                input.assignee_session_key,
                next_epoch,
                expires_str,
                now_str,
                input.evidence_json,
                input.handoff_json,
                target_id,
                existing.lease_epoch,
            ],
        )?;
        if changed == 0 {
            let current = load_coord_task(conn, &target_id)?
                .ok_or_else(|| anyhow::anyhow!("Task '{target_id}' disappeared during claim"))?;
            return Ok(ClaimProjectTaskOutcome::Conflict {
                task_id: target_id,
                current_owner: current.lease_owner,
                assignee_session_key: current.assignee_session_key,
                lease_epoch: current.lease_epoch,
                lease_expires_at: current.lease_expires_at,
            });
        }

        if let Some(lineage) = load_task_lineage(conn, &target_id)? {
            insert_task_event(
                conn,
                &workspace_id(config),
                &target_id,
                lineage,
                "xin.task.claimed",
                Some("running"),
                Some(
                    serde_json::json!({
                        "project_id": input.project_id,
                        "lease_owner": input.controller_id,
                        "assignee_session_key": input.assignee_session_key,
                        "lease_epoch": next_epoch,
                        "lease_expires_at": expires_str,
                    })
                    .to_string(),
                )
                .as_deref(),
            )?;
        }

        let claimed = load_coord_task(conn, &target_id)?
            .ok_or_else(|| anyhow::anyhow!("Claimed project task '{target_id}' missing on readback"))?;
        Ok(ClaimProjectTaskOutcome::Claimed {
            task: claimed,
            created: false,
        })
    })
}

/// Renew a claimed project task lease under a strict `lease_epoch` CAS check.
pub fn heartbeat_project_task(
    config: &Config,
    project_id: &str,
    task_id: &str,
    expected_epoch: i64,
    lease_ttl_secs: Option<u64>,
    evidence_json: Option<&str>,
) -> Result<CoordMutationOutcome> {
    let ttl_secs = clamp_ttl_secs(lease_ttl_secs);
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(CoordMutationOutcome::NotFound);
        };
        if existing.project_id != project_id {
            return Ok(CoordMutationOutcome::NotFound);
        }
        if existing.lease_epoch != expected_epoch || existing.status != "running" {
            return Ok(CoordMutationOutcome::FenceMismatch {
                expected_epoch,
                actual_epoch: existing.lease_epoch,
                actual_status: existing.status,
                actual_owner: existing.lease_owner,
            });
        }
        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();
        let expires_str = (now + Duration::seconds(ttl_secs)).to_rfc3339();
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 lease_expires_at = ?1,
                 last_heartbeat_at = ?2,
                 evidence_json = COALESCE(?3, evidence_json),
                 updated_at = ?2
             WHERE id = ?4 AND project_id = ?5 AND lease_epoch = ?6 AND status = 'running'",
            params![expires_str, now_str, evidence_json, task_id, project_id, expected_epoch],
        )?;
        let updated = load_coord_task(conn, task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after heartbeat"))?;
        Ok(CoordMutationOutcome::Updated(Box::new(updated)))
    })
}

/// Release a claimed project task for handoff to another controller/session, bumping `lease_epoch`
/// so the previous holder cannot overwrite it later.
pub fn handoff_project_task(
    config: &Config,
    project_id: &str,
    task_id: &str,
    expected_epoch: i64,
    handoff_json: &str,
    evidence_json: Option<&str>,
    target_session_key: Option<&str>,
) -> Result<CoordMutationOutcome> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(CoordMutationOutcome::NotFound);
        };
        if existing.project_id != project_id {
            return Ok(CoordMutationOutcome::NotFound);
        }
        if existing.lease_epoch != expected_epoch || existing.status != "running" {
            return Ok(CoordMutationOutcome::FenceMismatch {
                expected_epoch,
                actual_epoch: existing.lease_epoch,
                actual_status: existing.status,
                actual_owner: existing.lease_owner,
            });
        }
        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = 'pending',
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 assignee_session_key = ?1,
                 lease_epoch = ?2,
                 handoff_json = ?3,
                 evidence_json = COALESCE(?4, evidence_json),
                 updated_at = ?5
             WHERE id = ?6 AND project_id = ?7 AND lease_epoch = ?8",
            params![
                target_session_key,
                next_epoch,
                handoff_json,
                evidence_json,
                now_str,
                task_id,
                project_id,
                expected_epoch,
            ],
        )?;
        if let Some(lineage) = load_task_lineage(conn, task_id)? {
            insert_task_event(
                conn,
                &workspace_id(config),
                task_id,
                lineage,
                "xin.task.handoff",
                Some("pending"),
                Some(
                    serde_json::json!({
                        "project_id": project_id,
                        "previous_epoch": expected_epoch,
                        "next_epoch": next_epoch,
                        "target_session_key": target_session_key,
                    })
                    .to_string(),
                )
                .as_deref(),
            )?;
        }
        let updated =
            load_coord_task(conn, task_id)?.ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after handoff"))?;
        Ok(CoordMutationOutcome::Updated(Box::new(updated)))
    })
}

/// Complete a claimed project task under a strict `lease_epoch` CAS fence.
pub fn complete_project_task(
    config: &Config,
    project_id: &str,
    task_id: &str,
    expected_epoch: i64,
    summary: Option<&str>,
    evidence_json: Option<&str>,
    handoff_json: Option<&str>,
) -> Result<CoordMutationOutcome> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(CoordMutationOutcome::NotFound);
        };
        if existing.project_id != project_id {
            return Ok(CoordMutationOutcome::NotFound);
        }
        if existing.lease_epoch != expected_epoch || existing.status != "running" {
            return Ok(CoordMutationOutcome::FenceMismatch {
                expected_epoch,
                actual_epoch: existing.lease_epoch,
                actual_status: existing.status,
                actual_owner: existing.lease_owner,
            });
        }
        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        let bounded_output = summary.map(stored_task_output);
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = 'completed',
                 enabled = 0,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 lease_epoch = ?1,
                 last_run_at = ?2,
                 last_status = 'completed',
                 last_output = COALESCE(?3, last_output),
                 run_count = run_count + 1,
                 evidence_json = COALESCE(?4, evidence_json),
                 handoff_json = COALESCE(?5, handoff_json),
                 updated_at = ?2
             WHERE id = ?6 AND project_id = ?7 AND lease_epoch = ?8",
            params![
                next_epoch,
                now_str,
                bounded_output,
                evidence_json,
                handoff_json,
                task_id,
                project_id,
                expected_epoch,
            ],
        )?;
        conn.execute(
            "INSERT INTO xin_runs (task_id, started_at, finished_at, status, output, duration_ms)
             VALUES (?1, ?2, ?3, 'completed', ?4, 0)",
            params![
                task_id,
                existing.last_heartbeat_at.as_deref().unwrap_or(&now_str),
                now_str,
                bounded_output,
            ],
        )?;
        if let Some(lineage) = load_task_lineage(conn, task_id)? {
            insert_task_event(
                conn,
                &workspace_id(config),
                task_id,
                lineage,
                "xin.task.completed",
                Some("completed"),
                Some(
                    serde_json::json!({
                        "project_id": project_id,
                        "lease_epoch": next_epoch,
                    })
                    .to_string(),
                )
                .as_deref(),
            )?;
        }
        let updated = load_coord_task(conn, task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after completion"))?;
        Ok(CoordMutationOutcome::Updated(Box::new(updated)))
    })
}

/// List manual controller tasks for `project_id` (or across all projects when `cross_project == true`).
pub fn list_project_tasks(
    config: &Config,
    project_id: Option<&str>,
    status_filter: Option<&str>,
    cross_project: bool,
    limit: usize,
) -> Result<Vec<ProjectCoordTask>> {
    if !super::xin_db_path(config).exists() {
        return Ok(Vec::new());
    }
    let capped = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
    with_connection(config, |conn| {
        if cross_project {
            let sql = format!(
                "{SELECT_COORD_COLS}
                 WHERE manual_claim = 1
                   AND (?1 IS NULL OR status = ?1)
                 ORDER BY priority DESC, updated_at DESC
                 LIMIT ?2"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![status_filter, capped], map_coord_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
        } else {
            let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) else {
                return Ok(Vec::new());
            };
            let sql = format!(
                "{SELECT_COORD_COLS}
                 WHERE manual_claim = 1
                   AND project_id = ?1
                   AND (?2 IS NULL OR status = ?2)
                 ORDER BY priority DESC, updated_at DESC
                 LIMIT ?3"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![pid, status_filter, capped], map_coord_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
        }
    })
}
