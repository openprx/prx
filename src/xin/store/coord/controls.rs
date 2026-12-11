//! Operational execution controls (`AUTO-09`): project pause/resume with explicit allow &
//! reconciliation, safe task cancellation (including uncancellable `cancelling_awaiting_exit`),
//! human-decision gates, and single active schedule source binding.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::super::connection::{authoritative_now, with_connection, with_immediate_connection};
use super::deps::{ReconcileReport, reconcile_project_tasks_in_tx};
use super::{ProjectCoordTask, load_coord_task};
use crate::config::Config;

/// Project-level operational control record in `xin_coord_controls`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectControlState {
    pub project_id: String,
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_schedule_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_session_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_owner_id: Option<String>,
    pub updated_at: String,
}

/// Outcome of `cancel_project_task` (`AUTO-09`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CancelTaskOutcome {
    Cancelled { task: Box<ProjectCoordTask> },
    AwaitingSafeExit { task: Box<ProjectCoordTask> },
    NotFound,
}

#[derive(Debug, Clone)]
pub(super) struct ActiveProjectPause {
    pub(super) reason: Option<String>,
}

/// Returns `Some(ActiveProjectPause)` when `project_id` is paused, `None` when active.
pub(super) fn project_pause_reason_in_tx(conn: &Connection, project_id: &str) -> Result<Option<ActiveProjectPause>> {
    let row: Option<(i64, Option<String>)> = conn
        .query_row(
            "SELECT paused, pause_reason FROM xin_coord_controls WHERE project_id = ?1",
            params![project_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(paused, reason)| (paused != 0).then_some(ActiveProjectPause { reason })))
}

fn load_control_state_in_tx(conn: &Connection, project_id: &str, fallback_now: &str) -> Result<ProjectControlState> {
    let opt = conn
        .query_row(
            "SELECT project_id, paused, pause_reason, active_schedule_source,
                    notify_session_key, notify_owner_id, updated_at
             FROM xin_coord_controls
             WHERE project_id = ?1",
            params![project_id],
            |row| {
                Ok(ProjectControlState {
                    project_id: row.get(0)?,
                    paused: row.get::<_, i64>(1)? != 0,
                    pause_reason: row.get(2)?,
                    active_schedule_source: row.get(3)?,
                    notify_session_key: row.get(4)?,
                    notify_owner_id: row.get(5)?,
                    updated_at: row.get(6)?,
                })
            },
        )
        .optional()?;
    Ok(opt.unwrap_or_else(|| ProjectControlState {
        project_id: project_id.to_string(),
        paused: false,
        pause_reason: None,
        active_schedule_source: None,
        notify_session_key: None,
        notify_owner_id: None,
        updated_at: fallback_now.to_string(),
    }))
}

/// Inspect project operational control state (`AUTO-09`).
pub fn get_project_control_state(config: &Config, project_id: &str) -> Result<ProjectControlState> {
    if !super::super::xin_db_path(config).exists() {
        return Ok(ProjectControlState {
            project_id: project_id.to_string(),
            paused: false,
            pause_reason: None,
            active_schedule_source: None,
            notify_session_key: None,
            notify_owner_id: None,
            updated_at: chrono::Utc::now().to_rfc3339(),
        });
    }
    with_connection(config, |conn| {
        let now_str = authoritative_now(conn)?.to_rfc3339();
        load_control_state_in_tx(conn, project_id, &now_str)
    })
}

