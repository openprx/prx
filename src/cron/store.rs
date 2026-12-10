//! Cron job persistence across embedded SQLite and shared PostgreSQL backends.
//!
//! When the workspace storage provider resolves to `postgres` with a `db_url`
//! (`[storage.provider.config]`), public entrypoints dispatch to
//! [`crate::cron::postgres::PostgresCronStore`]; otherwise they execute against
//! the local SQLite store via [`with_connection`]. Lifecycle events are
//! recorded on `cron_job_events` and mirrored into `memory_events` (`cron.job.*`).

use crate::config::Config;
use crate::cron::{CronClaim, CronJob, CronJobLineage, CronJobPatch, CronJobTerminalState, DeliveryConfig};
use crate::cron::{JobCreator, Schedule, SessionTarget};
use crate::cron::{next_run_for_schedule, schedule_cron_expression, validate_schedule};
use crate::security::agent_level::CreatorStamp;
use anyhow::{Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

mod connection; // sqlite-pool
mod rows; // row-mappers
mod runs; // run-settlement

use self::connection::with_connection;
use self::rows::{
    JobLineage, insert_job_event, load_job_lineage, map_cron_job_row, map_job_event_row, parse_rfc3339,
    sql_conversion_error, workspace_id,
};
pub(crate) use self::rows::{MirrorLineage, cron_job_event_payload, decode_delivery, decode_schedule};
pub use self::runs::{finish_claimed_run, list_job_events, list_runs, record_terminal_manual_run};
pub(crate) use self::runs::{finish_claimed_run_preserving_schedule, stored_cron_output};
#[cfg(test)] // test-run-recorders
pub use self::runs::{record_one_shot_terminal_run, record_run};

const MAX_CRON_OUTPUT_BYTES: usize = 16_384;
const TRUNCATED_OUTPUT_MARKER: &str = concat!("\n", "...[truncated]");

const SELECT_CRON_JOBS_ORDERED_SQL: &str = "\
SELECT id, owner_id, topic_id, parent_task_id, source_message_event_id,
       expression, command, schedule, job_type, prompt, name, session_target, model,
       enabled, delivery, delete_after_run, created_at, next_run, last_run, last_status, last_output,
       terminal_state, approval_grant_json, claim_owner, attempt_id, claimed_at, claim_expires_at,
       creator_sender, creator_channel, creator_chat_type, origin, context, deliver
FROM cron_jobs AS cj
ORDER BY cj.next_run ASC";

const SELECT_CRON_JOB_BY_ID_SQL: &str = "\
SELECT id, owner_id, topic_id, parent_task_id, source_message_event_id,
       expression, command, schedule, job_type, prompt, name, session_target, model,
       enabled, delivery, delete_after_run, created_at, next_run, last_run, last_status, last_output,
       terminal_state, approval_grant_json, claim_owner, attempt_id, claimed_at, claim_expires_at,
       creator_sender, creator_channel, creator_chat_type, origin, context, deliver
FROM cron_jobs AS cj
WHERE cj.id = ?1";

const SELECT_DUE_CRON_JOBS_SQL: &str = "\
SELECT id, owner_id, topic_id, parent_task_id, source_message_event_id,
       expression, command, schedule, job_type, prompt, name, session_target, model,
       enabled, delivery, delete_after_run, created_at, next_run, last_run, last_status, last_output,
       terminal_state, approval_grant_json, claim_owner, attempt_id, claimed_at, claim_expires_at,
       creator_sender, creator_channel, creator_chat_type, origin, context, deliver
FROM cron_jobs AS cj
WHERE cj.enabled = 1 AND cj.terminal_state IS NULL AND cj.next_run <= ?1
  AND (
       (cj.claim_owner IS NULL AND cj.attempt_id IS NULL
        AND cj.claimed_at IS NULL AND cj.claim_expires_at IS NULL)
       OR
       (cj.claim_owner IS NOT NULL AND cj.attempt_id IS NOT NULL
        AND cj.claimed_at IS NOT NULL AND cj.claim_expires_at IS NOT NULL
        AND julianday(cj.claim_expires_at) <= julianday(?1))
  )
ORDER BY cj.next_run ASC
LIMIT ?2";

const INSERT_SHELL_CRON_JOB_SQL: &str = "\
INSERT INTO cron_jobs (
    id, owner_id, topic_id, parent_task_id, source_message_event_id,
    expression, command, schedule, job_type, prompt, name, session_target, model,
    enabled, delivery, delete_after_run, created_at, next_run, approval_grant_json,
    creator_sender, creator_channel, creator_chat_type, origin, created_via,
    creator_level, creator_agent, context, deliver
) VALUES (
    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'shell', NULL, ?9, 'isolated', NULL, 1, ?10, ?11, ?12, ?13, ?14,
    ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23
)";

const INSERT_AGENT_CRON_JOB_SQL: &str = "\
INSERT INTO cron_jobs (
    id, owner_id, topic_id, parent_task_id, source_message_event_id,
    expression, command, schedule, job_type, prompt, name, session_target, model,
    enabled, delivery, delete_after_run, created_at, next_run, approval_grant_json,
    creator_sender, creator_channel, creator_chat_type, origin, creator_level, creator_agent,
    context, deliver
) VALUES (
    ?1, ?2, ?3, ?4, ?5, ?6, '', ?7, 'agent', ?8, ?9, ?10, ?11, 1, ?12, ?13, ?14, ?15, NULL,
    ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23
)";

