//! Goal steps: creation with dependency edges, readiness, the lease-fenced
//! claim and commit, retry with backoff, skip and remove.

use super::JobLookupError;
use super::connection::{authoritative_now, with_connection, with_immediate_connection};
use super::goals::{emit_goal_event_with_payload, load_goal_lineage};
use super::graph::{
    GOAL_OPEN_AND_DEPENDENCIES_SATISFIED, PlannedStep, load_graph, plan_steps, retry_backoff_secs, roll_up_goal,
};
use super::rows::{insert_task_event, parse_rfc3339, sql_err, stored_task_output, workspace_id};
use super::step_runs::{StepRunEnd, close_running_step_runs, close_step_run, open_step_run};
use crate::config::Config;
use crate::cron::JobCreator;
use crate::security::agent_level::CreatorStamp;
use crate::xin::types::{ExecutionMode, NewXinStep, StepStatus, XinStep, default_lease_ttl_secs};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashSet, VecDeque};

pub(super) const SELECT_STEP_COLUMNS: &str = "SELECT id, goal_id, key, position, name, description, status,
            execution_mode, payload, provider, model, lease_owner, lease_epoch, lease_expires_at,
            last_heartbeat_at, checkpoint_json, lease_ttl_secs, attempts, max_attempts, retry_backoff_secs,
            not_before, created_at, updated_at, started_at, completed_at, last_output, approval_grant_json
     FROM xin_steps";

/// Exact Xin lease generation. Reusing the same worker id after expiry creates
/// a distinct epoch; renewal extends expiry without changing that generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct XinStepLease {
    pub(crate) worker_id: String,
    pub(crate) epoch: u64,
    pub(crate) expires_at: DateTime<Utc>,
}

/// Result of [`retry_step`]: the retried step and every step it reset (the
/// step itself and its descendants that were not already pending).
#[derive(Debug, Clone)]
pub struct XinStepRetry {
    pub step: XinStep,
    pub reset: Vec<String>,
}

fn epoch_param(epoch: u64) -> i64 {
    i64::try_from(epoch).unwrap_or(i64::MAX)
}

