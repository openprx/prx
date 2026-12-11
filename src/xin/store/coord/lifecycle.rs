//! 4-stage monotonic result receipts, deduplication, stale epoch fencing,
//! and interrupted-run state verification (`AUTO-03`).

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::super::connection::{authoritative_now, with_connection, with_immediate_connection};
use super::super::rows::stored_task_output;
use super::notices::{StageReadyNotice, evaluate_ready_dependents_in_tx};
use super::{ProjectCoordTask, base_xin_status_for_coord, generate_short_id, load_coord_task};
use crate::config::Config;

/// Monotonic 4-stage lifecycle record (`AUTO-03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleStage {
    Executed,
    Delivered,
    Acknowledged,
    Accepted,
}

impl LifecycleStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Executed => "executed",
            Self::Delivered => "delivered",
            Self::Acknowledged => "acknowledged",
            Self::Accepted => "accepted",
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::Executed => 1,
            Self::Delivered => 2,
            Self::Acknowledged => 3,
            Self::Accepted => 4,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "executed" => Some(Self::Executed),
            "delivered" => Some(Self::Delivered),
            "acknowledged" => Some(Self::Acknowledged),
            "accepted" => Some(Self::Accepted),
            _ => None,
        }
    }
}

/// Persisted receipt row in `xin_coord_receipts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoordReceipt {
    pub receipt_id: String,
    pub project_id: String,
    pub task_id: String,
    pub run_id: String,
    pub lease_epoch: i64,
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct LifecycleReceiptInput {
    pub project_id: String,
    pub task_id: String,
    pub run_id: String,
    pub lease_epoch: i64,
    pub stage: LifecycleStage,
    pub actor: Option<String>,
    pub verdict: Option<String>,
    pub verification_mode: Option<String>,
    pub repo_sha: Option<String>,
    pub artifact_path: Option<String>,
    pub evidence_json: Option<String>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleReceiptOutcome {
    Recorded {
        receipt: Box<CoordReceipt>,
        task: Box<ProjectCoordTask>,
        duplicate: bool,
        ready_notices: Vec<StageReadyNotice>,
    },
    NotFound,
    FenceMismatch {
        expected_epoch: i64,
        actual_epoch: i64,
        actual_status: String,
    },
    GateRejected {
        task: Box<ProjectCoordTask>,
        reason: String,
    },
}

/// Verification resolution for an interrupted `pending_verification` run (`AUTO-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyResolution {
    ConfirmCompleted { run_id: Option<String> },
    AuthorizeRetry { evidence_fingerprint: String },
}

fn map_receipt_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CoordReceipt> {
    Ok(CoordReceipt {
        receipt_id: row.get(0)?,
        project_id: row.get(1)?,
        task_id: row.get(2)?,
        run_id: row.get(3)?,
        lease_epoch: row.get(4)?,
        stage: row.get(5)?,
        actor: row.get(6)?,
        verdict: row.get(7)?,
        verification_mode: row.get(8)?,
        repo_sha: row.get(9)?,
        artifact_path: row.get(10)?,
        evidence_json: row.get(11)?,
        summary: row.get(12)?,
        created_at: row.get(13)?,
    })
}

pub(super) fn load_receipt_in_tx(
    conn: &Connection,
    task_id: &str,
    run_id: &str,
    stage: &str,
) -> Result<Option<CoordReceipt>> {
    conn.query_row(
        "SELECT receipt_id, project_id, task_id, run_id, lease_epoch, stage, actor, verdict,
                verification_mode, repo_sha, artifact_path, evidence_json, summary, created_at
         FROM xin_coord_receipts
         WHERE task_id = ?1 AND run_id = ?2 AND stage = ?3",
        params![task_id, run_id, stage],
        map_receipt_row,
    )
    .optional()
    .map_err(Into::into)
}

pub(super) fn insert_receipt_if_absent_in_tx(
    conn: &Connection,
    project_id: &str,
    task_id: &str,
    run_id: &str,
    lease_epoch: i64,
    stage: LifecycleStage,
    actor: Option<&str>,
    verdict: Option<&str>,
    verification_mode: Option<&str>,
    repo_sha: Option<&str>,
    artifact_path: Option<&str>,
    evidence_json: Option<&str>,
    summary: Option<&str>,
    now_str: &str,
) -> Result<(CoordReceipt, bool)> {
    if let Some(existing) = load_receipt_in_tx(conn, task_id, run_id, stage.as_str())? {
        return Ok((existing, true));
    }
    let receipt_id = generate_short_id("rcpt");
    conn.execute(
        "INSERT INTO xin_coord_receipts (
            receipt_id, project_id, task_id, run_id, lease_epoch, stage, actor, verdict,
            verification_mode, repo_sha, artifact_path, evidence_json, summary, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            receipt_id,
            project_id,
            task_id,
            run_id,
            lease_epoch,
            stage.as_str(),
            actor,
            verdict,
            verification_mode,
            repo_sha,
            artifact_path,
            evidence_json,
            summary,
            now_str,
        ],
    )?;
    let inserted = load_receipt_in_tx(conn, task_id, run_id, stage.as_str())?
        .ok_or_else(|| anyhow::anyhow!("Inserted receipt missing on readback"))?;
    Ok((inserted, false))
}