const UPDATE_CRON_JOB_FENCED_SQL: &str = "\
UPDATE cron_jobs
SET version = version + 1,
    expression = ?1, command = ?2, schedule = ?3, job_type = ?4, prompt = ?5, name = ?6,
    session_target = ?7, model = ?8, enabled = ?9,
    delivery = ?10, delete_after_run = ?11,
    next_run = ?12, last_run = ?13, last_status = ?14, last_output = ?15,
    terminal_state = ?16, approval_grant_json = ?17,
    claim_owner = ?18, attempt_id = ?19, claimed_at = ?20, claim_expires_at = ?21,
    creator_sender = ?31, creator_channel = ?32, creator_chat_type = ?33,
    created_via = COALESCE(?34, created_via),
    creator_level = CASE WHEN ?35 AND COALESCE(substr(creator_agent,1,2),'')<>'n:' THEN ?36 ELSE creator_level END,
    creator_agent = CASE WHEN ?35 AND COALESCE(substr(creator_agent,1,2),'')<>'n:' THEN ?37 ELSE creator_agent END,
    context = ?38, deliver = ?39
WHERE id = ?22 AND next_run = ?23
  AND (schedule = ?24 OR (schedule IS NULL AND expression = ?25))
  AND last_status IS ?26
  AND claim_owner IS ?27 AND attempt_id IS ?28 AND claimed_at IS ?29 AND claim_expires_at IS ?30";

pub(crate) fn format_claim_time(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

/// Resolve the Postgres cron backend when configured, else `None` (SQLite path).
fn pg_store(cfg: &'_ Config) -> Result<Option<std::sync::Arc<crate::cron::postgres::PostgresCronStore>>> {
    crate::cron::postgres::resolve(cfg)
}

/// Whether the configured cron store is Postgres, which keeps only `deliver = note`.
pub fn store_keeps_only_note_deliver(cfg: &'_ Config) -> Result<bool> {
    Ok(pg_store(cfg)?.is_some())
}

#[cfg(test)] // test-add-job
pub fn add_job(cfg: &'_ Config, cron_expr: &'_ str, shell_cmd: &'_ str) -> Result<CronJob> {
    let cron_sched = Schedule::Cron {
        expr: String::from(cron_expr),
        tz: Option::None,
    };
    add_shell_job(cfg, Option::None, cron_sched, shell_cmd)
}

pub fn add_shell_job(
    cfg: &'_ Config,
    job_label: Option<String>,
    sched: Schedule,
    shell_cmd: &'_ str,
) -> Result<CronJob> {
    add_shell_job_with_approval_grant(cfg, job_label, sched, shell_cmd, Option::None)
}

pub fn add_shell_job_with_approval_grant(
    cfg: &'_ Config,
    job_label: Option<String>,
    sched: Schedule,
    shell_cmd: &'_ str,
    grant_json: Option<String>,
) -> Result<CronJob> {
    add_shell_job_with_lineage_and_approval_grant(
        cfg,
        job_label,
        sched,
        shell_cmd,
        grant_json,
        CronJobLineage::default(),
    )
}

pub fn add_shell_job_with_lineage_and_approval_grant(
    cfg: &'_ Config,
    job_label: Option<String>,
    sched: Schedule,
    shell_cmd: &'_ str,
    grant_json: Option<String>,
    job_lineage: CronJobLineage,
) -> Result<CronJob> {
    add_shell_job_with_lineage_approval_and_delete(cfg, job_label, sched, shell_cmd, grant_json, false, job_lineage)
}

#[cfg_attr(all(), allow(clippy::too_many_arguments))]
pub fn add_shell_job_with_lineage_approval_and_delete(
    cfg: &'_ Config,
    job_label: Option<String>,
    sched: Schedule,
    shell_cmd: &'_ str,
    grant_json: Option<String>,
    remove_on_finish: bool,
    job_lineage: CronJobLineage,
) -> Result<CronJob> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.add_shell_job_with_lineage_approval_and_delete(
            &workspace_id(cfg),
            job_label,
            sched,
            shell_cmd,
            grant_json,
            remove_on_finish,
            job_lineage,
        );
    }

    let created_ts = Utc::now();
    validate_schedule(&sched, created_ts)?;
    let first_fire = next_run_for_schedule(&sched, created_ts)?;
    let job_uuid = Uuid::new_v4().to_string();
    let cron_expr = schedule_cron_expression(&sched).unwrap_or_default();
    let encoded_sched = serde_json::to_string(&sched)?;
    let encoded_delivery = serde_json::to_string(&DeliveryConfig::default())?;
    let delete_flag = i32::from(remove_on_finish);
    let created_rfc3339 = created_ts.to_rfc3339();
    let due_rfc3339 = first_fire.to_rfc3339();

    let owner_id = job_lineage.owner_id;
    let topic_id = job_lineage.topic_id;
    let parent_task_id = job_lineage.parent_task_id;
    let source_message_event_id = job_lineage.source_message_event_id;
    let principal = job_lineage.delivery_principal;
    let stored_origin = job_lineage.origin.to_stored()?;
    let created_via = job_lineage.created_via.as_str();
    let creator = job_lineage.creator;
    let stored_context = job_lineage.context;
    let stored_deliver = job_lineage.deliver;

    let insert_outcome = with_connection(cfg, |db| {
        db.execute(
            INSERT_SHELL_CRON_JOB_SQL,
            rusqlite::params![
                job_uuid.as_str(),
                owner_id.as_deref(),
                topic_id.as_deref(),
                parent_task_id.as_deref(),
                source_message_event_id.as_deref(),
                cron_expr.as_str(),
                shell_cmd,
                encoded_sched.as_str(),
                job_label.as_deref(),
                encoded_delivery.as_str(),
                delete_flag,
                created_rfc3339.as_str(),
                due_rfc3339.as_str(),
                grant_json.as_deref(),
                principal.sender.as_deref(),
                principal.channel.as_deref(),
                principal.chat_type.as_deref(),
                stored_origin.as_str(),
                created_via,
                creator.level_column(),
                creator.agent.as_deref(),
                stored_context.as_str(),
                stored_deliver.as_str(),
            ],
        )
        .context("sqlite cron_jobs shell insert failed")?;

        let evt_payload = serde_json::json!({
            "kind": "shell",
            "name": job_label,
            "schedule": encoded_sched,
            "source_message_event_id": source_message_event_id,
        })
        .to_string();
        insert_job_event(
            db,
            &workspace_id(cfg),
            &job_uuid,
            JobLineage {
                owner_id: owner_id.clone(),
                topic_id: topic_id.clone(),
                parent_task_id: parent_task_id.clone(),
                source_message_event_id: source_message_event_id.clone(),
                status: Some(String::from("pending")),
            },
            "cron.job.created",
            Some("pending"),
            Some(evt_payload.as_str()),
        )?;
        Ok(())
    });
    insert_outcome?;

    get_job(cfg, &job_uuid)
}