/// `now + secs`, saturating at the latest representable instant.
fn plus_secs(now: DateTime<Utc>, secs: u64) -> DateTime<Utc> {
    chrono::TimeDelta::try_seconds(i64::try_from(secs).unwrap_or(i64::MAX))
        .and_then(|delta| now.checked_add_signed(delta))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

fn optional_time(raw: Option<String>) -> rusqlite::Result<Option<DateTime<Utc>>> {
    raw.map(|raw| parse_rfc3339(&raw).map_err(sql_err)).transpose()
}

pub(super) fn map_step_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<XinStep> {
    let created_at_raw: String = row.get(21)?;
    let updated_at_raw: String = row.get(22)?;
    Ok(XinStep {
        id: row.get(0)?,
        goal_id: row.get(1)?,
        key: row.get(2)?,
        position: u32::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
        depends_on: Vec::new(),
        name: row.get(4)?,
        description: row.get(5)?,
        status: StepStatus::from_str_lossy(&row.get::<_, String>(6)?),
        execution_mode: ExecutionMode::from_str_lossy(&row.get::<_, String>(7)?),
        payload: row.get(8)?,
        provider: row.get(9)?,
        model: row.get(10)?,
        lease_owner: row.get(11)?,
        lease_epoch: u64::try_from(row.get::<_, i64>(12)?).unwrap_or(0),
        lease_expires_at: optional_time(row.get(13)?)?,
        last_heartbeat_at: optional_time(row.get(14)?)?,
        checkpoint_json: row.get(15)?,
        lease_ttl_secs: u64::try_from(row.get::<_, i64>(16)?).unwrap_or(0),
        attempts: u32::try_from(row.get::<_, i64>(17)?).unwrap_or(0),
        max_attempts: row
            .get::<_, Option<i64>>(18)?
            .and_then(|value| u32::try_from(value).ok()),
        retry_backoff_secs: row
            .get::<_, Option<i64>>(19)?
            .and_then(|value| u64::try_from(value).ok()),
        not_before: optional_time(row.get(20)?)?,
        created_at: parse_rfc3339(&created_at_raw).map_err(sql_err)?,
        updated_at: parse_rfc3339(&updated_at_raw).map_err(sql_err)?,
        started_at: optional_time(row.get(23)?)?,
        completed_at: optional_time(row.get(24)?)?,
        last_output: row.get(25)?,
        approval_grant_json: row.get(26)?,
    })
}

/// Fill each step's `depends_on` (dependency ids in position order).
fn fill_dependencies(conn: &Connection, steps: &mut [XinStep]) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT d.depends_on FROM xin_step_deps AS d JOIN xin_steps AS p ON p.id = d.depends_on
         WHERE d.step_id = ?1 ORDER BY p.position ASC",
    )?;
    for step in steps.iter_mut() {
        step.depends_on = stmt
            .query_map(params![step.id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
    }
    Ok(())
}

fn query_steps(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<Vec<XinStep>> {
    let mut stmt = conn.prepare(sql)?;
    let mut steps = stmt
        .query_map(params, map_step_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    fill_dependencies(conn, &mut steps)?;
    Ok(steps)
}

fn load_step(conn: &Connection, step_id: &str) -> Result<XinStep> {
    let sql = format!("{SELECT_STEP_COLUMNS} WHERE id = ?1");
    query_steps(conn, &sql, params![step_id])?
        .into_iter()
        .next()
        .ok_or_else(|| JobLookupError::Step(step_id.to_owned()).into())
}

/// Emit a lifecycle event for a step into its goal's stream.
fn emit_step_event(
    conn: &Connection,
    config: &Config,
    step_id: &str,
    event_type: &str,
    status: Option<&str>,
    payload: &serde_json::Value,
) -> Result<()> {
    let goal_id: Option<String> = conn
        .query_row("SELECT goal_id FROM xin_steps WHERE id = ?1", params![step_id], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(goal_id) = goal_id else {
        return Ok(());
    };
    let Some(lineage) = load_goal_lineage(conn, &goal_id)? else {
        return Ok(());
    };
    insert_task_event(
        conn,
        &workspace_id(config),
        &goal_id,
        lineage,
        event_type,
        status,
        Some(payload.to_string()).as_deref(),
    )
}

fn lease_payload(step_id: &str, lease: &XinStepLease) -> serde_json::Value {
    serde_json::json!({
        "step_id": step_id,
        "lease_owner": lease.worker_id,
        "lease_epoch": lease.epoch,
    })
}

/// Insert planned steps, their edges and their `xin.step.created` events
/// inside the caller's transaction.
pub(super) fn insert_planned_steps(
    conn: &Connection,
    config: &Config,
    goal_id: &str,
    new: &[NewXinStep],
    planned: &[PlannedStep],
    now: DateTime<Utc>,
) -> Result<()> {
    for (step, plan) in new.iter().zip(planned) {
        conn.execute(
            "INSERT INTO xin_steps (
                id, goal_id, key, position, name, description, status, execution_mode, payload,
                provider, model, lease_ttl_secs, max_attempts, retry_backoff_secs,
                created_at, updated_at, approval_grant_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14, ?15)",
            params![
                plan.id,
                goal_id,
                plan.key,
                i64::from(plan.position),
                step.name,
                step.description,
                step.execution_mode.as_str(),
                step.payload,
                step.provider,
                step.model,
                i64::try_from(step.lease_ttl_secs).unwrap_or(i64::MAX),
                step.max_attempts.map(i64::from),
                step.retry_backoff_secs
                    .map(|secs| i64::try_from(secs).unwrap_or(i64::MAX)),
                now.to_rfc3339(),
                step.approval_grant_json,
            ],
        )
        .context("Failed to insert xin step")?;
    }
    for plan in planned {
        for dep in &plan.depends_on {
            conn.execute(
                "INSERT OR IGNORE INTO xin_step_deps (goal_id, step_id, depends_on) VALUES (?1, ?2, ?3)",
                params![goal_id, plan.id, dep],
            )
            .context("Failed to insert xin step dependency")?;
        }
    }
    for plan in planned {
        emit_step_event(
            conn,
            config,
            &plan.id,
            "xin.step.created",
            Some("pending"),
            &serde_json::json!({
                "step_id": plan.id,
                "key": plan.key,
                "position": plan.position,
                "depends_on": plan.depends_on_keys,
            }),
        )?;
    }
    Ok(())
}

/// Append a step as the operator (`prx xin`): the goal is re-recorded as the
/// operator's (`created_via = operator_cli`, no stored level).
pub fn add_step(config: &Config, goal_id: &str, step: &NewXinStep) -> Result<XinStep> {
    add_step_with_creator_stamp(config, goal_id, step, JobCreator::OperatorCli, &CreatorStamp::default())
}

/// [`add_step`] re-recording the adding surface and the call's level and
/// agent on the goal: a new step rewrites what the goal runs (V7). The key,
/// dependencies and cycle check are validated in the same transaction; an
/// invalid step writes nothing.
pub fn add_step_with_creator_stamp(
    config: &Config,
    goal_id: &str,
    step: &NewXinStep,
    created_via: JobCreator,
    creator: &CreatorStamp,
) -> Result<XinStep> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        if conn
            .query_row("SELECT 1 FROM xin_goals WHERE id = ?1", params![goal_id], |_| Ok(()))
            .optional()?
            .is_none()
        {
            return Err(JobLookupError::Goal(goal_id.to_owned()).into());
        }
        let (nodes, edges) = load_graph(conn, goal_id)?;
        let planned = plan_steps(&nodes, &edges, std::slice::from_ref(step))?;
        insert_planned_steps(conn, config, goal_id, std::slice::from_ref(step), &planned, now)?;
        conn.execute(
            "UPDATE xin_goals
             SET version = version + 1, updated_at = ?1,
                 creator_level = CASE WHEN substr(creator_agent,1,2)='n:' THEN creator_level ELSE ?3 END,
                 creator_agent = CASE WHEN substr(creator_agent,1,2)='n:' THEN creator_agent ELSE ?4 END,
                 created_via = ?5
             WHERE id = ?2",
            params![
                now.to_rfc3339(),
                goal_id,
                creator.level_column(),
                creator.agent.as_deref(),
                created_via.as_str()
            ],
        )
        .context("Failed to record the xin goal's step writer")?;
        roll_up_goal(conn, config, goal_id, now, "add")?;
        let step_id = planned
            .first()
            .map(|plan| plan.id.clone())
            .context("planned xin step missing")?;
        load_step(conn, &step_id)
    })
}