/// Immediately freeze new task dispatches/claims on `project_id` without killing unrelated processes (`AUTO-09`).
pub fn pause_project(config: &Config, project_id: &str, reason: Option<&str>) -> Result<ProjectControlState> {
    let clean_pid = project_id.trim();
    if clean_pid.is_empty() {
        anyhow::bail!("project_pause: project_id must not be empty");
    }
    with_immediate_connection(config, |conn| {
        let now_str = authoritative_now(conn)?.to_rfc3339();
        conn.execute(
            "INSERT INTO xin_coord_controls (project_id, paused, pause_reason, updated_at)
             VALUES (?1, 1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET
                 paused = 1,
                 pause_reason = COALESCE(excluded.pause_reason, xin_coord_controls.pause_reason),
                 updated_at = excluded.updated_at",
            params![clean_pid, reason, now_str],
        )?;
        load_control_state_in_tx(conn, clean_pid, &now_str)
    })
}

/// Resume a paused project ONLY when `explicit_allow == true`, reconciling task and dependency states first (`AUTO-09`).
pub fn resume_project(
    config: &Config,
    project_id: &str,
    explicit_allow: bool,
) -> Result<(ProjectControlState, ReconcileReport)> {
    let clean_pid = project_id.trim();
    if clean_pid.is_empty() {
        anyhow::bail!("project_resume: project_id must not be empty");
    }
    if !explicit_allow {
        anyhow::bail!("project_resume_refused: explicit_allow=true is required to resume paused project '{clean_pid}'");
    }
    with_immediate_connection(config, |conn| {
        let now_str = authoritative_now(conn)?.to_rfc3339();
        conn.execute(
            "INSERT INTO xin_coord_controls (project_id, paused, pause_reason, updated_at)
             VALUES (?1, 0, NULL, ?2)
             ON CONFLICT(project_id) DO UPDATE SET
                 paused = 0,
                 pause_reason = NULL,
                 updated_at = excluded.updated_at",
            params![clean_pid, now_str],
        )?;
        let report = reconcile_project_tasks_in_tx(conn, clean_pid)?;
        let state = load_control_state_in_tx(conn, clean_pid, &now_str)?;
        Ok((state, report))
    })
}

/// Cancel a project task cleanly (`AUTO-09`).
///
/// - Pending/queued/blocked tasks cancel immediately.
/// - Cancellable running tasks revoke their lease and cancel immediately.
/// - Running tasks marked `cancellable = false` transition to `cancelling_awaiting_exit`
///   without killing unrelated processes and block dependent advancement until safe exit.
pub fn cancel_project_task(
    config: &Config,
    project_id: &str,
    task_id: &str,
    reason: Option<&str>,
) -> Result<CancelTaskOutcome> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(CancelTaskOutcome::NotFound);
        };
        if existing.project_id != project_id {
            return Ok(CancelTaskOutcome::NotFound);
        }
        if existing.status == "cancelled" || existing.control_state.as_deref() == Some("cancelled") {
            return Ok(CancelTaskOutcome::Cancelled {
                task: Box::new(existing),
            });
        }
        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();

        let actively_running = existing.status == "running"
            && existing
                .lease_expires_at
                .as_deref()
                .and_then(|raw| super::super::rows::parse_rfc3339(raw).ok())
                .is_some_and(|exp| exp > now);

        if actively_running && !existing.cancellable {
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = 'running',
                     coord_status = 'cancelling_awaiting_exit',
                     control_state = 'cancelling_awaiting_exit',
                     wait_reason = COALESCE(?1, 'cancel_requested_awaiting_safe_exit'),
                     updated_at = ?2
                 WHERE id = ?3 AND project_id = ?4",
                params![reason, now_str, task_id, project_id],
            )?;
            let awaiting = load_coord_task(conn, task_id)?
                .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after marking cancelling_awaiting_exit"))?;
            return Ok(CancelTaskOutcome::AwaitingSafeExit {
                task: Box::new(awaiting),
            });
        }

        let next_epoch = existing.lease_epoch.saturating_add(1);
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = 'cancelled',
                 coord_status = 'cancelled',
                 control_state = 'cancelled',
                 enabled = 0,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 lease_epoch = ?1,
                 queued_at = NULL,
                 wait_reason = ?2,
                 updated_at = ?3
             WHERE id = ?4 AND project_id = ?5",
            params![next_epoch, reason, now_str, task_id, project_id],
        )?;
        let cancelled = load_coord_task(conn, task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after cancellation"))?;
        Ok(CancelTaskOutcome::Cancelled {
            task: Box::new(cancelled),
        })
    })
}

/// Result of completing cooperative exit for an uncancellable task (`AUTO-09` / `W2b-D7`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishCancelExitOutcome {
    Completed {
        task: Box<ProjectCoordTask>,
    },
    InvalidState {
        task: Box<ProjectCoordTask>,
        actual_status: String,
    },
    NotFound,
}

/// Complete the cooperative exit of an uncancellable task that was marked `cancelling_awaiting_exit`.
pub fn finish_uncancellable_task_exit(
    config: &Config,
    project_id: &str,
    task_id: &str,
) -> Result<FinishCancelExitOutcome> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(FinishCancelExitOutcome::NotFound);
        };
        if existing.project_id != project_id {
            return Ok(FinishCancelExitOutcome::NotFound);
        }
        let is_awaiting_exit = existing.status == "cancelling_awaiting_exit"
            || existing.control_state.as_deref() == Some("cancelling_awaiting_exit");
        if !is_awaiting_exit {
            let actual_status = existing.status.clone();
            return Ok(FinishCancelExitOutcome::InvalidState {
                task: Box::new(existing),
                actual_status,
            });
        }
        let now_str = authoritative_now(conn)?.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = 'cancelled',
                 coord_status = 'cancelled',
                 control_state = 'cancelled',
                 enabled = 0,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 lease_epoch = ?1,
                 updated_at = ?2
             WHERE id = ?3 AND project_id = ?4",
            params![next_epoch, now_str, task_id, project_id],
        )?;
        let cancelled = load_coord_task(conn, task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after cooperative cancel exit"))?;
        Ok(FinishCancelExitOutcome::Completed {
            task: Box::new(cancelled),
        })
    })
}