#[doc(hidden)]
#[cfg_attr(all(), allow(clippy::too_many_arguments))]
pub fn create_agent_cron_job(
    cfg: &'_ Config,
    job_label: Option<String>,
    sched: Schedule,
    agent_prompt: &'_ str,
    target_scope: SessionTarget,
    model_hint: Option<String>,
    delivery_cfg: Option<DeliveryConfig>,
    remove_on_finish: bool,
) -> anyhow::Result<CronJob> {
    add_agent_job_with_lineage(
        cfg,
        job_label,
        sched,
        agent_prompt,
        target_scope,
        model_hint,
        delivery_cfg,
        remove_on_finish,
        CronJobLineage::default(),
    )
}

pub use self::create_agent_cron_job as add_agent_job;

#[cfg_attr(all(), allow(clippy::too_many_arguments))]
pub fn add_agent_job_with_lineage(
    cfg: &'_ Config,
    job_label: Option<String>,
    sched: Schedule,
    agent_prompt: &'_ str,
    target_scope: SessionTarget,
    model_hint: Option<String>,
    delivery_cfg: Option<DeliveryConfig>,
    remove_on_finish: bool,
    job_lineage: CronJobLineage,
) -> anyhow::Result<CronJob> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.add_agent_job_with_lineage(
            &workspace_id(cfg),
            job_label,
            sched,
            agent_prompt,
            target_scope,
            model_hint,
            delivery_cfg,
            remove_on_finish,
            job_lineage,
        );
    }

    let created_ts = Utc::now();
    validate_schedule(&sched, created_ts)?;
    let first_fire = next_run_for_schedule(&sched, created_ts)?;
    let job_uuid = Uuid::new_v4().to_string();
    let cron_expr = schedule_cron_expression(&sched).unwrap_or_default();
    let encoded_sched = serde_json::to_string(&sched)?;
    let effective_delivery = delivery_cfg.unwrap_or_default();
    let encoded_delivery = serde_json::to_string(&effective_delivery)?;
    let delete_flag = i32::from(remove_on_finish);
    let created_rfc3339 = created_ts.to_rfc3339();
    let due_rfc3339 = first_fire.to_rfc3339();
    let target_str = target_scope.as_str();

    let owner_id = job_lineage.owner_id;
    let topic_id = job_lineage.topic_id;
    let parent_task_id = job_lineage.parent_task_id;
    let source_message_event_id = job_lineage.source_message_event_id;
    let principal = job_lineage.delivery_principal;
    let stored_origin = job_lineage.origin.to_stored()?;
    let creator = job_lineage.creator;
    let stored_context = job_lineage.context;
    let stored_deliver = job_lineage.deliver;

    let insert_outcome = with_connection(cfg, |db| {
        db.execute(
            INSERT_AGENT_CRON_JOB_SQL,
            rusqlite::params![
                job_uuid.as_str(),
                owner_id.as_deref(),
                topic_id.as_deref(),
                parent_task_id.as_deref(),
                source_message_event_id.as_deref(),
                cron_expr.as_str(),
                encoded_sched.as_str(),
                agent_prompt,
                job_label.as_deref(),
                target_str,
                model_hint.as_deref(),
                encoded_delivery.as_str(),
                delete_flag,
                created_rfc3339.as_str(),
                due_rfc3339.as_str(),
                principal.sender.as_deref(),
                principal.channel.as_deref(),
                principal.chat_type.as_deref(),
                stored_origin.as_str(),
                creator.level_column(),
                creator.agent.as_deref(),
                stored_context.as_str(),
                stored_deliver.as_str(),
            ],
        )
        .context("sqlite cron_jobs agent insert failed")?;

        let evt_payload = serde_json::json!({
            "kind": "agent",
            "name": job_label,
            "schedule": encoded_sched,
            "session_target": target_str,
            "source_message_event_id": source_message_event_id,
        })
        .to_string();
        insert_job_event(
            db,
            &workspace_id(cfg),
            &job_uuid,
            JobLineage {
                owner_id: owner_id.clone(),
                topic_id: topic_id.clone(),
                parent_task_id: parent_task_id.clone(),
                source_message_event_id: source_message_event_id.clone(),
                status: Some(String::from("pending")),
            },
            "cron.job.created",
            Some("pending"),
            Some(evt_payload.as_str()),
        )?;
        Ok(())
    });
    insert_outcome?;

    get_job(cfg, &job_uuid)
}

