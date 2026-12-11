//! Core task, lifecycle, QA gate, slot pool, and dependency precheck action handlers for `ProjectCoordTool`.

use std::sync::Arc;

use serde_json::{Value, json};

use super::ProjectCoordTool;
use super::dep_prep::{ApprovedDepItem, precheck_dependencies, prepare_isolated_dependencies};
use super::qa_gate::{
    normalize_verification_mode, parse_string_vec, render_claim_outcome, render_coord_mutation,
    render_lifecycle_receipt, render_report_outcome, render_retry_outcome,
};
use crate::config::project_identity::{ResolveMode, list_registered_projects, resolve_git_common_dir_at};
use crate::tools::traits::ToolResult;
use crate::xin::store::{
    BlockerClass, ClaimProjectTaskInput, DevDeliveryInput, LifecycleReceiptInput, LifecycleStage, QaEvaluationInput,
    RegisterProjectTaskSpec, ReportTaskOutcomeInput, VerifyResolution, claim_next_ready_project_task,
    claim_project_task, classify_task_outcome_with_class, complete_project_task, configure_slot_pool,
    deliver_stage_ready_notices, evaluate_qa_gate, get_project_control_state, get_slot_pool_status,
    handoff_project_task, heartbeat_project_task, list_project_tasks, list_task_receipts, poll_project_notices,
    reconcile_project_tasks, record_dev_delivery, record_lifecycle_receipt, register_project_tasks,
    report_task_outcome, retry_project_task_with_evidence, verify_interrupted_task_state,
};

pub(super) fn err_result(msg: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(msg.into()),
    }
}

pub(super) fn ok_json(payload: &Value) -> anyhow::Result<ToolResult> {
    Ok(ToolResult {
        success: true,
        output: serde_json::to_string_pretty(payload)?,
        error: None,
    })
}

impl ProjectCoordTool {
    pub(super) async fn dispatch_action(&self, action: &str, args: Value) -> anyhow::Result<ToolResult> {
        let cfg = self.config.load_full();
        let workspace_id = cfg.workspace_id().into_owned();
        let cross_project = args.get("cross_project").and_then(Value::as_bool).unwrap_or(false);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(50usize, |n| usize::try_from(n).unwrap_or(500).clamp(1, 500));

        match action {
            "project_status" => {
                let effective_dir = cfg.effective_working_dir();
                let resolved_identity = cfg.project_identity(ResolveMode::ReadOnly).ok().flatten();
                let git_common = resolved_identity
                    .as_ref()
                    .and_then(|p| p.git_common_dir.clone())
                    .or_else(|| resolve_git_common_dir_at(effective_dir));
                let active_pid = self.resolve_effective_project_id(&cfg, &args);
                let registered = list_registered_projects(&cfg.workspace_dir).unwrap_or_default();
                let controls = if let Some(ref pid) = active_pid {
                    let c = Arc::clone(&cfg);
                    let p = pid.clone();
                    crate::runtime::blocking::spawn_blocking(move || get_project_control_state(&c, &p))
                        .await?
                        .ok()
                } else {
                    None
                };
                ok_json(&json!({
                    "workspace_id": workspace_id,
                    "project_id": active_pid,
                    "working_dir": effective_dir.display().to_string(),
                    "git_common_dir": git_common.map(|p| p.display().to_string()),
                    "registered_projects": registered,
                    "controls": controls,
                }))
            }

            "task_register" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_register") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let owner_id = Self::trusted_str_field(&args, "owner_id");
                let specs: Vec<RegisterProjectTaskSpec> = if let Some(arr) = args.get("tasks") {
                    match serde_json::from_value(arr.clone()) {
                        Ok(parsed) => parsed,
                        Err(err) => return Ok(err_result(format!("Invalid 'tasks' array: {err}"))),
                    }
                } else if let Some(task_id) = Self::arg_str(&args, "task_id") {
                    let priority = args
                        .get("priority")
                        .and_then(Value::as_i64)
                        .map_or(1i32, |p| i32::try_from(p).unwrap_or(i32::MAX));
                    vec![RegisterProjectTaskSpec {
                        name: Self::arg_str(&args, "title").unwrap_or_else(|| task_id.clone()),
                        task_id,
                        description: Self::arg_str(&args, "description"),
                        priority,
                        assignee_session_key: Self::arg_str(&args, "assignee_session_key"),
                        owner_id,
                        acceptance_criteria: Self::arg_str(&args, "acceptance_criteria"),
                        depends_on: parse_string_vec(&args, "depends_on"),
                        resource_pool: Self::arg_str(&args, "resource_pool"),
                        qa_mode_required: Self::arg_str(&args, "qa_mode_required"),
                        cancellable: args.get("cancellable").and_then(Value::as_bool).unwrap_or(true),
                        notify_session_key: Self::arg_str(&args, "notify_session_key"),
                    }]
                } else {
                    return Ok(err_result("task_register requires 'tasks' array or 'task_id'"));
                };

                let cfg_clone = Arc::clone(&cfg);
                let res = crate::runtime::blocking::spawn_blocking(move || {
                    register_project_tasks(&cfg_clone, &project_id, &specs)
                })
                .await?;
                match res {
                    Ok(report) => ok_json(&json!(report)),
                    Err(err) => Ok(err_result(err.to_string())),
                }
            }

            "task_reconcile" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_reconcile") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let cfg_clone = Arc::clone(&cfg);
                let report =
                    crate::runtime::blocking::spawn_blocking(move || reconcile_project_tasks(&cfg_clone, &project_id))
                        .await??;
                ok_json(&json!(report))
            }