/// Place a task into `awaiting_human_decision`, blocking execution, automated retry, and dependents (`AUTO-09`).
pub fn gate_task_human_decision(
    config: &Config,
    project_id: &str,
    task_id: &str,
    reason: &str,
) -> Result<Option<ProjectCoordTask>> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(None);
        };
        if existing.project_id != project_id {
            return Ok(None);
        }
        if matches!(existing.status.as_str(), "completed" | "cancelled")
            || existing.lifecycle_stage.as_deref() == Some("accepted")
            || existing.control_state.as_deref() == Some("cancelled")
        {
            anyhow::bail!(
                "human_decision_gate_refused: task '{task_id}' is already terminal ('{}')",
                existing.status
            );
        }
        let now_str = authoritative_now(conn)?.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = 'pending',
                 coord_status = 'awaiting_human_decision',
                 control_state = 'awaiting_human_decision',
                 blocker_class = 'human_decision_required',
                 wait_reason = ?1,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 lease_epoch = ?2,
                 updated_at = ?3
             WHERE id = ?4 AND project_id = ?5",
            params![reason.trim(), next_epoch, now_str, task_id, project_id],
        )?;
        load_coord_task(conn, task_id)
    })
}

/// Resolve a `awaiting_human_decision` gate only upon explicit operator authorization (`AUTO-09`).
pub fn resolve_task_human_decision(
    config: &Config,
    project_id: &str,
    task_id: &str,
    decision: &str,
    explicit_allow: bool,
    note: Option<&str>,
) -> Result<Option<ProjectCoordTask>> {
    if !explicit_allow {
        anyhow::bail!("human_decision_resolve_refused: explicit_allow=true is required");
    }
    let clean_decision = decision.trim();
    if !matches!(clean_decision, "approve" | "reject") {
        anyhow::bail!("human_decision_resolve: decision must be 'approve' or 'reject'");
    }
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(None);
        };
        if existing.project_id != project_id {
            return Ok(None);
        }
        let is_gated = existing.status == "awaiting_human_decision"
            || existing.control_state.as_deref() == Some("awaiting_human_decision")
            || existing.blocker_class.as_deref() == Some("human_decision_required");
        if !is_gated {
            anyhow::bail!(
                "human_decision_resolve_refused: task '{task_id}' is in state '{}' (not awaiting human decision)",
                existing.status
            );
        }
        let now_str = authoritative_now(conn)?.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        if clean_decision == "approve" {
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = 'pending',
                     coord_status = 'pending',
                     control_state = 'active',
                     blocker_class = NULL,
                     wait_reason = NULL,
                     real_fail_count = 0,
                     lease_epoch = ?1,
                     last_output = COALESCE(?2, last_output),
                     updated_at = ?3
                 WHERE id = ?4 AND project_id = ?5",
                params![next_epoch, note, now_str, task_id, project_id],
            )?;
        } else {
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = 'cancelled',
                     coord_status = 'cancelled',
                     control_state = 'cancelled',
                     blocker_class = NULL,
                     enabled = 0,
                     wait_reason = COALESCE(?2, 'rejected_by_human_decision'),
                     lease_epoch = ?1,
                     updated_at = ?3
                 WHERE id = ?4 AND project_id = ?5",
                params![next_epoch, note, now_str, task_id, project_id],
            )?;
        }
        load_coord_task(conn, task_id)
    })
}

/// Bind a single active schedule source (`cron` | `chat_schedule` | `xin` | `manual`) for `project_id`
/// so duplicate concurrent schedule loops do not double-dispatch the same project (`AUTO-07` / `AUTO-09`).
pub fn bind_project_schedule_source(
    config: &Config,
    project_id: &str,
    source: &str,
    notify_session_key: Option<&str>,
    notify_owner_id: Option<&str>,
) -> Result<ProjectControlState> {
    let clean_pid = project_id.trim();
    let clean_source = source.trim();
    if clean_pid.is_empty() {
        anyhow::bail!("schedule_source_bind: project_id must not be empty");
    }
    if !matches!(clean_source, "cron" | "chat_schedule" | "xin" | "manual") {
        anyhow::bail!(
            "schedule_source_bind: invalid schedule source '{clean_source}' (expected 'cron', 'chat_schedule', 'xin', or 'manual')"
        );
    }
    with_immediate_connection(config, |conn| {
        let now_str = authoritative_now(conn)?.to_rfc3339();
        conn.execute(
            "INSERT INTO xin_coord_controls (
                project_id, paused, active_schedule_source, notify_session_key, notify_owner_id, updated_at
             ) VALUES (?1, 0, ?2, ?3, ?4, ?5)
             ON CONFLICT(project_id) DO UPDATE SET
                 active_schedule_source = excluded.active_schedule_source,
                 notify_session_key = COALESCE(excluded.notify_session_key, xin_coord_controls.notify_session_key),
                 notify_owner_id = COALESCE(excluded.notify_owner_id, xin_coord_controls.notify_owner_id),
                 updated_at = excluded.updated_at",
            params![clean_pid, clean_source, notify_session_key, notify_owner_id, now_str],
        )?;
        load_control_state_in_tx(conn, clean_pid, &now_str)
    })
}