pub fn list_jobs(cfg: &'_ Config) -> Result<Vec<CronJob>> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.list_jobs();
    }
    with_connection(cfg, |db| {
        let mut prepared = db.prepare(SELECT_CRON_JOBS_ORDERED_SQL)?;
        let mapped = prepared.query_map([], map_cron_job_row)?;
        mapped.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    })
}

pub fn get_job(cfg: &'_ Config, target_id: &'_ str) -> Result<CronJob> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.get_job(target_id);
    }
    with_connection(cfg, |db| {
        let found = db
            .query_row(SELECT_CRON_JOB_BY_ID_SQL, params![target_id], map_cron_job_row)
            .optional()?;
        found.ok_or_else(|| anyhow::anyhow!("Cron job '{target_id}' not found"))
    })
}

/// Which surface created the job and the stored creator stamp; NULL
/// `created_via` is `agent_tool`, and an unreadable stamp reads as empty.
pub fn job_creator(cfg: &'_ Config, target_id: &'_ str) -> Result<(JobCreator, CreatorStamp)> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.job_creator(target_id);
    }
    if !cfg.workspace_dir.join("cron").join("jobs.db").exists() {
        return Ok((JobCreator::AgentTool, CreatorStamp::default()));
    }
    with_connection(cfg, |db| {
        let (created_via, level, agent) = db
            .query_row(
                "SELECT created_via, creator_level, creator_agent FROM cron_jobs WHERE id = ?1",
                params![target_id],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .with_context(|| format!("Cron job '{target_id}' not found"))?;
        Ok((
            JobCreator::from_stored(created_via.as_deref()),
            CreatorStamp::from_stored(level.as_deref(), agent),
        ))
    })
}

/// Record that the operator vouches for a job as their own (`prx cron mark-operator`).
pub fn mark_job_operator(cfg: &'_ Config, target_id: &'_ str) -> Result<()> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.mark_job_operator(target_id);
    }
    let updated_rows = with_connection(cfg, |db| {
        db.execute(
            "UPDATE cron_jobs SET version=version+1, created_via = 'operator_cli' WHERE id = ?1",
            params![target_id],
        )
        .context("Failed to mark cron job as the operator's")
    })?;
    anyhow::ensure!(updated_rows > 0, "Cron job '{target_id}' not found");
    Ok(())
}

/// Shell jobs stored before the creator was recorded (NULL `created_via`), as `(id, command)`.
pub fn unmarked_shell_jobs(cfg: &'_ Config) -> Result<Vec<(String, String)>> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.unmarked_shell_jobs();
    }
    with_connection(cfg, |db| {
        let mut query = db.prepare(
            "SELECT id, command FROM cron_jobs WHERE job_type = 'shell' AND created_via IS NULL ORDER BY id",
        )?;
        let rows = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    })
}

pub fn remove_job(cfg: &'_ Config, target_id: &'_ str) -> Result<()> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.remove_job(&workspace_id(cfg), target_id);
    }
    let deleted_outcome = with_connection(cfg, |db| {
        if let Some(lineage) = load_job_lineage(db, target_id)? {
            insert_job_event(
                db,
                &workspace_id(cfg),
                target_id,
                lineage.clone(),
                "cron.job.removed",
                lineage.status.as_deref(),
                Option::None,
            )?;
        }
        db.execute("DELETE FROM cron_jobs WHERE id = ?1", params![target_id])
            .context("sqlite cron_jobs delete failed")
    });
    let deleted_rows = deleted_outcome?;

    anyhow::ensure!(deleted_rows > 0, "Cron job '{target_id}' not found");
    Ok(())
}

/// Atomically mark a non-running cron job as `running` (test-only legacy claim helper).
#[cfg(test)] // test-legacy-claim
pub fn claim_job(cfg: &'_ Config, target_id: &'_ str) -> Result<bool> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.claim_job(&workspace_id(cfg), target_id);
    }
    with_connection(cfg, |db| {
        let changed = db.execute(
            "UPDATE cron_jobs SET last_status = 'running'
             WHERE id = ?1 AND enabled = 1 AND terminal_state IS NULL
               AND (last_status IS NULL OR last_status != 'running')",
            params![target_id],
        )?;
        if changed > 0 {
            if let Some(lineage) = load_job_lineage(db, target_id)? {
                insert_job_event(
                    db,
                    &workspace_id(cfg),
                    target_id,
                    lineage,
                    "cron.job.claimed",
                    Some("running"),
                    Option::None,
                )?;
            }
        }
        Ok(changed > 0)
    })
}

pub fn claim_job_if_current(
    cfg: &'_ Config,
    job: &'_ CronJob,
    worker_id: &'_ str,
    now: DateTime<Utc>,
    lease_duration: ChronoDuration,
) -> Result<Option<CronClaim>> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.claim_job_if_current(&workspace_id(cfg), job, worker_id, now, lease_duration, true);
    }
    claim_sqlite_job_snapshot(cfg, job, worker_id, now, lease_duration, true)
}

pub fn claim_job_if_current_for_manual_run(
    cfg: &'_ Config,
    job: &'_ CronJob,
    worker_id: &'_ str,
    now: DateTime<Utc>,
    lease_duration: ChronoDuration,
) -> Result<Option<CronClaim>> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.claim_job_if_current(&workspace_id(cfg), job, worker_id, now, lease_duration, false);
    }
    claim_sqlite_job_snapshot(cfg, job, worker_id, now, lease_duration, false)
}

