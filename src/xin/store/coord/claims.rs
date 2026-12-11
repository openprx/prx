//! `lease_epoch`-fenced task claim, heartbeat, handoff, completion, and listing.

use anyhow::{Context, Result};
use chrono::Duration;
use rusqlite::params;

use super::super::connection::{authoritative_now, with_immediate_connection};
use super::super::rows::{insert_task_event, load_task_lineage, parse_rfc3339, stored_task_output, workspace_id};
use super::{
    ClaimProjectTaskInput, ClaimProjectTaskOutcome, CoordMutationOutcome, LifecycleStage, clamp_ttl_secs, controls,
    deps, generate_short_id, lifecycle, load_coord_task, notices, slots,
};
use crate::config::Config;

/// Atomically create-or-claim a manual controller task under `project_id` with a `lease_epoch` fence.
pub fn claim_project_task(config: &Config, input: ClaimProjectTaskInput) -> Result<ClaimProjectTaskOutcome> {
    let ttl_secs = clamp_ttl_secs(input.lease_ttl_secs);
    with_immediate_connection(config, |conn| {
        if let Some(pause) = controls::project_pause_reason_in_tx(conn, &input.project_id)? {
            return Ok(ClaimProjectTaskOutcome::ProjectPaused {
                project_id: input.project_id,
                reason: pause.reason,
            });
        }

        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();
        let expires_str = (now + Duration::seconds(ttl_secs)).to_rfc3339();
        let target_id = input
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| generate_short_id("task"));
        let run_id = input
            .run_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("run-{target_id}-1"));
        let cancellable_flag = if input.cancellable.unwrap_or(true) {
            1_i64
        } else {
            0_i64
        };

        let existing = load_coord_task(conn, &target_id)?;
        let Some(existing) = existing else {
            let name = input
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(target_id.as_str());
            let priority = input.priority.clamp(0, 3);
            let pool = input.resource_pool.as_deref().map(str::trim).filter(|s| !s.is_empty());

            if let Some(pool_name) = pool
                && let Some((max_slots, active_slots, holders)) =
                    slots::check_pool_saturated_in_tx(conn, now, &input.project_id, pool_name, None)?
            {
                let wait_reason = format!("SLOT_BUSY:{pool_name}");
                conn.execute(
                    "INSERT INTO xin_tasks (
                        id, owner_id, project_id, name, description, kind, status, coord_status, priority,
                        execution_mode, payload, recurring, interval_secs, created_at, updated_at,
                        next_run_at, enabled, manual_claim, assignee_session_key,
                        lease_epoch, evidence_json, handoff_json, resource_pool, queued_at,
                        wait_reason, blocker_class, cancellable, origin_session_key, context, deliver
                     ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, 'user', 'pending', 'queued_resource', ?6,
                        'internal', '', 0, 0, ?7, ?7,
                        ?7, 1, 1, ?8,
                        0, ?9, ?10, ?11, ?7,
                        ?12, 'resource_wait', ?13, ?8, 'task', 'none'
                     )",
                    params![
                        target_id,
                        input.owner_id,
                        input.project_id,
                        name,
                        input.description,
                        priority,
                        now_str,
                        input.assignee_session_key,
                        input.evidence_json,
                        input.handoff_json,
                        pool_name,
                        wait_reason,
                        cancellable_flag,
                    ],
                )
                .context("Failed to queue manual controller task on saturated slot pool")?;
                let queued = load_coord_task(conn, &target_id)?
                    .ok_or_else(|| anyhow::anyhow!("Queued project task '{target_id}' missing on readback"))?;
                return Ok(ClaimProjectTaskOutcome::SlotBusy {
                    task: queued,
                    pool_name: pool_name.to_string(),
                    max_slots,
                    active_slots,
                    holders,
                });
            }

            conn.execute(
                "INSERT INTO xin_tasks (
                    id, owner_id, project_id, name, description, kind, status, coord_status, priority,
                    execution_mode, payload, recurring, interval_secs, created_at, updated_at,
                    next_run_at, enabled, manual_claim, lease_owner, assignee_session_key,
                    lease_epoch, lease_expires_at, last_heartbeat_at, evidence_json, handoff_json,
                    resource_pool, current_run_id, cancellable, control_state,
                    origin_session_key, context, deliver
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, 'user', 'running', 'running', ?6,
                    'internal', '', 0, 0, ?7, ?7,
                    ?8, 1, 1, ?9, ?10,
                    1, ?8, ?7, ?11, ?12,
                    ?13, ?14, ?15, 'active',
                    ?10, 'task', 'none'
                 )",
                params![
                    target_id,
                    input.owner_id,
                    input.project_id,
                    name,
                    input.description,
                    priority,
                    now_str,
                    expires_str,
                    input.controller_id,
                    input.assignee_session_key,
                    input.evidence_json,
                    input.handoff_json,
                    pool,
                    run_id,
                    cancellable_flag,
                ],
            )
            .context("Failed to insert manual controller task")?;

            if let Some(lineage) = load_task_lineage(conn, &target_id)? {
                insert_task_event(
                    conn,
                    &workspace_id(config),
                    &target_id,
                    lineage,
                    "xin.task.claimed",
                    Some("running"),
                    Some(
                        serde_json::json!({
                            "project_id": input.project_id,
                            "lease_owner": input.controller_id,
                            "assignee_session_key": input.assignee_session_key,
                            "lease_epoch": 1,
                            "lease_expires_at": expires_str,
                        })
                        .to_string(),
                    )
                    .as_deref(),
                )?;
            }

            let created = load_coord_task(conn, &target_id)?
                .ok_or_else(|| anyhow::anyhow!("Inserted project task '{target_id}' missing on readback"))?;
            return Ok(ClaimProjectTaskOutcome::Claimed {
                task: created,
                created: true,
            });
        };

        if !existing.project_id.is_empty() && existing.project_id != input.project_id {
            return Ok(ClaimProjectTaskOutcome::ProjectMismatch {
                task_id: target_id,
                stored_project_id: Some(existing.project_id),
            });
        }
        if existing.status == "completed" {
            return Ok(ClaimProjectTaskOutcome::AlreadyCompleted { task: existing });
        }
        if matches!(
            existing.status.as_str(),
            "blocked"
                | "pending_verification"
                | "failed"
                | "cancelled"
                | "cancelling_awaiting_exit"
                | "awaiting_human_decision"
                | "pending_qa"
                | "qa_blocked"
        ) || matches!(
            existing.control_state.as_deref(),
            Some("cancelled" | "cancelling_awaiting_exit" | "awaiting_human_decision")
        ) {
            let reason = format!("task_not_claimable:{}", existing.status);
            return Ok(ClaimProjectTaskOutcome::Blocked { task: existing, reason });
        }

        let unmet = deps::unmet_dependencies_in_tx(conn, &input.project_id, &target_id)?;
        if !unmet.is_empty() {
            return Ok(ClaimProjectTaskOutcome::DependenciesUnmet {
                task_id: target_id,
                unmet_dependencies: unmet,
            });
        }

        let lease_still_active = existing.status == "running"
            && existing
                .lease_expires_at
                .as_deref()
                .and_then(|raw| parse_rfc3339(raw).ok())
                .is_some_and(|exp| exp > now);
        let same_owner = existing.lease_owner.as_deref() == Some(input.controller_id.as_str())
            || (input.assignee_session_key.is_some() && existing.assignee_session_key == input.assignee_session_key);

        if lease_still_active && !same_owner {
            return Ok(ClaimProjectTaskOutcome::Conflict {
                task_id: target_id,
                current_owner: existing.lease_owner,
                assignee_session_key: existing.assignee_session_key,
                lease_epoch: existing.lease_epoch,
                lease_expires_at: existing.lease_expires_at,
            });
        }

        let effective_pool = input
            .resource_pool
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(existing.resource_pool.as_deref());
        if !(lease_still_active && same_owner)
            && let Some(pool_name) = effective_pool
            && let Some(slot_busy) =
                slots::try_enqueue_if_pool_busy_in_tx(conn, &now_str, now, &input.project_id, &existing, pool_name)?
        {
            return Ok(slot_busy);
        }

        let next_epoch = existing.lease_epoch.saturating_add(1);
        let next_run_id = input
            .run_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("run-{target_id}-{next_epoch}"));
        let changed = conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 project_id = ?1,
                 manual_claim = 1,
                 status = 'running',
                 coord_status = 'running',
                 enabled = 1,
                 name = COALESCE(?2, name),
                 description = COALESCE(?3, description),
                 lease_owner = ?4,
                 assignee_session_key = COALESCE(?5, assignee_session_key),
                 lease_epoch = ?6,
                 lease_expires_at = ?7,
                 last_heartbeat_at = ?8,
                 evidence_json = COALESCE(?9, evidence_json),
                 handoff_json = COALESCE(?10, handoff_json),
                 resource_pool = COALESCE(?11, resource_pool),
                 queued_at = NULL,
                 wait_reason = NULL,
                 current_run_id = ?12,
                 cancellable = COALESCE(?13, cancellable),
                 control_state = 'active',
                 updated_at = ?8
             WHERE id = ?14 AND lease_epoch = ?15",
            params![
                input.project_id,
                input.name.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                input.description,
                input.controller_id,
                input.assignee_session_key,
                next_epoch,
                expires_str,
                now_str,
                input.evidence_json,
                input.handoff_json,
                input.resource_pool.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                next_run_id,
                input.cancellable.map(|b| if b { 1_i64 } else { 0_i64 }),
                target_id,
                existing.lease_epoch,
            ],
        )?;
        if changed == 0 {
            let current = load_coord_task(conn, &target_id)?
                .ok_or_else(|| anyhow::anyhow!("Task '{target_id}' disappeared during claim"))?;
            return Ok(ClaimProjectTaskOutcome::Conflict {
                task_id: target_id,
                current_owner: current.lease_owner,
                assignee_session_key: current.assignee_session_key,
                lease_epoch: current.lease_epoch,
                lease_expires_at: current.lease_expires_at,
            });
        }

        if let Some(lineage) = load_task_lineage(conn, &target_id)? {
            insert_task_event(
                conn,
                &workspace_id(config),
                &target_id,
                lineage,
                "xin.task.claimed",
                Some("running"),
                Some(
                    serde_json::json!({
                        "project_id": input.project_id,
                        "lease_owner": input.controller_id,
                        "assignee_session_key": input.assignee_session_key,
                        "lease_epoch": next_epoch,
                        "lease_expires_at": expires_str,
                    })
                    .to_string(),
                )
                .as_deref(),
            )?;
        }

        let claimed = load_coord_task(conn, &target_id)?
            .ok_or_else(|| anyhow::anyhow!("Claimed project task '{target_id}' missing on readback"))?;
        Ok(ClaimProjectTaskOutcome::Claimed {
            task: claimed,
            created: false,
        })
    })
}

