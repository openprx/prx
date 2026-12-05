//! Project coordination tool (`project_coord`): project identity status, `lease_epoch`-fenced
//! manual controller task claims in `xin/tasks.db`, project-scoped defect registry in `brain.db`,
//! and verified-memory distillation to `<workspace_dir>/projects/<project_id>/MEMORY.md`.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::atomic_file_cas::mutate_file_atomic_cas;
use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::config::SharedConfig;
use crate::config::project_identity::{ResolveMode, list_registered_projects, resolve_git_common_dir_at};
use crate::memory::Memory;
use crate::memory::project_scope::{ProjectDefectUpsert, ProjectDefectVerify, VerifiedProjectMemory};
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel};
use crate::security::{SecurityPolicy, SideEffectGate};
use crate::xin::store::{
    ClaimProjectTaskInput, ClaimProjectTaskOutcome, CoordMutationOutcome, claim_project_task, complete_project_task,
    handoff_project_task, heartbeat_project_task, list_project_tasks,
};

const DISTILL_MARKER_PREFIX: &str = "<!-- prx-verified-key:";

/// Built-in multi-session project coordination and defect registry tool.
pub struct ProjectCoordTool {
    config: SharedConfig,
    memory: Arc<dyn Memory>,
    security: Arc<SecurityPolicy>,
}

impl ProjectCoordTool {
    #[must_use]
    pub fn new(config: SharedConfig, memory: Arc<dyn Memory>, security: Arc<SecurityPolicy>) -> Self {
        Self {
            config,
            memory,
            security,
        }
    }