pub fn claim_terminal_job_for_manual_rerun(
    cfg: &'_ Config,
    job: &'_ CronJob,
    worker_id: &'_ str,
    now: DateTime<Utc>,
    lease_duration: ChronoDuration,
) -> Result<Option<CronClaim>> {
    if !matches!(job.schedule, Schedule::At { .. }) || job.terminal_state.is_none() {
        anyhow::bail!("terminal manual rerun claim requires an already terminal Schedule::At job");
    }
    if let Some(pg) = pg_store(cfg)? {
        return pg.claim_terminal_job_for_manual_rerun(&workspace_id(cfg), job, worker_id, now, lease_duration);
    }
    if worker_id.trim().is_empty() || lease_duration <= ChronoDuration::zero() {
        anyhow::bail!("terminal cron claim requires a worker_id and positive lease duration");
    }
    let schedule_json = serde_json::to_string(&job.schedule)?;
    let attempt_id = Uuid::new_v4().to_string();
    let expires_at = now + lease_duration;
    with_connection(cfg, |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE cron_jobs SET claim_owner = ?1, attempt_id = ?2, claimed_at = ?3, claim_expires_at = ?4
             WHERE id = ?5 AND terminal_state IS NOT NULL AND next_run = ?6 AND schedule = ?7
               AND ((claim_owner IS NULL AND attempt_id IS NULL AND claimed_at IS NULL AND claim_expires_at IS NULL)
                    OR (claim_owner IS NOT NULL AND attempt_id IS NOT NULL AND claimed_at IS NOT NULL
                        AND claim_expires_at IS NOT NULL AND claim_expires_at <= ?3))",
            params![
                worker_id,
                attempt_id,
                format_claim_time(now),
                format_claim_time(expires_at),
                job.id,
                job.next_run.to_rfc3339(),
                schedule_json,
            ],
        )?;
        if changed == 0 {
            tx.rollback()?;
            return Ok(Option::None);
        }
        if let Some(lineage) = load_job_lineage(&tx, &job.id)? {
            let payload = serde_json::json!({
                "worker_id": worker_id,
                "attempt_id": attempt_id,
                "claimed_at": now.to_rfc3339(),
                "expires_at": expires_at.to_rfc3339(),
            })
            .to_string();
            insert_job_event(
                &tx,
                &workspace_id(cfg),
                &job.id,
                lineage,
                "cron.job.manual_rerun_claimed",
                Some("running"),
                Some(&payload),
            )?;
        }
        tx.commit()?;
        Ok(Some(CronClaim {
            worker_id: worker_id.to_string(),
            attempt_id,
            claimed_at: now,
            expires_at,
        }))
    })
}

fn claim_sqlite_job_snapshot(
    cfg: &'_ Config,
    job: &'_ CronJob,
    worker_id: &'_ str,
    now: DateTime<Utc>,
    lease_duration: ChronoDuration,
    require_due: bool,
) -> Result<Option<CronClaim>> {
    if worker_id.trim().is_empty() {
        anyhow::bail!("cron claim worker_id must not be empty");
    }
    if lease_duration <= ChronoDuration::zero() {
        anyhow::bail!("cron claim lease duration must be greater than zero");
    }
    let schedule_json = serde_json::to_string(&job.schedule)?;
    with_connection(cfg, |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Option<(Option<String>, Option<String>, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT claim_owner, attempt_id, claimed_at, claim_expires_at FROM cron_jobs WHERE id = ?1",
                params![job.id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let attempt_id = Uuid::new_v4().to_string();
        let expires_at = now + lease_duration;
        let due_guard = if require_due {
            "AND enabled = 1 AND next_run <= ?8"
        } else {
            ""
        };
        let sql = format!(
            "UPDATE cron_jobs
             SET last_status = 'running', claim_owner = ?1, attempt_id = ?2, claimed_at = ?3, claim_expires_at = ?4
             WHERE id = ?5 AND terminal_state IS NULL AND next_run = ?6
               AND (schedule = ?7 OR (schedule IS NULL AND expression = ?9))
               {due_guard}
               AND (
                    (claim_owner IS NULL AND attempt_id IS NULL AND claimed_at IS NULL AND claim_expires_at IS NULL)
                    OR
                    (claim_owner IS NOT NULL AND attempt_id IS NOT NULL AND claimed_at IS NOT NULL
                     AND claim_expires_at IS NOT NULL AND claim_expires_at <= ?3)
               )"
        );
        let changed = tx.execute(
            &sql,
            params![
                worker_id,
                attempt_id,
                format_claim_time(now),
                format_claim_time(expires_at),
                job.id,
                job.next_run.to_rfc3339(),
                schedule_json,
                format_claim_time(now),
                job.expression
            ],
        )?;
        if changed == 0 {
            tx.rollback()?;
            return Ok(Option::None);
        }
        if let Some(lineage) = load_job_lineage(&tx, &job.id)? {
            let recovered = matches!(previous.as_ref(), Some((Some(_), Some(_), Some(_), Some(_))));
            let (previous_worker_id, previous_attempt_id, previous_expires_at) = previous
                .as_ref()
                .map_or((Option::None, Option::None, Option::None), |(w_id, a_id, _, exp)| {
                    (w_id.as_deref(), a_id.as_deref(), exp.as_deref())
                });
            let payload = serde_json::json!({
                "worker_id": worker_id,
                "attempt_id": attempt_id,
                "claimed_at": now.to_rfc3339(),
                "expires_at": expires_at.to_rfc3339(),
                "previous_worker_id": previous_worker_id,
                "previous_attempt_id": previous_attempt_id,
                "previous_expires_at": previous_expires_at,
            })
            .to_string();
            insert_job_event(
                &tx,
                &workspace_id(cfg),
                &job.id,
                lineage,
                if recovered {
                    "cron.job.claim_recovered"
                } else {
                    "cron.job.claimed"
                },
                Some("running"),
                Some(&payload),
            )?;
        }
        tx.commit()?;
        Ok(Some(CronClaim {
            worker_id: worker_id.to_string(),
            attempt_id,
            claimed_at: now,
            expires_at,
        }))
    })
}

pub fn renew_job_claim(
    cfg: &'_ Config,
    target_id: &'_ str,
    claim: &'_ CronClaim,
    now: DateTime<Utc>,
    lease_duration: ChronoDuration,
) -> Result<Option<CronClaim>> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.renew_job_claim(target_id, claim, now, lease_duration);
    }
    if lease_duration <= ChronoDuration::zero() {
        anyhow::bail!("cron claim lease duration must be greater than zero");
    }
    let expires_at = now + lease_duration;
    with_connection(cfg, |db| {
        let changed = db.execute(
            "UPDATE cron_jobs SET claim_expires_at = ?1
             WHERE id = ?2 AND claim_owner = ?3 AND attempt_id = ?4
               AND claimed_at = ?5 AND claim_expires_at = ?6 AND claim_expires_at > ?7",
            params![
                format_claim_time(expires_at),
                target_id,
                claim.worker_id,
                claim.attempt_id,
                format_claim_time(claim.claimed_at),
                format_claim_time(claim.expires_at),
                format_claim_time(now)
            ],
        )?;
        Ok((changed > 0).then(|| CronClaim {
            expires_at,
            ..claim.clone()
        }))
    })
}