/// Retrieve a single step by ID.
pub fn get_step(config: &Config, step_id: &str) -> Result<XinStep> {
    with_connection(config, |conn| load_step(conn, step_id))
}

/// List a goal's steps in position order.
pub fn list_steps(config: &Config, goal_id: &str) -> Result<Vec<XinStep>> {
    with_connection(config, |conn| {
        let sql = format!("{SELECT_STEP_COLUMNS} WHERE goal_id = ?1 ORDER BY position ASC");
        query_steps(conn, &sql, params![goal_id])
    })
}

/// Every ready step across all goals: `pending` or `stale`, past its backoff,
/// in an enabled pending or running goal, with every dependency completed or
/// skipped. Ordered by goal priority, goal age and position; no batch cap.
pub fn ready_steps(config: &Config, now: DateTime<Utc>) -> Result<Vec<XinStep>> {
    with_connection(config, |conn| {
        let sql = format!(
            "{SELECT_STEP_COLUMNS}
             WHERE status IN ('pending', 'stale')
               AND COALESCE(manual_claim, 0) = 0
               AND (not_before IS NULL OR not_before <= ?1)
               AND {GOAL_OPEN_AND_DEPENDENCIES_SATISFIED}
             ORDER BY (SELECT priority FROM xin_goals WHERE id = xin_steps.goal_id) DESC,
                      (SELECT created_at FROM xin_goals WHERE id = xin_steps.goal_id) ASC,
                      position ASC"
        );
        query_steps(conn, &sql, params![now.to_rfc3339()])
    })
}

/// Resolve the effective lease TTL for a step, in priority order:
/// 1. the caller-supplied `ttl_secs` (when non-zero),
/// 2. the per-step persisted `lease_ttl_secs` (when non-zero),
/// 3. the per-execution-mode default.
const fn effective_lease_ttl(mode: &ExecutionMode, persisted_ttl: u64, ttl_secs: u64) -> u64 {
    if ttl_secs != 0 {
        ttl_secs
    } else if persisted_ttl != 0 {
        persisted_ttl
    } else {
        default_lease_ttl_secs(mode)
    }
}

/// Read a step's `(execution_mode, lease_ttl_secs)` for TTL resolution.
fn step_lease_params(conn: &Connection, step_id: &str) -> Result<Option<(ExecutionMode, u64)>> {
    Ok(conn
        .query_row(
            "SELECT execution_mode, lease_ttl_secs FROM xin_steps WHERE id = ?1",
            params![step_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?
        .map(|(mode, ttl)| (ExecutionMode::from_str_lossy(&mode), u64::try_from(ttl).unwrap_or(0))))
}

/// Atomically claim a step for a worker.
///
/// The CAS carries the whole readiness predicate: the goal is enabled and
/// pending or running, every dependency is satisfied, and the step is either
/// free (`pending`/`stale` past its backoff) or held under an expired (or
/// null) lease. On success the step is `claimed` with a fresh lease and epoch,
/// a `running` step-run row is opened, and a pending goal becomes `running`.
pub(crate) fn claim_step_with_lease(
    config: &Config,
    step_id: &str,
    worker_id: &str,
    ttl_secs: u64,
) -> Result<Option<XinStepLease>> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let Some((mode, persisted)) = step_lease_params(conn, step_id)? else {
            return Ok(None);
        };
        let expires = plus_secs(now, effective_lease_ttl(&mode, persisted, ttl_secs));
        let sql = format!(
            "UPDATE xin_steps
             SET status = 'claimed', lease_owner = ?1, lease_expires_at = ?2,
                 lease_epoch = lease_epoch + 1, last_heartbeat_at = ?3, updated_at = ?3
             WHERE id = ?4
               AND lease_epoch < 9223372036854775807
               AND {GOAL_OPEN_AND_DEPENDENCIES_SATISFIED}
               AND (
                 -- A free step is claimable once its retry backoff has passed.
                 (status IN ('pending', 'stale') AND (not_before IS NULL OR not_before <= ?3))
                 -- A still-held step is only claimable once its lease has lapsed.
                 OR (status IN ('claimed', 'running')
                     AND (lease_expires_at IS NULL OR lease_expires_at < ?3))
               )"
        );
        let changed = conn
            .execute(
                &sql,
                params![worker_id, expires.to_rfc3339(), now.to_rfc3339(), step_id],
            )
            .context("Failed to claim xin step")?;
        if changed == 0 {
            return Ok(None);
        }
        let (epoch, goal_id): (i64, String) = conn.query_row(
            "SELECT lease_epoch, goal_id FROM xin_steps WHERE id = ?1 AND lease_owner = ?2",
            params![step_id, worker_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let lease = XinStepLease {
            worker_id: worker_id.to_string(),
            epoch: u64::try_from(epoch).unwrap_or(0),
            expires_at: expires,
        };
        open_step_run(conn, step_id, lease.epoch, now)?;
        emit_step_event(
            conn,
            config,
            step_id,
            "xin.step.claimed",
            Some("claimed"),
            &lease_payload(step_id, &lease),
        )?;
        let started = conn.execute(
            "UPDATE xin_goals SET status = 'running', updated_at = ?1 WHERE id = ?2 AND status = 'pending'",
            params![now.to_rfc3339(), goal_id],
        )?;
        if started > 0 {
            emit_goal_event_with_payload(
                conn,
                config,
                &goal_id,
                "xin.goal.running",
                Some("running"),
                Some(&serde_json::json!({ "step_id": step_id })),
            )?;
        }
        Ok(Some(lease))
    })
}

#[cfg(test)]
pub fn claim_step(config: &Config, step_id: &str, worker_id: &str, ttl_secs: u64) -> Result<bool> {
    Ok(claim_step_with_lease(config, step_id, worker_id, ttl_secs)?.is_some())
}

/// Transition a claimed step to `running` (sets `started_at` on first run).
pub(crate) fn mark_step_running_with_lease(config: &Config, step_id: &str, lease: &XinStepLease) -> Result<bool> {
    let changed = with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let changed = conn
            .execute(
                "UPDATE xin_steps
                 SET status = 'running',
                     started_at = COALESCE(started_at, ?1),
                     last_heartbeat_at = ?1,
                     updated_at = ?1
                 WHERE id = ?2 AND lease_owner = ?3 AND lease_epoch = ?4
                   AND status IN ('claimed', 'running') AND lease_expires_at >= ?1",
                params![now.to_rfc3339(), step_id, lease.worker_id, epoch_param(lease.epoch)],
            )
            .context("Failed to mark xin step running")?;
        if changed > 0 {
            emit_step_event(
                conn,
                config,
                step_id,
                "xin.step.running",
                Some("running"),
                &lease_payload(step_id, lease),
            )?;
        }
        Ok(changed)
    })?;
    Ok(changed > 0)
}

