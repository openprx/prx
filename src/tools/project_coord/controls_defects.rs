//! Operational execution controls (`AUTO-09`), `project_defects` registry, and
//! verified-memory distillation handlers for `ProjectCoordTool`.

use std::sync::Arc;

use serde_json::{Value, json};

use super::actions::{err_result, ok_json};
use super::{ProjectCoordTool, render_distilled_markdown};
use crate::config::Config;
use crate::memory::project_scope::{ProjectDefectUpsert, ProjectDefectVerify};
use crate::tools::atomic_file_cas::mutate_file_atomic_cas;
use crate::tools::traits::ToolResult;
use crate::xin::store::{
    CancelTaskOutcome, FinishCancelExitOutcome, bind_project_schedule_source, cancel_project_task,
    finish_uncancellable_task_exit, gate_task_human_decision, pause_project, resolve_task_human_decision,
    resume_project,
};

impl ProjectCoordTool {
    pub(super) async fn dispatch_controls_or_defects(
        &self,
        action: &str,
        cfg: &Arc<Config>,
        workspace_id: &str,
        cross_project: bool,
        limit: usize,
        args: &Value,
    ) -> anyhow::Result<ToolResult> {
        match action {
            "project_pause" => {
                let project_id = match self.require_project_id(cfg, args, "project_pause") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let reason = Self::arg_str(args, "summary").or_else(|| Self::arg_str(args, "description"));
                let cfg_clone = Arc::clone(cfg);
                let state = crate::runtime::blocking::spawn_blocking(move || {
                    pause_project(&cfg_clone, &project_id, reason.as_deref())
                })
                .await??;
                ok_json(&json!(state))
            }

            "project_resume" => {
                let project_id = match self.require_project_id(cfg, args, "project_resume") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let explicit_allow = args.get("explicit_allow").and_then(Value::as_bool).unwrap_or(false);
                let cfg_clone = Arc::clone(cfg);
                match crate::runtime::blocking::spawn_blocking(move || {
                    resume_project(&cfg_clone, &project_id, explicit_allow)
                })
                .await?
                {
                    Ok((state, reconciled)) => ok_json(&json!({ "controls": state, "reconciled": reconciled })),
                    Err(err) => Ok(err_result(err.to_string())),
                }
            }

            "task_cancel" => {
                let project_id = match self.require_project_id(cfg, args, "task_cancel") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for task_cancel"));
                };
                let reason = Self::arg_str(args, "summary");
                let cfg_clone = Arc::clone(cfg);
                let outcome = crate::runtime::blocking::spawn_blocking(move || {
                    cancel_project_task(&cfg_clone, &project_id, &task_id, reason.as_deref())
                })
                .await??;
                match outcome {
                    CancelTaskOutcome::Cancelled { task } => {
                        ok_json(&json!({ "cancelled": true, "awaiting_exit": false, "task": task }))
                    }
                    CancelTaskOutcome::AwaitingSafeExit { task } => {
                        ok_json(&json!({ "cancelled": false, "awaiting_exit": true, "task": task }))
                    }
                    CancelTaskOutcome::NotFound => Ok(err_result("task_cancel: task not found in active project")),
                }
            }

            "task_finish_cancel_exit" => {
                let project_id = match self.require_project_id(cfg, args, "task_finish_cancel_exit") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for task_finish_cancel_exit"));
                };
                let cfg_clone = Arc::clone(cfg);
                let exited = crate::runtime::blocking::spawn_blocking(move || {
                    finish_uncancellable_task_exit(&cfg_clone, &project_id, &task_id)
                })
                .await??;
                match exited {
                    FinishCancelExitOutcome::Completed { task } => ok_json(&json!({ "cancelled": true, "task": task })),
                    FinishCancelExitOutcome::InvalidState { task, actual_status } => Ok(ToolResult {
                        success: false,
                        output: serde_json::to_string_pretty(&json!({
                            "cancelled": false,
                            "reason": "not_awaiting_cancel_exit",
                            "actual_status": actual_status,
                            "task": task,
                        }))?,
                        error: Some(format!(
                            "finish_cancel_exit_refused: task '{}' is in state '{actual_status}', expected 'cancelling_awaiting_exit'",
                            task.task_id
                        )),
                    }),
                    FinishCancelExitOutcome::NotFound => {
                        Ok(err_result("task_finish_cancel_exit: task not found in active project"))
                    }
                }
            }

