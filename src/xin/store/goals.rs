//! Goals: creation with their initial step graph, reads, control (pause,
//! resume, cancel, remove), result bookkeeping and lifecycle events.

use super::JobLookupError;
use super::connection::{authoritative_now, with_connection, with_immediate_connection};
use super::graph::{plan_steps, roll_up_goal};
use super::rows::{TaskLineage, insert_task_event, parse_rfc3339, sql_err, stored_origin, workspace_id};
use super::step_runs::{StepRunEnd, close_running_step_runs};
use super::steps::insert_planned_steps;
use crate::config::Config;
use crate::cron::{JobCreator, ScheduledDeliver};
use crate::security::agent_level::CreatorStamp;
use crate::tools::execution::JobOrigin;
use crate::xin::types::{GoalStatus, NewXinGoal, TaskKind, TaskPriority, XinGoal};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

const SELECT_GOAL_COLUMNS: &str = "SELECT id, owner_id, topic_id, parent_task_id, source_message_event_id,
            origin_session_key, origin_run_id, name, description, kind, status, priority,
            steps_completed, steps_failed, steps_total, default_provider, default_model, deliver,
            result_recorded_at, created_at, updated_at, completed_at, final_output, enabled, origin
     FROM xin_goals";

/// Insert a goal and (optionally) its initial steps in a single transaction.
///
/// The goal records no creator and so runs as [`JobOrigin::Unattributed`];
/// entry points that know who created it use [`add_goal_with_origin`].
#[cfg(test)]
pub fn add_goal(config: &Config, new: &NewXinGoal) -> Result<XinGoal> {
    add_goal_with_origin(config, new, &JobOrigin::Unattributed)
}

/// Insert a goal created by `origin` (CRON-ORIGIN); every step of it runs
/// under that origin. It records no operator creator.
#[cfg(test)]
pub fn add_goal_with_origin(config: &Config, new: &NewXinGoal, origin: &JobOrigin) -> Result<XinGoal> {
    add_goal_with_creator_stamp(config, new, origin, JobCreator::AgentTool, &CreatorStamp::default())
}

/// Insert a goal created by `origin`, recording which surface created it
/// (`created_via`: only `prx xin` passes [`JobCreator::OperatorCli`]) and the
/// creating call's level and agent.
///
/// The goal, all initial steps and all their dependency edges are written in
/// one transaction. An invalid step graph (unknown or self dependency, cycle,
/// duplicate or invalid key) fails the whole call and writes nothing.
pub fn add_goal_with_creator_stamp(
    config: &Config,
    new: &NewXinGoal,
    origin: &JobOrigin,
    created_via: JobCreator,
    creator: &CreatorStamp,
) -> Result<XinGoal> {
    let goal_id = Uuid::new_v4().to_string();
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        insert_goal_rows(conn, config, &goal_id, new, origin, (created_via, creator), now)?;
        load_goal(conn, &goal_id)
    })
}