/// Publish the model outcome before its session terminal becomes visible while preserving the lease.
pub(crate) fn mark_run_finalizing(
    cfg: &'_ Config,
    target_id: &'_ str,
    attempt: &'_ str,
    status: &'_ str,
) -> Result<()> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.mark_run_finalizing(target_id, attempt, status);
    }
    let updated_rows = with_connection(cfg, |db| {
        Ok(db.execute(
            "UPDATE cron_jobs SET last_status=?3 WHERE id=?1 AND attempt_id=?2 AND claim_expires_at>?4",
            params![target_id, attempt, status, format_claim_time(Utc::now())],
        )?)
    })?;
    anyhow::ensure!(updated_rows == 1, "cron finalization claim lost");
    Ok(())
}

pub fn job_claim_is_current(
    cfg: &'_ Config,
    target_id: &'_ str,
    claim: &'_ CronClaim,
    now: DateTime<Utc>,
) -> Result<bool> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.job_claim_is_current(target_id, claim, now);
    }
    with_connection(cfg, |db| {
        let count: i64 = db.query_row(
            "SELECT COUNT(*) FROM cron_jobs
             WHERE id = ?1 AND claim_owner = ?2 AND attempt_id = ?3
               AND claim_expires_at > ?4",
            params![target_id, claim.worker_id, claim.attempt_id, format_claim_time(now)],
            |row| row.get(0),
        )?;
        Ok(count == 1)
    })
}

/// Release a claim only while the caller still owns the exact fenced tuple.
pub fn abandon_job_claim(
    cfg: &'_ Config,
    target_id: &'_ str,
    claim: &'_ CronClaim,
    previous_last_status: Option<&'_ str>,
    reason: &'_ str,
) -> Result<bool> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.abandon_job_claim(&workspace_id(cfg), target_id, claim, previous_last_status, reason);
    }
    with_connection(cfg, |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE cron_jobs
             SET last_status = ?6,
                 claim_owner = NULL, attempt_id = NULL, claimed_at = NULL, claim_expires_at = NULL
             WHERE id = ?1 AND claim_owner = ?2 AND attempt_id = ?3
               AND claimed_at = ?4 AND claim_expires_at = ?5",
            params![
                target_id,
                claim.worker_id,
                claim.attempt_id,
                format_claim_time(claim.claimed_at),
                format_claim_time(claim.expires_at),
                previous_last_status,
            ],
        )?;
        if changed > 0 {
            if let Some(lineage) = load_job_lineage(&tx, target_id)? {
                let payload = serde_json::json!({
                    "worker_id": claim.worker_id,
                    "attempt_id": claim.attempt_id,
                    "claimed_at": claim.claimed_at.to_rfc3339(),
                    "expires_at": claim.expires_at.to_rfc3339(),
                    "reason": reason,
                })
                .to_string();
                insert_job_event(
                    &tx,
                    &workspace_id(cfg),
                    target_id,
                    lineage,
                    "cron.job.claim_abandoned",
                    Some("abandoned"),
                    Some(&payload),
                )?;
            }
        }
        tx.commit()?;
        Ok(changed > 0)
    })
}

/// Append an observability audit event when a scheduler detects lost claim authority.
pub fn record_claim_lost(
    cfg: &'_ Config,
    target_id: &'_ str,
    claim: &'_ CronClaim,
    detected_at: DateTime<Utc>,
    reason: &'_ str,
) -> Result<()> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.record_claim_lost(&workspace_id(cfg), target_id, claim, detected_at, reason);
    }
    with_connection(cfg, |db| {
        if let Some(lineage) = load_job_lineage(db, target_id)? {
            let payload = serde_json::json!({
                "worker_id": claim.worker_id,
                "attempt_id": claim.attempt_id,
                "claimed_at": claim.claimed_at.to_rfc3339(),
                "expires_at": claim.expires_at.to_rfc3339(),
                "detected_at": detected_at.to_rfc3339(),
                "reason": reason,
            })
            .to_string();
            insert_job_event(
                db,
                &workspace_id(cfg),
                target_id,
                lineage,
                "cron.job.claim_lost",
                Some("claim_lost"),
                Some(&payload),
            )?;
        }
        Ok(())
    })
}