    fn trusted_str_field(args: &Value, key: &str) -> Option<String> {
        let trusted = args.get("_zc_scope_trusted").and_then(Value::as_bool).unwrap_or(false);
        if !trusted {
            return None;
        }
        args.get("_zc_scope")?
            .get(key)?
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    fn arg_str(args: &Value, key: &str) -> Option<String> {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    fn arg_json_or_str(args: &Value, key: &str) -> Option<String> {
        let val = args.get(key)?;
        if val.is_null() {
            return None;
        }
        if let Some(s) = val.as_str() {
            let trimmed = s.trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        serde_json::to_string(val).ok()
    }

    fn resolve_effective_project_id(&self, cfg: &crate::config::Config, args: &Value) -> Option<String> {
        Self::arg_str(args, "project_id")
            .or_else(|| Self::trusted_str_field(args, "project_id"))
            .or_else(|| cfg.active_project_id())
            .or_else(|| self.memory.active_project_id())
    }

    fn authorize_mutation(&self, action: &str, args: &Value) -> Result<(), ToolResult> {
        let policy = crate::tools::effective_autonomy::call_policy(&self.security);
        if !policy.can_act() {
            return Err(ToolResult {
                success: false,
                output: String::new(),
                error: Some("Action blocked: autonomy is read-only".to_string()),
            });
        }
        let op_name = format!("project_coord:{action}");
        let approval_grant = ApprovalGrant::from_runtime_args(self.name(), args);
        if let Err(error) = SideEffectGate::new(&policy).authorize_resource_operation(
            self.name(),
            &op_name,
            ResourceRiskLevel::Medium,
            approval_grant.as_ref(),
        ) {
            return Err(ToolResult {
                success: false,
                output: String::new(),
                error: Some(error),
            });
        }
        Ok(())
    }
}

fn render_distilled_markdown(
    project_id: &str,
    existing_md: Option<&str>,
    verified: &[VerifiedProjectMemory],
) -> (String, usize) {
    let mut existing_blocks: BTreeMap<String, String> = BTreeMap::new();
    let mut manual_preamble = String::new();

    if let Some(raw) = existing_md {
        let mut current_key: Option<String> = None;
        let mut current_buf = String::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix(DISTILL_MARKER_PREFIX)
                && let Some(key) = rest.strip_suffix("-->")
            {
                if let Some(prev_key) = current_key.take() {
                    existing_blocks.insert(prev_key, current_buf.trim_end().to_string());
                    current_buf.clear();
                }
                let clean_key = key.trim().to_string();
                if !clean_key.is_empty() {
                    current_key = Some(clean_key);
                }
                continue;
            }
            if current_key.is_some() {
                current_buf.push_str(line);
                current_buf.push('\n');
            } else if !trimmed.starts_with("# Distilled Project Memory")
                && !trimmed.starts_with("> Auto-promoted from verified SQLite")
            {
                manual_preamble.push_str(line);
                manual_preamble.push('\n');
            }
        }
        if let Some(prev_key) = current_key.take() {
            existing_blocks.insert(prev_key, current_buf.trim_end().to_string());
        }
    }

    for item in verified {
        let mut provenance = vec![
            format!("key={}", item.key),
            format!("category={}", item.category),
            format!("updated_at={}", item.updated_at),
        ];
        if let Some(ref sha) = item.repo_sha {
            provenance.push(format!("repo_sha={sha}"));
        }
        if let Some(ref wt) = item.worktree_path {
            provenance.push(format!("worktree={wt}"));
        }
        if let Some(ref art) = item.artifact_path {
            provenance.push(format!("artifact={art}"));
        }
        if let Some(ref ev) = item.source_event_id {
            provenance.push(format!("source_event_id={ev}"));
        }
        let block = format!(
            "### `{}`\n*Provenance: {}*\n\n{}",
            item.key,
            provenance.join(" | "),
            item.content.trim()
        );
        existing_blocks.insert(item.key.clone(), block);
    }

    let total_entries = existing_blocks.len();
    let mut out = format!(
        "# Distilled Project Memory (`{project_id}`)\n\n\
         > Auto-promoted from verified SQLite `memories` (`verification_status = 'verified'`).\n\n"
    );
    let trimmed_manual = manual_preamble.trim();
    if !trimmed_manual.is_empty() {
        out.push_str(trimmed_manual);
        out.push_str("\n\n");
    }
    for (key, block) in existing_blocks {
        out.push_str(&format!("{DISTILL_MARKER_PREFIX} {key} -->\n{block}\n\n"));
    }
    (out, total_entries)
}

#[async_trait]
impl Tool for ProjectCoordTool {
    fn name(&self) -> &str {
        "project_coord"
    }

    fn description(&self) -> &str {
        "Coordinate project-scoped multi-session work, defects, and verified-memory distillation. Actions: 'project_status' (active project_id, working_dir, git_common_dir, registered_projects), 'task_claim' | 'task_heartbeat' | 'task_handoff' | 'task_complete' | 'task_list' (lease_epoch-fenced controller workboard in xin/tasks.db), 'defect_upsert' | 'defect_list' | 'defect_verify' (deduplicated project_defects registry in brain.db), and 'distill_to_md' (promote verified SQLite memories to projects/<project_id>/MEMORY.md via atomic CAS)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": [
                        "project_status",
                        "task_claim",
                        "task_heartbeat",
                        "task_handoff",
                        "task_complete",
                        "task_list",
                        "defect_upsert",
                        "defect_list",
                        "defect_verify",
                        "distill_to_md"
                    ],
                    "description": "Coordination action to execute."
                },
                "project_id": {
                    "type": "string",
                    "description": "Optional explicit project_id override (defaults to active project)."
                },
                "cross_project": {
                    "type": "boolean",
                    "description": "For task_list / defect_list: inspect across all projects (defect_list returns compact reference IDs only)."
                },
                "task_id": {
                    "type": "string",
                    "description": "Task identifier for task_claim / task_heartbeat / task_handoff / task_complete."
                },
                "title": {
                    "type": "string",
                    "description": "Task title (for task_claim) or defect title (for defect_upsert)."
                },
                "description": {
                    "type": "string",
                    "description": "Task description (for task_claim)."
                },
                "summary": {
                    "type": "string",
                    "description": "Defect summary (for defect_upsert) or completion summary (for task_complete)."
                },
                "priority": {
                    "type": "integer",
                    "description": "Task priority 0..3 (default: 1)."
                },
                "lease_epoch": {
                    "type": "integer",
                    "description": "Required CAS fence token for task_heartbeat, task_handoff, and task_complete."
                },
                "lease_ttl_secs": {
                    "type": "integer",
                    "description": "Lease duration in seconds for task_claim / task_heartbeat (default: 900)."
                },
                "controller_id": {
                    "type": "string",
                    "description": "Controller identifier claiming the task (defaults to session_key or 'controller:local')."
                },
                "assignee_session_key": {
                    "type": "string",
                    "description": "Session key assigned to the task (or target session on task_handoff)."
                },
                "evidence_json": {
                    "description": "Structured JSON object or string recording verification evidence."
                },
                "handoff_json": {
                    "description": "Structured JSON object or string recording handoff state and next steps."
                },
                "defect_id": {
                    "type": "string",
                    "description": "Defect ID for defect_upsert or defect_verify."
                },
                "dedup_fingerprint": {
                    "type": "string",
                    "description": "Optional deduplication fingerprint for defect_upsert (defaults to normalized title hash)."
                },
                "severity": {
                    "type": "string",
                    "description": "Defect severity ('critical', 'high', 'medium', 'low')."
                },
                "status": {
                    "type": "string",
                    "description": "Status filter (task_list / defect_list) or target defect status ('open', 'in_progress', 'fixed', 'verified', 'closed')."
                },
                "repo_sha": {
                    "type": "string",
                    "description": "Git commit SHA associated with the defect."
                },
                "worktree_path": {
                    "type": "string",
                    "description": "Worktree path associated with the defect."
                },
                "artifact_path": {
                    "type": "string",
                    "description": "Evidence artifact path associated with the defect."
                },
                "test_result": {
                    "type": "string",
                    "description": "Verification test result summary."
                },
                "fix_commit_sha": {
                    "type": "string",
                    "description": "Commit SHA that fixed the defect."
                },
                "expected_sha256": {
                    "type": "string",
                    "description": "Optional expected SHA-256 of projects/<project_id>/MEMORY.md for distill_to_md CAS."
                },
                "limit": {
                    "type": "integer",
                    "description": "Max records to return or distill (default: 50)."
                }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let Some(action) = Self::arg_str(&args, "action") else {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("Missing 'action' parameter".to_string()),
            });
        };