#[cfg(test)]
pub fn mark_step_running(config: &Config, step_id: &str, worker_id: &str) -> Result<bool> {
    let Some(step) = get_step(config, step_id).ok() else {
        return Ok(false);
    };
    let Some(expires_at) = step.lease_expires_at else {
        return Ok(false);
    };
    mark_step_running_with_lease(
        config,
        step_id,
        &XinStepLease {
            worker_id: worker_id.to_string(),
            epoch: step.lease_epoch,
            expires_at,
        },
    )
}

/// Atomically renew a lease. Succeeds only when the caller still owns a
/// non-expired lease. Returns `true` iff the lease was extended.
#[cfg(test)]
pub fn renew_step_lease(config: &Config, step_id: &str, worker_id: &str, ttl_secs: u64) -> Result<bool> {
    Ok(renew_step_lease_with_expiry(config, step_id, worker_id, ttl_secs)?.is_some())
}

/// Renew a lease and return the exact persisted expiry.
#[cfg(test)]
pub fn renew_step_lease_with_expiry(
    config: &Config,
    step_id: &str,
    worker_id: &str,
    ttl_secs: u64,
) -> Result<Option<DateTime<Utc>>> {
    let Some(step) = get_step(config, step_id).ok() else {
        return Ok(None);
    };
    let Some(expires_at) = step.lease_expires_at else {
        return Ok(None);
    };
    Ok(renew_step_lease_generation(
        config,
        step_id,
        &XinStepLease {
            worker_id: worker_id.to_string(),
            epoch: step.lease_epoch,
            expires_at,
        },
        ttl_secs,
    )?
    .map(|lease| lease.expires_at))
}

/// Renew a lease. The claim epoch stays unchanged and remains the mutation
/// fence.
pub(crate) fn renew_step_lease_generation(
    config: &Config,
    step_id: &str,
    lease: &XinStepLease,
    ttl_secs: u64,
) -> Result<Option<XinStepLease>> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let Some((mode, persisted)) = step_lease_params(conn, step_id)? else {
            return Ok(None);
        };
        let expires = plus_secs(now, effective_lease_ttl(&mode, persisted, ttl_secs));
        let changed = conn
            .execute(
                "UPDATE xin_steps
                 SET lease_expires_at = ?1, last_heartbeat_at = ?2, updated_at = ?2
                 WHERE id = ?3 AND lease_owner = ?4
                   AND status IN ('claimed', 'running')
                   AND lease_epoch = ?5 AND lease_expires_at >= ?2",
                params![
                    expires.to_rfc3339(),
                    now.to_rfc3339(),
                    step_id,
                    lease.worker_id,
                    epoch_param(lease.epoch)
                ],
            )
            .context("Failed to renew xin step lease")?;
        Ok((changed > 0).then(|| XinStepLease {
            worker_id: lease.worker_id.clone(),
            epoch: lease.epoch,
            expires_at: expires,
        }))
    })
}

