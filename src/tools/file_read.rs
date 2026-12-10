//! Native file reading tool with turn-context root confinement and memory ACL protection.

mod reader;

use self::reader::{
    extract_required_path, failed_read_result, is_acl_protected_memory_file, parameters_contract, read_verified_file,
};
use super::owner_filesystem::OwnerFilesystem;
use super::owner_filesystem_dispatch::{
    NativeFileOperation, apply_file_operation, current as current_owner_filesystem, supervise_file_operation,
};
use super::traits::{Tool, ToolCategory, ToolResult, ToolSpec, ToolTier};
use crate::security::{AutonomyLevel, PathRefusal, PathRefusalReason, SecurityPolicy};
use async_trait::async_trait;
use serde_json::Value;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;

const TOOL_NAME: &str = "file_read";
const TOOL_DESCRIPTION: &str = "Read the contents of a file";
const TOOL_CATEGORIES: &[ToolCategory] = &[ToolCategory::FileSystem];

/// Core file-reading tool enforcing workspace confinement below `Full` and optional memory ACLs.
pub struct NativeFileReadTool {
    policy: Arc<SecurityPolicy>,
    working_root: Option<PathBuf>,
    controlled_fs: Option<Arc<OwnerFilesystem>>,
    acl_guard_enabled: bool,
}

/// Public type alias preserving the canonical `FileReadTool` symbol across crate callers.
pub type FileReadTool = NativeFileReadTool;

impl NativeFileReadTool {
    /// Construct a `FileReadTool` bound to `security_policy` and `acl_enabled`.
    #[must_use]
    pub const fn new(security_policy: Arc<SecurityPolicy>, acl_enabled: bool) -> Self {
        Self {
            policy: security_policy,
            working_root: None,
            controlled_fs: None,
            acl_guard_enabled: acl_enabled,
        }
    }

    /// Construct a controlled-filesystem `FileReadTool` restricted to `filesystem`.
    #[must_use]
    pub(crate) const fn new_controlled(
        security_policy: Arc<SecurityPolicy>,
        acl_enabled: bool,
        filesystem: Arc<OwnerFilesystem>,
    ) -> Self {
        Self {
            policy: security_policy,
            working_root: None,
            controlled_fs: Some(filesystem),
            acl_guard_enabled: acl_enabled,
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

    async fn confine(&self, requested_path: &str) -> Result<io::Result<PathBuf>, PathRefusalReason> {
        let active_root = self.working_root();
        self.policy.check_path_at(&active_root, requested_path)?;
        let joined = crate::security::path_policy::resolve_request_path(&active_root, requested_path)
            .map_err(|_| PathRefusalReason::InvalidPath)?;
        let canonical = match tokio::fs::canonicalize(&joined).await {
            Ok(target) => target,
            Err(io_err) => return Ok(Err(io_err)),
        };
        if !self.policy.is_resolved_path_allowed(&canonical) {
            return Err(PathRefusalReason::SymlinkEscape);
        }
        Ok(Ok(canonical))
    }

    async fn execute_operation(&self, args: Value) -> anyhow::Result<ToolResult> {
        if let Some(bound_fs) = &self.controlled_fs {
            anyhow::ensure!(
                current_owner_filesystem().as_ref() == Some(bound_fs),
                "controlled file tool requires its exact data filesystem"
            );
        }
        if let Some(owner_scope) = current_owner_filesystem() {
            return apply_file_operation(owner_scope, &self.policy, NativeFileOperation::Read, args).await;
        }

        let requested_path = extract_required_path(&args)?;

        let unrestricted =
            super::effective_autonomy::current() == Some(AutonomyLevel::Full) && !self.policy.evaluation_sandbox;

        let canonical_res = if unrestricted {
            match crate::security::approval_operation::resolve_full_target(&self.working_root(), requested_path).await {
                Ok(candidate) => tokio::fs::canonicalize(&candidate).await,
                Err(io_err) => Err(io_err),
            }
        } else {
            match self.confine(requested_path).await {
                Ok(io_outcome) => io_outcome,
                Err(refusal_reason) => {
                    let refusal = PathRefusal::file(refusal_reason, requested_path);
                    return Ok(failed_read_result(refusal.to_string()));
                }
            }
        };

        let canonical_target = match canonical_res {
            Ok(valid_path) => valid_path,
            Err(io_err) => {
                return Ok(failed_read_result(format!("Failed to resolve file path: {io_err}")));
            }
        };

        if is_acl_protected_memory_file(self.acl_guard_enabled, &self.policy.workspace_dir, &canonical_target) {
            return Ok(failed_read_result(
                "Access denied: memory files are protected by ACL policy",
            ));
        }

        Ok(read_verified_file(&canonical_target, &args).await)
    }
}

#[async_trait]
impl Tool for NativeFileReadTool {
    fn name(&'_ self) -> &'_ str {
        TOOL_NAME
    }

    fn description(&'_ self) -> &'_ str {
        TOOL_DESCRIPTION
    }

    fn parameters_schema(&'_ self) -> Value {
        parameters_contract()
    }

    fn immutable_catalog_specs(&'_ self) -> Option<&'_ [ToolSpec]> {
        static CACHED_SPEC: OnceLock<ToolSpec> = OnceLock::new();
        Some(std::slice::from_ref(CACHED_SPEC.get_or_init(|| self.spec())))
    }

    fn catalog_availability_is_configured(&'_ self) -> bool {
        true
    }

    async fn path_precheck(&self, args: &Value) -> Result<(), PathRefusal> {
        if self.controlled_fs.is_some() {
            return Ok(());
        }
        let Some(requested_path) = args.get("path").and_then(Value::as_str) else {
            return Ok(());
        };
        self.confine(requested_path)
            .await
            .map(|_| ())
            .map_err(|reason| PathRefusal::file(reason, requested_path))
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
