//! Liveness of the scheduler processes of a store (`xin_workers`) and the
//! release of the work a stopped or dead process still holds.
//!
//! Every process that runs a dispatcher keeps one row and renews its
//! heartbeat; a row whose heartbeat is more than 20 s old belongs to a dead
//! process. That age is liveness detection, not a limit on any work. Times are
//! written and compared by SQLite's own clock (`strftime(..., 'now')`) in one
//! format, so two processes agree on which rows are live.

use super::connection::{authoritative_now, with_connection, with_immediate_connection};
use super::rows::{insert_task_event, load_task_lineage, workspace_id};
use super::steps::release_worker_steps;
use crate::config::Config;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};

/// What kind of process a scheduler worker is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerKind {
    /// `prx daemon`: always dispatches.
    Daemon,
    /// An interactive or one-shot `prx chat`: dispatches while no live daemon
    /// is registered for the store.
    Chat,
}

impl WorkerKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::Chat => "chat",
        }
    }
}

/// Work put back for the next dispatcher by one release.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WorkerRelease {
    /// Claimed or running goal steps now `stale`.
    pub(crate) steps: usize,
    /// Running tasks now `stale`.
    pub(crate) tasks: usize,
}

impl WorkerRelease {
    const fn add(self, other: Self) -> Self {
        Self {
            steps: self.steps + other.steps,
            tasks: self.tasks + other.tasks,
        }
    }
}

/// Insert the row of `worker_id` or renew its heartbeat. A process whose row
/// was removed as dead while it was frozen inserts it again here.
pub(crate) fn upsert_worker(config: &Config, worker_id: &str, kind: WorkerKind) -> Result<()> {
    with_connection(config, |conn| {
        conn.execute(
            "INSERT INTO xin_workers (worker_id, kind, started_at, heartbeat_at)
             VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
             ON CONFLICT(worker_id) DO UPDATE SET heartbeat_at = excluded.heartbeat_at",
            params![worker_id, kind.as_str()],
        )
        .context("Failed to record the xin worker heartbeat")?;
        Ok(())
    })
}

/// Whether a daemon other than `worker_id` has a live row for this store.
pub(crate) fn live_daemon(config: &Config, worker_id: &str) -> Result<bool> {
    with_connection(config, |conn| {
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM xin_workers
             WHERE kind = 'daemon' AND worker_id <> ?1
               AND heartbeat_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-20 seconds'))",
            params![worker_id],
            |row| row.get::<_, bool>(0),
        )?)
    })
}

/// Release the work of every dead worker and delete its row, in one
/// immediate transaction. A read-only check runs first, so a pass with no
/// dead worker takes no write lock.
pub(crate) fn release_dead_workers(config: &Config) -> Result<WorkerRelease> {
    let any_dead = with_connection(config, |conn| {
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM xin_workers
             WHERE heartbeat_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-20 seconds'))",
            [],
            |row| row.get::<_, bool>(0),
        )?)
    })?;
    if !any_dead {
        return Ok(WorkerRelease::default());
    }
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let mut stmt = conn.prepare(
            "SELECT worker_id FROM xin_workers
             WHERE heartbeat_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-20 seconds')",
        )?;
        let dead = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        let mut released = WorkerRelease::default();
        for worker_id in &dead {
            released = released.add(release_in(conn, config, worker_id, now)?);
        }
        Ok(released)
    })
}

/// Release the work `worker_id` holds and delete its row: the exit sequence
/// of a stopping scheduler process, applied to its own id.
pub(crate) fn release_worker(config: &Config, worker_id: &str) -> Result<WorkerRelease> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        release_in(conn, config, worker_id, now)
    })
}

/// Inside the caller's transaction: every claimed or running step and every
/// running task leased to `worker_id` becomes `stale` with its lease cleared
/// (step run rows `lost`), then the worker's row is deleted.
fn release_in(conn: &Connection, config: &Config, worker_id: &str, now: DateTime<Utc>) -> Result<WorkerRelease> {
    let steps = release_worker_steps(conn, config, worker_id, now)?;
    let mut stmt = conn.prepare(
        "SELECT id FROM xin_tasks WHERE lease_owner = ?1 AND status = 'running' AND COALESCE(manual_claim, 0) = 0",
    )?;
    let task_ids = stmt
        .query_map(params![worker_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for task_id in &task_ids {
        conn.execute(
            "UPDATE xin_tasks
             SET status = 'stale', lease_owner = NULL, lease_expires_at = NULL, updated_at = ?1
             WHERE id = ?2 AND lease_owner = ?3 AND status = 'running' AND COALESCE(manual_claim, 0) = 0",
            params![now.to_rfc3339(), task_id, worker_id],
        )
        .context("Failed to release xin task")?;
        if let Some(lineage) = load_task_lineage(conn, task_id)? {
            insert_task_event(
                conn,
                &workspace_id(config),
                task_id,
                lineage,
                "xin.task.stale",
                Some("stale"),
                Some(serde_json::json!({ "released_from": worker_id }).to_string()).as_deref(),
            )?;
        }
    }
    conn.execute("DELETE FROM xin_workers WHERE worker_id = ?1", params![worker_id])
        .context("Failed to delete xin worker row")?;
    Ok(WorkerRelease {
        steps,
        tasks: task_ids.len(),
    })
}
