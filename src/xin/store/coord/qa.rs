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
    pub verdict: Option<String>,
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

fn is_meaningful_evidence(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return false;
    }
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return match parsed {
            serde_json::Value::Null => false,
            serde_json::Value::String(s) => !s.trim().is_empty(),
            serde_json::Value::Array(arr) => !arr.is_empty(),
            serde_json::Value::Object(map) => !map.is_empty(),
            serde_json::Value::Bool(_) | serde_json::Value::Number(_) => true,
        };
    }
    true
}

/// Record developer delivery metadata (`dev_actor`, `repo_sha`, `artifact_path`, `self_test_mode`)
/// and hold the task at `pending_qa` (or `pending_verification` when uncertain) until independent QA evaluates it (`AUTO-08`).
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
        let submitted_run = input
            .run_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let run_id = submitted_run
            .clone()
            .or_else(|| existing.current_run_id.clone())
            .unwrap_or_else(|| format!("run-{}-{}", input.task_id, input.lease_epoch));

        if let Some(dup) = load_receipt_in_tx(conn, &input.task_id, &run_id, LifecycleStage::Delivered.as_str())? {
            if input.lease_epoch < dup.lease_epoch.saturating_sub(1) {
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
                    "delivery_rejected_terminal_state: task '{}' is already terminal ('{}')",
                    existing.task_id,
                    existing.lifecycle_stage.as_deref().unwrap_or(&existing.status)
                ),
                task: Box::new(existing),
            });
        }
        if existing.status == "pending_verification" {
            return Ok(LifecycleReceiptOutcome::GateRejected {
                reason: format!(
                    "delivery_rejected_pending_verification: task '{}' requires task_verify_state resolution before delivery",
                    existing.task_id
                ),
                task: Box::new(existing),
            });
        }
        if let (Some(sub_run), Some(cur_run)) = (submitted_run.as_deref(), existing.current_run_id.as_deref())
            && sub_run != cur_run
        {
            return Ok(LifecycleReceiptOutcome::GateRejected {
                reason: format!(
                    "stale_or_mismatched_run_id: submitted run_id '{sub_run}' does not match current_run_id '{cur_run}'"
                ),
                task: Box::new(existing),
            });
        }

        let now_str = authoritative_now(conn)?.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        let bounded_summary = input.summary.as_deref().map(stored_task_output);
        let clean_self_mode = input.self_test_mode.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let is_uncertain = input
            .verdict
            .as_deref()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("uncertain"))
            || clean_self_mode.is_some_and(|m| m.eq_ignore_ascii_case("uncertain"));
        let receipt_verdict = if is_uncertain { "uncertain" } else { "delivered" };

        let (receipt, duplicate) = insert_receipt_if_absent_in_tx(
            conn,
            &input.project_id,
            &input.task_id,
            &run_id,
            next_epoch,
            LifecycleStage::Delivered,
            Some(clean_actor),
            Some(receipt_verdict),
            clean_self_mode,
            input.repo_sha.as_deref(),
            input.artifact_path.as_deref(),
            input.evidence_json.as_deref(),
            bounded_summary.as_deref(),
            &now_str,
        )?;
        let merged_stage = next_monotonic_stage(existing.lifecycle_stage.as_deref(), LifecycleStage::Delivered);
        let (next_base_status, next_coord_status, next_qa_verdict, next_wait_reason) = if is_uncertain {
            (
                "stale",
                "pending_verification",
                Some("uncertain"),
                Some("uncertain_outcome_requires_verification"),
            )
        } else {
            ("pending", "pending_qa", None, None)
        };
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = ?1,
                 coord_status = ?2,
                 lifecycle_stage = ?3,
                 current_run_id = ?4,
                 dev_actor = ?5,
                 verification_mode = COALESCE(?6, verification_mode),
                 qa_verdict = ?7,
                 wait_reason = ?8,
                 repo_sha = COALESCE(?9, repo_sha),
                 artifact_path = COALESCE(?10, artifact_path),
                 evidence_json = COALESCE(?11, evidence_json),
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 lease_epoch = ?12,
                 last_output = COALESCE(?13, last_output),
                 updated_at = ?14
             WHERE id = ?15 AND project_id = ?16",
            params![
                next_base_status,
                next_coord_status,
                merged_stage,
                run_id,
                clean_actor,
                clean_self_mode.filter(|m| !m.eq_ignore_ascii_case("uncertain")),
                next_qa_verdict,
                next_wait_reason,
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
        let ready_notices = if !is_uncertain && existing.qa_mode_required.is_none() {
            evaluate_ready_dependents_in_tx(conn, &input.project_id, &input.task_id, next_epoch, &now_str)?
        } else {
            Vec::new()
        };
        let updated = load_coord_task(conn, &input.task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{}' missing after delivery", input.task_id))?;
        Ok(LifecycleReceiptOutcome::Recorded {
            receipt: Box::new(receipt),
            task: Box::new(updated),
            duplicate,
            ready_notices,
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
                expected_epoch: submitted_epoch,
                actual_epoch: existing.lease_epoch,
                actual_status: existing.status,
            });
        }

        let submitted_run = input
            .run_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let run_id = submitted_run
            .clone()
            .or_else(|| existing.current_run_id.clone())
            .unwrap_or_else(|| format!("run-{}-{}", input.task_id, existing.lease_epoch));

        if input.verdict.trim().eq_ignore_ascii_case("passed")
            && let Some(dup) = load_receipt_in_tx(conn, &input.task_id, &run_id, LifecycleStage::Accepted.as_str())?
        {
            return Ok(LifecycleReceiptOutcome::Recorded {
                receipt: Box::new(dup),
                task: Box::new(existing),
                duplicate: true,
                ready_notices: Vec::new(),
            });
        }
        if existing.status == "cancelled"
            || existing.control_state.as_deref() == Some("cancelled")
            || existing.lifecycle_stage.as_deref() == Some("accepted")
        {
            return Ok(LifecycleReceiptOutcome::GateRejected {
                reason: format!(
                    "qa_gate_rejected: task '{}' is already in terminal state '{}'",
                    existing.task_id,
                    existing.lifecycle_stage.as_deref().unwrap_or(&existing.status)
                ),
                task: Box::new(existing),
            });
        }
        if existing.status == "pending_verification" {
            return Ok(LifecycleReceiptOutcome::GateRejected {
                reason: format!(
                    "qa_gate_rejected: task '{}' is in pending_verification and requires task_verify_state resolution before QA acceptance",
                    existing.task_id
                ),
                task: Box::new(existing),
            });
        }
        if let (Some(sub_run), Some(cur_run)) = (submitted_run.as_deref(), existing.current_run_id.as_deref())
            && sub_run != cur_run
        {
            return Ok(LifecycleReceiptOutcome::GateRejected {
                reason: format!(
                    "qa_gate_rejected: stale_or_mismatched_run_id '{sub_run}' (current_run_id is '{cur_run}')"
                ),
                task: Box::new(existing),
            });
        }

        let clean_qa = input.qa_actor.trim();
        let raw_mode = input.verification_mode.trim();
        let clean_mode = if raw_mode == "unspecified"
            && let Some(prev_mode) = existing.verification_mode.as_deref()
            && matches!(prev_mode, "real_runtime" | "mock_or_substitute")
        {
            prev_mode
        } else {
            raw_mode
        };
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
            .filter(|s| is_meaningful_evidence(s))
            .or_else(|| {
                existing
                    .evidence_json
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| is_meaningful_evidence(s))
            });
        let requires_real_runtime = existing.qa_mode_required.as_deref() == Some("real_runtime");

        let mut rejection: Option<String> = None;
        if clean_qa.is_empty() {
            rejection = Some("qa_gate_rejected: missing independent qa_actor".to_string());
        } else if existing.dev_actor.as_deref().is_some_and(|dev| dev.trim() == clean_qa) {
            rejection = Some(format!(
                "qa_gate_rejected: self_certification_forbidden (qa_actor '{clean_qa}' == dev_actor)"
            ));
        } else if let Some(invalid_raw) = clean_mode.strip_prefix("invalid:") {
            rejection = Some(format!(
                "qa_gate_rejected: unrecognized verification_mode '{invalid_raw}' (expected 'real_runtime' or 'mock_or_substitute')"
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
            let is_uncertain = clean_verdict.eq_ignore_ascii_case("uncertain");
            let hold_status = if is_uncertain {
                "pending_verification"
            } else if matches!(clean_verdict, "not_executed" | "missing_evidence")
                || effective_artifact.is_none()
                || effective_evidence.is_none()
            {
                "pending_qa"
            } else {
                "qa_blocked"
            };
            let base_status = if is_uncertain { "stale" } else { "pending" };
            let record_actor = (!clean_qa.is_empty()
                && existing.dev_actor.as_deref().is_none_or(|dev| dev.trim() != clean_qa))
            .then_some(clean_qa);
            let record_mode =
                (!clean_mode.starts_with("invalid:") && clean_mode != "unspecified").then_some(clean_mode);
            let display_verdict = match clean_verdict {
                "failed" | "uncertain" => Some(clean_verdict),
                _ => None,
            };
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = ?1,
                     coord_status = ?2,
                     qa_actor = COALESCE(?3, qa_actor),
                     verification_mode = COALESCE(?4, verification_mode),
                     qa_verdict = COALESCE(?5, qa_verdict, 'gate_rejected'),
                     wait_reason = ?6,
                     updated_at = ?7,
                     last_output = COALESCE(?8, last_output)
                 WHERE id = ?9 AND project_id = ?10",
                params![
                    base_status,
                    hold_status,
                    record_actor,
                    record_mode,
                    display_verdict,
                    reason,
                    now_str,
                    bounded_summary,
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