            "human_decision_gate" => {
                let project_id = match self.require_project_id(cfg, args, "human_decision_gate") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for human_decision_gate"));
                };
                let reason = Self::arg_str(args, "summary").unwrap_or_else(|| "operator decision required".to_string());
                let cfg_clone = Arc::clone(cfg);
                match crate::runtime::blocking::spawn_blocking(move || {
                    gate_task_human_decision(&cfg_clone, &project_id, &task_id, &reason)
                })
                .await?
                {
                    Ok(Some(task)) => ok_json(&json!({ "awaiting_human_decision": true, "task": task })),
                    Ok(None) => Ok(err_result("human_decision_gate: task not found in active project")),
                    Err(err) => Ok(err_result(err.to_string())),
                }
            }

            "human_decision_resolve" => {
                let project_id = match self.require_project_id(cfg, args, "human_decision_resolve") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for human_decision_resolve"));
                };
                let Some(decision) = Self::arg_str(args, "decision") else {
                    return Ok(err_result(
                        "Missing 'decision' ('approve' | 'reject') for human_decision_resolve",
                    ));
                };
                let explicit_allow = args.get("explicit_allow").and_then(Value::as_bool).unwrap_or(false);
                let note = Self::arg_str(args, "summary");
                let cfg_clone = Arc::clone(cfg);
                match crate::runtime::blocking::spawn_blocking(move || {
                    resolve_task_human_decision(
                        &cfg_clone,
                        &project_id,
                        &task_id,
                        &decision,
                        explicit_allow,
                        note.as_deref(),
                    )
                })
                .await?
                {
                    Ok(Some(task)) => ok_json(&json!({ "resolved": true, "task": task })),
                    Ok(None) => Ok(err_result("human_decision_resolve: task not found in active project")),
                    Err(err) => Ok(err_result(err.to_string())),
                }
            }

            "schedule_source_bind" => {
                let project_id = match self.require_project_id(cfg, args, "schedule_source_bind") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(source) = Self::arg_str(args, "schedule_source") else {
                    return Ok(err_result("Missing 'schedule_source' for schedule_source_bind"));
                };
                let notify_sk = Self::arg_str(args, "notify_session_key");
                let owner_id = Self::trusted_str_field(args, "owner_id");
                let cfg_clone = Arc::clone(cfg);
                match crate::runtime::blocking::spawn_blocking(move || {
                    bind_project_schedule_source(
                        &cfg_clone,
                        &project_id,
                        &source,
                        notify_sk.as_deref(),
                        owner_id.as_deref(),
                    )
                })
                .await?
                {
                    Ok(state) => ok_json(&json!(state)),
                    Err(err) => Ok(err_result(err.to_string())),
                }
            }

            "defect_upsert" | "defect_list" | "defect_verify" | "distill_to_md" => {
                self.dispatch_defect_or_distill_action(action, cfg, workspace_id, cross_project, limit, args)
                    .await
            }

            other => Ok(err_result(format!("Unsupported project_coord action '{other}'"))),
        }
    }

    async fn dispatch_defect_or_distill_action(
        &self,
        action: &str,
        cfg: &Config,
        workspace_id: &str,
        cross_project: bool,
        limit: usize,
        args: &Value,
    ) -> anyhow::Result<ToolResult> {
        let Some(store) = self.memory.project_defect_store() else {
            return Ok(err_result(format!("Active memory backend does not support {action}")));
        };
        match action {
            "defect_upsert" => {
                let project_id = match self.require_project_id(cfg, args, "defect_upsert") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(title) = Self::arg_str(args, "title") else {
                    return Ok(err_result("Missing 'title' for defect_upsert"));
                };
                let summary = Self::arg_str(args, "summary")
                    .or_else(|| Self::arg_str(args, "description"))
                    .unwrap_or_else(|| title.clone());
                let severity = Self::arg_str(args, "severity").unwrap_or_else(|| "medium".to_string());
                let session_key = Self::arg_str(args, "assignee_session_key")
                    .or_else(|| Self::trusted_str_field(args, "session_key"));
                let (record, created) = store
                    .upsert_defect(ProjectDefectUpsert {
                        workspace_id: workspace_id.to_string(),
                        project_id,
                        defect_id: Self::arg_str(args, "defect_id"),
                        dedup_fingerprint: Self::arg_str(args, "dedup_fingerprint"),
                        severity,
                        status: Self::arg_str(args, "status"),
                        title,
                        summary,
                        session_key,
                        repo_sha: Self::arg_str(args, "repo_sha"),
                        worktree_path: Self::arg_str(args, "worktree_path"),
                        artifact_path: Self::arg_str(args, "artifact_path"),
                        test_result: Self::arg_str(args, "test_result"),
                        fix_commit_sha: Self::arg_str(args, "fix_commit_sha"),
                        blocker_class: Self::arg_str(args, "blocker_class"),
                        verification_mode: Self::arg_str(args, "verification_mode"),
                        qa_actor: Self::arg_str(args, "qa_actor"),
                    })
                    .await?;
                ok_json(&json!({ "created": created, "deduplicated": !created, "defect": record }))
            }
            "defect_list" => {
                let status_filter = Self::arg_str(args, "status");
                if cross_project {
                    let refs = store
                        .list_cross_project_defect_refs(workspace_id, status_filter.as_deref(), limit)
                        .await?;
                    return ok_json(&json!({ "cross_project": true, "count": refs.len(), "defect_refs": refs }));
                }
                let Some(project_id) = self.resolve_effective_project_id(cfg, args) else {
                    return ok_json(&json!({ "project_id": Value::Null, "count": 0, "defects": [] }));
                };
                let defects = store
                    .list_project_defects(workspace_id, &project_id, status_filter.as_deref(), limit)
                    .await?;
                ok_json(&json!({
                    "project_id": project_id,
                    "cross_project": false,
                    "count": defects.len(),
                    "defects": defects
                }))
            }
            "defect_verify" => {
                let project_id = match self.require_project_id(cfg, args, "defect_verify") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(defect_id) = Self::arg_str(args, "defect_id") else {
                    return Ok(err_result("Missing 'defect_id' for defect_verify"));
                };
                let status = Self::arg_str(args, "status").unwrap_or_else(|| "verified".to_string());
                let updated = store
                    .verify_defect(ProjectDefectVerify {
                        workspace_id: workspace_id.to_string(),
                        project_id: project_id.clone(),
                        defect_id: defect_id.clone(),
                        status,
                        test_result: Self::arg_str(args, "test_result"),
                        fix_commit_sha: Self::arg_str(args, "fix_commit_sha"),
                        artifact_path: Self::arg_str(args, "artifact_path"),
                        verification_mode: Self::arg_str(args, "verification_mode"),
                        qa_actor: Self::arg_str(args, "qa_actor"),
                    })
                    .await?;
                updated.map_or_else(
                    || {
                        Ok(err_result(format!(
                            "Defect '{defect_id}' not found in project '{project_id}'"
                        )))
                    },
                    |record| ok_json(&json!({ "verified": true, "defect": record })),
                )
            }
            _ => {
                let project_id = match self.require_project_id(cfg, args, "distill_to_md") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let verified = store
                    .list_verified_project_memories(workspace_id, &project_id, limit)
                    .await?;
                let target_dir = cfg.workspace_dir.join("projects").join(&project_id);
                tokio::fs::create_dir_all(&target_dir).await?;
                let target_md = target_dir.join("MEMORY.md");
                let expected_sha256 = Self::arg_str(args, "expected_sha256");
                let ws_dir = cfg.workspace_dir.clone();
                let pid_clone = project_id.clone();
                let target_clone = target_md.clone();
                let verified_count = verified.len();
                let cas_res = crate::runtime::blocking::spawn_blocking(move || {
                    mutate_file_atomic_cas(
                        &ws_dir,
                        &target_clone,
                        expected_sha256.as_deref(),
                        false,
                        None,
                        "write",
                        move |existing| Ok(render_distilled_markdown(&pid_clone, existing, &verified)),
                    )
                })
                .await?;
                match cas_res {
                    Ok(outcome) => ok_json(&json!({
                        "project_id": project_id,
                        "path": target_md.display().to_string(),
                        "promoted_verified_count": verified_count,
                        "total_entries": outcome.extra,
                        "sha256": outcome.sha256,
                        "archived_snapshot": outcome.archived_snapshot.map(|p| p.display().to_string()),
                    })),
                    Err(err) => Ok(err_result(err)),
                }
            }
        }
    }
}