pub(super) fn next_monotonic_stage(current: Option<&str>, candidate: LifecycleStage) -> &'static str {
    if let Some(cur_raw) = current
        && let Some(cur) = LifecycleStage::parse(cur_raw)
        && cur.rank() > candidate.rank()
    {
        return cur.as_str();
    }
    candidate.as_str()
}

/// Record an idempotent, `lease_epoch`-fenced lifecycle receipt (`executed`, `delivered`, `acknowledged`).
pub fn record_lifecycle_receipt(config: &Config, input: LifecycleReceiptInput) -> Result<LifecycleReceiptOutcome> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, &input.task_id)? else {
            return Ok(LifecycleReceiptOutcome::NotFound);
        };
        if existing.project_id != input.project_id {
            return Ok(LifecycleReceiptOutcome::NotFound);
        }
        let clean_run_id = input.run_id.trim();
        if let Some(dup) = load_receipt_in_tx(conn, &input.task_id, clean_run_id, input.stage.as_str())? {
            if input.lease_epoch < dup.lease_epoch {
                return Ok(LifecycleReceiptOutcome::FenceMismatch {
                    expected_epoch: input.lease_epoch,
                    actual_epoch: existing.lease_epoch,
                    actual_status: existing.status,
                });
            }
            return Ok(LifecycleReceiptOutcome::Recorded {
                receipt: Box::new(dup),
                task: Box::new(existing),
                duplicate: true,
                ready_notices: Vec::new(),
            });
        }
        if input.lease_epoch < existing.lease_epoch {
            return Ok(LifecycleReceiptOutcome::FenceMismatch {
                expected_epoch: input.lease_epoch,
                actual_epoch: existing.lease_epoch,
                actual_status: existing.status,
            });
        }
        if existing.status == "cancelled"
            || existing.control_state.as_deref() == Some("cancelled")
            || existing.lifecycle_stage.as_deref() == Some("accepted")
        {
            return Ok(LifecycleReceiptOutcome::GateRejected {
                reason: format!(
                    "receipt_rejected_terminal_state: task '{}' is already terminal ('{}')",
                    existing.task_id,
                    existing.lifecycle_stage.as_deref().unwrap_or(&existing.status)
                ),
                task: Box::new(existing),
            });
        }
        if let Some(ref cur_run) = existing.current_run_id
            && !clean_run_id.is_empty()
            && clean_run_id != cur_run
        {
            return Ok(LifecycleReceiptOutcome::GateRejected {
                reason: format!(
                    "stale_or_mismatched_run_id: submitted run_id '{clean_run_id}' does not match current_run_id '{cur_run}'"
                ),
                task: Box::new(existing),
            });
        }

        let now_str = authoritative_now(conn)?.to_rfc3339();
        let bounded_summary = input.summary.as_deref().map(stored_task_output);
        let is_uncertain = input
            .verdict
            .as_deref()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("uncertain"));
        let (receipt, duplicate) = insert_receipt_if_absent_in_tx(
            conn,
            &input.project_id,
            &input.task_id,
            clean_run_id,
            input.lease_epoch,
            input.stage,
            input.actor.as_deref(),
            input.verdict.as_deref(),
            input.verification_mode.as_deref(),
            input.repo_sha.as_deref(),
            input.artifact_path.as_deref(),
            input.evidence_json.as_deref(),
            bounded_summary.as_deref(),
            &now_str,
        )?;
        let merged_stage = next_monotonic_stage(existing.lifecycle_stage.as_deref(), input.stage);
        if is_uncertain {
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = 'stale',
                     coord_status = 'pending_verification',
                     qa_verdict = 'uncertain',
                     wait_reason = 'uncertain_outcome_requires_verification',
                     lifecycle_stage = ?1,
                     current_run_id = COALESCE(current_run_id, ?2),
                     evidence_json = COALESCE(?3, evidence_json),
                     lease_epoch = lease_epoch + 1,
                     lease_owner = NULL,
                     lease_expires_at = NULL,
                     updated_at = ?4
                 WHERE id = ?5 AND project_id = ?6",
                params![
                    merged_stage,
                    clean_run_id,
                    input.evidence_json,
                    now_str,
                    input.task_id,
                    input.project_id,
                ],
            )?;
        } else {
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     lifecycle_stage = ?1,
                     current_run_id = COALESCE(current_run_id, ?2),
                     evidence_json = COALESCE(?3, evidence_json),
                     updated_at = ?4
                 WHERE id = ?5 AND project_id = ?6",
                params![
                    merged_stage,
                    clean_run_id,
                    input.evidence_json,
                    now_str,
                    input.task_id,
                    input.project_id,
                ],
            )?;
        }
        let updated = load_coord_task(conn, &input.task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{}' missing after receipt", input.task_id))?;
        Ok(LifecycleReceiptOutcome::Recorded {
            receipt: Box::new(receipt),
            task: Box::new(updated),
            duplicate,
            ready_notices: Vec::new(),
        })
    })
}

