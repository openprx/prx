//! Deduplicated stage-completion readiness notices and non-interrupting mailbox delivery (`AUTO-02`).

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::super::connection::{authoritative_now, with_connection, with_immediate_connection};
use super::{controls, deps, load_coord_task};
use crate::config::Config;

/// Deduplicated stage-completion readiness notice (`AUTO-02`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageReadyNotice {
    pub notice_id: String,
    pub project_id: String,
    pub completed_task_id: String,
    pub completed_epoch: i64,
    pub ready_task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_session_key: Option<String>,
    pub delivery_status: String,
    pub attempt_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub payload_json: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<String>,
}

/// Evaluate direct dependents of `completed_task_id` and persist deduplicated readiness notices (`AUTO-02`).
pub(super) fn evaluate_ready_dependents_in_tx(
    conn: &Connection,
    project_id: &str,
    completed_task_id: &str,
    completed_epoch: i64,
    now_str: &str,
) -> Result<Vec<StageReadyNotice>> {
    if controls::project_pause_reason_in_tx(conn, project_id)?.is_some() {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT task_id FROM xin_coord_deps
         WHERE project_id = ?1 AND depends_on = ?2
         ORDER BY task_id ASC",
    )?;
    let direct_dependents = stmt
        .query_map(params![project_id, completed_task_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    if direct_dependents.is_empty() {
        return Ok(Vec::new());
    }

    let project_notify_session: Option<String> = conn
        .query_row(
            "SELECT notify_session_key FROM xin_coord_controls WHERE project_id = ?1",
            params![project_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();

    let mut emitted = Vec::new();
    for dep_task_id in direct_dependents {
        let Some(dep_task) = load_coord_task(conn, &dep_task_id)? else {
            continue;
        };
        if !matches!(dep_task.status.as_str(), "pending" | "queued_resource") {
            continue;
        }
        if !deps::unmet_dependencies_in_tx(conn, project_id, &dep_task_id)?.is_empty() {
            continue;
        }
        let notice_id = format!("notice:{project_id}:{completed_task_id}:{completed_epoch}:{dep_task_id}");
        let target_session_key = dep_task
            .notify_session_key
            .clone()
            .or_else(|| dep_task.assignee_session_key.clone())
            .or_else(|| project_notify_session.clone());
        let payload_json = serde_json::json!({
            "project_id": project_id,
            "completed_task_id": completed_task_id,
            "completed_epoch": completed_epoch,
            "ready_task_id": dep_task_id,
            "ready_task_name": dep_task.name,
        })
        .to_string();

        let inserted = conn.execute(
            "INSERT OR IGNORE INTO xin_coord_notices (
                notice_id, project_id, completed_task_id, completed_epoch, ready_task_id,
                target_session_key, delivery_status, attempt_count, payload_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', 0, ?7, ?8)",
            params![
                notice_id,
                project_id,
                completed_task_id,
                completed_epoch,
                dep_task_id,
                target_session_key,
                payload_json,
                now_str,
            ],
        )?;
        if inserted > 0 {
            emitted.push(StageReadyNotice {
                notice_id,
                project_id: project_id.to_string(),
                completed_task_id: completed_task_id.to_string(),
                completed_epoch,
                ready_task_id: dep_task_id,
                target_session_key,
                delivery_status: "pending".to_string(),
                attempt_count: 0,
                last_error: None,
                payload_json,
                created_at: now_str.to_string(),
                delivered_at: None,
            });
        }
    }
    Ok(emitted)
}

fn map_notice_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StageReadyNotice> {
    let attempts_raw: i64 = row.get(7)?;
    Ok(StageReadyNotice {
        notice_id: row.get(0)?,
        project_id: row.get(1)?,
        completed_task_id: row.get(2)?,
        completed_epoch: row.get(3)?,
        ready_task_id: row.get(4)?,
        target_session_key: row.get(5)?,
        delivery_status: row.get(6)?,
        attempt_count: u32::try_from(attempts_raw.max(0)).unwrap_or(u32::MAX),
        last_error: row.get(8)?,
        payload_json: row.get(9)?,
        created_at: row.get(10)?,
        delivered_at: row.get(11)?,
    })
}

/// Poll persisted stage-completion readiness notices for `project_id` (`AUTO-02`).
pub fn poll_project_notices(
    config: &Config,
    project_id: &str,
    include_all: bool,
    acknowledge: bool,
) -> Result<Vec<StageReadyNotice>> {
    if !super::super::xin_db_path(config).exists() {
        return Ok(Vec::new());
    }
    if acknowledge {
        with_immediate_connection(config, |conn| {
            let now_str = authoritative_now(conn)?.to_rfc3339();
            let mut stmt = conn.prepare(
                "SELECT notice_id, project_id, completed_task_id, completed_epoch, ready_task_id,
                        target_session_key, delivery_status, attempt_count, last_error,
                        payload_json, created_at, delivered_at
                 FROM xin_coord_notices
                 WHERE project_id = ?1
                   AND (?2 = 1 OR delivery_status IN ('pending', 'delivered'))
                 ORDER BY created_at ASC, notice_id ASC",
            )?;
            let mut notices = stmt
                .query_map(
                    params![project_id, if include_all { 1_i64 } else { 0_i64 }],
                    map_notice_row,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            conn.execute(
                "UPDATE xin_coord_notices
                 SET delivery_status = 'acknowledged',
                     delivered_at = COALESCE(delivered_at, ?1)
                 WHERE project_id = ?2 AND delivery_status IN ('pending', 'delivered')",
                params![now_str, project_id],
            )?;
            for notice in &mut notices {
                if notice.delivery_status != "acknowledged" {
                    notice.delivery_status = "acknowledged".to_string();
                    if notice.delivered_at.is_none() {
                        notice.delivered_at = Some(now_str.clone());
                    }
                }
            }
            Ok(notices)
        })
    } else {
        with_connection(config, |conn| {
            let mut stmt = conn.prepare(
                "SELECT notice_id, project_id, completed_task_id, completed_epoch, ready_task_id,
                        target_session_key, delivery_status, attempt_count, last_error,
                        payload_json, created_at, delivered_at
                 FROM xin_coord_notices
                 WHERE project_id = ?1
                   AND (?2 = 1 OR delivery_status IN ('pending', 'delivered'))
                 ORDER BY created_at ASC, notice_id ASC",
            )?;
            let rows = stmt.query_map(
                params![project_id, if include_all { 1_i64 } else { 0_i64 }],
                map_notice_row,
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
        })
    }
}

fn deterministic_notice_uuid(notice_id: &str) -> Uuid {
    let digest = Sha256::digest(notice_id.as_bytes());
    let mut bytes = [0_u8; 16];
    for (dst, src) in bytes.iter_mut().zip(digest.iter()) {
        *dst = *src;
    }
    if let Some(b6) = bytes.get_mut(6) {
        *b6 = (*b6 & 0x0f) | 0x40;
    }
    if let Some(b8) = bytes.get_mut(8) {
        *b8 = (*b8 & 0x3f) | 0x80;
    }
    Uuid::from_bytes(bytes)
}

/// Attempt non-interrupting `SqliteMailboxSender::send_with_id` delivery for pending notices
/// that have a registered `target_session_key` resolving to a real workspace session.
/// Unresolvable or failed deliveries remain `pending` with `last_error` for reconciliation.
pub async fn deliver_stage_ready_notices(
    config: &Config,
    session_probe: Option<&dyn crate::memory::project_scope::ProjectDefectStore>,
    project_id: &str,
) -> Result<usize> {
    if !super::super::xin_db_path(config).exists() {
        return Ok(0);
    }
    let cfg_read = config.clone();
    let pid_read = project_id.to_string();
    let (pending, owner_override) = crate::runtime::blocking::spawn_blocking(move || -> Result<_> {
        with_connection(&cfg_read, |conn| {
            let owner_opt: Option<String> = conn
                .query_row(
                    "SELECT notify_owner_id FROM xin_coord_controls WHERE project_id = ?1",
                    params![pid_read],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
            let mut stmt = conn.prepare(
                "SELECT notice_id, project_id, completed_task_id, completed_epoch, ready_task_id,
                        target_session_key, delivery_status, attempt_count, last_error,
                        payload_json, created_at, delivered_at
                 FROM xin_coord_notices
                 WHERE project_id = ?1
                   AND delivery_status = 'pending'
                   AND target_session_key IS NOT NULL
                   AND attempt_count < 8
                 ORDER BY created_at ASC, notice_id ASC
                 LIMIT 50",
            )?;
            let list = stmt
                .query_map(params![pid_read], map_notice_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((list, owner_opt))
        })
    })
    .await??;

    if pending.is_empty() {
        return Ok(0);
    }

    let ws_id = config.workspace_id().into_owned();
    let owner_id =
        owner_override.unwrap_or_else(|| crate::runtime::envelope::RuntimeEnvelope::terminal_owner_id(&ws_id));
    let runtime_res = crate::messaging::runtime::MessagingRuntime::for_config(config);

    let mut delivered_count = 0usize;
    for notice in pending {
        let Some(ref target_session) = notice.target_session_key else {
            continue;
        };
        let resolvable = match session_probe {
            Some(probe) => probe.has_registered_session(target_session).await.unwrap_or(false),
            None => false,
        };
        let send_outcome: std::result::Result<(), String> = if !resolvable {
            Err(format!(
                "unresolvable_recipient_session: target '{target_session}' is not a registered workspace session"
            ))
        } else {
            match runtime_res {
                Ok(ref runtime) => {
                    let source = runtime.address(&owner_id, target_session, "main");
                    let target = runtime.address(&owner_id, target_session, "main");
                    match runtime.bind(source, None) {
                        Ok(sender) => {
                            let text = format!(
                                "[project_coord:stage_ready] project={} completed={} ready={}",
                                notice.project_id, notice.completed_task_id, notice.ready_task_id
                            );
                            let msg_id = deterministic_notice_uuid(&notice.notice_id);
                            sender
                                .send_with_id(target, text, "text/plain".to_owned(), msg_id)
                                .await
                                .map(|_| ())
                                .map_err(|err| err.to_string())
                        }
                        Err(err) => Err(err.to_string()),
                    }
                }
                Err(ref err) => Err(err.to_string()),
            }
        };

        let cfg_upd = config.clone();
        let nid = notice.notice_id.clone();
        match send_outcome {
            Ok(()) => {
                delivered_count += 1;
                crate::runtime::blocking::spawn_blocking(move || -> Result<()> {
                    with_immediate_connection(&cfg_upd, |conn| {
                        let now_str = authoritative_now(conn)?.to_rfc3339();
                        conn.execute(
                            "UPDATE xin_coord_notices
                             SET delivery_status = 'delivered',
                                 delivered_at = ?1,
                                 attempt_count = attempt_count + 1,
                                 last_error = NULL
                             WHERE notice_id = ?2 AND delivery_status = 'pending'",
                            params![now_str, nid],
                        )?;
                        Ok(())
                    })
                })
                .await??;
            }
            Err(err_msg) => {
                crate::runtime::blocking::spawn_blocking(move || -> Result<()> {
                    with_immediate_connection(&cfg_upd, |conn| {
                        conn.execute(
                            "UPDATE xin_coord_notices
                             SET attempt_count = attempt_count + 1,
                                 last_error = ?1
                             WHERE notice_id = ?2 AND delivery_status = 'pending'",
                            params![err_msg, nid],
                        )?;
                        Ok(())
                    })
                })
                .await??;
            }
        }
    }
    Ok(delivered_count)
}
