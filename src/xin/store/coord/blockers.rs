//! 6-class deterministic blocker taxonomy, shell exit `75` (`EX_TEMPFAIL`) preservation,
//! and bounded evidence-gated retry enforcement (`AUTO-04`).

use anyhow::Result;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::super::connection::{authoritative_now, with_immediate_connection};
use super::super::rows::stored_task_output;
use super::notices::{StageReadyNotice, evaluate_ready_dependents_in_tx};
use super::{ProjectCoordTask, base_xin_status_for_coord, load_coord_task};
use crate::config::Config;

/// 6-class deterministic blocker taxonomy (`AUTO-04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerClass {
    RealFailure,
    ResourceWait,
    DependencyMissing,
    NotExecuted,
    CapabilityUnavailable,
    HumanDecisionRequired,
}

impl BlockerClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RealFailure => "real_failure",
            Self::ResourceWait => "resource_wait",
            Self::DependencyMissing => "dependency_missing",
            Self::NotExecuted => "not_executed",
            Self::CapabilityUnavailable => "capability_unavailable",
            Self::HumanDecisionRequired => "human_decision_required",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "real_failure" => Some(Self::RealFailure),
            "resource_wait" => Some(Self::ResourceWait),
            "dependency_missing" => Some(Self::DependencyMissing),
            "not_executed" => Some(Self::NotExecuted),
            "capability_unavailable" => Some(Self::CapabilityUnavailable),
            "human_decision_required" => Some(Self::HumanDecisionRequired),
            _ => None,
        }
    }
}

/// Classified execution outcome (`AUTO-04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcomeClassification {
    Completed,
    Blocked(BlockerClass),
}

/// Deterministic classifier mapping exit codes (including shell exit `75` / `EX_TEMPFAIL`),
/// structured error codes, and output markers into the 6-class taxonomy (`AUTO-04`).
pub fn classify_task_outcome(
    exit_code: Option<i32>,
    error_code: Option<&str>,
    output: &str,
) -> TaskOutcomeClassification {
    let upper_err = error_code.unwrap_or_default().to_ascii_uppercase();
    let upper_out = output.to_ascii_uppercase();

    if exit_code == Some(75)
        || upper_err.contains("EX_TEMPFAIL")
        || upper_err.contains("QA_BUSY")
        || upper_err.contains("NOT_EXECUTED")
        || upper_err.contains("PRE_EXEC_SKIP")
        || upper_out.contains("EXIT_CODE=75")
        || upper_out.contains("EXIT STATUS: 75")
        || upper_out.contains("EX_TEMPFAIL")
        || upper_out.contains("QA_BUSY")
        || upper_out.contains("PRE_EXEC_SKIP")
    {
        return TaskOutcomeClassification::Blocked(BlockerClass::NotExecuted);
    }
    if upper_err.contains("SLOT_BUSY")
        || upper_err.contains("RESOURCE_WAIT")
        || upper_err.contains("COMPILE_SLOT")
        || upper_out.contains("SLOT_BUSY")
        || upper_out.contains("RESOURCE_WAIT")
    {
        return TaskOutcomeClassification::Blocked(BlockerClass::ResourceWait);
    }
    if upper_err.contains("DEPENDENCY_MISSING")
        || upper_err.contains("MISSING_DEP")
        || upper_err.contains("VERSION_MISMATCH")
        || upper_out.contains("DEPENDENCY_MISSING")
        || upper_out.contains("MISSING_DEPENDENCY")
    {
        return TaskOutcomeClassification::Blocked(BlockerClass::DependencyMissing);
    }
    if upper_err.contains("CAPABILITY_UNAVAILABLE")
        || upper_err.contains("TOOL_NOT_PERMITTED")
        || upper_err.contains("CONTEXT_CAPABILITY_MISSING")
        || upper_out.contains("CAPABILITY_UNAVAILABLE")
        || upper_out.contains("TOOL_NOT_PERMITTED")
    {
        return TaskOutcomeClassification::Blocked(BlockerClass::CapabilityUnavailable);
    }
    if upper_err.contains("HUMAN_DECISION_REQUIRED")
        || upper_err.contains("AWAITING_APPROVAL")
        || upper_err.contains("OPERATOR_DECISION")
        || upper_out.contains("HUMAN_DECISION_REQUIRED")
        || upper_out.contains("AWAITING_HUMAN_DECISION")
    {
        return TaskOutcomeClassification::Blocked(BlockerClass::HumanDecisionRequired);
    }
    if exit_code == Some(0) && error_code.map_or(true, |c| c.trim().is_empty()) {
        return TaskOutcomeClassification::Completed;
    }
    TaskOutcomeClassification::Blocked(BlockerClass::RealFailure)
}