/// Record that a job's `announce` delivery was refused by outbound scope rules.
pub fn record_delivery_withheld(
    cfg: &'_ Config,
    target_id: &'_ str,
    dst_channel: &'_ str,
    destination_ref: &'_ str,
    principal_channel: &'_ str,
) -> Result<()> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.record_delivery_withheld(
            &workspace_id(cfg),
            target_id,
            dst_channel,
            destination_ref,
            principal_channel,
        );
    }
    with_connection(cfg, |db| {
        if let Some(lineage) = load_job_lineage(db, target_id)? {
            let payload = serde_json::json!({
                "dst_channel": dst_channel,
                "destination_ref": destination_ref,
                "src_channel": principal_channel,
                "reason": "outbound scope rules",
            })
            .to_string();
            insert_job_event(
                db,
                &workspace_id(cfg),
                target_id,
                lineage,
                "cron.job.delivery_withheld",
                Some("delivery_withheld"),
                Some(&payload),
            )?;
        }
        Ok(())
    })
}

pub fn due_jobs(cfg: &'_ Config, cutoff: DateTime<Utc>) -> Result<Vec<CronJob>> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.due_jobs(cutoff, cfg.scheduler.max_tasks);
    }
    let batch_limit = i64::try_from(cfg.scheduler.max_tasks.max(1)).context("Scheduler max_tasks overflows i64")?;
    let cutoff_str = cutoff.to_rfc3339();
    with_connection(cfg, |db| {
        let mut prepared = db.prepare(SELECT_DUE_CRON_JOBS_SQL)?;
        let mapped = prepared.query_map(params![cutoff_str, batch_limit], map_cron_job_row)?;
        mapped.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    })
}

pub fn update_job(cfg: &'_ Config, target_id: &'_ str, mutation: CronJobPatch) -> Result<CronJob> {
    update_job_at(cfg, target_id, mutation, Utc::now())
}

pub fn update_job_at(
    cfg: &'_ Config,
    target_id: &'_ str,
    mutation: CronJobPatch,
    at_time: DateTime<Utc>,
) -> Result<CronJob> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.update_job_at(&workspace_id(cfg), target_id, mutation, at_time);
    }

    let mut current = get_job(cfg, target_id)?;
    let previously_enabled = current.enabled;
    let prior_sched_json = serde_json::to_string(&current.schedule)?;
    let prior_expr = current.expression.clone();
    let prior_next_run = current.next_run.to_rfc3339();
    let prior_status = current.last_status.clone();
    let prior_claim = current.claim.clone();
    let next_grant = mutation.approval_grant_json.clone();

    let sched_transition = if let Some(next_sched) = mutation.schedule {
        validate_schedule(&next_sched, at_time)?;
        if current.claim.as_ref().is_some_and(|lease| lease.expires_at > at_time) {
            anyhow::bail!("cannot update the schedule of a job with an active claim lease");
        }
        let rearm_terminal_at = current.terminal_state.is_some()
            && matches!(current.schedule, Schedule::At { .. })
            && matches!(next_sched, Schedule::At { .. });
        if current.terminal_state.is_some() && matches!(current.schedule, Schedule::At { .. }) && !rearm_terminal_at {
            anyhow::bail!("a terminal Schedule::At job can only be re-armed with a new future Schedule::At");
        }
        let derived_expr = schedule_cron_expression(&next_sched).unwrap_or_default();
        current.schedule = next_sched;
        current.expression = derived_expr;
        current.claim = Option::None;
        Some(rearm_terminal_at)
    } else {
        Option::None
    };

    let command_created_via = mutation
        .command
        .as_ref()
        .map(|_| mutation.created_via.unwrap_or_default().as_str());
    let rewritten_creator =
        (mutation.command.is_some() || mutation.prompt.is_some()).then(|| mutation.creator.unwrap_or_default());

    if let Some(new_cmd) = mutation.command {
        current.command = new_cmd;
        current.approval_grant_json = next_grant;
    }
    if let Some(new_prompt) = mutation.prompt {
        current.prompt = Some(new_prompt);
    }
    if let Some(new_label) = mutation.name {
        current.name = Some(new_label);
    }
    if let Some(new_enabled) = mutation.enabled {
        current.enabled = new_enabled;
    }
    if let Some(new_delivery) = mutation.delivery {
        current.delivery = new_delivery;
    }
    if let Some(new_principal) = mutation.delivery_principal {
        current.delivery_principal = new_principal;
    }
    if let Some(new_model) = mutation.model {
        current.model = Some(new_model);
    }
    if let Some(new_scope) = mutation.session_target {
        current.session_target = new_scope;
    }
    if let Some(new_delete) = mutation.delete_after_run {
        current.delete_after_run = new_delete;
    }
    if let Some(new_ctx) = mutation.context {
        current.context = new_ctx;
    }
    if let Some(new_deliver) = mutation.deliver {
        current.deliver = new_deliver;
    }

    if let Some(rearm_terminal_at) = sched_transition {
        current.next_run = next_run_for_schedule(&current.schedule, at_time)?;
        if rearm_terminal_at {
            current.last_run = Option::None;
            current.last_status = Option::None;
            current.last_output = Option::None;
            current.terminal_state = Option::None;
            current.enabled = true;
        }
    }

    let encoded_sched = serde_json::to_string(&current.schedule)?;
    let encoded_delivery = serde_json::to_string(&current.delivery)?;
    let enabled_int = i32::from(current.enabled);
    let delete_int = i32::from(current.delete_after_run);
    let next_run_str = current.next_run.to_rfc3339();
    let last_run_str = current.last_run.map(|ts| ts.to_rfc3339());
    let terminal_str = current.terminal_state.map(CronJobTerminalState::as_str);

    let update_outcome = with_connection(cfg, |db| {
        let updated_rows = db
            .execute(
                UPDATE_CRON_JOB_FENCED_SQL,
                rusqlite::params![
                    current.expression.as_str(),
                    current.command.as_str(),
                    encoded_sched.as_str(),
                    current.job_type.as_str(),
                    current.prompt.as_deref(),
                    current.name.as_deref(),
                    current.session_target.as_str(),
                    current.model.as_deref(),
                    enabled_int,
                    encoded_delivery.as_str(),
                    delete_int,
                    next_run_str.as_str(),
                    last_run_str.as_deref(),
                    current.last_status.as_deref(),
                    current.last_output.as_deref(),
                    terminal_str,
                    current.approval_grant_json.as_deref(),
                    current.claim.as_ref().map(|c| c.worker_id.as_str()),
                    current.claim.as_ref().map(|c| c.attempt_id.as_str()),
                    current.claim.as_ref().map(|c| format_claim_time(c.claimed_at)),
                    current.claim.as_ref().map(|c| format_claim_time(c.expires_at)),
                    current.id.as_str(),
                    prior_next_run.as_str(),
                    prior_sched_json.as_str(),
                    prior_expr.as_str(),
                    prior_status.as_deref(),
                    prior_claim.as_ref().map(|c| c.worker_id.as_str()),
                    prior_claim.as_ref().map(|c| c.attempt_id.as_str()),
                    prior_claim.as_ref().map(|c| format_claim_time(c.claimed_at)),
                    prior_claim.as_ref().map(|c| format_claim_time(c.expires_at)),
                    current.delivery_principal.sender.as_deref(),
                    current.delivery_principal.channel.as_deref(),
                    current.delivery_principal.chat_type.as_deref(),
                    command_created_via,
                    rewritten_creator.is_some(),
                    rewritten_creator.as_ref().and_then(CreatorStamp::level_column),
                    rewritten_creator.as_ref().and_then(|c| c.agent.as_deref()),
                    current.context.as_str(),
                    current.deliver.as_str(),
                ],
            )
            .context("sqlite cron_jobs update failed")?;
        if updated_rows == 0 {
            anyhow::bail!("cron job '{}' was deleted or modified concurrently", current.id);
        }
        let evt_kind = match (previously_enabled, current.enabled) {
            (true, false) => "cron.job.disabled",
            (false, true) => "cron.job.enabled",
            _ => "cron.job.updated",
        };
        if let Some(lineage) = load_job_lineage(db, &current.id)? {
            let evt_payload = serde_json::json!({
                "enabled": current.enabled,
                "expression": current.expression,
                "kind": current.job_type.as_str(),
            })
            .to_string();
            insert_job_event(
                db,
                &workspace_id(cfg),
                &current.id,
                lineage,
                evt_kind,
                current.last_status.as_deref(),
                Some(evt_payload.as_str()),
            )?;
        }
        Ok(())
    });
    update_outcome?;

    get_job(cfg, target_id)
}