/// Renew a claimed project task lease under a strict `lease_epoch` CAS check.
pub fn heartbeat_project_task(
    config: &Config,
    project_id: &str,
    task_id: &str,
    expected_epoch: i64,
    lease_ttl_secs: Option<u64>,
    evidence_json: Option<&str>,
) -> Result<CoordMutationOutcome> {
    let ttl_secs = clamp_ttl_secs(lease_ttl_secs);
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(CoordMutationOutcome::NotFound);
        };
        if existing.project_id != project_id {
            return Ok(CoordMutationOutcome::NotFound);
        }
        if existing.lease_epoch != expected_epoch || existing.status != "running" {
            return Ok(CoordMutationOutcome::FenceMismatch {
                expected_epoch,
                actual_epoch: existing.lease_epoch,
                actual_status: existing.status,
                actual_owner: existing.lease_owner,
            });
        }
        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();
        let expires_str = (now + Duration::seconds(ttl_secs)).to_rfc3339();
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 lease_expires_at = ?1,
                 last_heartbeat_at = ?2,
                 evidence_json = COALESCE(?3, evidence_json),
                 updated_at = ?2
             WHERE id = ?4 AND project_id = ?5 AND lease_epoch = ?6 AND COALESCE(coord_status, status) = 'running'",
            params![expires_str, now_str, evidence_json, task_id, project_id, expected_epoch],
        )?;
        let updated = load_coord_task(conn, task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after heartbeat"))?;
        Ok(CoordMutationOutcome::Updated(Box::new(updated)))
    })
}