/// Persist a checkpoint only if the exact lease generation is still current.
pub(crate) fn save_step_checkpoint_with_lease(
    config: &Config,
    step_id: &str,
    lease: &XinStepLease,
    checkpoint_json: &str,
) -> Result<bool> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let changed = conn.execute(
            "UPDATE xin_steps SET checkpoint_json = ?1, updated_at = ?2
             WHERE id = ?3 AND lease_owner = ?4 AND lease_epoch = ?5
               AND lease_expires_at >= ?2 AND status IN ('claimed', 'running')",
            params![
                checkpoint_json,
                now.to_rfc3339(),
                step_id,
                lease.worker_id,
                epoch_param(lease.epoch)
            ],
        )?;
        Ok(changed > 0)
    })
}

/// Failed attempts recorded so far, when `lease` still holds the step.
fn fenced_attempt_state(
    conn: &Connection,
    step_id: &str,
    lease: &XinStepLease,
    now: DateTime<Utc>,
) -> Result<Option<(u32, Option<u32>, Option<u64>)>> {
    Ok(conn
        .query_row(
            "SELECT attempts, max_attempts, retry_backoff_secs FROM xin_steps
             WHERE id = ?1 AND lease_owner = ?2 AND lease_epoch = ?3
               AND lease_expires_at >= ?4 AND status IN ('claimed', 'running')",
            params![step_id, lease.worker_id, epoch_param(lease.epoch), now.to_rfc3339()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()?
        .map(|(attempts, max, backoff)| {
            (
                u32::try_from(attempts).unwrap_or(0),
                max.and_then(|value| u32::try_from(value).ok()),
                backoff.and_then(|value| u64::try_from(value).ok()),
            )
        }))
}

/// Complete only the exact lease generation that performed the work, close
/// its run row and roll the goal up, in one transaction.
pub(crate) fn complete_step_with_lease(
    config: &Config,
    step_id: &str,
    lease: &XinStepLease,
    output: &str,
) -> Result<bool> {
    let bounded = stored_task_output(output);
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let Some((attempts, _, _)) = fenced_attempt_state(conn, step_id, lease, now)? else {
            return Ok(false);
        };
        let goal_id: String =
            conn.query_row("SELECT goal_id FROM xin_steps WHERE id = ?1", params![step_id], |row| {
                row.get(0)
            })?;
        conn.execute(
            "UPDATE xin_steps
             SET status = 'completed', completed_at = ?1, last_output = ?2, not_before = NULL,
                 lease_owner = NULL, lease_expires_at = NULL, updated_at = ?1
             WHERE id = ?3 AND lease_owner = ?4 AND lease_epoch = ?5",
            params![
                now.to_rfc3339(),
                bounded,
                step_id,
                lease.worker_id,
                epoch_param(lease.epoch)
            ],
        )?;
        close_step_run(conn, step_id, lease.epoch, StepRunEnd::Completed, now, Some(&bounded))?;
        let mut payload = lease_payload(step_id, lease);
        if let Some(object) = payload.as_object_mut() {
            object.insert("attempt".to_owned(), attempts.saturating_add(1).into());
        }
        emit_step_event(conn, config, step_id, "xin.step.completed", Some("completed"), &payload)?;
        roll_up_goal(conn, config, &goal_id, now, "complete")?;
        Ok(true)
    })
}

/// Record a failed attempt of the exact lease generation that performed it.
///
/// Without `max_attempts` (the default) the step goes back to `pending` and
/// is not claimable before `now + backoff(attempt)` (section 2.5 of the
/// workflow design); nothing is refused and the step keeps being retried. With
/// `max_attempts` set and reached the step is terminally `failed` and the
/// goal is rolled up.
pub(crate) fn fail_step_with_lease(config: &Config, step_id: &str, lease: &XinStepLease, output: &str) -> Result<bool> {
    let bounded = stored_task_output(output);
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let Some((attempts, max_attempts, step_backoff)) = fenced_attempt_state(conn, step_id, lease, now)? else {
            return Ok(false);
        };
        let attempt = attempts.saturating_add(1);
        let terminal = max_attempts.is_some_and(|max| attempt >= max);
        let (status, not_before) = if terminal {
            ("failed", None)
        } else {
            let base = step_backoff.unwrap_or(config.xin.step_retry_backoff_secs);
            let wait = retry_backoff_secs(base, config.xin.step_retry_backoff_max_secs, attempt);
            ("pending", Some(plus_secs(now, wait)))
        };
        conn.execute(
            "UPDATE xin_steps
             SET status = ?1, attempts = ?2, not_before = ?3, last_output = ?4,
                 lease_owner = NULL, lease_expires_at = NULL, updated_at = ?5
             WHERE id = ?6 AND lease_owner = ?7 AND lease_epoch = ?8",
            params![
                status,
                i64::from(attempt),
                not_before.map(|time| time.to_rfc3339()),
                bounded,
                now.to_rfc3339(),
                step_id,
                lease.worker_id,
                epoch_param(lease.epoch)
            ],
        )?;
        close_step_run(conn, step_id, lease.epoch, StepRunEnd::Failed, now, Some(&bounded))?;
        if let Some(retry_at) = not_before {
            let mut payload = lease_payload(step_id, lease);
            if let Some(object) = payload.as_object_mut() {
                object.insert("attempt".to_owned(), attempt.into());
                object.insert("retry_at".to_owned(), retry_at.to_rfc3339().into());
            }
            emit_step_event(
                conn,
                config,
                step_id,
                "xin.step.attempt_failed",
                Some("pending"),
                &payload,
            )?;
        } else {
            emit_step_event(
                conn,
                config,
                step_id,
                "xin.step.failed",
                Some("failed"),
                &serde_json::json!({ "step_id": step_id, "attempts": attempt }),
            )?;
            let goal_id: String =
                conn.query_row("SELECT goal_id FROM xin_steps WHERE id = ?1", params![step_id], |row| {
                    row.get(0)
                })?;
            roll_up_goal(conn, config, &goal_id, now, "fail")?;
        }
        Ok(true)
    })
}