/// Insert a goal, its initial steps with their edges, and the lifecycle
/// events inside the caller's transaction.
fn insert_goal_rows(
    conn: &Connection,
    config: &Config,
    goal_id: &str,
    new: &NewXinGoal,
    origin: &JobOrigin,
    (created_via, creator): (JobCreator, &CreatorStamp),
    now: DateTime<Utc>,
) -> Result<()> {
    let planned = plan_steps(&[], &[], &new.initial_steps)?;
    let steps_total = u32::try_from(planned.len()).unwrap_or(u32::MAX);
    let origin = origin.to_stored()?;
    conn.execute(
        "INSERT INTO xin_goals (
                id, owner_id, topic_id, parent_task_id, source_message_event_id,
                origin_session_key, origin_run_id, name, description, kind, status, priority,
                steps_completed, steps_failed, steps_total, default_provider, default_model, deliver,
                created_at, updated_at, enabled, origin, creator_level, creator_agent, created_via
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9, ?10, 'pending', ?11,
                0, 0, ?12, ?13, ?14, ?15,
                ?16, ?16, 1, ?17, ?18, ?19, ?20
             )",
        params![
            goal_id,
            new.owner_id,
            new.topic_id,
            new.parent_task_id,
            new.source_message_event_id,
            new.origin_link.session_key,
            new.origin_link.run_id,
            new.name,
            new.description,
            new.kind.as_str(),
            new.priority.as_i32(),
            i64::from(steps_total),
            new.default_provider,
            new.default_model,
            new.deliver.as_str(),
            now.to_rfc3339(),
            origin,
            creator.level_column(),
            creator.agent.as_deref(),
            created_via.as_str(),
        ],
    )
    .context("Failed to insert xin goal")?;

    insert_task_event(
        conn,
        &workspace_id(config),
        goal_id,
        TaskLineage {
            owner_id: new.owner_id.clone(),
            topic_id: new.topic_id.clone(),
            parent_task_id: new.parent_task_id.clone(),
            source_message_event_id: new.source_message_event_id.clone(),
            status: Some("pending".to_string()),
        },
        "xin.goal.created",
        Some("pending"),
        Some(
            serde_json::json!({
                "name": new.name,
                "kind": new.kind.as_str(),
                "steps_total": steps_total,
                "deliver": new.deliver.as_str(),
            })
            .to_string(),
        )
        .as_deref(),
    )?;
    insert_planned_steps(conn, config, goal_id, &new.initial_steps, &planned, now)?;
    roll_up_goal(conn, config, goal_id, now, "add")
}

fn load_goal(conn: &Connection, goal_id: &str) -> Result<XinGoal> {
    let sql = format!("{SELECT_GOAL_COLUMNS} WHERE id = ?1");
    conn.query_row(&sql, params![goal_id], map_goal_row)
        .optional()?
        .ok_or_else(|| JobLookupError::Goal(goal_id.to_owned()).into())
}

/// Retrieve a goal by ID.
pub fn get_goal(config: &Config, goal_id: &str) -> Result<XinGoal> {
    with_connection(config, |conn| load_goal(conn, goal_id))
}