            "task_claim" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_claim") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let session_key = Self::arg_str(&args, "assignee_session_key")
                    .or_else(|| Self::trusted_str_field(&args, "session_key"));
                let controller_id = Self::arg_str(&args, "controller_id")
                    .or_else(|| session_key.clone())
                    .unwrap_or_else(|| "controller:local".to_string());
                let owner_id = Self::trusted_str_field(&args, "owner_id");
                let priority = args
                    .get("priority")
                    .and_then(Value::as_i64)
                    .map_or(1i32, |p| i32::try_from(p.clamp(0, 3)).unwrap_or(1));
                let input = ClaimProjectTaskInput {
                    project_id,
                    task_id: Self::arg_str(&args, "task_id"),
                    name: Self::arg_str(&args, "title"),
                    description: Self::arg_str(&args, "description"),
                    priority,
                    controller_id,
                    assignee_session_key: session_key,
                    owner_id,
                    lease_ttl_secs: args.get("lease_ttl_secs").and_then(Value::as_u64),
                    evidence_json: Self::arg_json_or_str(&args, "evidence_json"),
                    handoff_json: Self::arg_json_or_str(&args, "handoff_json"),
                    resource_pool: Self::arg_str(&args, "resource_pool"),
                    run_id: Self::arg_str(&args, "run_id"),
                    cancellable: args.get("cancellable").and_then(Value::as_bool),
                };
                let cfg_clone = Arc::clone(&cfg);
                let outcome =
                    crate::runtime::blocking::spawn_blocking(move || claim_project_task(&cfg_clone, input)).await??;
                render_claim_outcome(outcome)
            }

            "task_claim_next" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_claim_next") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let session_key = Self::arg_str(&args, "assignee_session_key")
                    .or_else(|| Self::trusted_str_field(&args, "session_key"));
                let controller_id = Self::arg_str(&args, "controller_id")
                    .or_else(|| session_key.clone())
                    .unwrap_or_else(|| "controller:local".to_string());
                let pool_filter = Self::arg_str(&args, "resource_pool");
                let ttl = args.get("lease_ttl_secs").and_then(Value::as_u64);
                let cfg_clone = Arc::clone(&cfg);
                let outcome_opt = crate::runtime::blocking::spawn_blocking(move || {
                    claim_next_ready_project_task(
                        &cfg_clone,
                        &project_id,
                        pool_filter.as_deref(),
                        &controller_id,
                        session_key.as_deref(),
                        ttl,
                    )
                })
                .await??;
                outcome_opt.map_or_else(
                    || ok_json(&json!({ "claimed": false, "reason": "no_ready_tasks" })),
                    render_claim_outcome,
                )
            }

            "task_heartbeat" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_heartbeat") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for task_heartbeat"));
                };
                let Some(lease_epoch) = args.get("lease_epoch").and_then(Value::as_i64) else {
                    return Ok(err_result("Missing 'lease_epoch' CAS fence for task_heartbeat"));
                };
                let ttl = args.get("lease_ttl_secs").and_then(Value::as_u64);
                let evidence = Self::arg_json_or_str(&args, "evidence_json");
                let cfg_clone = Arc::clone(&cfg);
                let outcome = crate::runtime::blocking::spawn_blocking(move || {
                    heartbeat_project_task(&cfg_clone, &project_id, &task_id, lease_epoch, ttl, evidence.as_deref())
                })
                .await??;
                render_coord_mutation("task_heartbeat", outcome)
            }

            "task_handoff" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_handoff") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for task_handoff"));
                };
                let Some(lease_epoch) = args.get("lease_epoch").and_then(Value::as_i64) else {
                    return Ok(err_result("Missing 'lease_epoch' CAS fence for task_handoff"));
                };
                let handoff = Self::arg_json_or_str(&args, "handoff_json")
                    .or_else(|| Self::arg_str(&args, "summary"))
                    .unwrap_or_else(|| "{}".to_string());
                let evidence = Self::arg_json_or_str(&args, "evidence_json");
                let target_session = Self::arg_str(&args, "assignee_session_key");
                let cfg_clone = Arc::clone(&cfg);
                let outcome = crate::runtime::blocking::spawn_blocking(move || {
                    handoff_project_task(
                        &cfg_clone,
                        &project_id,
                        &task_id,
                        lease_epoch,
                        &handoff,
                        evidence.as_deref(),
                        target_session.as_deref(),
                    )
                })
                .await??;
                render_coord_mutation("task_handoff", outcome)
            }

            "task_complete" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_complete") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for task_complete"));
                };
                let Some(lease_epoch) = args.get("lease_epoch").and_then(Value::as_i64) else {
                    return Ok(err_result("Missing 'lease_epoch' CAS fence for task_complete"));
                };
                let raw_mode = Self::arg_str(&args, "verification_mode");
                let normalized_mode = raw_mode.as_deref().map(|m| normalize_verification_mode(Some(m)));
                if let Some(ref nm) = normalized_mode
                    && let Some(bad) = nm.strip_prefix("invalid:")
                {
                    return Ok(err_result(format!(
                        "task_complete: unrecognized verification_mode '{bad}' (expected 'real_runtime' or 'mock_or_substitute')"
                    )));
                }
                let persist_mode = normalized_mode.filter(|m| m != "unspecified");
                let summary = Self::arg_str(&args, "summary");
                let evidence = Self::arg_json_or_str(&args, "evidence_json");
                let handoff = Self::arg_json_or_str(&args, "handoff_json");
                let cfg_clone = Arc::clone(&cfg);
                let pid_deliver = project_id.clone();
                let outcome = crate::runtime::blocking::spawn_blocking(move || {
                    complete_project_task(
                        &cfg_clone,
                        &project_id,
                        &task_id,
                        lease_epoch,
                        persist_mode.as_deref(),
                        summary.as_deref(),
                        evidence.as_deref(),
                        handoff.as_deref(),
                    )
                })
                .await??;
                let _ = deliver_stage_ready_notices(&cfg, self.memory.project_defect_store(), &pid_deliver).await;
                render_coord_mutation("task_complete", outcome)
            }

            "task_execute_record" | "task_ack" => {
                let project_id = match self.require_project_id(&cfg, &args, action) {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(err_result(format!("Missing 'task_id' for {action}")));
                };
                let Some(run_id) = Self::arg_str(&args, "run_id") else {
                    return Ok(err_result(format!("Missing 'run_id' for {action}")));
                };
                let lease_epoch = args.get("lease_epoch").and_then(Value::as_i64).unwrap_or(0);
                let stage = if action == "task_ack" {
                    LifecycleStage::Acknowledged
                } else {
                    LifecycleStage::Executed
                };
                let input = LifecycleReceiptInput {
                    project_id,
                    task_id,
                    run_id,
                    lease_epoch,
                    stage,
                    actor: Self::arg_str(&args, "controller_id").or_else(|| Self::arg_str(&args, "dev_actor")),
                    verdict: Self::arg_str(&args, "verdict").or_else(|| Self::arg_str(&args, "test_result")),
                    verification_mode: Self::arg_str(&args, "verification_mode"),
                    repo_sha: Self::arg_str(&args, "repo_sha"),
                    artifact_path: Self::arg_str(&args, "artifact_path"),
                    evidence_json: Self::arg_json_or_str(&args, "evidence_json"),
                    summary: Self::arg_str(&args, "summary"),
                };
                let cfg_clone = Arc::clone(&cfg);
                let outcome =
                    crate::runtime::blocking::spawn_blocking(move || record_lifecycle_receipt(&cfg_clone, input))
                        .await??;
                render_lifecycle_receipt(action, outcome)
            }

            "task_receipts" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_receipts") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for task_receipts"));
                };
                let cfg_clone = Arc::clone(&cfg);
                let receipts = crate::runtime::blocking::spawn_blocking(move || {
                    list_task_receipts(&cfg_clone, &project_id, &task_id)
                })
                .await??;
                ok_json(&json!({ "count": receipts.len(), "receipts": receipts }))
            }

            "task_classify_outcome" => {
                let exit_code = args
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .and_then(|n| i32::try_from(n).ok());
                let raw_bc = Self::arg_str(&args, "blocker_class");
                let err_code = Self::arg_str(&args, "error_code");
                let out = Self::arg_str(&args, "summary")
                    .or_else(|| Self::arg_str(&args, "test_result"))
                    .unwrap_or_default();
                let detailed =
                    classify_task_outcome_with_class(raw_bc.as_deref(), exit_code, err_code.as_deref(), &out);
                ok_json(&json!({
                    "classification": detailed.classification,
                    "matched_by": detailed.matched_by,
                    "fallback_used": detailed.fallback_used,
                    "unrecognized_blocker_class": detailed.unrecognized_blocker_class,
                }))
            }

            "task_deliver" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_deliver") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for task_deliver"));
                };
                let Some(dev_actor) =
                    Self::arg_str(&args, "dev_actor").or_else(|| Self::arg_str(&args, "controller_id"))
                else {
                    return Ok(err_result("Missing 'dev_actor' for task_deliver"));
                };
                let lease_epoch = args.get("lease_epoch").and_then(Value::as_i64).unwrap_or(0);
                let raw_self_mode = Self::arg_str(&args, "verification_mode");
                let self_test_mode = raw_self_mode.as_deref().map(|m| {
                    if m.trim().eq_ignore_ascii_case("uncertain") {
                        "uncertain".to_string()
                    } else {
                        normalize_verification_mode(Some(m))
                    }
                });
                if let Some(ref sm) = self_test_mode
                    && let Some(bad) = sm.strip_prefix("invalid:")
                {
                    return Ok(err_result(format!(
                        "task_deliver: unrecognized verification_mode '{bad}' (expected 'real_runtime' or 'mock_or_substitute')"
                    )));
                }
                let pid_deliver = project_id.clone();
                let input = DevDeliveryInput {
                    project_id,
                    task_id,
                    run_id: Self::arg_str(&args, "run_id"),
                    lease_epoch,
                    dev_actor,
                    repo_sha: Self::arg_str(&args, "repo_sha"),
                    artifact_path: Self::arg_str(&args, "artifact_path"),
                    self_test_mode: self_test_mode.filter(|m| m != "unspecified"),
                    verdict: Self::arg_str(&args, "verdict").or_else(|| Self::arg_str(&args, "test_result")),
                    evidence_json: Self::arg_json_or_str(&args, "evidence_json"),
                    summary: Self::arg_str(&args, "summary"),
                };
                let cfg_clone = Arc::clone(&cfg);
                let outcome =
                    crate::runtime::blocking::spawn_blocking(move || record_dev_delivery(&cfg_clone, input)).await??;
                let _ = deliver_stage_ready_notices(&cfg, self.memory.project_defect_store(), &pid_deliver).await;
                render_lifecycle_receipt("task_deliver", outcome)
            }

            "qa_evaluate" => {
                let project_id = match self.require_project_id(&cfg, &args, "qa_evaluate") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for qa_evaluate"));
                };
                let qa_actor = Self::arg_str(&args, "qa_actor").unwrap_or_default();
                let verdict = Self::arg_str(&args, "verdict").unwrap_or_else(|| "missing_evidence".to_string());
                let verification_mode =
                    normalize_verification_mode(Self::arg_str(&args, "verification_mode").as_deref());
                let input = QaEvaluationInput {
                    project_id: project_id.clone(),
                    task_id,
                    run_id: Self::arg_str(&args, "run_id"),
                    lease_epoch: args.get("lease_epoch").and_then(Value::as_i64),
                    qa_actor,
                    verification_mode,
                    verdict,
                    artifact_path: Self::arg_str(&args, "artifact_path"),
                    evidence_json: Self::arg_json_or_str(&args, "evidence_json"),
                    summary: Self::arg_str(&args, "summary"),
                };
                let cfg_clone = Arc::clone(&cfg);
                let outcome =
                    crate::runtime::blocking::spawn_blocking(move || evaluate_qa_gate(&cfg_clone, input)).await??;
                let _ = deliver_stage_ready_notices(&cfg, self.memory.project_defect_store(), &project_id).await;
                render_lifecycle_receipt("qa_evaluate", outcome)
            }

            "task_verify_state" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_verify_state") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for task_verify_state"));
                };
                let resolution = match Self::arg_str(&args, "resolution").as_deref() {
                    Some("confirm_completed") => VerifyResolution::ConfirmCompleted {
                        run_id: Self::arg_str(&args, "run_id"),
                    },
                    Some("authorize_retry") => VerifyResolution::AuthorizeRetry {
                        evidence_fingerprint: Self::arg_str(&args, "evidence_fingerprint").unwrap_or_default(),
                    },
                    _ => {
                        return Ok(err_result(
                            "task_verify_state requires resolution='confirm_completed'|'authorize_retry'",
                        ));
                    }
                };
                let summary = Self::arg_str(&args, "summary");
                let cfg_clone = Arc::clone(&cfg);
                let pid_deliver = project_id.clone();
                let res = crate::runtime::blocking::spawn_blocking(move || {
                    verify_interrupted_task_state(&cfg_clone, &project_id, &task_id, resolution, summary.as_deref())
                })
                .await?;
                match res {
                    Ok((task, notices)) => {
                        let _ =
                            deliver_stage_ready_notices(&cfg, self.memory.project_defect_store(), &pid_deliver).await;
                        ok_json(&json!({ "verified": true, "task": task, "ready_notices": notices }))
                    }
                    Err(err) => Ok(err_result(err.to_string())),
                }
            }

            "task_report_outcome" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_report_outcome") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for task_report_outcome"));
                };
                let Some(lease_epoch) = args.get("lease_epoch").and_then(Value::as_i64) else {
                    return Ok(err_result("Missing 'lease_epoch' for task_report_outcome"));
                };
                let exit_code = args
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .and_then(|n| i32::try_from(n).ok());
                let explicit_blocker_class = match Self::arg_str(&args, "blocker_class") {
                    Some(raw_bc) => match BlockerClass::parse(&raw_bc) {
                        Some(parsed) => Some(parsed),
                        None => {
                            return Ok(err_result(format!(
                                "unrecognized_blocker_class: '{raw_bc}' is not a valid blocker taxonomy class"
                            )));
                        }
                    },
                    None => None,
                };
                let input = ReportTaskOutcomeInput {
                    project_id: project_id.clone(),
                    task_id,
                    lease_epoch,
                    exit_code,
                    error_code: Self::arg_str(&args, "error_code"),
                    explicit_blocker_class,
                    output: Self::arg_str(&args, "summary")
                        .or_else(|| Self::arg_str(&args, "test_result"))
                        .unwrap_or_default(),
                    evidence_fingerprint: Self::arg_str(&args, "evidence_fingerprint"),
                };
                let cfg_clone = Arc::clone(&cfg);
                let outcome =
                    crate::runtime::blocking::spawn_blocking(move || report_task_outcome(&cfg_clone, input)).await??;
                let _ = deliver_stage_ready_notices(&cfg, self.memory.project_defect_store(), &project_id).await;
                render_report_outcome(outcome)
            }

            "task_retry" => {
                let project_id = match self.require_project_id(&cfg, &args, "task_retry") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(err_result("Missing 'task_id' for task_retry"));
                };
                let fp = Self::arg_str(&args, "evidence_fingerprint");
                let cfg_clone = Arc::clone(&cfg);
                let outcome = crate::runtime::blocking::spawn_blocking(move || {
                    retry_project_task_with_evidence(&cfg_clone, &project_id, &task_id, fp.as_deref())
                })
                .await??;
                render_retry_outcome(outcome)
            }

            "task_list" => {
                let project_id = self.resolve_effective_project_id(&cfg, &args);
                let status_filter = Self::arg_str(&args, "status");
                let cfg_clone = Arc::clone(&cfg);
                let pid_clone = project_id.clone();
                let tasks = crate::runtime::blocking::spawn_blocking(move || {
                    list_project_tasks(
                        &cfg_clone,
                        pid_clone.as_deref(),
                        status_filter.as_deref(),
                        cross_project,
                        limit,
                    )
                })
                .await??;
                ok_json(&json!({
                    "project_id": project_id,
                    "cross_project": cross_project,
                    "count": tasks.len(),
                    "tasks": tasks,
                }))
            }

            "coord_poll_notices" => {
                let project_id = match self.require_project_id(&cfg, &args, "coord_poll_notices") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let ack = args.get("acknowledge").and_then(Value::as_bool).unwrap_or(false);
                let include_all = args.get("include_all").and_then(Value::as_bool).unwrap_or(false);
                let cfg_clone = Arc::clone(&cfg);
                let pid_clone = project_id.clone();
                let notices = crate::runtime::blocking::spawn_blocking(move || {
                    poll_project_notices(&cfg_clone, &pid_clone, include_all, ack)
                })
                .await??;
                ok_json(&json!({
                    "project_id": project_id,
                    "include_all": include_all,
                    "acknowledged": ack,
                    "count": notices.len(),
                    "notices": notices,
                }))
            }

            "slot_configure" => {
                let project_id = match self.require_project_id(&cfg, &args, "slot_configure") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let Some(pool_name) = Self::arg_str(&args, "resource_pool") else {
                    return Ok(err_result("Missing 'resource_pool' for slot_configure"));
                };
                let Some(max_raw) = args.get("max_slots").and_then(Value::as_u64) else {
                    return Ok(err_result("Missing 'max_slots' for slot_configure"));
                };
                let max_slots = u32::try_from(max_raw).unwrap_or(u32::MAX);
                let warn_secs = args.get("wait_warn_secs").and_then(Value::as_u64);
                let cfg_clone = Arc::clone(&cfg);
                match crate::runtime::blocking::spawn_blocking(move || {
                    configure_slot_pool(&cfg_clone, &project_id, &pool_name, max_slots, warn_secs)
                })
                .await?
                {
                    Ok(status) => ok_json(&json!(status)),
                    Err(err) => Ok(err_result(err.to_string())),
                }
            }

            "slot_status" => {
                let project_id = match self.require_project_id(&cfg, &args, "slot_status") {
                    Ok(pid) => pid,
                    Err(e) => return Ok(e),
                };
                let pool_filter = Self::arg_str(&args, "resource_pool");
                let cfg_clone = Arc::clone(&cfg);
                let pid_clone = project_id.clone();
                let pools = crate::runtime::blocking::spawn_blocking(move || {
                    get_slot_pool_status(&cfg_clone, &pid_clone, pool_filter.as_deref())
                })
                .await??;
                ok_json(&json!({ "project_id": project_id, "pools": pools }))
            }

            "dep_precheck" => {
                let Some(dep_val) = args.get("dependencies") else {
                    return Ok(err_result("Missing 'dependencies' array for dep_precheck"));
                };
                let items: Vec<ApprovedDepItem> = match serde_json::from_value(dep_val.clone()) {
                    Ok(parsed) => parsed,
                    Err(err) => return Ok(err_result(format!("Invalid 'dependencies' manifest: {err}"))),
                };
                let report = precheck_dependencies(&cfg, &items).await;
                ok_json(&json!(report))
            }

            "dep_prepare_isolated" => {
                let Some(dep_val) = args.get("dependencies") else {
                    return Ok(err_result("Missing 'dependencies' array for dep_prepare_isolated"));
                };
                let items: Vec<ApprovedDepItem> = match serde_json::from_value(dep_val.clone()) {
                    Ok(parsed) => parsed,
                    Err(err) => return Ok(err_result(format!("Invalid 'dependencies' manifest: {err}"))),
                };
                let verify_cmd = Self::arg_str(&args, "verify_command");
                let report = prepare_isolated_dependencies(&cfg, &items, verify_cmd.as_deref()).await?;
                Ok(ToolResult {
                    success: report.success,
                    output: serde_json::to_string_pretty(&report)?,
                    error: report.error,
                })
            }

            _ => {
                self.dispatch_controls_or_defects(action, &cfg, &workspace_id, cross_project, limit, &args)
                    .await
            }
        }
    }
}