/// Mark a step completed without a lease, recompute the goal's progress and
/// roll it up.
pub fn complete_step(config: &Config, step_id: &str, output: &str) -> Result<()> {
    let bounded = stored_task_output(output);
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let Some(goal_id) = conn
            .query_row("SELECT goal_id FROM xin_steps WHERE id = ?1", params![step_id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
        else {
            return Ok(());
        };
        conn.execute(
            "UPDATE xin_steps
             SET status = 'completed', completed_at = ?1, last_output = ?2, not_before = NULL,
                 lease_owner = NULL, lease_expires_at = NULL, updated_at = ?1
             WHERE id = ?3",
            params![now.to_rfc3339(), bounded, step_id],
        )
        .context("Failed to complete xin step")?;
        close_running_step_runs(conn, step_id, StepRunEnd::Completed, now)?;
        // Without a claim nothing has moved the goal on; do what a claim does.
        conn.execute(
            "UPDATE xin_goals SET status = 'running' WHERE id = ?1 AND status = 'pending'",
            params![goal_id],
        )?;
        emit_step_event(
            conn,
            config,
            step_id,
            "xin.step.completed",
            Some("completed"),
            &serde_json::json!({ "step_id": step_id }),
        )?;
        roll_up_goal(conn, config, &goal_id, now, "complete")
    })
}

/// Record a failed attempt without a lease: the step goes back to `pending`
/// with one more attempt and no backoff.
#[cfg(test)]
pub fn fail_step(config: &Config, step_id: &str, output: &str) -> Result<()> {
    let bounded = stored_task_output(output);
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        conn.execute(
            "UPDATE xin_steps
             SET status = 'pending', attempts = attempts + 1, last_output = ?1,
                 lease_owner = NULL, lease_expires_at = NULL, updated_at = ?2
             WHERE id = ?3",
            params![bounded, now.to_rfc3339(), step_id],
        )
        .context("Failed to reset xin step for retry")?;
        close_running_step_runs(conn, step_id, StepRunEnd::Failed, now)?;
        emit_step_event(
            conn,
            config,
            step_id,
            "xin.step.attempt_failed",
            Some("pending"),
            &serde_json::json!({ "step_id": step_id }),
        )
    })
}

/// Re-run a step and every step that depends on it, directly or not.
///
/// In one transaction the step and each descendant that is not already
/// `pending` go back to `pending` with no attempts, no backoff, no lease and
/// no checkpoint (their last output is kept). A held lease is revoked, so the
/// running attempt drops its execution and its run row reads `cancelled`.
/// The goal is enabled again and rolled up.
pub fn retry_step(config: &Config, step_id: &str) -> Result<XinStepRetry> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let goal_id: String = conn
            .query_row("SELECT goal_id FROM xin_steps WHERE id = ?1", params![step_id], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| JobLookupError::Step(step_id.to_owned()))?;
        let (nodes, edges) = load_graph(conn, &goal_id)?;
        let mut members: HashSet<&str> = HashSet::from([step_id]);
        let mut queue: VecDeque<&str> = VecDeque::from([step_id]);
        while let Some(id) = queue.pop_front() {
            for (dependent, _) in edges.iter().filter(|(_, dep)| dep == id) {
                if members.insert(dependent.as_str()) {
                    queue.push_back(dependent.as_str());
                }
            }
        }
        let mut reset = Vec::new();
        for node in nodes.iter().filter(|node| members.contains(node.id.as_str())) {
            if node.id != step_id && node.status == StepStatus::Pending {
                continue;
            }
            if matches!(node.status, StepStatus::Claimed | StepStatus::Running) {
                close_running_step_runs(conn, &node.id, StepRunEnd::Cancelled, now)?;
            }
            conn.execute(
                "UPDATE xin_steps
                 SET status = 'pending', attempts = 0, not_before = NULL, lease_owner = NULL,
                     lease_expires_at = NULL, last_heartbeat_at = NULL, checkpoint_json = NULL,
                     completed_at = NULL, failure_reported_at = NULL, updated_at = ?1
                 WHERE id = ?2",
                params![now.to_rfc3339(), node.id],
            )?;
            reset.push(node.id.clone());
        }
        conn.execute(
            "UPDATE xin_goals
             SET version = version + 1, enabled = 1, updated_at = ?1,
                 completed_at = CASE WHEN status = 'cancelled' THEN NULL ELSE completed_at END,
                 status = CASE WHEN status = 'cancelled' THEN 'pending' ELSE status END
             WHERE id = ?2",
            params![now.to_rfc3339(), goal_id],
        )?;
        roll_up_goal(conn, config, &goal_id, now, "retry")?;
        emit_step_event(
            conn,
            config,
            step_id,
            "xin.step.retry_requested",
            Some("pending"),
            &serde_json::json!({ "step_id": step_id, "reset": reset }),
        )?;
        Ok(XinStepRetry {
            step: load_step(conn, step_id)?,
            reset,
        })
    })
}

