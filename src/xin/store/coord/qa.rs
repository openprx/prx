//! Independent developer delivery and QA exit gate persistence (`AUTO-08`).

use anyhow::Result;
use rusqlite::params;

use super::super::connection::{authoritative_now, with_immediate_connection};
use super::super::rows::stored_task_output;
use super::lifecycle::{
    LifecycleReceiptOutcome, LifecycleStage, insert_receipt_if_absent_in_tx, load_receipt_in_tx, next_monotonic_stage,
};
use super::load_coord_task;
use super::notices::evaluate_ready_dependents_in_tx;
use crate::config::Config;

#[derive(Debug, Clone)]
pub struct DevDeliveryInput {
    pub project_id: String,
    pub task_id: String,
    pub run_id: Option<String>,
    pub lease_epoch: i64,
    pub dev_actor: String,
    pub repo_sha: Option<String>,
    pub artifact_path: Option<String>,
    pub self_test_mode: Option<String>,
    pub evidence_json: Option<String>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone)]
pub struct QaEvaluationInput {
    pub project_id: String,
    pub task_id: String,
    pub run_id: Option<String>,
    pub lease_epoch: Option<i64>,
    pub qa_actor: String,
    pub verification_mode: String,
    pub verdict: String,
    pub artifact_path: Option<String>,
    pub evidence_json: Option<String>,
    pub summary: Option<String>,
}

/// Record developer delivery metadata (`dev_actor`, `repo_sha`, `artifact_path`, `self_test_mode`)
/// and hold the task at `pending_qa` until independent QA evaluates it (`AUTO-08`).
pub fn record_dev_delivery(config: &Config, input: DevDeliveryInput) -> Result<LifecycleReceiptOutcome> {
    let clean_actor = input.dev_actor.trim();
    if clean_actor.is_empty() {
        anyhow::bail!("task_deliver: dev_actor must not be empty");
    }
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, &input.task_id)? else {
            return Ok(LifecycleReceiptOutcome::NotFound);
        };
        if existing.project_id != input.project_id {
            return Ok(LifecycleReceiptOutcome::NotFound);
        };
        let run_id = input
            .run_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| existing.current_run_id.clone())
            .unwrap_or_else(|| format!("run-{}-{}", input.task_id, input.lease_epoch));

        if let Some(dup) = load_receipt_in_tx(conn, &input.task_id, &run_id, LifecycleStage::Delivered.as_str())? {
            if input.lease_epoch < dup.lease_epoch {
                return Ok(LifecycleReceiptOutcome::FenceMismatch {
                    expected_epoch: existing.lease_epoch,
                    actual_epoch: input.lease_epoch,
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
                expected_epoch: existing.lease_epoch,
                actual_epoch: input.lease_epoch,
                actual_status: existing.status,
            });
        }

        let now_str = authoritative_now(conn)?.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        let bounded_summary = input.summary.as_deref().map(stored_task_output);
        let (receipt, duplicate) = insert_receipt_if_absent_in_tx(
            conn,
            &input.project_id,
            &input.task_id,
            &run_id,
            next_epoch,
            LifecycleStage::Delivered,
            Some(clean_actor),
            Some("delivered"),
            input.self_test_mode.as_deref(),
            input.repo_sha.as_deref(),
            input.artifact_path.as_deref(),
            input.evidence_json.as_deref(),
            bounded_summary.as_deref(),
            &now_str,
        )?;
        let merged_stage = next_monotonic_stage(existing.lifecycle_stage.as_deref(), LifecycleStage::Delivered);
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = 'pending',
                 coord_status = 'pending_qa',
                 lifecycle_stage = ?1,
                 current_run_id = ?2,
                 dev_actor = ?3,
                 repo_sha = COALESCE(?4, repo_sha),
                 artifact_path = COALESCE(?5, artifact_path),
                 evidence_json = COALESCE(?6, evidence_json),
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 lease_epoch = ?7,
                 last_output = COALESCE(?8, last_output),
                 updated_at = ?9
             WHERE id = ?10 AND project_id = ?11",
            params![
                merged_stage,
                run_id,
                clean_actor,
                input.repo_sha,
                input.artifact_path,
                input.evidence_json,
                next_epoch,
                bounded_summary,
                now_str,
                input.task_id,
                input.project_id,
            ],
        )?;
        let updated = load_coord_task(conn, &input.task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{}' missing after delivery", input.task_id))?;
        Ok(LifecycleReceiptOutcome::Recorded {
            receipt: Box::new(receipt),
            task: Box::new(updated),
            duplicate,
            ready_notices: Vec::new(),
        })
    })
}