#[derive(Debug, Clone)]
pub struct ReportTaskOutcomeInput {
    pub project_id: String,
    pub task_id: String,
    pub lease_epoch: i64,
    pub exit_code: Option<i32>,
    pub error_code: Option<String>,
    pub explicit_blocker_class: Option<BlockerClass>,
    pub output: String,
    pub evidence_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportOutcomeResult {
    Classified {
        classification: TaskOutcomeClassification,
        task: Box<ProjectCoordTask>,
        ready_notices: Vec<StageReadyNotice>,
    },
    NotFound,
    FenceMismatch {
        expected_epoch: i64,
        actual_epoch: i64,
        actual_status: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetryTaskOutcome {
    Authorized { task: Box<ProjectCoordTask> },
    RefusedNoNewEvidence { task: Box<ProjectCoordTask> },
    EscalatedHumanDecision { task: Box<ProjectCoordTask> },
    NotFound,
}

/// Report a claimed task's execution outcome, applying the 6-class blocker taxonomy and
/// bounded evidence-gated retry budget (`AUTO-04`).
pub fn report_task_outcome(config: &Config, input: ReportTaskOutcomeInput) -> Result<ReportOutcomeResult> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, &input.task_id)? else {
            return Ok(ReportOutcomeResult::NotFound);
        };
        if existing.project_id != input.project_id {
            return Ok(ReportOutcomeResult::NotFound);
        }
        if existing.lease_epoch != input.lease_epoch || existing.status != "running" {
            return Ok(ReportOutcomeResult::FenceMismatch {
                expected_epoch: input.lease_epoch,
                actual_epoch: existing.lease_epoch,
                actual_status: existing.status,
            });
        }

        let classification = if input.exit_code == Some(75) {
            TaskOutcomeClassification::Blocked(BlockerClass::NotExecuted)
        } else if let Some(explicit) = input.explicit_blocker_class {
            TaskOutcomeClassification::Blocked(explicit)
        } else {
            classify_task_outcome(input.exit_code, input.error_code.as_deref(), &input.output)
        };

        let now_str = authoritative_now(conn)?.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        let bounded_output = stored_task_output(&input.output);
        let clean_fp = input
            .evidence_fingerprint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut notices = Vec::new();
        match classification {
            TaskOutcomeClassification::Completed => {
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
                         lease_owner = NULL,
                         lease_expires_at = NULL,
                         lease_epoch = ?3,
                         last_output = ?4,
                         run_count = run_count + 1,
                         blocker_class = NULL,
                         wait_reason = NULL,
                         updated_at = ?5
                     WHERE id = ?6 AND project_id = ?7 AND lease_epoch = ?8",
                    params![
                        target_base,
                        target_coord,
                        next_epoch,
                        bounded_output,
                        now_str,
                        input.task_id,
                        input.project_id,
                        input.lease_epoch
                    ],
                )?;
                if target_coord == "completed" {
                    notices =
                        evaluate_ready_dependents_in_tx(conn, &input.project_id, &input.task_id, next_epoch, &now_str)?;
                }
            }
            TaskOutcomeClassification::Blocked(BlockerClass::NotExecuted) => {
                conn.execute(
                    "UPDATE xin_tasks
                     SET version = version + 1,
                         status = 'pending',
                         coord_status = 'pending',
                         lease_owner = NULL,
                         lease_expires_at = NULL,
                         lease_epoch = ?1,
                         blocker_class = 'not_executed',
                         wait_reason = 'EX_TEMPFAIL_NOT_EXECUTED',
                         last_output = ?2,
                         updated_at = ?3
                     WHERE id = ?4 AND project_id = ?5 AND lease_epoch = ?6",
                    params![
                        next_epoch,
                        bounded_output,
                        now_str,
                        input.task_id,
                        input.project_id,
                        input.lease_epoch
                    ],
                )?;
            }
            TaskOutcomeClassification::Blocked(BlockerClass::ResourceWait) => {
                conn.execute(
                    "UPDATE xin_tasks
                     SET version = version + 1,
                         status = 'pending',
                         coord_status = 'queued_resource',
                         queued_at = COALESCE(queued_at, ?3),
                         lease_owner = NULL,
                         lease_expires_at = NULL,
                         lease_epoch = ?1,
                         blocker_class = 'resource_wait',
                         wait_reason = 'SLOT_BUSY',
                         last_output = ?2,
                         updated_at = ?3
                     WHERE id = ?4 AND project_id = ?5 AND lease_epoch = ?6",
                    params![
                        next_epoch,
                        bounded_output,
                        now_str,
                        input.task_id,
                        input.project_id,
                        input.lease_epoch
                    ],
                )?;
            }
            TaskOutcomeClassification::Blocked(BlockerClass::RealFailure) => {
                let next_fails = existing.real_fail_count.saturating_add(1);
                let (next_coord, next_blocker) = if next_fails >= 2 {
                    ("blocked", "human_decision_required")
                } else {
                    ("failed", "real_failure")
                };
                let next_base = base_xin_status_for_coord(next_coord);
                conn.execute(
                    "UPDATE xin_tasks
                     SET version = version + 1,
                         status = ?1,
                         coord_status = ?2,
                         lease_owner = NULL,
                         lease_expires_at = NULL,
                         lease_epoch = ?3,
                         real_fail_count = ?4,
                         fail_count = fail_count + 1,
                         last_evidence_fingerprint = COALESCE(?5, last_evidence_fingerprint),
                         blocker_class = ?6,
                         last_output = ?7,
                         updated_at = ?8
                     WHERE id = ?9 AND project_id = ?10 AND lease_epoch = ?11",
                    params![
                        next_base,
                        next_coord,
                        next_epoch,
                        i64::from(next_fails),
                        clean_fp,
                        next_blocker,
                        bounded_output,
                        now_str,
                        input.task_id,
                        input.project_id,
                        input.lease_epoch
                    ],
                )?;
            }
            TaskOutcomeClassification::Blocked(other_class) => {
                let next_coord = if other_class == BlockerClass::HumanDecisionRequired {
                    "awaiting_human_decision"
                } else {
                    "blocked"
                };
                let next_control = if other_class == BlockerClass::HumanDecisionRequired {
                    Some("awaiting_human_decision")
                } else {
                    existing.control_state.as_deref()
                };
                conn.execute(
                    "UPDATE xin_tasks
                     SET version = version + 1,
                         status = 'pending',
                         coord_status = ?1,
                         control_state = ?2,
                         lease_owner = NULL,
                         lease_expires_at = NULL,
                         lease_epoch = ?3,
                         blocker_class = ?4,
                         last_output = ?5,
                         updated_at = ?6
                     WHERE id = ?7 AND project_id = ?8 AND lease_epoch = ?9",
                    params![
                        next_coord,
                        next_control,
                        next_epoch,
                        other_class.as_str(),
                        bounded_output,
                        now_str,
                        input.task_id,
                        input.project_id,
                        input.lease_epoch
                    ],
                )?;
            }
        }

