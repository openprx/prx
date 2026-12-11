//! Project-scoped controller workboard backed by `xin_tasks` (`manual_claim = 1`)
//! with `lease_epoch` compare-and-swap fencing, DAG dependencies, 4-stage receipts,
//! 6-class blocker taxonomy, slot pools, QA gates, and operational controls.

pub mod blockers;
pub mod claims;
pub mod controls;
pub mod deps;
pub mod lifecycle;
pub mod notices;
pub mod qa;
pub mod slots;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::connection::with_connection;
use crate::config::Config;

#[cfg(test)]
pub use blockers::classify_task_outcome;
pub use blockers::{
    BlockerClass, ReportOutcomeResult, ReportTaskOutcomeInput, RetryTaskOutcome, classify_task_outcome_with_class,
    report_task_outcome, retry_project_task_with_evidence,
};
pub use claims::{claim_project_task, complete_project_task, handoff_project_task, heartbeat_project_task};
pub use controls::{
    CancelTaskOutcome, FinishCancelExitOutcome, bind_project_schedule_source, cancel_project_task,
    finish_uncancellable_task_exit, gate_task_human_decision, get_project_control_state, pause_project,
    resolve_task_human_decision, resume_project,
};
pub use deps::{RegisterProjectTaskSpec, reconcile_project_tasks, register_project_tasks};
pub use lifecycle::{
    LifecycleReceiptInput, LifecycleReceiptOutcome, LifecycleStage, VerifyResolution, list_task_receipts,
    record_lifecycle_receipt, verify_interrupted_task_state,
};
pub use notices::{deliver_stage_ready_notices, poll_project_notices};
pub use qa::{DevDeliveryInput, QaEvaluationInput, evaluate_qa_gate, record_dev_delivery};
pub use slots::{SlotHolderInfo, claim_next_ready_project_task, configure_slot_pool, get_slot_pool_status};

const DEFAULT_MANUAL_LEASE_TTL_SECS: u64 = 900;
const MIN_MANUAL_LEASE_TTL_SECS: u64 = 15;
const MAX_MANUAL_LEASE_TTL_SECS: u64 = 86_400;

/// Persisted manual-claim controller task entry from `xin_tasks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectCoordTask {
    pub task_id: String,
    pub project_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub status: String,
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_session_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_owner: Option<String>,
    pub lease_epoch: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance_criteria: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_pool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qa_mode_required: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker_class: Option<String>,
    #[serde(default)]
    pub real_fail_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_evidence_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qa_actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qa_verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_state: Option<String>,
    #[serde(default = "default_cancellable")]
    pub cancellable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_session_key: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

const fn default_cancellable() -> bool {
    true
}

/// Input parameters for `claim_project_task`.
#[derive(Debug, Clone)]
pub struct ClaimProjectTaskInput {
    pub project_id: String,
    pub task_id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub priority: i32,
    pub controller_id: String,
    pub assignee_session_key: Option<String>,
    pub owner_id: Option<String>,
    pub lease_ttl_secs: Option<u64>,
    pub evidence_json: Option<String>,
    pub handoff_json: Option<String>,
    pub resource_pool: Option<String>,
    pub run_id: Option<String>,
    pub cancellable: Option<bool>,
}

/// Result of attempting to claim a project task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimProjectTaskOutcome {
    Claimed {
        task: ProjectCoordTask,
        created: bool,
    },
    Conflict {
        task_id: String,
        current_owner: Option<String>,
        assignee_session_key: Option<String>,
        lease_epoch: i64,
        lease_expires_at: Option<String>,
    },
    ProjectMismatch {
        task_id: String,
        stored_project_id: Option<String>,
    },
    AlreadyCompleted {
        task: ProjectCoordTask,
    },
    DependenciesUnmet {
        task_id: String,
        unmet_dependencies: Vec<String>,
    },
    SlotBusy {
        task: ProjectCoordTask,
        pool_name: String,
        max_slots: u32,
        active_slots: u32,
        holders: Vec<SlotHolderInfo>,
    },
    ProjectPaused {
        project_id: String,
        reason: Option<String>,
    },
    Blocked {
        task: ProjectCoordTask,
        reason: String,
    },
}

/// Result of a `lease_epoch`-fenced heartbeat, handoff, or completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordMutationOutcome {
    Updated(Box<ProjectCoordTask>),
    NotFound,
    FenceMismatch {
        expected_epoch: i64,
        actual_epoch: i64,
        actual_status: String,
        actual_owner: Option<String>,
    },
    GateRejected {
        task: Box<ProjectCoordTask>,
        reason: String,
    },
}

pub(super) const SELECT_COORD_COLS: &str = "SELECT id, COALESCE(project_id, ''), name, description,
    COALESCE(coord_status, status), priority,
    assignee_session_key, lease_owner, lease_epoch, lease_expires_at, last_heartbeat_at,
    evidence_json, handoff_json, last_output,
    acceptance_criteria, resource_pool, queued_at, wait_reason, qa_mode_required,
    blocker_class, COALESCE(real_fail_count, 0), last_evidence_fingerprint, current_run_id,
    lifecycle_stage, dev_actor, qa_actor, verification_mode, qa_verdict,
    repo_sha, artifact_path, control_state, COALESCE(cancellable, 1), notify_session_key,
    created_at, updated_at
 FROM xin_tasks";

