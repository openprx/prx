//! Native file writing tool with turn-context root confinement, TOCTOU re-verification, and atomic CAS writes.

mod writer;

use self::writer::{
    execute_atomic_cas_write, extract_required_str, failed_write_result, format_write_gate_denial, parameters_contract,
};
use super::owner_filesystem::OwnerFilesystem;
use super::owner_filesystem_dispatch::{
    NativeFileOperation, apply_file_operation, current as current_owner_filesystem, supervise_file_operation,
};
use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::acl::approval_grant::RiskLevel;
use crate::security::policy::ApprovalGrant;
use crate::security::{AutonomyLevel, PathRefusal, SecurityPolicy, SideEffectGate};
use async_trait::async_trait;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const TOOL_NAME: &str = "file_write";
const TOOL_DESCRIPTION: &str = "Write contents to a file";
const TOOL_CATEGORIES: &[ToolCategory] = &[ToolCategory::FileSystem];

/// Core file-writing tool enforcing workspace confinement below `Full`, launch/git-control risk tiers, and atomic CAS.
pub struct NativeFileWriteTool {
    policy: Arc<SecurityPolicy>,
    working_root: Option<PathBuf>,
    controlled_fs: Option<Arc<OwnerFilesystem>>,
}

/// Public type alias preserving the canonical `FileWriteTool` symbol across crate callers.
pub type FileWriteTool = NativeFileWriteTool;

impl NativeFileWriteTool {
    /// Construct a `FileWriteTool` bound to `security_policy`.
    #[must_use]
    pub const fn new(security_policy: Arc<SecurityPolicy>) -> Self {
        Self {
            policy: security_policy,
            working_root: None,
            controlled_fs: None,
        }
    }

    /// Construct a controlled-filesystem `FileWriteTool` restricted to `filesystem`.
    #[must_use]
    pub(crate) const fn new_controlled(security_policy: Arc<SecurityPolicy>, filesystem: Arc<OwnerFilesystem>) -> Self {
        Self {
            policy: security_policy,
            working_root: None,
            controlled_fs: Some(filesystem),
        }
    }

    /// Attach an explicit default working directory used when no per-call turn directory is active.
    #[must_use]
    pub fn with_workdir(mut self, root: Option<PathBuf>) -> Self {
        self.working_root = root;
        self
    }

    fn working_root(&self) -> PathBuf {
        crate::context::call::working_dir().unwrap_or_else(|| {
            crate::security::path_policy::effective_root(self.working_root.as_deref(), &self.policy).to_path_buf()
        })
    }