/// Evaluate the independent QA hard exit gate (`AUTO-08`).
pub fn evaluate_qa_gate(config: &Config, input: QaEvaluationInput) -> Result<LifecycleReceiptOutcome> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, &input.task_id)? else {
            return Ok(LifecycleReceiptOutcome::NotFound);
        };
        if existing.project_id != input.project_id {
            return Ok(LifecycleReceiptOutcome::NotFound);
        }
        if let Some(submitted_epoch) = input.lease_epoch
            && submitted_epoch < existing.lease_epoch
        {
            return Ok(LifecycleReceiptOutcome::FenceMismatch {
                expected_epoch: existing.lease_epoch,
                actual_epoch: submitted_epoch,
                actual_status: existing.status,
            });
        }

        let run_id = input
            .run_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| existing.current_run_id.clone())
            .unwrap_or_else(|| format!("run-{}-{}", input.task_id, existing.lease_epoch));

        if let Some(dup) = load_receipt_in_tx(conn, &input.task_id, &run_id, LifecycleStage::Accepted.as_str())? {
            return Ok(LifecycleReceiptOutcome::Recorded {
                receipt: Box::new(dup),
                task: Box::new(existing),
                duplicate: true,
                ready_notices: Vec::new(),
            });
        }

        let clean_qa = input.qa_actor.trim();
        let clean_mode = input.verification_mode.trim();
        let clean_verdict = input.verdict.trim();
        let effective_artifact = input
            .artifact_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                existing
                    .artifact_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        let effective_evidence = input
            .evidence_json
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "{}" && *s != "null");
        let requires_real_runtime = existing.qa_mode_required.as_deref() != Some("mock_allowed");

        let mut rejection: Option<String> = None;
        if clean_qa.is_empty() {
            rejection = Some("qa_gate_rejected: missing independent qa_actor".to_string());
        } else if existing.dev_actor.as_deref().is_some_and(|dev| dev.trim() == clean_qa) {
            rejection = Some(format!(
                "qa_gate_rejected: self_certification_forbidden (qa_actor '{clean_qa}' == dev_actor)"
            ));
        } else if clean_verdict != "passed" {
            rejection = Some(format!(
                "qa_gate_rejected: verdict is '{clean_verdict}' (must be 'passed')"
            ));
        } else if requires_real_runtime && clean_mode != "real_runtime" {
            rejection = Some(format!(
                "qa_gate_rejected: verification_mode '{clean_mode}' cannot satisfy required 'real_runtime'"
            ));
        } else if effective_artifact.is_none() || effective_evidence.is_none() {
            rejection =
                Some("qa_gate_rejected: missing_evidence (artifact_path and evidence_json are required)".to_string());
        }

        let now_str = authoritative_now(conn)?.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        let bounded_summary = input.summary.as_deref().map(stored_task_output);

        if let Some(reason) = rejection {
            let hold_status = if matches!(clean_verdict, "not_executed" | "missing_evidence")
                || effective_artifact.is_none()
                || effective_evidence.is_none()
            {
                "pending_qa"
            } else {
                "qa_blocked"
            };
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = 'pending',
                     coord_status = ?1,
                     qa_actor = ?2,
                     verification_mode = ?3,
                     qa_verdict = ?4,
                     wait_reason = ?5,
                     lease_epoch = ?6,
                     last_output = COALESCE(?7, last_output),
                     updated_at = ?8
                 WHERE id = ?9 AND project_id = ?10",
                params![
                    hold_status,
                    clean_qa,
                    clean_mode,
                    clean_verdict,
                    reason,
                    next_epoch,
                    bounded_summary,
                    now_str,
                    input.task_id,
                    input.project_id,
                ],
            )?;
            let held = load_coord_task(conn, &input.task_id)?
                .ok_or_else(|| anyhow::anyhow!("Task '{}' missing after QA rejection", input.task_id))?;
            return Ok(LifecycleReceiptOutcome::GateRejected {
                task: Box::new(held),
                reason,
            });
        }

        let (receipt, duplicate) = insert_receipt_if_absent_in_tx(
            conn,
            &input.project_id,
            &input.task_id,
            &run_id,
            next_epoch,
            LifecycleStage::Accepted,
            Some(clean_qa),
            Some(clean_verdict),
            Some(clean_mode),
            existing.repo_sha.as_deref(),
            effective_artifact,
            effective_evidence,
            bounded_summary.as_deref(),
            &now_str,
        )?;
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = 'completed',
                 coord_status = 'completed',
                 lifecycle_stage = 'accepted',
                 enabled = 0,
                 qa_actor = ?1,
                 verification_mode = ?2,
                 qa_verdict = ?3,
                 artifact_path = COALESCE(?4, artifact_path),
                 evidence_json = COALESCE(?5, evidence_json),
                 blocker_class = NULL,
                 wait_reason = NULL,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 lease_epoch = ?6,
                 last_status = 'completed',
                 last_output = COALESCE(?7, last_output),
                 updated_at = ?8
             WHERE id = ?9 AND project_id = ?10",
            params![
                clean_qa,
                clean_mode,
                clean_verdict,
                effective_artifact,
                effective_evidence,
                next_epoch,
                bounded_summary,
                now_str,
                input.task_id,
                input.project_id,
            ],
        )?;
        let notices = evaluate_ready_dependents_in_tx(conn, &input.project_id, &input.task_id, next_epoch, &now_str)?;
        let completed = load_coord_task(conn, &input.task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{}' missing after QA acceptance", input.task_id))?;
        Ok(LifecycleReceiptOutcome::Recorded {
            receipt: Box::new(receipt),
            task: Box::new(completed),
            duplicate,
            ready_notices: notices,
        })
    })
}