/// Schema tag identifying a typed research execution step inside Xin.
pub const RESEARCH_RUN_STEP_SCHEMA_V1: &str = "research.run.v1";

/// Return `true` when `payload` is a JSON envelope declaring `schema == "research.run.v1"`.
#[must_use]
pub(crate) fn is_research_run_payload(payload: &str) -> bool {
    let trimmed = payload.trim();
    if !trimmed.starts_with('{') {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(trimmed)
        .ok()
        .and_then(|val| val.get("schema").and_then(serde_json::Value::as_str).map(str::to_owned))
        .is_some_and(|schema| schema == RESEARCH_RUN_STEP_SCHEMA_V1)
}

/// Verify that a Xin step status is admissible as a completed research step (explicitly rejecting `skipped`).
pub(crate) fn verify_step_admissible_for_research(step: &XinStep) -> Result<()> {
    if step.status == StepStatus::Skipped {
        anyhow::bail!(
            "SKIPPED_NOT_ADMISSIBLE: research step `{}` was skipped and cannot satisfy required receipts",
            step.id
        );
    }
    if step.status != StepStatus::Completed {
        anyhow::bail!(
            "RECEIPT_INCOMPLETE: research step `{}` has status `{}` (expected `completed`)",
            step.id,
            step.status.as_str()
        );
    }
    Ok(())
}

/// Skip a step: its dependents treat it as satisfied. A held lease is
/// revoked. Skipping a step that is already completed or skipped changes
/// nothing. Research steps (`research.run.v1`) are refused because scheduler
/// `skipped` can never substitute for a required research receipt.
pub(crate) fn skip_step(config: &Config, step_id: &str) -> Result<XinStep> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let step = load_step(conn, step_id)?;
        if is_research_run_payload(&step.payload) {
            anyhow::bail!(
                "SKIPPED_NOT_ADMISSIBLE: research.run.v1 step `{}` cannot be marked skipped",
                step.id
            );
        }
        if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
            return Ok(step);
        }
        if matches!(step.status, StepStatus::Claimed | StepStatus::Running) {
            close_running_step_runs(conn, step_id, StepRunEnd::Cancelled, now)?;
        }
        conn.execute(
            "UPDATE xin_steps
             SET status = 'skipped', lease_owner = NULL, lease_expires_at = NULL, not_before = NULL,
                 completed_at = ?1, last_output = 'skipped', updated_at = ?1
             WHERE id = ?2",
            params![now.to_rfc3339(), step_id],
        )?;
        emit_step_event(
            conn,
            config,
            step_id,
            "xin.step.skipped",
            Some("skipped"),
            &serde_json::json!({ "step_id": step_id, "key": step.key }),
        )?;
        roll_up_goal(conn, config, &step.goal_id, now, "skip")?;
        load_step(conn, step_id)
    })
}

/// Remove a step. Each step that depended on it now depends on the removed
/// step's own dependencies (the ordering intent is kept); with none, it may
/// become ready. A held lease disappears with the row.
pub(crate) fn remove_step(config: &Config, step_id: &str) -> Result<()> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let (goal_id, key): (String, String) = conn
            .query_row(
                "SELECT goal_id, key FROM xin_steps WHERE id = ?1",
                params![step_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| JobLookupError::Step(step_id.to_owned()))?;
        conn.execute(
            "INSERT OR IGNORE INTO xin_step_deps (goal_id, step_id, depends_on)
             SELECT ?1, dependent.step_id, dependency.depends_on
               FROM xin_step_deps AS dependent JOIN xin_step_deps AS dependency
                 ON dependency.step_id = ?2
              WHERE dependent.depends_on = ?2",
            params![goal_id, step_id],
        )
        .context("Failed to bridge xin step dependencies")?;
        conn.execute("DELETE FROM xin_steps WHERE id = ?1", params![step_id])
            .context("Failed to delete xin step")?;
        conn.execute(
            "UPDATE xin_goals SET version = version + 1, updated_at = ?1 WHERE id = ?2",
            params![now.to_rfc3339(), goal_id],
        )?;
        emit_goal_event_with_payload(
            conn,
            config,
            &goal_id,
            "xin.step.removed",
            None,
            Some(&serde_json::json!({ "step_id": step_id, "key": key })),
        )?;
        roll_up_goal(conn, config, &goal_id, now, "remove")
    })
}