/// Release a claimed project task for handoff to another controller/session, bumping `lease_epoch`
/// so the previous holder cannot overwrite it later.
pub fn handoff_project_task(
    config: &Config,
    project_id: &str,
    task_id: &str,
    expected_epoch: i64,
    handoff_json: &str,
    evidence_json: Option<&str>,
    target_session_key: Option<&str>,
) -> Result<CoordMutationOutcome> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(CoordMutationOutcome::NotFound);
        };
        if existing.project_id != project_id {
            return Ok(CoordMutationOutcome::NotFound);
        }
        if existing.lease_epoch != expected_epoch || existing.status != "running" {
            return Ok(CoordMutationOutcome::FenceMismatch {
                expected_epoch,
                actual_epoch: existing.lease_epoch,
                actual_status: existing.status,
                actual_owner: existing.lease_owner,
            });
        }
        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = 'pending',
                 coord_status = 'pending',
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 assignee_session_key = ?1,
                 lease_epoch = ?2,
                 handoff_json = ?3,
                 evidence_json = COALESCE(?4, evidence_json),
                 updated_at = ?5
             WHERE id = ?6 AND project_id = ?7 AND lease_epoch = ?8",
            params![
                target_session_key,
                next_epoch,
                handoff_json,
                evidence_json,
                now_str,
                task_id,
                project_id,
                expected_epoch,
            ],
        )?;
        if let Some(lineage) = load_task_lineage(conn, task_id)? {
            insert_task_event(
                conn,
                &workspace_id(config),
                task_id,
                lineage,
                "xin.task.handoff",
                Some("pending"),
                Some(
                    serde_json::json!({
                        "project_id": project_id,
                        "previous_epoch": expected_epoch,
                        "next_epoch": next_epoch,
                        "target_session_key": target_session_key,
                    })
                    .to_string(),
                )
                .as_deref(),
            )?;
        }
        let updated =
            load_coord_task(conn, task_id)?.ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after handoff"))?;
        Ok(CoordMutationOutcome::Updated(Box::new(updated)))
    })
}