        let updated = load_coord_task(conn, &input.task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{}' missing after outcome report", input.task_id))?;
        Ok(ReportOutcomeResult::Classified {
            classification,
            task: Box::new(updated),
            ready_notices: notices,
        })
    })
}

/// Request a bounded retry for a failed task (`AUTO-04`).
pub fn retry_project_task_with_evidence(
    config: &Config,
    project_id: &str,
    task_id: &str,
    new_evidence_fingerprint: Option<&str>,
) -> Result<RetryTaskOutcome> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(RetryTaskOutcome::NotFound);
        };
        if existing.project_id != project_id {
            return Ok(RetryTaskOutcome::NotFound);
        }
        let now_str = authoritative_now(conn)?.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);

        if matches!(
            existing.blocker_class.as_deref(),
            Some("not_executed" | "resource_wait")
        ) && existing.real_fail_count == 0
        {
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = 'pending',
                     coord_status = 'pending',
                     lease_epoch = ?1,
                     wait_reason = NULL,
                     updated_at = ?2
                 WHERE id = ?3 AND project_id = ?4",
                params![next_epoch, now_str, task_id, project_id],
            )?;
            let resumed = load_coord_task(conn, task_id)?
                .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after resume"))?;
            return Ok(RetryTaskOutcome::Authorized {
                task: Box::new(resumed),
            });
        }

        if existing.real_fail_count >= 2
            || existing.blocker_class.as_deref() == Some("human_decision_required")
            || existing.status == "awaiting_human_decision"
        {
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = 'pending',
                     coord_status = 'blocked',
                     blocker_class = 'human_decision_required',
                     updated_at = ?1
                 WHERE id = ?2 AND project_id = ?3",
                params![now_str, task_id, project_id],
            )?;
            let blocked = load_coord_task(conn, task_id)?
                .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after escalation"))?;
            return Ok(RetryTaskOutcome::EscalatedHumanDecision {
                task: Box::new(blocked),
            });
        }

        let clean_new = new_evidence_fingerprint.map(str::trim).filter(|s| !s.is_empty());
        let has_new_evidence = match (clean_new, existing.last_evidence_fingerprint.as_deref()) {
            (None, _) => false,
            (Some(new_fp), Some(old_fp)) => new_fp != old_fp,
            (Some(_), None) => true,
        };
        if !has_new_evidence {
            return Ok(RetryTaskOutcome::RefusedNoNewEvidence {
                task: Box::new(existing),
            });
        }

        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = 'pending',
                 coord_status = 'pending',
                 lease_epoch = ?1,
                 last_evidence_fingerprint = ?2,
                 blocker_class = NULL,
                 wait_reason = NULL,
                 updated_at = ?3
             WHERE id = ?4 AND project_id = ?5",
            params![next_epoch, clean_new, now_str, task_id, project_id],
        )?;
        let authorized = load_coord_task(conn, task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after retry authorization"))?;
        Ok(RetryTaskOutcome::Authorized {
            task: Box::new(authorized),
        })
    })
}
