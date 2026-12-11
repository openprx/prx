//! Independent QA exit gate validation and rendering (`AUTO-08`).

use serde_json::{Value, json};

use crate::tools::traits::ToolResult;
use crate::xin::store::{
    ClaimProjectTaskOutcome, CoordMutationOutcome, LifecycleReceiptOutcome, ReportOutcomeResult, RetryTaskOutcome,
};

/// Pre-validate QA exit gate parameters and return a descriptive label of the verification tier.
pub fn normalize_verification_mode(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some("real_runtime") => "real_runtime".to_string(),
        Some("mock_only" | "mock_or_substitute" | "mock_allowed" | "substitute" | "simulation") => {
            "mock_or_substitute".to_string()
        }
        Some("" | "unspecified") | None => "unspecified".to_string(),
        Some(other) => format!("invalid:{other}"),
    }
}

pub fn render_claim_outcome(outcome: ClaimProjectTaskOutcome) -> anyhow::Result<ToolResult> {
    match outcome {
        ClaimProjectTaskOutcome::Claimed { task, created } => Ok(ToolResult {
            success: true,
            output: serde_json::to_string_pretty(&json!({
                "claimed": true,
                "created": created,
                "task": task,
            }))?,
            error: None,
        }),
        ClaimProjectTaskOutcome::Conflict {
            task_id,
            current_owner,
            assignee_session_key,
            lease_epoch,
            lease_expires_at,
        } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "claimed": false,
                "reason": "lease_conflict",
                "task_id": task_id,
                "current_owner": current_owner,
                "assignee_session_key": assignee_session_key,
                "lease_epoch": lease_epoch,
                "lease_expires_at": lease_expires_at,
            }))?,
            error: Some(format!(
                "task_claim_conflict: task '{task_id}' is actively leased by {:?} (lease_epoch={lease_epoch}, expires_at={:?})",
                current_owner, lease_expires_at
            )),
        }),
        ClaimProjectTaskOutcome::ProjectMismatch {
            task_id,
            stored_project_id,
        } => Ok(ToolResult {
            success: false,
            output: String::new(),
            error: Some(format!(
                "task_project_mismatch: task '{task_id}' belongs to project {:?}",
                stored_project_id
            )),
        }),
        ClaimProjectTaskOutcome::AlreadyCompleted { task } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "claimed": false,
                "reason": "already_completed",
                "task": task,
            }))?,
            error: Some(format!("Task '{}' is already completed", task.task_id)),
        }),
        ClaimProjectTaskOutcome::DependenciesUnmet {
            task_id,
            unmet_dependencies,
        } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "claimed": false,
                "reason": "dependencies_unmet",
                "task_id": task_id,
                "unmet_dependencies": unmet_dependencies,
            }))?,
            error: Some(format!(
                "dependencies_unmet: task '{task_id}' awaits {:?}",
                unmet_dependencies
            )),
        }),
        ClaimProjectTaskOutcome::SlotBusy {
            task,
            pool_name,
            max_slots,
            active_slots,
            holders,
        } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "claimed": false,
                "queued": true,
                "reason": "slot_busy",
                "pool_name": pool_name,
                "max_slots": max_slots,
                "active_slots": active_slots,
                "holders": holders,
                "task": task,
            }))?,
            error: Some(format!(
                "SLOT_BUSY:{pool_name} ({active_slots}/{max_slots} active); task '{}' queued fairly",
                task.task_id
            )),
        }),
        ClaimProjectTaskOutcome::ProjectPaused { project_id, reason } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "claimed": false,
                "reason": "project_paused",
                "project_id": project_id,
                "pause_reason": reason,
            }))?,
            error: Some(format!(
                "project_paused: dispatches are frozen for project '{project_id}'"
            )),
        }),
        ClaimProjectTaskOutcome::Blocked { task, reason } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "claimed": false,
                "reason": reason,
                "task": task,
            }))?,
            error: Some(format!("task_blocked: '{}' ({reason})", task.task_id)),
        }),
    }
}

pub fn render_coord_mutation(action: &str, outcome: CoordMutationOutcome) -> anyhow::Result<ToolResult> {
    match outcome {
        CoordMutationOutcome::Updated(task) => Ok(ToolResult {
            success: true,
            output: serde_json::to_string_pretty(&json!({
                "action": action,
                "task": task,
            }))?,
            error: None,
        }),
        CoordMutationOutcome::NotFound => Ok(ToolResult {
            success: false,
            output: String::new(),
            error: Some(format!("{action}: task not found in active project")),
        }),
        CoordMutationOutcome::FenceMismatch {
            expected_epoch,
            actual_epoch,
            actual_status,
            actual_owner,
        } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "action": action,
                "reason": "lease_epoch_fence_mismatch",
                "expected_epoch": expected_epoch,
                "actual_epoch": actual_epoch,
                "actual_status": actual_status,
                "actual_owner": actual_owner,
            }))?,
            error: Some(format!(
                "lease_epoch_conflict: expected epoch {expected_epoch}, found epoch {actual_epoch} (status='{actual_status}', owner={actual_owner:?})"
            )),
        }),
        CoordMutationOutcome::GateRejected { task, reason } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "action": action,
                "accepted": false,
                "reason": reason,
                "task": task,
            }))?,
            error: Some(reason),
        }),
    }
}

