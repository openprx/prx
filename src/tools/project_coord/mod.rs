//! Project coordination tool (`project_coord`): project identity status, `lease_epoch`-fenced
//! controller task workboard with DAG dependencies, 4-stage receipts, 6-class blocker taxonomy,
//! slot budgets, isolated dependency prechecks, independent QA exit gate, operational controls,
//! `project_defects` registry in `brain.db`, and verified-memory distillation to `MEMORY.md`.

pub mod actions;
pub mod controls_defects;
pub mod dep_prep;
pub mod qa_gate;

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::config::SharedConfig;
use crate::memory::Memory;
use crate::memory::project_scope::VerifiedProjectMemory;
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel};
use crate::security::{SecurityPolicy, SideEffectGate};

const DISTILL_MARKER_PREFIX: &str = "<!-- prx-verified-key:";

/// Built-in multi-session project coordination and defect registry tool.
pub struct ProjectCoordTool {
    pub(super) config: SharedConfig,
    pub(super) memory: Arc<dyn Memory>,
    pub(super) security: Arc<SecurityPolicy>,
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

    pub(super) fn trusted_str_field(args: &Value, key: &str) -> Option<String> {
        let trusted = args.get("_prx_scope_vouched").and_then(Value::as_bool).unwrap_or(false);
        if !trusted {
            return None;
        }
        args.get("_prx_scope")?
            .get(key)?
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    pub(super) fn arg_str(args: &Value, key: &str) -> Option<String> {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    pub(super) fn arg_json_or_str(args: &Value, key: &str) -> Option<String> {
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

    pub(super) fn resolve_effective_project_id(&self, cfg: &crate::config::Config, args: &Value) -> Option<String> {
        Self::arg_str(args, "project_id")
            .or_else(|| Self::trusted_str_field(args, "project_id"))
            .or_else(|| cfg.active_project_id())
            .or_else(|| self.memory.active_project_id())
    }

    pub(super) fn require_project_id(
        &self,
        cfg: &crate::config::Config,
        args: &Value,
        action: &str,
    ) -> Result<String, ToolResult> {
        self.resolve_effective_project_id(cfg, args).ok_or_else(|| ToolResult {
            success: false,
            output: String::new(),
            error: Some(format!("Unable to resolve project_id for {action}")),
        })
    }

    pub(super) fn authorize_mutation(&self, action: &str, args: &Value) -> Result<(), ToolResult> {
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

pub(super) fn render_distilled_markdown(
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

fn build_parameters_schema() -> Value {
    let mut props = Map::new();
    let group_a = json!({
        "action": {
            "type": "string",
            "enum": [
                "project_status", "task_register", "task_reconcile", "task_claim", "task_claim_next",
                "task_heartbeat", "task_handoff", "task_complete", "task_execute_record", "task_deliver",
                "task_ack", "task_receipts", "qa_evaluate", "task_verify_state", "task_report_outcome",
                "task_classify_outcome", "task_retry", "task_list", "coord_poll_notices", "slot_configure",
                "slot_status", "dep_precheck", "dep_prepare_isolated", "project_pause", "project_resume",
                "task_cancel", "task_finish_cancel_exit", "human_decision_gate", "human_decision_resolve",
                "schedule_source_bind", "defect_upsert", "defect_list", "defect_verify", "distill_to_md"
            ]
        },
        "project_id": { "type": "string" },
        "cross_project": { "type": "boolean" },
        "task_id": { "type": "string" },
        "run_id": { "type": "string" },
        "tasks": { "type": "array", "items": { "type": "object" } },
        "depends_on": { "type": "array", "items": { "type": "string" } },
        "acceptance_criteria": { "type": "string" },
        "resource_pool": { "type": "string" },
        "max_slots": { "type": "integer" },
        "wait_warn_secs": { "type": "integer" },
        "qa_mode_required": { "type": "string", "enum": ["real_runtime", "mock_allowed"] },
        "dev_actor": { "type": "string" },
        "qa_actor": { "type": "string" },
        "verification_mode": { "type": "string" },
        "verdict": { "type": "string" }
    });
    let group_b = json!({
        "exit_code": { "type": "integer" },
        "error_code": { "type": "string" },
        "blocker_class": { "type": "string" },
        "evidence_fingerprint": { "type": "string" },
        "resolution": { "type": "string", "enum": ["confirm_completed", "authorize_retry"] },
        "cancellable": { "type": "boolean" },
        "explicit_allow": { "type": "boolean" },
        "decision": { "type": "string", "enum": ["approve", "reject"] },
        "schedule_source": { "type": "string", "enum": ["cron", "chat_schedule", "xin", "manual"] },
        "notify_session_key": { "type": "string" },
        "acknowledge": { "type": "boolean" },
        "include_all": { "type": "boolean" },
        "dependencies": { "type": "array", "items": { "type": "object" } },
        "verify_command": { "type": "string" },
        "title": { "type": "string" },
        "description": { "type": "string" },
        "summary": { "type": "string" },
        "priority": { "type": "integer", "minimum": 0, "maximum": 3 },
        "lease_epoch": { "type": "integer" },
        "lease_ttl_secs": { "type": "integer" },
        "controller_id": { "type": "string" },
        "assignee_session_key": { "type": "string" }
    });
    let group_c = json!({
        "evidence_json": { "description": "Structured JSON object or string recording verification evidence." },
        "handoff_json": { "description": "Structured JSON object or string recording handoff state and next steps." },
        "defect_id": { "type": "string" },
        "dedup_fingerprint": { "type": "string" },
        "severity": { "type": "string" },
        "status": { "type": "string" },
        "repo_sha": { "type": "string" },
        "worktree_path": { "type": "string" },
        "artifact_path": { "type": "string" },
        "test_result": { "type": "string" },
        "fix_commit_sha": { "type": "string" },
        "expected_sha256": { "type": "string" },
        "limit": { "type": "integer" }
    });
    for grp in [group_a, group_b, group_c] {
        if let Value::Object(map) = grp {
            props.extend(map);
        }
    }
    json!({
        "type": "object",
        "properties": Value::Object(props),
        "required": ["action"]
    })
}

#[async_trait]
impl Tool for ProjectCoordTool {
    fn name(&self) -> &str {
        "project_coord"
    }

    fn description(&self) -> &str {
        "Coordinate project-scoped multi-session work, DAG task dependencies, slot pools, dependency prechecks, independent QA exit gates, operational controls, defects, and verified-memory distillation."
    }

    fn parameters_schema(&self) -> Value {
        build_parameters_schema()
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let Some(action) = Self::arg_str(&args, "action") else {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("Missing 'action' parameter".to_string()),
            });
        };

        let ack_flag = args.get("acknowledge").and_then(Value::as_bool).unwrap_or(false);
        let is_read_only = matches!(
            action.as_str(),
            "project_status"
                | "task_list"
                | "task_receipts"
                | "task_classify_outcome"
                | "defect_list"
                | "slot_status"
                | "dep_precheck"
        ) || (action == "coord_poll_notices" && !ack_flag);

        if !is_read_only && let Err(blocked) = self.authorize_mutation(&action, &args) {
            return Ok(blocked);
        }

        self.dispatch_action(&action, args).await
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Memory, ToolCategory::Scheduling]
    }
}

#[cfg(test)]
mod auto_tests_a;
#[cfg(test)]
mod auto_tests_b;
#[cfg(test)]
mod auto_tests_r8;
#[cfg(test)]
#[path = "../project_coord_tests.rs"]
mod tests;