/// Complete a claimed project task under a strict `lease_epoch` CAS fence.
pub fn complete_project_task(
    config: &Config,
    project_id: &str,
    task_id: &str,
    expected_epoch: i64,
    verification_mode: Option<&str>,
    summary: Option<&str>,
    evidence_json: Option<&str>,
    handoff_json: Option<&str>,
) -> Result<CoordMutationOutcome> {
    with_immediate_connection(config, |conn| {
        let Some(existing) = load_coord_task(conn, task_id)? else {
            return Ok(CoordMutationOutcome::NotFound);
        };
        if existing.project_id != project_id {
            return Ok(CoordMutationOutcome::NotFound);
        }
        let awaiting_cancel_exit = existing.status == "cancelling_awaiting_exit"
            || existing.control_state.as_deref() == Some("cancelling_awaiting_exit");
        if existing.lease_epoch != expected_epoch || (existing.status != "running" && !awaiting_cancel_exit) {
            return Ok(CoordMutationOutcome::FenceMismatch {
                expected_epoch,
                actual_epoch: existing.lease_epoch,
                actual_status: existing.status,
                actual_owner: existing.lease_owner,
            });
        }
        let now = authoritative_now(conn)?;
        let now_str = now.to_rfc3339();
        let next_epoch = existing.lease_epoch.saturating_add(1);
        let bounded_output = summary.map(stored_task_output);

        if awaiting_cancel_exit {
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = 'cancelled',
                     coord_status = 'cancelled',
                     control_state = 'cancelled',
                     enabled = 0,
                     lease_owner = NULL,
                     lease_expires_at = NULL,
                     lease_epoch = ?1,
                     last_run_at = ?2,
                     last_status = 'cancelled',
                     last_output = COALESCE(?3, last_output),
                     updated_at = ?2
                 WHERE id = ?4 AND project_id = ?5 AND lease_epoch = ?6",
                params![next_epoch, now_str, bounded_output, task_id, project_id, expected_epoch],
            )?;
            let cancelled = load_coord_task(conn, task_id)?
                .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after cancel exit"))?;
            return Ok(CoordMutationOutcome::Updated(Box::new(cancelled)));
        }

        let run_id = existing
            .current_run_id
            .clone()
            .unwrap_or_else(|| format!("run-{task_id}-{expected_epoch}"));
        let clean_mode = verification_mode.map(str::trim).filter(|s| !s.is_empty());
        lifecycle::insert_receipt_if_absent_in_tx(
            conn,
            project_id,
            task_id,
            &run_id,
            next_epoch,
            LifecycleStage::Executed,
            existing.lease_owner.as_deref(),
            Some("executed"),
            clean_mode,
            None,
            None,
            evidence_json,
            bounded_output.as_deref(),
            &now_str,
        )?;

        if existing.qa_mode_required.is_some() {
            conn.execute(
                "UPDATE xin_tasks
                 SET version = version + 1,
                     status = 'pending',
                     coord_status = 'pending_qa',
                     lifecycle_stage = 'executed',
                     current_run_id = ?1,
                     dev_actor = COALESCE(dev_actor, ?2),
                     verification_mode = COALESCE(?3, verification_mode),
                     lease_owner = NULL,
                     lease_expires_at = NULL,
                     lease_epoch = ?4,
                     last_run_at = ?5,
                     last_output = COALESCE(?6, last_output),
                     run_count = run_count + 1,
                     evidence_json = COALESCE(?7, evidence_json),
                     handoff_json = COALESCE(?8, handoff_json),
                     updated_at = ?5
                 WHERE id = ?9 AND project_id = ?10 AND lease_epoch = ?11",
                params![
                    run_id,
                    existing.lease_owner,
                    clean_mode,
                    next_epoch,
                    now_str,
                    bounded_output,
                    evidence_json,
                    handoff_json,
                    task_id,
                    project_id,
                    expected_epoch,
                ],
            )?;
            let pending_qa = load_coord_task(conn, task_id)?
                .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after QA gate hold"))?;
            return Ok(CoordMutationOutcome::GateRejected {
                task: Box::new(pending_qa),
                reason: "qa_gate_required: task moved to pending_qa awaiting independent qa_evaluate".to_string(),
            });
        }

        conn.execute(
            "UPDATE xin_tasks
             SET version = version + 1,
                 status = 'completed',
                 coord_status = 'completed',
                 lifecycle_stage = 'executed',
                 current_run_id = ?1,
                 verification_mode = COALESCE(?2, verification_mode),
                 enabled = 0,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 lease_epoch = ?3,
                 last_run_at = ?4,
                 last_status = 'completed',
                 last_output = COALESCE(?5, last_output),
                 run_count = run_count + 1,
                 evidence_json = COALESCE(?6, evidence_json),
                 handoff_json = COALESCE(?7, handoff_json),
                 blocker_class = NULL,
                 wait_reason = NULL,
                 queued_at = NULL,
                 updated_at = ?4
             WHERE id = ?8 AND project_id = ?9 AND lease_epoch = ?10",
            params![
                run_id,
                clean_mode,
                next_epoch,
                now_str,
                bounded_output,
                evidence_json,
                handoff_json,
                task_id,
                project_id,
                expected_epoch,
            ],
        )?;
        conn.execute(
            "INSERT INTO xin_runs (task_id, started_at, finished_at, status, output, duration_ms)
             VALUES (?1, ?2, ?3, 'completed', ?4, 0)",
            params![
                task_id,
                existing.last_heartbeat_at.as_deref().unwrap_or(&now_str),
                now_str,
                bounded_output,
            ],
        )?;
        if let Some(lineage) = load_task_lineage(conn, task_id)? {
            insert_task_event(
                conn,
                &workspace_id(config),
                task_id,
                lineage,
                "xin.task.completed",
                Some("completed"),
                Some(
                    serde_json::json!({
                        "project_id": project_id,
                        "lease_epoch": next_epoch,
                    })
                    .to_string(),
                )
                .as_deref(),
            )?;
        }
        let _ = notices::evaluate_ready_dependents_in_tx(conn, project_id, task_id, next_epoch, &now_str)?;
        let updated = load_coord_task(conn, task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' missing after completion"))?;
        Ok(CoordMutationOutcome::Updated(Box::new(updated)))
    })
}