pub(super) fn base_xin_status_for_coord(coord_status: &str) -> &'static str {
    match coord_status {
        "running" | "cancelling_awaiting_exit" => "running",
        "completed" => "completed",
        "failed" => "failed",
        "pending_verification" | "stale" => "stale",
        "cancelled" => "cancelled",
        _ => "pending",
    }
}

pub(super) fn map_coord_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectCoordTask> {
    let real_fail_raw: i64 = row.get(20)?;
    let cancellable_raw: i64 = row.get(31)?;
    Ok(ProjectCoordTask {
        task_id: row.get(0)?,
        project_id: row.get(1)?,
        name: row.get(2)?,
        description: row.get(3)?,
        status: row.get(4)?,
        priority: row.get(5)?,
        assignee_session_key: row.get(6)?,
        lease_owner: row.get(7)?,
        lease_epoch: row.get(8)?,
        lease_expires_at: row.get(9)?,
        last_heartbeat_at: row.get(10)?,
        evidence_json: row.get(11)?,
        handoff_json: row.get(12)?,
        last_output: row.get(13)?,
        acceptance_criteria: row.get(14)?,
        depends_on: Vec::new(),
        resource_pool: row.get(15)?,
        queued_at: row.get(16)?,
        wait_reason: row.get(17)?,
        qa_mode_required: row.get(18)?,
        blocker_class: row.get(19)?,
        real_fail_count: u32::try_from(real_fail_raw.max(0)).unwrap_or(u32::MAX),
        last_evidence_fingerprint: row.get(21)?,
        current_run_id: row.get(22)?,
        lifecycle_stage: row.get(23)?,
        dev_actor: row.get(24)?,
        qa_actor: row.get(25)?,
        verification_mode: row.get(26)?,
        qa_verdict: row.get(27)?,
        repo_sha: row.get(28)?,
        artifact_path: row.get(29)?,
        control_state: row.get(30)?,
        cancellable: cancellable_raw != 0,
        notify_session_key: row.get(32)?,
        created_at: row.get(33)?,
        updated_at: row.get(34)?,
    })
}

pub(super) fn load_task_deps(conn: &Connection, project_id: &str, task_id: &str) -> Result<Vec<String>> {
    if project_id.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT depends_on FROM xin_coord_deps
         WHERE project_id = ?1 AND task_id = ?2
         ORDER BY depends_on ASC",
    )?;
    let rows = stmt.query_map(params![project_id, task_id], |row| row.get::<_, String>(0))?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}

pub(super) fn load_coord_task(conn: &Connection, task_id: &str) -> Result<Option<ProjectCoordTask>> {
    let sql = format!("{SELECT_COORD_COLS} WHERE id = ?1");
    let mut task_opt = conn.query_row(&sql, params![task_id], map_coord_row).optional()?;
    if let Some(ref mut task) = task_opt {
        task.depends_on = load_task_deps(conn, &task.project_id, &task.task_id)?;
    }
    Ok(task_opt)
}

pub(super) fn clamp_ttl_secs(ttl: Option<u64>) -> i64 {
    let bounded = ttl
        .unwrap_or(DEFAULT_MANUAL_LEASE_TTL_SECS)
        .clamp(MIN_MANUAL_LEASE_TTL_SECS, MAX_MANUAL_LEASE_TTL_SECS);
    i64::try_from(bounded).unwrap_or(900)
}

pub(super) fn generate_short_id(prefix: &str) -> String {
    let raw = Uuid::new_v4().simple().to_string();
    let short = raw.get(..12).unwrap_or(&raw);
    format!("{prefix}-{short}")
}

/// List manual controller tasks for `project_id` (or across all projects when `cross_project == true`).
pub fn list_project_tasks(
    config: &Config,
    project_id: Option<&str>,
    status_filter: Option<&str>,
    cross_project: bool,
    limit: usize,
) -> Result<Vec<ProjectCoordTask>> {
    if !super::xin_db_path(config).exists() {
        return Ok(Vec::new());
    }
    let capped = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
    with_connection(config, |conn| {
        let mut tasks = if cross_project {
            let sql = format!(
                "{SELECT_COORD_COLS}
                 WHERE manual_claim = 1
                   AND (?1 IS NULL OR COALESCE(coord_status, status) = ?1)
                 ORDER BY priority DESC, updated_at DESC
                 LIMIT ?2"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![status_filter, capped], map_coord_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) else {
                return Ok(Vec::new());
            };
            let sql = format!(
                "{SELECT_COORD_COLS}
                 WHERE manual_claim = 1
                   AND project_id = ?1
                   AND (?2 IS NULL OR COALESCE(coord_status, status) = ?2)
                 ORDER BY priority DESC, updated_at DESC
                 LIMIT ?3"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![pid, status_filter, capped], map_coord_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for task in &mut tasks {
            task.depends_on = load_task_deps(conn, &task.project_id, &task.task_id)?;
        }
        Ok(tasks)
    })
}