/// List all persisted 4-stage lifecycle receipts for `(project_id, task_id)`.
pub fn list_task_receipts(config: &Config, project_id: &str, task_id: &str) -> Result<Vec<CoordReceipt>> {
    if !super::super::xin_db_path(config).exists() {
        return Ok(Vec::new());
    }
    with_connection(config, |conn| {
        let mut stmt = conn.prepare(
            "SELECT receipt_id, project_id, task_id, run_id, lease_epoch, stage, actor, verdict,
                    verification_mode, repo_sha, artifact_path, evidence_json, summary, created_at
             FROM xin_coord_receipts
             WHERE project_id = ?1 AND task_id = ?2
             ORDER BY created_at ASC, receipt_id ASC",
        )?;
        let rows = stmt.query_map(params![project_id, task_id], map_receipt_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    })
}

/// Resolve an interrupted `pending_verification` task before allowing any re-claim (`AUTO-03`).
pub fn verify_interrupted_task_state(
    config: &Config,
    project_id: &str,
    task_id: &str,
    resolution: VerifyResolution,
    summary: Option<&str>,
) -> Result<(ProjectCoordTask, Vec<StageReadyNotice>)> {
    with_immediate_connection(config, |conn| {
        let existing = load_coord_task(conn, task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' not found in project '{project_id}'"))?;
        if existing.project_id != project_id {
            anyhow::bail!("Task '{task_id}' does not belong to project '{project_id}'");
        }
        if existing.status != "pending_verification" {
            anyhow::bail!(
                "Task '{task_id}' is in state '{}', expected 'pending_verification'",
                existing.status
            );
        }
        let now_str = authoritative_now(conn)?.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        let bounded_summary = summary.map(stored_task_output);

        match resolution {
            VerifyResolution::ConfirmCompleted { run_id } => {
                let effective_run = run_id
                    .or_else(|| existing.current_run_id.clone())
                    .unwrap_or_else(|| format!("run-{task_id}-{next_epoch}"));
                insert_receipt_if_absent_in_tx(
                    conn,
                    project_id,
                    task_id,
                    &effective_run,
                    next_epoch,
                    LifecycleStage::Executed,
                    Some("recovery_verifier"),
                    Some("confirmed_completed"),
                    None,
                    None,
                    None,
                    existing.evidence_json.as_deref(),
                    bounded_summary.as_deref(),
                    &now_str,
                )?;
                let target_coord = if existing.qa_mode_required.is_some() {
                    "pending_qa"
                } else {
                    "completed"
                };
                let target_base = base_xin_status_for_coord(target_coord);
                conn.execute(
                    "UPDATE xin_tasks
                     SET version = version + 1,
                         status = ?1,
                         coord_status = ?2,
                         lifecycle_stage = 'executed',
                         lease_epoch = ?3,
                         qa_verdict = NULL,
                         wait_reason = NULL,
                         last_output = COALESCE(?4, last_output),
                         updated_at = ?5
                     WHERE id = ?6 AND project_id = ?7",
                    params![
                        target_base,
                        target_coord,
                        next_epoch,
                        bounded_summary,
                        now_str,
                        task_id,
                        project_id
                    ],
                )?;
                let notices = if target_coord == "completed" {
                    evaluate_ready_dependents_in_tx(conn, project_id, task_id, next_epoch, &now_str)?
                } else {
                    Vec::new()
                };
                let updated = load_coord_task(conn, task_id)?
                    .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after state verification"))?;
                Ok((updated, notices))
            }
            VerifyResolution::AuthorizeRetry { evidence_fingerprint } => {
                let clean_fp = evidence_fingerprint.trim();
                if clean_fp.is_empty() {
                    anyhow::bail!("verify_interrupted_task_state: non-empty evidence_fingerprint required for retry");
                }
                conn.execute(
                    "UPDATE xin_tasks
                     SET version = version + 1,
                         status = 'pending',
                         coord_status = 'pending',
                         lease_epoch = ?1,
                         last_evidence_fingerprint = ?2,
                         qa_verdict = NULL,
                         wait_reason = NULL,
                         last_output = COALESCE(?3, last_output),
                         updated_at = ?4
                     WHERE id = ?5 AND project_id = ?6",
                    params![next_epoch, clean_fp, bounded_summary, now_str, task_id, project_id],
                )?;
                let updated = load_coord_task(conn, task_id)?
                    .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after retry authorization"))?;
                Ok((updated, Vec::new()))
            }
        }
    })
}
