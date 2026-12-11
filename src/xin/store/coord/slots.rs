//! Resource slot budgets, `SLOT_BUSY` capacity diagnostics, and fair FIFO/priority
//! queueing without blocking independent unpooled/doc work (`AUTO-05`).

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::super::connection::{authoritative_now, with_connection, with_immediate_connection};
use super::super::rows::parse_rfc3339;
use super::{
    ClaimProjectTaskOutcome, ProjectCoordTask, SELECT_COORD_COLS, clamp_ttl_secs, controls, deps, load_coord_task,
    load_task_deps, map_coord_row,
};
use crate::config::Config;

/// Active lease holder occupying a slot in a configured resource pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotHolderInfo {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at: Option<String>,
}

/// Live occupancy and queue diagnostics for a configured resource pool (`AUTO-05`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotPoolStatus {
    pub project_id: String,
    pub pool_name: String,
    pub max_slots: u32,
    pub wait_warn_secs: u64,
    pub active_slots: u32,
    pub queued_tasks: u32,
    pub active_holders: Vec<SlotHolderInfo>,
    pub over_wait_warn_tasks: Vec<String>,
}

fn active_pool_holders_in_tx(
    conn: &Connection,
    now: DateTime<Utc>,
    project_id: &str,
    pool_name: &str,
    exclude_task_id: Option<&str>,
) -> Result<Vec<SlotHolderInfo>> {
    let now_str = now.to_rfc3339();
    let mut stmt = conn.prepare(
        "SELECT id, lease_owner, lease_expires_at
         FROM xin_tasks
         WHERE project_id = ?1
           AND manual_claim = 1
           AND resource_pool = ?2
           AND (?3 IS NULL OR id <> ?3)
           AND (
                (COALESCE(coord_status, status) = 'running' AND lease_expires_at > ?4)
                OR COALESCE(coord_status, status) = 'cancelling_awaiting_exit'
           )
         ORDER BY updated_at ASC, id ASC",
    )?;
    let rows = stmt.query_map(params![project_id, pool_name, exclude_task_id, now_str], |row| {
        Ok(SlotHolderInfo {
            task_id: row.get(0)?,
            lease_owner: row.get(1)?,
            lease_expires_at: row.get(2)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}

pub(super) fn check_pool_saturated_in_tx(
    conn: &Connection,
    now: DateTime<Utc>,
    project_id: &str,
    pool_name: &str,
    exclude_task_id: Option<&str>,
) -> Result<Option<(u32, u32, Vec<SlotHolderInfo>)>> {
    let max_slots_opt: Option<i64> = conn
        .query_row(
            "SELECT max_slots FROM xin_coord_slots WHERE project_id = ?1 AND pool_name = ?2",
            params![project_id, pool_name],
            |row| row.get(0),
        )
        .optional()?;
    let Some(max_raw) = max_slots_opt else {
        return Ok(None);
    };
    let max_slots = u32::try_from(max_raw.max(1)).unwrap_or(1);
    let holders = active_pool_holders_in_tx(conn, now, project_id, pool_name, exclude_task_id)?;
    let active_slots = u32::try_from(holders.len()).unwrap_or(u32::MAX);
    if active_slots >= max_slots {
        Ok(Some((max_slots, active_slots, holders)))
    } else {
        Ok(None)
    }
}

pub(super) fn try_enqueue_if_pool_busy_in_tx(
    conn: &Connection,
    now_str: &str,
    now: DateTime<Utc>,
    project_id: &str,
    existing: &ProjectCoordTask,
    pool_name: &str,
) -> Result<Option<ClaimProjectTaskOutcome>> {
    let Some((max_slots, active_slots, holders)) =
        check_pool_saturated_in_tx(conn, now, project_id, pool_name, Some(&existing.task_id))?
    else {
        return Ok(None);
    };
    let wait_reason = format!("SLOT_BUSY:{pool_name}");
    conn.execute(
        "UPDATE xin_tasks
         SET version = version + 1,
             status = 'pending',
             coord_status = 'queued_resource',
             resource_pool = ?1,
             queued_at = COALESCE(queued_at, ?2),
             wait_reason = ?3,
             blocker_class = 'resource_wait',
             updated_at = ?2
         WHERE id = ?4 AND project_id = ?5",
        params![pool_name, now_str, wait_reason, existing.task_id, project_id],
    )?;
    let queued = load_coord_task(conn, &existing.task_id)?
        .ok_or_else(|| anyhow::anyhow!("Queued task '{}' missing on readback", existing.task_id))?;
    Ok(Some(ClaimProjectTaskOutcome::SlotBusy {
        task: queued,
        pool_name: pool_name.to_string(),
        max_slots,
        active_slots,
        holders,
    }))
}

fn build_pool_status_in_tx(
    conn: &Connection,
    now: DateTime<Utc>,
    project_id: &str,
    pool_name: &str,
    max_slots: u32,
    wait_warn_secs: u64,
) -> Result<SlotPoolStatus> {
    let holders = active_pool_holders_in_tx(conn, now, project_id, pool_name, None)?;
    let active_slots = u32::try_from(holders.len()).unwrap_or(u32::MAX);
    let mut stmt = conn.prepare(
        "SELECT id, queued_at
         FROM xin_tasks
         WHERE project_id = ?1
           AND manual_claim = 1
           AND resource_pool = ?2
           AND COALESCE(coord_status, status) = 'queued_resource'
         ORDER BY queued_at ASC, created_at ASC, id ASC",
    )?;
    let queued_rows = stmt
        .query_map(params![project_id, pool_name], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let queued_tasks = u32::try_from(queued_rows.len()).unwrap_or(u32::MAX);
    let warn_threshold = Duration::seconds(i64::try_from(wait_warn_secs).unwrap_or(i64::MAX));
    let mut over_wait_warn_tasks = Vec::new();
    for (tid, q_at) in queued_rows {
        if let Some(raw) = q_at
            && let Ok(parsed) = parse_rfc3339(&raw)
            && now.signed_duration_since(parsed) >= warn_threshold
        {
            over_wait_warn_tasks.push(tid);
        }
    }
    Ok(SlotPoolStatus {
        project_id: project_id.to_string(),
        pool_name: pool_name.to_string(),
        max_slots,
        wait_warn_secs,
        active_slots,
        queued_tasks,
        active_holders: holders,
        over_wait_warn_tasks,
    })
}

/// Configure or update a bounded resource slot pool for `project_id` (`AUTO-05`).
pub fn configure_slot_pool(
    config: &Config,
    project_id: &str,
    pool_name: &str,
    max_slots: u32,
    wait_warn_secs: Option<u64>,
) -> Result<SlotPoolStatus> {
    let clean_pid = project_id.trim();
    let clean_pool = pool_name.trim();
    if clean_pid.is_empty() || clean_pool.is_empty() {
        anyhow::bail!("slot_configure: project_id and pool_name must not be empty");
    }
    if max_slots == 0 {
        anyhow::bail!("slot_configure: max_slots must be >= 1");
    }
    let warn_secs = wait_warn_secs.unwrap_or(900);
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();
        conn.execute(
            "INSERT INTO xin_coord_slots (project_id, pool_name, max_slots, wait_warn_secs, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(project_id, pool_name) DO UPDATE SET
                 max_slots = excluded.max_slots,
                 wait_warn_secs = excluded.wait_warn_secs,
                 updated_at = excluded.updated_at",
            params![
                clean_pid,
                clean_pool,
                i64::from(max_slots),
                i64::try_from(warn_secs).unwrap_or(i64::MAX),
                now_str,
            ],
        )?;
        build_pool_status_in_tx(conn, now, clean_pid, clean_pool, max_slots, warn_secs)
    })
}

/// Query live occupancy, queue depth, active holders, and wait-warning diagnostics for resource pools (`AUTO-05`).
pub fn get_slot_pool_status(
    config: &Config,
    project_id: &str,
    pool_filter: Option<&str>,
) -> Result<Vec<SlotPoolStatus>> {
    if !super::super::xin_db_path(config).exists() {
        return Ok(Vec::new());
    }
    with_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let mut stmt = conn.prepare(
            "SELECT pool_name, max_slots, wait_warn_secs
             FROM xin_coord_slots
             WHERE project_id = ?1
               AND (?2 IS NULL OR pool_name = ?2)
             ORDER BY pool_name ASC",
        )?;
        let pools = stmt
            .query_map(params![project_id, pool_filter], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        let mut out = Vec::with_capacity(pools.len());
        for (pname, max_raw, warn_raw) in pools {
            let max_slots = u32::try_from(max_raw.max(1)).unwrap_or(1);
            let warn_secs = u64::try_from(warn_raw.max(0)).unwrap_or(900);
            out.push(build_pool_status_in_tx(
                conn, now, project_id, &pname, max_slots, warn_secs,
            )?);
        }
        Ok(out)
    })
}

/// Fairly claim the next ready task in `project_id` (optionally filtered by `pool_filter`)
/// ordered by `priority DESC, queued_at ASC, created_at ASC, id ASC` (`AUTO-05`).
///
/// When `pool_filter` is `None`, tasks in a saturated resource pool are kept queued while
/// independent unpooled or other-pool (e.g. `"docs"`) tasks advance with zero blocking!
pub fn claim_next_ready_project_task(
    config: &Config,
    project_id: &str,
    pool_filter: Option<&str>,
    controller_id: &str,
    assignee_session_key: Option<&str>,
    lease_ttl_secs: Option<u64>,
) -> Result<Option<ClaimProjectTaskOutcome>> {
    if !super::super::xin_db_path(config).exists() {
        return Ok(None);
    }
    let ttl_secs = clamp_ttl_secs(lease_ttl_secs);
    with_immediate_connection(config, |conn| {
        if let Some(pause) = controls::project_pause_reason_in_tx(conn, project_id)? {
            return Ok(Some(ClaimProjectTaskOutcome::ProjectPaused {
                project_id: project_id.to_string(),
                reason: pause.reason,
            }));
        }
        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();
        let expires_str = (now + Duration::seconds(ttl_secs)).to_rfc3339();

        let sql = format!(
            "{SELECT_COORD_COLS}
             WHERE manual_claim = 1
               AND project_id = ?1
               AND COALESCE(coord_status, status) IN ('pending', 'queued_resource')
               AND COALESCE(control_state, 'active') = 'active'
               AND (?2 IS NULL OR COALESCE(resource_pool, '') = ?2)
             ORDER BY priority DESC,
                      CASE WHEN queued_at IS NOT NULL THEN 0 ELSE 1 END ASC,
                      COALESCE(queued_at, created_at) ASC,
                      created_at ASC,
                      id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut candidates = stmt
            .query_map(params![project_id, pool_filter], map_coord_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        let mut first_slot_busy: Option<ClaimProjectTaskOutcome> = None;

        for candidate in &mut candidates {
            candidate.depends_on = load_task_deps(conn, project_id, &candidate.task_id)?;
            if !deps::unmet_dependencies_in_tx(conn, project_id, &candidate.task_id)?.is_empty() {
                continue;
            }
            if let Some(ref pool_name) = candidate.resource_pool.clone()
                && let Some(slot_busy) =
                    try_enqueue_if_pool_busy_in_tx(conn, &now_str, now, project_id, candidate, pool_name)?
            {
                if first_slot_busy.is_none() {
                    first_slot_busy = Some(slot_busy);
                }
                continue;
            }

            let next_epoch = candidate.lease_epoch.saturating_add(1);
            let next_run_id = format!("run-{}-{next_epoch}", candidate.task_id);
            let changed = conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = 'running',
                     coord_status = 'running',
                     enabled = 1,
                     lease_owner = ?1,
                     assignee_session_key = COALESCE(?2, assignee_session_key),
                     lease_epoch = ?3,
                     lease_expires_at = ?4,
                     last_heartbeat_at = ?5,
                     queued_at = NULL,
                     wait_reason = NULL,
                     blocker_class = NULL,
                     current_run_id = ?6,
                     updated_at = ?5
                 WHERE id = ?7 AND project_id = ?8 AND lease_epoch = ?9",
                params![
                    controller_id,
                    assignee_session_key,
                    next_epoch,
                    expires_str,
                    now_str,
                    next_run_id,
                    candidate.task_id,
                    project_id,
                    candidate.lease_epoch,
                ],
            )?;
            if changed > 0 {
                let claimed = load_coord_task(conn, &candidate.task_id)?
                    .ok_or_else(|| anyhow::anyhow!("Claimed task '{}' missing on readback", candidate.task_id))?;
                return Ok(Some(ClaimProjectTaskOutcome::Claimed {
                    task: claimed,
                    created: false,
                }));
            }
        }

        if pool_filter.is_some() {
            Ok(first_slot_busy)
        } else {
            Ok(None)
        }
    })
}