        let is_read_only = matches!(action.as_str(), "project_status" | "task_list" | "defect_list");
        if !is_read_only && let Err(blocked) = self.authorize_mutation(&action, &args) {
            return Ok(blocked);
        }

        let cfg = self.config.load_full();
        let workspace_id = cfg.workspace_id().into_owned();
        let cross_project = args.get("cross_project").and_then(Value::as_bool).unwrap_or(false);
        #[allow(clippy::cast_possible_truncation)]
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(50usize, |n| (n as usize).clamp(1, 500));

        match action.as_str() {
            "project_status" => {
                let effective_dir = cfg.effective_working_dir();
                let resolved_identity = cfg.project_identity(ResolveMode::ReadOnly).ok().flatten();
                let git_common = resolved_identity
                    .as_ref()
                    .and_then(|p| p.git_common_dir.clone())
                    .or_else(|| resolve_git_common_dir_at(effective_dir));
                let active_pid = Self::arg_str(&args, "project_id")
                    .or_else(|| Self::trusted_str_field(&args, "project_id"))
                    .or_else(|| cfg.active_project_id())
                    .or_else(|| self.memory.active_project_id());
                let registered = list_registered_projects(&cfg.workspace_dir).unwrap_or_default();
                let payload = json!({
                    "workspace_id": workspace_id,
                    "project_id": active_pid,
                    "working_dir": effective_dir.display().to_string(),
                    "git_common_dir": git_common.map(|p| p.display().to_string()),
                    "registered_projects": registered,
                });
                Ok(ToolResult {
                    success: true,
                    output: serde_json::to_string_pretty(&payload)?,
                    error: None,
                })
            }

            "task_claim" => {
                let Some(project_id) = self.resolve_effective_project_id(&cfg, &args) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Unable to resolve project_id for task_claim".to_string()),
                    });
                };
                let session_key = Self::arg_str(&args, "assignee_session_key")
                    .or_else(|| Self::trusted_str_field(&args, "session_key"));
                let controller_id = Self::arg_str(&args, "controller_id")
                    .or_else(|| session_key.clone())
                    .unwrap_or_else(|| "controller:local".to_string());
                let owner_id = Self::trusted_str_field(&args, "owner_id");
                #[allow(clippy::cast_possible_truncation)]
                let priority = args
                    .get("priority")
                    .and_then(Value::as_i64)
                    .map_or(1i32, |p| p.clamp(0, 3) as i32);
                let lease_ttl_secs = args.get("lease_ttl_secs").and_then(Value::as_u64);
                let input = ClaimProjectTaskInput {
                    project_id,
                    task_id: Self::arg_str(&args, "task_id"),
                    name: Self::arg_str(&args, "title"),
                    description: Self::arg_str(&args, "description"),
                    priority,
                    controller_id,
                    assignee_session_key: session_key,
                    owner_id,
                    lease_ttl_secs,
                    evidence_json: Self::arg_json_or_str(&args, "evidence_json"),
                    handoff_json: Self::arg_json_or_str(&args, "handoff_json"),
                };
                let cfg_clone = Arc::clone(&cfg);
                let outcome =
                    crate::runtime::blocking::spawn_blocking(move || claim_project_task(&cfg_clone, input)).await??;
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
                }
            }

            "task_heartbeat" => {
                let Some(project_id) = self.resolve_effective_project_id(&cfg, &args) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Unable to resolve project_id for task_heartbeat".to_string()),
                    });
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Missing 'task_id' for task_heartbeat".to_string()),
                    });
                };
                let Some(lease_epoch) = args.get("lease_epoch").and_then(Value::as_i64) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Missing 'lease_epoch' CAS fence for task_heartbeat".to_string()),
                    });
                };
                let ttl = args.get("lease_ttl_secs").and_then(Value::as_u64);
                let evidence = Self::arg_json_or_str(&args, "evidence_json");
                let cfg_clone = Arc::clone(&cfg);
                let outcome = crate::runtime::blocking::spawn_blocking(move || {
                    heartbeat_project_task(&cfg_clone, &project_id, &task_id, lease_epoch, ttl, evidence.as_deref())
                })
                .await??;
                Self::render_coord_mutation("task_heartbeat", outcome)
            }

            "task_handoff" => {
                let Some(project_id) = self.resolve_effective_project_id(&cfg, &args) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Unable to resolve project_id for task_handoff".to_string()),
                    });
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Missing 'task_id' for task_handoff".to_string()),
                    });
                };
                let Some(lease_epoch) = args.get("lease_epoch").and_then(Value::as_i64) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Missing 'lease_epoch' CAS fence for task_handoff".to_string()),
                    });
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
                Self::render_coord_mutation("task_handoff", outcome)
            }

            "task_complete" => {
                let Some(project_id) = self.resolve_effective_project_id(&cfg, &args) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Unable to resolve project_id for task_complete".to_string()),
                    });
                };
                let Some(task_id) = Self::arg_str(&args, "task_id") else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Missing 'task_id' for task_complete".to_string()),
                    });
                };
                let Some(lease_epoch) = args.get("lease_epoch").and_then(Value::as_i64) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Missing 'lease_epoch' CAS fence for task_complete".to_string()),
                    });
                };
                let summary = Self::arg_str(&args, "summary");
                let evidence = Self::arg_json_or_str(&args, "evidence_json");
                let handoff = Self::arg_json_or_str(&args, "handoff_json");
                let cfg_clone = Arc::clone(&cfg);
                let outcome = crate::runtime::blocking::spawn_blocking(move || {
                    complete_project_task(
                        &cfg_clone,
                        &project_id,
                        &task_id,
                        lease_epoch,
                        summary.as_deref(),
                        evidence.as_deref(),
                        handoff.as_deref(),
                    )
                })
                .await??;
                Self::render_coord_mutation("task_complete", outcome)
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
                Ok(ToolResult {
                    success: true,
                    output: serde_json::to_string_pretty(&json!({
                        "project_id": project_id,
                        "cross_project": cross_project,
                        "count": tasks.len(),
                        "tasks": tasks,
                    }))?,
                    error: None,
                })
            }

            "defect_upsert" => {
                let Some(store) = self.memory.project_defect_store() else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Active memory backend does not support project_defects".to_string()),
                    });
                };
                let Some(project_id) = self.resolve_effective_project_id(&cfg, &args) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Unable to resolve project_id for defect_upsert".to_string()),
                    });
                };
                let Some(title) = Self::arg_str(&args, "title") else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Missing 'title' for defect_upsert".to_string()),
                    });
                };
                let summary = Self::arg_str(&args, "summary")
                    .or_else(|| Self::arg_str(&args, "description"))
                    .unwrap_or_else(|| title.clone());
                let severity = Self::arg_str(&args, "severity").unwrap_or_else(|| "medium".to_string());
                let session_key = Self::arg_str(&args, "assignee_session_key")
                    .or_else(|| Self::trusted_str_field(&args, "session_key"));
                let (record, created) = store
                    .upsert_defect(ProjectDefectUpsert {
                        workspace_id,
                        project_id,
                        defect_id: Self::arg_str(&args, "defect_id"),
                        dedup_fingerprint: Self::arg_str(&args, "dedup_fingerprint"),
                        severity,
                        status: Self::arg_str(&args, "status"),
                        title,
                        summary,
                        session_key,
                        repo_sha: Self::arg_str(&args, "repo_sha"),
                        worktree_path: Self::arg_str(&args, "worktree_path"),
                        artifact_path: Self::arg_str(&args, "artifact_path"),
                        test_result: Self::arg_str(&args, "test_result"),
                        fix_commit_sha: Self::arg_str(&args, "fix_commit_sha"),
                    })
                    .await?;
                Ok(ToolResult {
                    success: true,
                    output: serde_json::to_string_pretty(&json!({
                        "created": created,
                        "deduplicated": !created,
                        "defect": record,
                    }))?,
                    error: None,
                })
            }

            "defect_list" => {
                let Some(store) = self.memory.project_defect_store() else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Active memory backend does not support project_defects".to_string()),
                    });
                };
                let status_filter = Self::arg_str(&args, "status");
                if cross_project {
                    let refs = store
                        .list_cross_project_defect_refs(&workspace_id, status_filter.as_deref(), limit)
                        .await?;
                    return Ok(ToolResult {
                        success: true,
                        output: serde_json::to_string_pretty(&json!({
                            "cross_project": true,
                            "count": refs.len(),
                            "defect_refs": refs,
                        }))?,
                        error: None,
                    });
                }
                let Some(project_id) = self.resolve_effective_project_id(&cfg, &args) else {
                    return Ok(ToolResult {
                        success: true,
                        output: serde_json::to_string_pretty(&json!({
                            "project_id": Value::Null,
                            "count": 0,
                            "defects": [],
                        }))?,
                        error: None,
                    });
                };
                let defects = store
                    .list_project_defects(&workspace_id, &project_id, status_filter.as_deref(), limit)
                    .await?;
                Ok(ToolResult {
                    success: true,
                    output: serde_json::to_string_pretty(&json!({
                        "project_id": project_id,
                        "cross_project": false,
                        "count": defects.len(),
                        "defects": defects,
                    }))?,
                    error: None,
                })
            }

            "defect_verify" => {
                let Some(store) = self.memory.project_defect_store() else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Active memory backend does not support project_defects".to_string()),
                    });
                };
                let Some(project_id) = self.resolve_effective_project_id(&cfg, &args) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Unable to resolve project_id for defect_verify".to_string()),
                    });
                };
                let Some(defect_id) = Self::arg_str(&args, "defect_id") else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Missing 'defect_id' for defect_verify".to_string()),
                    });
                };
                let status = Self::arg_str(&args, "status").unwrap_or_else(|| "verified".to_string());
                let updated = store
                    .verify_defect(ProjectDefectVerify {
                        workspace_id,
                        project_id: project_id.clone(),
                        defect_id: defect_id.clone(),
                        status,
                        test_result: Self::arg_str(&args, "test_result"),
                        fix_commit_sha: Self::arg_str(&args, "fix_commit_sha"),
                        artifact_path: Self::arg_str(&args, "artifact_path"),
                    })
                    .await?;
                match updated {
                    Some(record) => Ok(ToolResult {
                        success: true,
                        output: serde_json::to_string_pretty(&json!({
                            "verified": true,
                            "defect": record,
                        }))?,
                        error: None,
                    }),
                    None => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!("Defect '{defect_id}' not found in project '{project_id}'")),
                    }),
                }
            }

            "distill_to_md" => {
                let Some(store) = self.memory.project_defect_store() else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Active memory backend does not support distill_to_md".to_string()),
                    });
                };
                let Some(project_id) = self.resolve_effective_project_id(&cfg, &args) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Unable to resolve project_id for distill_to_md".to_string()),
                    });
                };
                let verified = store
                    .list_verified_project_memories(&workspace_id, &project_id, limit)
                    .await?;
                let target_dir = cfg.workspace_dir.join("projects").join(&project_id);
                tokio::fs::create_dir_all(&target_dir).await?;
                let target_md = target_dir.join("MEMORY.md");
                let expected_sha256 = Self::arg_str(&args, "expected_sha256");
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
                    Ok(outcome) => Ok(ToolResult {
                        success: true,
                        output: serde_json::to_string_pretty(&json!({
                            "project_id": project_id,
                            "path": target_md.display().to_string(),
                            "promoted_verified_count": verified_count,
                            "total_entries": outcome.extra,
                            "sha256": outcome.sha256,
                            "archived_snapshot": outcome.archived_snapshot.map(|p| p.display().to_string()),
                        }))?,
                        error: None,
                    }),
                    Err(err) => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(err),
                    }),
                }
            }

            other => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Unsupported project_coord action '{other}'")),
            }),
        }
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Memory, ToolCategory::Scheduling]
    }
}

impl ProjectCoordTool {
    fn render_coord_mutation(action: &str, outcome: CoordMutationOutcome) -> anyhow::Result<ToolResult> {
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
        }
    }
}

#[cfg(test)]
#[path = "project_coord_tests.rs"]
mod tests;