pub fn render_lifecycle_receipt(action: &str, outcome: LifecycleReceiptOutcome) -> anyhow::Result<ToolResult> {
    match outcome {
        LifecycleReceiptOutcome::Recorded {
            receipt,
            task,
            duplicate,
            ready_notices,
        } => Ok(ToolResult {
            success: true,
            output: serde_json::to_string_pretty(&json!({
                "action": action,
                "accepted": task.status == "completed",
                "duplicate": duplicate,
                "receipt": receipt,
                "task": task,
                "ready_notices_count": ready_notices.len(),
                "ready_notices": ready_notices,
            }))?,
            error: None,
        }),
        LifecycleReceiptOutcome::NotFound => Ok(ToolResult {
            success: false,
            output: String::new(),
            error: Some(format!("{action}: task not found in active project")),
        }),
        LifecycleReceiptOutcome::FenceMismatch {
            expected_epoch,
            actual_epoch,
            actual_status,
        } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "action": action,
                "reason": "lease_epoch_fence_mismatch",
                "expected_epoch": expected_epoch,
                "actual_epoch": actual_epoch,
                "actual_status": actual_status,
            }))?,
            error: Some(format!(
                "lease_epoch_conflict: expected epoch {expected_epoch}, found current epoch {actual_epoch} (status='{actual_status}')"
            )),
        }),
        LifecycleReceiptOutcome::GateRejected { task, reason } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "action": action,
                "accepted": false,
                "reason": reason,
                "task": task,
            }))?,
            error: Some(reason),
        }),
    }
}

pub fn render_report_outcome(outcome: ReportOutcomeResult) -> anyhow::Result<ToolResult> {
    match outcome {
        ReportOutcomeResult::Classified {
            classification,
            matched_by,
            fallback_used,
            task,
            ready_notices,
        } => Ok(ToolResult {
            success: true,
            output: serde_json::to_string_pretty(&json!({
                "classification": classification,
                "matched_by": matched_by,
                "fallback_used": fallback_used,
                "task": task,
                "ready_notices": ready_notices,
            }))?,
            error: None,
        }),
        ReportOutcomeResult::NotFound => Ok(ToolResult {
            success: false,
            output: String::new(),
            error: Some("task_report_outcome: task not found in active project".to_string()),
        }),
        ReportOutcomeResult::InvalidState { actual_status } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "reason": "invalid_task_state",
                "expected_status": "running",
                "actual_status": actual_status,
            }))?,
            error: Some(format!(
                "invalid_task_state: task is in state '{actual_status}', expected 'running'"
            )),
        }),
        ReportOutcomeResult::FenceMismatch {
            expected_epoch,
            actual_epoch,
            actual_status,
        } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "reason": "lease_epoch_fence_mismatch",
                "expected_epoch": expected_epoch,
                "actual_epoch": actual_epoch,
                "actual_status": actual_status,
            }))?,
            error: Some(format!(
                "lease_epoch_conflict: expected epoch {expected_epoch}, found current epoch {actual_epoch} (status='{actual_status}')"
            )),
        }),
    }
}

pub fn render_retry_outcome(outcome: RetryTaskOutcome) -> anyhow::Result<ToolResult> {
    match outcome {
        RetryTaskOutcome::Authorized { task } => Ok(ToolResult {
            success: true,
            output: serde_json::to_string_pretty(&json!({
                "retry_authorized": true,
                "task": task,
            }))?,
            error: None,
        }),
        RetryTaskOutcome::RefusedNoNewEvidence { task } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "retry_authorized": false,
                "reason": "no_new_evidence",
                "task": task,
            }))?,
            error: Some("retry_refused: concrete new evidence_fingerprint required before retrying".to_string()),
        }),
        RetryTaskOutcome::EscalatedHumanDecision { task } => Ok(ToolResult {
            success: false,
            output: serde_json::to_string_pretty(&json!({
                "retry_authorized": false,
                "reason": "human_decision_required",
                "task": task,
            }))?,
            error: Some("retry_escalated: bounded retry budget exhausted; human_decision_required".to_string()),
        }),
        RetryTaskOutcome::NotFound => Ok(ToolResult {
            success: false,
            output: String::new(),
            error: Some("task_retry: task not found in active project".to_string()),
        }),
    }
}

pub fn parse_string_vec(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}