#[cfg(test)] // test-reschedule
pub fn reschedule_after_run(cfg: &'_ Config, current: &'_ CronJob, ok: bool, raw_output: &'_ str) -> Result<()> {
    if matches!(current.schedule, Schedule::At { .. }) {
        anyhow::bail!("Schedule::At is terminal after its attempt and cannot be rescheduled");
    }
    if let Some(pg) = pg_store(cfg)? {
        return pg.reschedule_after_run(&workspace_id(cfg), current, ok, raw_output);
    }
    let finished_ts = Utc::now();
    let upcoming = next_run_for_schedule(&current.schedule, finished_ts)?;
    let run_state = super::agent_jobs::run_status(ok, raw_output);
    let capped_out = stored_cron_output(raw_output);
    let upcoming_str = upcoming.to_rfc3339();
    let finished_str = finished_ts.to_rfc3339();

    with_connection(cfg, |db| {
        db.execute(
            "UPDATE cron_jobs SET next_run = ?1, last_run = ?2, last_status = ?3, last_output = ?4 WHERE id = ?5",
            params![upcoming_str, finished_str, run_state, capped_out, current.id],
        )
        .context("sqlite cron_jobs reschedule failed")?;
        if let Some(lineage) = load_job_lineage(db, &current.id)? {
            let evt_payload = serde_json::json!({
                "next_run": upcoming_str,
                "success": ok,
            })
            .to_string();
            insert_job_event(
                db,
                &workspace_id(cfg),
                &current.id,
                lineage,
                "cron.job.rescheduled",
                Some(run_state),
                Some(evt_payload.as_str()),
            )?;
        }
        Ok(())
    })
}

/// The persisted job revision, independent of claims and execution attempts.
pub fn job_revision(cfg: &'_ Config, target_id: &'_ str) -> Result<u64> {
    if let Some(pg) = pg_store(cfg)? {
        return pg.job_revision(target_id);
    }
    with_connection(cfg, |db| {
        let rev: i64 = db.query_row("SELECT version FROM cron_jobs WHERE id=?1", [target_id], |r| r.get(0))?;
        Ok(u64::try_from(rev)?)
    })
}

#[cfg(test)] // cron-store-tests
#[allow(clippy::indexing_slicing)]
mod tests; // store-test-suite