/// Clear the retry backoff of every pending step of a goal so each one is
/// claimable at once. Returns how many steps were waiting.
pub(crate) fn clear_goal_backoff(config: &Config, goal_id: &str) -> Result<usize> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        if conn
            .query_row("SELECT 1 FROM xin_goals WHERE id = ?1", params![goal_id], |_| Ok(()))
            .optional()?
            .is_none()
        {
            return Err(JobLookupError::Goal(goal_id.to_owned()).into());
        }
        let cleared = conn.execute(
            "UPDATE xin_steps SET not_before = NULL, updated_at = ?1
             WHERE goal_id = ?2 AND status IN ('pending', 'stale') AND not_before IS NOT NULL",
            params![now.to_rfc3339(), goal_id],
        )?;
        emit_goal_event_with_payload(
            conn,
            config,
            goal_id,
            "xin.goal.run_requested",
            None,
            Some(&serde_json::json!({ "cleared": cleared })),
        )?;
        Ok(cleared)
    })
}

/// Reset steps whose lease expired (while claimed/running) to `stale` so they
/// can be re-claimed; their open run rows read `lost`. A read-only check runs
/// first, so a pass with nothing expired takes no write lock. Returns the
/// affected step ids.
pub fn mark_steps_stale(config: &Config, now: DateTime<Utc>) -> Result<Vec<String>> {
    let any_expired = with_connection(config, |conn| {
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM xin_steps WHERE status IN ('claimed', 'running')
               AND lease_expires_at IS NOT NULL AND lease_expires_at < ?1)",
            params![now.to_rfc3339()],
            |row| row.get::<_, bool>(0),
        )?)
    })?;
    if !any_expired {
        return Ok(Vec::new());
    }
    with_immediate_connection(config, |conn| {
        let mut stmt = conn.prepare(
            "SELECT id FROM xin_steps
             WHERE status IN ('claimed', 'running')
               AND lease_expires_at IS NOT NULL AND lease_expires_at < ?1",
        )?;
        let ids = stmt
            .query_map(params![now.to_rfc3339()], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        for id in &ids {
            mark_step_stale(conn, config, id, now, &serde_json::json!({ "step_id": id }))?;
        }
        Ok(ids)
    })
}

/// Put one claimed or running step back to `stale` with its lease cleared,
/// close its open run row as `lost` and emit `xin.step.stale` with `payload`.
fn mark_step_stale(
    conn: &Connection,
    config: &Config,
    step_id: &str,
    now: DateTime<Utc>,
    payload: &serde_json::Value,
) -> Result<()> {
    conn.execute(
        "UPDATE xin_steps
         SET status = 'stale', lease_owner = NULL, lease_expires_at = NULL, updated_at = ?1
         WHERE id = ?2",
        params![now.to_rfc3339(), step_id],
    )
    .context("Failed to mark xin step stale")?;
    close_running_step_runs(conn, step_id, StepRunEnd::Lost, now)?;
    emit_step_event(conn, config, step_id, "xin.step.stale", Some("stale"), payload)
}

/// Release every claimed or running step whose lease `worker_id` holds,
/// inside the caller's transaction: each one becomes `stale` with its lease
/// cleared and its run row `lost`, so any dispatcher claims it again at once.
/// Returns how many steps were released.
pub(super) fn release_worker_steps(
    conn: &Connection,
    config: &Config,
    worker_id: &str,
    now: DateTime<Utc>,
) -> Result<usize> {
    let mut stmt = conn.prepare(
        "SELECT id FROM xin_steps WHERE lease_owner = ?1 AND status IN ('claimed', 'running') AND COALESCE(manual_claim, 0) = 0",
    )?;
    let ids = stmt
        .query_map(params![worker_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for id in &ids {
        mark_step_stale(
            conn,
            config,
            id,
            now,
            &serde_json::json!({ "step_id": id, "released_from": worker_id }),
        )?;
    }
    Ok(ids.len())
}

/// Terminally failed steps whose failure has not been reported yet
/// (`failure_reported_at IS NULL`), oldest first.
pub(crate) fn unreported_step_failures(config: &Config) -> Result<Vec<XinStep>> {
    with_connection(config, |conn| {
        let sql = format!(
            "{SELECT_STEP_COLUMNS} WHERE status = 'failed' AND failure_reported_at IS NULL ORDER BY updated_at ASC"
        );
        query_steps(conn, &sql, [])
    })
}

/// Mark the terminal failure of `step_id` after `attempts` attempts as
/// reported. Returns `false` when the step is gone, no longer failed, failed
/// again with another attempt count, or was already marked.
pub(crate) fn mark_step_failure_reported(config: &Config, step_id: &str, attempts: u32) -> Result<bool> {
    with_immediate_connection(config, |conn| {
        let now = authoritative_now(conn)?;
        let changed = conn.execute(
            "UPDATE xin_steps SET failure_reported_at = ?1
             WHERE id = ?2 AND status = 'failed' AND failure_reported_at IS NULL AND attempts = ?3",
            params![now.to_rfc3339(), step_id, i64::from(attempts)],
        )?;
        Ok(changed > 0)
    })
}

/// List steps whose lease has expired while claimed/running.
#[cfg(test)]
pub fn expired_step_leases(config: &Config, now: DateTime<Utc>) -> Result<Vec<XinStep>> {
    with_connection(config, |conn| {
        let sql = format!(
            "{SELECT_STEP_COLUMNS} WHERE status IN ('claimed', 'running') \
             AND lease_expires_at IS NOT NULL AND lease_expires_at < ?1 ORDER BY position ASC"
        );
        query_steps(conn, &sql, params![now.to_rfc3339()])
    })
}