    async fn execute_operation(&self, args: Value) -> anyhow::Result<ToolResult> {
        if let Some(bound_fs) = &self.controlled_fs {
            anyhow::ensure!(
                current_owner_filesystem().as_ref() == Some(bound_fs),
                "controlled file tool requires its exact data filesystem"
            );
        }
        if let Some(owner_scope) = current_owner_filesystem() {
            return apply_file_operation(owner_scope, &self.policy, NativeFileOperation::Write, args).await;
        }

        let requested_path = extract_required_str(&args, "path")?;
        let payload = extract_required_str(&args, "content")?;
        let expected_digest = args.get("expected_sha256").and_then(Value::as_str).map(str::to_owned);

        let effective_policy = crate::tools::effective_autonomy::call_policy(&self.policy);
        if !effective_policy.can_act() {
            return Ok(failed_write_result("Action blocked: autonomy is read-only"));
        }

        let unrestricted =
            super::effective_autonomy::current() == Some(AutonomyLevel::Full) && !self.policy.evaluation_sandbox;

        let target_res = if unrestricted {
            crate::security::approval_operation::resolve_full_target(&self.working_root(), requested_path).await
        } else {
            match crate::security::path_policy::confine_file_target(
                &self.policy,
                &self.working_root(),
                requested_path,
                true,
            )
            .await
            {
                Ok(io_outcome) => io_outcome,
                Err(refusal_reason) => {
                    let refusal = PathRefusal::file(refusal_reason, requested_path);
                    return Ok(failed_write_result(refusal.to_string()));
                }
            }
        };

        let authorized_target = match target_res {
            Ok(resolved) => resolved,
            Err(io_err) => {
                return Ok(failed_write_result(format!("Failed to resolve file path: {io_err}")));
            }
        };

        let parent_dir = authorized_target
            .parent()
            .ok_or_else(|| anyhow::anyhow!("file parent missing"))?;

        let (op_name, risk_tier, is_launch_def, is_git_ctrl) = crate::security::approval_operation::file_operation(
            TOOL_NAME,
            &self.policy.workspace_dir,
            &authorized_target,
        );
        let grant = ApprovalGrant::from_runtime_args(TOOL_NAME, &args);
        if let Err(gate_err) = SideEffectGate::new(&effective_policy).authorize_resource_operation(
            TOOL_NAME,
            &op_name,
            risk_tier,
            grant.as_ref(),
        ) {
            return Ok(failed_write_result(format_write_gate_denial(
                gate_err,
                &self.policy.workspace_dir,
                &authorized_target,
                is_launch_def,
                is_git_ctrl,
            )));
        }

        let stage_admission = crate::runtime::experiment_stage::current()
            .map(|stage| stage.prepare_native_write(&self.policy.workspace_dir, &authorized_target, payload.len()))
            .transpose()?;

        tokio::fs::create_dir_all(parent_dir).await?;

        if !unrestricted {
            let post_mkdir_target =
                crate::security::approval_operation::resolve_file_target(&self.working_root(), requested_path, false)
                    .await?;
            let post_mkdir_parent = post_mkdir_target
                .parent()
                .ok_or_else(|| anyhow::anyhow!("file parent missing"))?;
            if post_mkdir_target != authorized_target || !self.policy.is_resolved_path_allowed(post_mkdir_parent) {
                return Ok(failed_write_result("File path changed after authorization"));
            }
        }

        Ok(execute_atomic_cas_write(
            self.policy.workspace_dir.clone(),
            authorized_target,
            requested_path,
            payload,
            expected_digest,
            stage_admission,
        )
        .await)
    }
}

#[async_trait]
impl Tool for NativeFileWriteTool {
    fn name(&'_ self) -> &'_ str {
        TOOL_NAME
    }

    fn description(&'_ self) -> &'_ str {
        TOOL_DESCRIPTION
    }

    fn parameters_schema(&'_ self) -> Value {
        parameters_contract()
    }

    async fn execute_with_cancellation(
        &self,
        args: Value,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        supervise_file_operation(|| Box::pin(self.execute_operation(args)), cancellation).await
    }

    fn supports_owner_filesystem(&'_ self) -> bool {
        true
    }

    async fn resolve_approval_operation(&self, args: &Value) -> anyhow::Result<Option<(String, RiskLevel)>> {
        if self.controlled_fs.is_some() {
            return Ok(None);
        }
        let Some(requested_path) = args.get("path").and_then(Value::as_str) else {
            return Ok(None);
        };
        Ok(crate::security::approval_operation::confined_file_approval_operation(
            TOOL_NAME,
            &self.policy,
            &self.working_root(),
            requested_path,
            true,
        )
        .await)
    }

    async fn path_precheck(&self, args: &Value) -> Result<(), PathRefusal> {
        if self.controlled_fs.is_some() {
            return Ok(());
        }
        let Some(requested_path) = args.get("path").and_then(Value::as_str) else {
            return Ok(());
        };
        crate::security::path_policy::confine_file_target(&self.policy, &self.working_root(), requested_path, true)
            .await
            .map(|_| ())
            .map_err(|reason| PathRefusal::file(reason, requested_path))
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        self.execute_operation(args).await
    }

    fn tier(&'_ self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&'_ self) -> &'static [ToolCategory] {
        TOOL_CATEGORIES
    }
}
