//! The Xin work one session created: what `prx chat --message` waits for.

use super::connection::with_connection;
use crate::config::Config;
use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::params;

/// Whether a member of the wait set is a goal or a one-off task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OriginWorkKind {
    Goal,
    Task,
}

/// One goal or one-off task created by a session, with how far it got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OriginWork {
    pub(crate) kind: OriginWorkKind,
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) status: String,
    /// A goal is finished when it is cancelled, or completed or failed with
    /// its result recorded; a task when it is completed, failed or cancelled.
    pub(crate) finished: bool,
    /// Goal step counters (`completed` counts skipped steps); 0 for a task.
    pub(crate) steps_completed: u32,
    pub(crate) steps_total: u32,
}

/// Every goal and every one-off user task whose origin session is `session_key`
/// and that was created at or after `since`. Recurring tasks are never part of
/// it: they do not finish.
pub(crate) fn origin_work(config: &Config, session_key: &str, since: DateTime<Utc>) -> Result<Vec<OriginWork>> {
    with_connection(config, |conn| {
        let since = since.to_rfc3339();
        let mut work = Vec::new();
        let mut goals = conn.prepare(
            "SELECT id, name, status,
                    status = 'cancelled' OR (status IN ('completed', 'failed') AND result_recorded_at IS NOT NULL),
                    steps_completed, steps_total
             FROM xin_goals WHERE origin_session_key = ?1 AND created_at >= ?2 ORDER BY created_at ASC",
        )?;
        let rows = goals.query_map(params![session_key, since], |row| {
            Ok(OriginWork {
                kind: OriginWorkKind::Goal,
                id: row.get(0)?,
                name: row.get(1)?,
                status: row.get(2)?,
                finished: row.get(3)?,
                steps_completed: u32::try_from(row.get::<_, i64>(4)?).unwrap_or(0),
                steps_total: u32::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
            })
        })?;
        for row in rows {
            work.push(row?);
        }
        let mut tasks = conn.prepare(
            "SELECT id, name, status, status IN ('completed', 'failed', 'cancelled')
             FROM xin_tasks
             WHERE origin_session_key = ?1 AND created_at >= ?2 AND recurring = 0 AND kind = 'user'
             ORDER BY created_at ASC",
        )?;
        let rows = tasks.query_map(params![session_key, since], |row| {
            Ok(OriginWork {
                kind: OriginWorkKind::Task,
                id: row.get(0)?,
                name: row.get(1)?,
                status: row.get(2)?,
                finished: row.get(3)?,
                steps_completed: 0,
                steps_total: 0,
            })
        })?;
        for row in rows {
            work.push(row?);
        }
        Ok(work)
    })
}
