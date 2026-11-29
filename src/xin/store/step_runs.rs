//! `xin_step_runs`: one row per claimed attempt of a goal step.

use super::connection::with_connection;
use super::rows::{parse_rfc3339, sql_err, stored_task_output};
use crate::config::Config;
use crate::xin::types::XinStepRun;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};

/// Characters of the redacted output kept on a run row.
const OUTPUT_EXCERPT_CHARS: usize = 400;

/// Terminal state of a step run row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StepRunEnd {
    Completed,
    Failed,
    /// The lease expired while the attempt ran.
    Lost,
    /// A retry, skip or goal cancel revoked the attempt.
    Cancelled,
}

impl StepRunEnd {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Lost => "lost",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Run id of one attempt (`xin:{step_id}:{epoch}`).
pub(super) fn step_run_id(step_id: &str, epoch: u64) -> String {
    format!("xin:{step_id}:{epoch}")
}

/// Session key of a goal step (`xin:goal:{goal_id}:{step_id}`), shared by
/// every attempt of the step.
pub(super) fn step_session_key(goal_id: &str, step_id: &str) -> String {
    format!("xin:goal:{goal_id}:{step_id}")
}

/// Record a newly claimed attempt. An earlier attempt of the step still marked
/// `running` lost its lease (this claim took over an expired one) and is
/// closed as `lost` first.
pub(super) fn open_step_run(conn: &Connection, step_id: &str, epoch: u64, now: DateTime<Utc>) -> Result<()> {
    close_running_step_runs(conn, step_id, StepRunEnd::Lost, now)?;
    let (goal_id, provider, model): (String, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT s.goal_id, COALESCE(s.provider, g.default_provider), COALESCE(s.model, g.default_model)
               FROM xin_steps s JOIN xin_goals g ON g.id = s.goal_id WHERE s.id = ?1",
            params![step_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .context("Failed to read xin step for its run row")?;
    conn.execute(
        "INSERT INTO xin_step_runs (step_id, goal_id, lease_epoch, run_id, session_key, provider, model, started_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            step_id,
            goal_id,
            i64::try_from(epoch).unwrap_or(i64::MAX),
            step_run_id(step_id, epoch),
            step_session_key(&goal_id, step_id),
            provider,
            model,
            now.to_rfc3339(),
        ],
    )
    .context("Failed to insert xin step run")?;
    Ok(())
}

fn finish_row(
    conn: &Connection,
    row_id: i64,
    started_at: &str,
    end: StepRunEnd,
    now: DateTime<Utc>,
    output: Option<&str>,
) -> Result<()> {
    let duration_ms = parse_rfc3339(started_at).map_or(0, |started| (now - started).num_milliseconds());
    let excerpt = output.map(|text| {
        stored_task_output(text)
            .chars()
            .take(OUTPUT_EXCERPT_CHARS)
            .collect::<String>()
    });
    conn.execute(
        "UPDATE xin_step_runs SET status = ?1, finished_at = ?2, duration_ms = ?3, output_excerpt = ?4
         WHERE id = ?5 AND status = 'running'",
        params![end.as_str(), now.to_rfc3339(), duration_ms, excerpt, row_id],
    )
    .context("Failed to finish xin step run")?;
    Ok(())
}

/// Close the run row of the exact attempt `epoch`.
pub(super) fn close_step_run(
    conn: &Connection,
    step_id: &str,
    epoch: u64,
    end: StepRunEnd,
    now: DateTime<Utc>,
    output: Option<&str>,
) -> Result<()> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, started_at FROM xin_step_runs WHERE step_id = ?1 AND lease_epoch = ?2 AND status = 'running'",
            params![step_id, i64::try_from(epoch).unwrap_or(i64::MAX)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match row {
        Some((row_id, started_at)) => finish_row(conn, row_id, &started_at, end, now, output),
        None => Ok(()),
    }
}

/// Close every run row of the step still marked `running`.
pub(super) fn close_running_step_runs(
    conn: &Connection,
    step_id: &str,
    end: StepRunEnd,
    now: DateTime<Utc>,
) -> Result<()> {
    let mut stmt =
        conn.prepare("SELECT id, started_at FROM xin_step_runs WHERE step_id = ?1 AND status = 'running'")?;
    let rows = stmt
        .query_map(params![step_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for (row_id, started_at) in rows {
        finish_row(conn, row_id, &started_at, end, now, None)?;
    }
    Ok(())
}

fn map_step_run_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<XinStepRun> {
    let started_raw: String = row.get(8)?;
    let finished_raw: Option<String> = row.get(9)?;
    Ok(XinStepRun {
        id: row.get(0)?,
        step_id: row.get(1)?,
        goal_id: row.get(2)?,
        lease_epoch: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
        run_id: row.get(4)?,
        session_key: row.get(5)?,
        provider: row.get(6)?,
        model: row.get(7)?,
        started_at: parse_rfc3339(&started_raw).map_err(sql_err)?,
        finished_at: match finished_raw {
            Some(raw) => Some(parse_rfc3339(&raw).map_err(sql_err)?),
            None => None,
        },
        status: row.get(10)?,
        duration_ms: row.get(11)?,
        output_excerpt: row.get(12)?,
    })
}

const SELECT_STEP_RUN_COLUMNS: &str = "SELECT id, step_id, goal_id, lease_epoch, run_id, session_key, provider, model,
            started_at, finished_at, status, duration_ms, output_excerpt
     FROM xin_step_runs";

/// Every attempt of one step, oldest first.
pub(crate) fn list_step_runs(config: &Config, step_id: &str) -> Result<Vec<XinStepRun>> {
    with_connection(config, |conn| {
        let sql = format!("{SELECT_STEP_RUN_COLUMNS} WHERE step_id = ?1 ORDER BY id ASC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![step_id], map_step_run_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    })
}

/// Every attempt of every step of one goal, in start order.
pub(crate) fn list_goal_step_runs(config: &Config, goal_id: &str) -> Result<Vec<XinStepRun>> {
    with_connection(config, |conn| {
        let sql = format!("{SELECT_STEP_RUN_COLUMNS} WHERE goal_id = ?1 ORDER BY id ASC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![goal_id], map_step_run_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    })
}