/// List all goals ordered by priority DESC then creation time.
pub fn list_goals(config: &Config) -> Result<Vec<XinGoal>> {
    with_connection(config, |conn| {
        let sql = format!("{SELECT_GOAL_COLUMNS} ORDER BY priority DESC, created_at ASC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_goal_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    })
}

/// Goals that reached `completed` or `failed` and whose result has not been
/// recorded yet, oldest finish first.
pub(crate) fn goals_with_pending_result(config: &Config) -> Result<Vec<XinGoal>> {
    with_connection(config, |conn| {
        let sql = format!(
            "{SELECT_GOAL_COLUMNS} WHERE status IN ('completed', 'failed') AND result_recorded_at IS NULL
             ORDER BY completed_at ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_goal_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    })
}

/// Mark the result of a finished goal as recorded. Returns `false` when the
/// goal is gone, not finished, or already marked.
pub(crate) fn mark_goal_result_recorded(
    config: &Config,
    goal_id: &str,
    deliver: ScheduledDeliver,
    delivered: bool,
) -> Result<bool> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let changed = conn.execute(
            "UPDATE xin_goals SET result_recorded_at = ?1, updated_at = ?1
             WHERE id = ?2 AND status IN ('completed', 'failed') AND result_recorded_at IS NULL",
            params![now.to_rfc3339(), goal_id],
        )?;
        if changed > 0 {
            emit_goal_event_with_payload(
                conn,
                config,
                goal_id,
                "xin.goal.result_recorded",
                None,
                Some(&serde_json::json!({ "deliver": deliver.as_str(), "delivered": delivered })),
            )?;
        }
        Ok(changed > 0)
    })
}

pub fn pause_goal(config: &Config, goal_id: &str) -> Result<XinGoal> {
    set_goal_control_state(config, goal_id, "pause")
}

pub fn resume_goal(config: &Config, goal_id: &str) -> Result<XinGoal> {
    set_goal_control_state(config, goal_id, "resume")
}

pub fn cancel_goal(config: &Config, goal_id: &str) -> Result<XinGoal> {
    set_goal_control_state(config, goal_id, "cancel")
}

fn set_goal_control_state(config: &Config, goal_id: &str, action: &str) -> Result<XinGoal> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let exists = conn
            .query_row("SELECT 1 FROM xin_goals WHERE id = ?1", params![goal_id], |_| Ok(()))
            .optional()?
            .is_some();
        if !exists {
            return Err(JobLookupError::Goal(goal_id.to_owned()).into());
        }
        match action {
            "pause" => {
                conn.execute(
                    "UPDATE xin_goals SET version = version + 1, enabled = 0, updated_at = ?1 WHERE id = ?2",
                    params![now.to_rfc3339(), goal_id],
                )?;
            }
            "resume" => {
                conn.execute(
                    "UPDATE xin_goals
                     SET version = version + 1, enabled = 1,
                         status = CASE
                             WHEN status = 'cancelled' AND steps_completed = 0 THEN 'pending'
                             WHEN status = 'cancelled' THEN 'running'
                             ELSE status
                         END,
                         completed_at = CASE WHEN status = 'cancelled' THEN NULL ELSE completed_at END,
                         updated_at = ?1
                     WHERE id = ?2",
                    params![now.to_rfc3339(), goal_id],
                )?;
                // A goal cancelled with nothing left to run finishes at once.
                roll_up_goal(conn, config, goal_id, now, "resume")?;
            }
            "cancel" => {
                conn.execute(
                    "UPDATE xin_goals
                     SET version = version + 1, enabled = 0, status = 'cancelled', completed_at = ?1, updated_at = ?1
                     WHERE id = ?2",
                    params![now.to_rfc3339(), goal_id],
                )?;
                let mut stmt =
                    conn.prepare("SELECT id FROM xin_steps WHERE goal_id = ?1 AND status IN ('claimed', 'running')")?;
                let held = stmt
                    .query_map(params![goal_id], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                for step_id in &held {
                    close_running_step_runs(conn, step_id, StepRunEnd::Cancelled, now)?;
                }
                conn.execute(
                    "UPDATE xin_steps
                     SET status = 'stale', lease_owner = NULL, lease_expires_at = NULL, last_heartbeat_at = NULL,
                         updated_at = ?1
                     WHERE goal_id = ?2 AND status IN ('claimed', 'running')",
                    params![now.to_rfc3339(), goal_id],
                )?;
            }
            _ => anyhow::bail!("Unsupported Xin goal control action '{action}'"),
        }
        let event_type = match action {
            "pause" => "xin.goal.paused",
            "resume" => "xin.goal.resumed",
            "cancel" => "xin.goal.cancelled",
            _ => anyhow::bail!("Unsupported Xin goal control action '{action}'"),
        };
        let status: String = conn.query_row("SELECT status FROM xin_goals WHERE id = ?1", params![goal_id], |row| {
            row.get(0)
        })?;
        emit_goal_event_with_payload(conn, config, goal_id, event_type, Some(&status), None)?;
        load_goal(conn, goal_id)
    })
}

pub fn remove_goal(config: &Config, goal_id: &str) -> Result<()> {
    let changed = with_immediate_connection(config, |conn| {
        if conn
            .query_row("SELECT 1 FROM xin_goals WHERE id = ?1", params![goal_id], |_| Ok(()))
            .optional()?
            .is_none()
        {
            return Ok(0);
        }
        emit_goal_event_with_payload(conn, config, goal_id, "xin.goal.removed", None, None)?;
        conn.execute("DELETE FROM xin_goals WHERE id = ?1", params![goal_id])
            .context("Failed to delete xin goal")
    })?;
    if changed == 0 {
        return Err(JobLookupError::Goal(goal_id.to_owned()).into());
    }
    Ok(())
}

/// Retain the retirement reason in the goal's existing lifecycle stream.
pub(crate) fn record_retired_goal(conn: &Connection, config: &Config, goal_id: &str) -> Result<()> {
    let lineage = load_goal_lineage(conn, goal_id)?.context("retired goal missing")?;
    insert_task_event(
        conn,
        &workspace_id(config),
        goal_id,
        lineage,
        "goal.paused",
        Some("retired"),
        Some(r#"{"reason":"retired"}"#),
    )
}

/// Emit a lifecycle event into a goal's stream (`task_id` = goal id).
pub(super) fn emit_goal_event_with_payload(
    conn: &Connection,
    config: &Config,
    goal_id: &str,
    event_type: &str,
    status: Option<&str>,
    payload: Option<&serde_json::Value>,
) -> Result<()> {
    let Some(lineage) = load_goal_lineage(conn, goal_id)? else {
        return Ok(());
    };
    let payload = payload.map(serde_json::Value::to_string);
    insert_task_event(
        conn,
        &workspace_id(config),
        goal_id,
        lineage,
        event_type,
        status,
        payload.as_deref(),
    )
}

pub(super) fn load_goal_lineage(conn: &Connection, goal_id: &str) -> Result<Option<TaskLineage>> {
    let mut stmt = conn.prepare(
        "SELECT owner_id, topic_id, parent_task_id, source_message_event_id, status
         FROM xin_goals WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![goal_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    Ok(Some(TaskLineage {
        owner_id: row.get(0)?,
        topic_id: row.get(1)?,
        parent_task_id: row.get(2)?,
        source_message_event_id: row.get(3)?,
        status: row.get(4)?,
    }))
}

fn optional_time(raw: Option<String>) -> rusqlite::Result<Option<DateTime<Utc>>> {
    raw.map(|raw| parse_rfc3339(&raw).map_err(sql_err)).transpose()
}

fn map_goal_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<XinGoal> {
    let kind = TaskKind::from_str_lossy(&row.get::<_, String>(9)?);
    let created_at_raw: String = row.get(19)?;
    let updated_at_raw: String = row.get(20)?;
    Ok(XinGoal {
        id: row.get(0)?,
        owner_id: row.get(1)?,
        topic_id: row.get(2)?,
        parent_task_id: row.get(3)?,
        source_message_event_id: row.get(4)?,
        origin_session_key: row.get(5)?,
        origin_run_id: row.get(6)?,
        name: row.get(7)?,
        description: row.get(8)?,
        kind: kind.clone(),
        status: GoalStatus::from_str_lossy(&row.get::<_, String>(10)?),
        priority: TaskPriority::from_i32(row.get(11)?),
        steps_completed: u32::try_from(row.get::<_, i64>(12)?).unwrap_or(0),
        steps_failed: u32::try_from(row.get::<_, i64>(13)?).unwrap_or(0),
        steps_total: u32::try_from(row.get::<_, i64>(14)?).unwrap_or(0),
        default_provider: row.get(15)?,
        default_model: row.get(16)?,
        deliver: ScheduledDeliver::parse(&row.get::<_, String>(17)?),
        result_recorded_at: optional_time(row.get(18)?)?,
        created_at: parse_rfc3339(&created_at_raw).map_err(sql_err)?,
        updated_at: parse_rfc3339(&updated_at_raw).map_err(sql_err)?,
        completed_at: optional_time(row.get(21)?)?,
        final_output: row.get(22)?,
        enabled: row.get::<_, i64>(23)? != 0,
        origin: stored_origin(row.get::<_, Option<String>>(24)?.as_deref(), &kind),
    })
}

/// A step runs against the goal revision; edits to steps advance that goal.
pub fn task_revision(config: &Config, id: &str) -> Result<u64> {
    with_connection(config, |conn| {
        Ok(u64::try_from(conn.query_row("SELECT version FROM xin_tasks WHERE id=?1 UNION ALL SELECT g.version FROM xin_steps s JOIN xin_goals g ON g.id=s.goal_id WHERE s.id=?1 UNION ALL SELECT version FROM xin_goals WHERE id=?1 LIMIT 1", [id], |r| r.get::<_, i64>(0))?)?)
    })
}
