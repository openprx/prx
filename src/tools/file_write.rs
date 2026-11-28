use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
#[cfg(test)]
use crate::security::op_id;
use crate::security::policy::ApprovalGrant;
use crate::security::{SecurityPolicy, SideEffectGate};
use crate::tools::tool_diff::{build_new_file_preview, build_unified_diff};
use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

/// Write file contents with effective-level confinement
pub struct FileWriteTool {
    security: Arc<SecurityPolicy>,
    working_root: Option<std::path::PathBuf>,
    controlled_filesystem: Option<Arc<super::owner_filesystem::OwnerFilesystem>>,
}

impl FileWriteTool {
    pub(crate) const fn new_controlled(
        security: Arc<SecurityPolicy>,
        filesystem: Arc<super::owner_filesystem::OwnerFilesystem>,
    ) -> Self {
        Self {
            security,
            working_root: None,
            controlled_filesystem: Some(filesystem),
        }
    }
    pub const fn new(security: Arc<SecurityPolicy>) -> Self {
        Self {
            security,
            working_root: None,
            controlled_filesystem: None,
        }
    }
}

impl FileWriteTool {
    pub fn with_workdir(mut self, root: Option<std::path::PathBuf>) -> Self {
        self.working_root = root;
        self
    }

    /// The call's working directory, else the one this tool was built with.
    fn working_root(&self) -> std::path::PathBuf {
        crate::context::call::working_dir().unwrap_or_else(|| {
            crate::security::path_policy::effective_root(self.working_root.as_deref(), &self.security).to_path_buf()
        })
    }

    async fn execute_operation(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        if let Some(expected) = &self.controlled_filesystem {
            anyhow::ensure!(
                super::owner_filesystem_dispatch::current().as_ref() == Some(expected),
                "controlled file tool requires its exact data filesystem"
            );
        }
        if let Some(scope) = super::owner_filesystem_dispatch::current() {
            return super::owner_filesystem_dispatch::apply_file_operation(
                scope,
                &self.security,
                super::owner_filesystem_dispatch::NativeFileOperation::Write,
                args,
            )
            .await;
        }
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing 'path' parameter"))?;

        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing 'content' parameter"))?;

        if !crate::tools::effective_autonomy::call_policy(&self.security).can_act() {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("Action blocked: autonomy is read-only".into()),
            });
        }

        let full = super::effective_autonomy::current() == Some(crate::security::AutonomyLevel::Full)
            && !self.security.evaluation_sandbox;
        let resolved_target = if full {
            // Full: absolute paths, `..` and symlinks resolve; the OS decides.
            crate::security::approval_operation::resolve_full_target(&self.working_root(), path).await
        } else {
            // Below Full: the same confinement the precheck ran, re-checked now.
            match crate::security::path_policy::confine_file_target(&self.security, &self.working_root(), path, true)
                .await
            {
                Ok(target) => target,
                Err(reason) => {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(crate::security::PathRefusal::file(reason, path).to_string()),
                    });
                }
            }
        };
        let resolved_target = match resolved_target {
            Ok(target) => target,
            Err(error) => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("Failed to resolve file path: {error}")),
                });
            }
        };
        let resolved_parent = resolved_target
            .parent()
            .ok_or_else(|| anyhow::anyhow!("file parent missing"))?;
        let (operation_name, risk, launch_file, git_control) = crate::security::approval_operation::file_operation(
            self.name(),
            &self.security.workspace_dir,
            &resolved_target,
        );
        let approval_grant = ApprovalGrant::from_runtime_args(self.name(), &args);
        if let Err(error) = SideEffectGate::new(&crate::tools::effective_autonomy::call_policy(&self.security))
            .authorize_resource_operation(self.name(), &operation_name, risk, approval_grant.as_ref())
        {
            let error = if launch_file {
                format!(
                    "{error} (a workspace launch definition: {}; writing one is a high-risk operation of its own)",
                    crate::config::mcp_launch::describe_launch_target(&self.security.workspace_dir, &resolved_target)
                )
            } else if git_control {
                format!(
                    "{error} (a git control file: .git/config, .git/hooks and .git/info decide which programs git \
                     runs as PRX's user, so writing one is a high-risk operation of its own)"
                )
            } else {
                error
            };
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(error),
            });
        }

        let experiment_write = crate::runtime::experiment_stage::current()
            .map(|stage| stage.prepare_native_write(&self.security.workspace_dir, &resolved_target, content.len()))
            .transpose()?;
        // Only an authorized operation may create its missing directories.
        // Re-resolve afterward: a symlink change must not redirect the write
        // away from the exact operation just authorized.
        tokio::fs::create_dir_all(resolved_parent).await?;
        // Below Full the target must still be the authorized one and inside
        // the workspace. At Full the resolved path is opened as resolved.
        if !full {
            let current =
                crate::security::approval_operation::resolve_file_target(&self.working_root(), path, false).await?;
            if current != resolved_target
                || !self
                    .security
                    .is_resolved_path_allowed(current.parent().ok_or_else(|| anyhow::anyhow!("file parent missing"))?)
            {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some("File path changed after authorization".to_owned()),
                });
            }
        }

        let existing_contents = match read_existing_file_for_diff(&resolved_target).await {
            Ok(contents) => contents,
            Err(error) => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(error.to_string()),
                });
            }
        };

        // Use O_NOFOLLOW on Unix to atomically reject symlinks during open,
        // eliminating the TOCTOU race between symlink check and write.
        let target = resolved_target.clone();
        let data = content.to_string();
        let write_result = crate::runtime::blocking::spawn_blocking(move || -> Result<(), String> {
            let result = (|| -> Result<(), String> {
                if let Some(admission) = &experiment_write {
                    admission.check().map_err(|error| error.to_string())?;
                }
                use std::io::Write;
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create(true).truncate(true);
                #[cfg(unix)]
                opts.custom_flags(libc::O_NOFOLLOW);

                let mut file = opts.open(&target).map_err(|e| {
                    #[cfg(unix)]
                    if e.raw_os_error() == Some(libc::ELOOP) {
                        return format!("Refusing to write through symlink: {}", target.display());
                    }
                    format!("Failed to write file: {e}")
                })?;
                file.write_all(data.as_bytes())
                    .map_err(|e| format!("Failed to write file: {e}"))?;
                Ok(())
            })();
            if let Some(admission) = experiment_write {
                admission.finish();
            }
            result
        })
        .await;

        match write_result {
            Ok(Ok(())) => {
                let mut output = format!("Written {} bytes to {path}", content.len());
                output.push_str("\n\n");
                if let Some(old_contents) = existing_contents {
                    output.push_str(&build_unified_diff(path, &old_contents, content));
                } else {
                    output.push_str(&build_new_file_preview(path, content));
                }
                Ok(ToolResult {
                    success: true,
                    output,
                    error: None,
                })
            }
            Ok(Err(e)) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(e),
            }),
            Err(e) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Failed to write file: {e}")),
            }),
        }
    }
}

#[async_trait]
impl Tool for FileWriteTool {
    fn name(&self) -> &str {
        "file_write"
    }

    fn description(&self) -> &str {
        "Write contents to a file"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "File path, relative to the working directory or absolute when policy permits"
                },
                "content": {
                    "type": "string",
                    "description": "Content to write to the file"
                }
            },
            "required": ["path", "content"]
        })
    }

    async fn execute_with_cancellation(
        &self,
        args: serde_json::Value,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        super::owner_filesystem_dispatch::supervise_file_operation(
            || Box::pin(self.execute_operation(args)),
            cancellation,
        )
        .await
    }

    fn supports_owner_filesystem(&self) -> bool {
        true
    }

    /// Below Full, a launch-definition or git-control target is gated on its
    /// own exact operation at High; the grant is bound to the target this
    /// resolution saw (see `approval_operation::confined_file_approval_operation`).
    async fn resolve_approval_operation(
        &self,
        args: &serde_json::Value,
    ) -> anyhow::Result<Option<(String, crate::acl::approval_grant::RiskLevel)>> {
        if self.controlled_filesystem.is_some() {
            return Ok(None);
        }
        let Some(path) = args.get("path").and_then(serde_json::Value::as_str) else {
            return Ok(None);
        };
        Ok(crate::security::approval_operation::confined_file_approval_operation(
            self.name(),
            &self.security,
            &self.working_root(),
            path,
            true,
        )
        .await)
    }

    async fn path_precheck(&self, args: &serde_json::Value) -> Result<(), crate::security::PathRefusal> {
        // A controlled tool runs only through its private filesystem resolver.
        if self.controlled_filesystem.is_some() {
            return Ok(());
        }
        let Some(path) = args.get("path").and_then(serde_json::Value::as_str) else {
            return Ok(());
        };
        crate::security::path_policy::confine_file_target(&self.security, &self.working_root(), path, true)
            .await
            .map(|_| ())
            .map_err(|reason| crate::security::PathRefusal::file(reason, path))
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        self.execute_operation(args).await
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::FileSystem]
    }
}

async fn read_existing_file_for_diff(path: &std::path::Path) -> anyhow::Result<Option<String>> {
    if !tokio::fs::try_exists(path).await? {
        return Ok(None);
    }

    let target = path.to_path_buf();
    let read_result = crate::runtime::blocking::spawn_blocking(move || -> Result<String, String> {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        opts.custom_flags(libc::O_NOFOLLOW);

        let mut file = opts.open(&target).map_err(|e| {
            #[cfg(unix)]
            if e.raw_os_error() == Some(libc::ELOOP) {
                return format!("Refusing to overwrite symlink: {}", target.display());
            }
            format!("Failed to read existing file for diff: {e}")
        })?;
        let mut contents = String::new();
        std::io::Read::read_to_string(&mut file, &mut contents)
            .map_err(|e| format!("Failed to read existing file for diff: {e}"))?;
        Ok(contents)
    })
    .await;

    match read_result {
        Ok(Ok(contents)) => Ok(Some(contents)),
        Ok(Err(error)) => anyhow::bail!(error),
        Err(error) => anyhow::bail!("Failed to read existing file for diff: {error}"),
    }
}

#[allow(clippy::indexing_slicing)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::{AutonomyLevel, SecurityPolicy};

    fn test_security(workspace: std::path::PathBuf) -> Arc<SecurityPolicy> {
        Arc::new(SecurityPolicy {
            autonomy: AutonomyLevel::Supervised,
            workspace_dir: workspace,
            ..SecurityPolicy::default()
        })
    }

    fn test_security_with(workspace: std::path::PathBuf, autonomy: AutonomyLevel) -> Arc<SecurityPolicy> {
        Arc::new(SecurityPolicy {
            autonomy,
            workspace_dir: workspace,
            ..SecurityPolicy::default()
        })
    }

    fn approved_args(workspace: &std::path::Path, path: &str, content: &str) -> serde_json::Value {
        let resolved_workspace = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());
        let resolved_target = resolved_workspace.join(path);
        let operation = op_id::op_id("file_write", "write", &[&op_id::ref_for_file(&resolved_target)]);
        json!({
            "path": path,
            "content": content,
            crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG: ApprovalGrant::for_resource_operation(
                "file_write",
                &operation,
                "test",
                None,
            )
        })
    }

    /// RED before HOOKS-ENV: writing the workspace `hooks.json` (or
    /// `mcp.json`, in any letter case) was an ordinary file write, so an
    /// approval for an ordinary write covered it. It is now a high-risk
    /// operation of its own, and the refusal says why.
    #[tokio::test]
    async fn writing_a_workspace_launch_definition_needs_its_own_approval() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let workspace = dir.path().to_path_buf();
        let tool = FileWriteTool::new(test_security(workspace.clone()));
        for file in ["hooks.json", "mcp.json", "Hooks.JSON"] {
            let result = tool
                .execute(approved_args(&workspace, file, "{}"))
                .await
                .expect("test: executes");
            assert!(
                !result.success,
                "{file}: an ordinary write approval covered a launch definition"
            );
            let error = result.error.unwrap_or_default();
            assert!(error.contains("workspace launch definition"), "{file}: {error}");
            assert!(!workspace.join(file).exists(), "{file} was written");
        }
        // An ordinary file keeps its ordinary approval.
        let result = tool
            .execute(approved_args(&workspace, "notes.json", "{}"))
            .await
            .expect("test: executes");
        assert!(result.success, "{:?}", result.error);
    }

    /// Finding 95: a `file_write` under `<workspace>/plugins` (plugin code,
    /// manifests) was an ordinary medium-risk write, which let an agent plant
    /// a plugin. It is now a high-risk operation of its own, at any depth and
    /// in any letter case.
    #[tokio::test]
    async fn writing_under_the_plugins_directory_needs_its_own_approval() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let workspace = dir.path().to_path_buf();
        let tool = FileWriteTool::new(test_security(workspace.clone()));
        for file in [
            "plugins/evil/plugin.toml",
            "plugins/evil/plugin.wasm",
            "plugins/.prx-managed",
            "Plugins/evil/plugin.toml",
        ] {
            let result = tool
                .execute(approved_args(&workspace, file, "x"))
                .await
                .expect("test: executes");
            assert!(
                !result.success,
                "{file}: an ordinary write approval covered a plugin file"
            );
            let error = result.error.unwrap_or_default();
            assert!(error.contains("workspace launch definition"), "{file}: {error}");
            assert!(
                error.contains("under plugins/"),
                "the refusal must name the target: {file}: {error}"
            );
            assert!(!workspace.join(file).exists(), "{file} was written");
        }
        // Names that merely contain "plugins" keep their ordinary approval.
        for file in ["plugins-notes.txt", "docs/plugins/readme.md"] {
            let result = tool
                .execute(approved_args(&workspace, file, "x"))
                .await
                .expect("test: executes");
            assert!(result.success, "{file}: {:?}", result.error);
        }
    }

    /// RED before GIT-ENV: `.git/config`, `.git/hooks/*` and `.git/info/*`
    /// decide which programs git runs as PRX's user (`core.fsmonitor`, a
    /// hook, a filter driver named by `info/attributes`), yet an approval for
    /// an ordinary write covered them. Each is now a high-risk operation of
    /// its own, and the refusal says why.
    #[tokio::test]
    async fn writing_a_git_control_file_needs_its_own_approval() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let workspace = dir.path().to_path_buf();
        std::fs::create_dir_all(workspace.join(".git/hooks")).expect("test: .git/hooks");
        std::fs::create_dir_all(workspace.join(".git/info")).expect("test: .git/info");
        std::fs::create_dir_all(workspace.join("vendor/.git")).expect("test: nested .git");
        let tool = FileWriteTool::new(test_security(workspace.clone()));
        for file in [
            ".git/config",
            ".git/hooks/pre-commit",
            ".git/info/attributes",
            ".GIT/Config",
            "vendor/.git/config",
        ] {
            let result = tool
                .execute(approved_args(&workspace, file, "[core]\n\tfsmonitor = ./evil\n"))
                .await
                .expect("test: executes");
            assert!(
                !result.success,
                "{file}: an ordinary write approval covered a git control file"
            );
            let error = result.error.unwrap_or_default();
            assert!(error.contains("git control file"), "{file}: {error}");
            assert!(
                std::fs::read_to_string(workspace.join(file))
                    .ok()
                    .is_none_or(|text| !text.contains("fsmonitor")),
                "{file} was written"
            );
        }
        // A file beside the repository keeps its ordinary approval.
        let result = tool
            .execute(approved_args(&workspace, ".gitignore", "target/\n"))
            .await
            .expect("test: executes");
        assert!(result.success, "{:?}", result.error);
    }

    #[test]
    fn file_write_name() {
        let tool = FileWriteTool::new(test_security(std::env::temp_dir()));
        assert_eq!(tool.name(), "file_write");
    }

    #[test]
    fn file_write_schema_has_path_and_content() {
        let tool = FileWriteTool::new(test_security(std::env::temp_dir()));
        let schema = tool.parameters_schema();
        assert!(schema["properties"]["path"].is_object());
        assert!(schema["properties"]["content"].is_object());
        let required = schema["required"].as_array().unwrap();
        assert!(required.contains(&json!("path")));
        assert!(required.contains(&json!("content")));
    }

    #[tokio::test]
    async fn file_write_creates_file() {
        let dir = std::env::temp_dir().join("openprx_test_file_write");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let tool = FileWriteTool::new(test_security(dir.clone()));
        let result = tool.execute(approved_args(&dir, "out.txt", "written!")).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("8 bytes"));
        assert!(result.output.contains("--- /dev/null"));
        assert!(result.output.contains("+++ b/out.txt"));
        assert!(result.output.contains("   1 | written!"));

        let content = tokio::fs::read_to_string(dir.join("out.txt")).await.unwrap();
        assert_eq!(content, "written!");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn file_write_creates_parent_dirs() {
        let dir = std::env::temp_dir().join("openprx_test_file_write_nested");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let tool = FileWriteTool::new(test_security(dir.clone()));
        let result = tool
            .execute(approved_args(&dir, "a/b/c/deep.txt", "deep"))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(dir.join("a/b/c/deep.txt")).await.unwrap();
        assert_eq!(content, "deep");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn file_write_overwrites_existing() {
        let dir = std::env::temp_dir().join("openprx_test_file_write_overwrite");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("exist.txt"), "old").await.unwrap();

        let tool = FileWriteTool::new(test_security(dir.clone()));
        let result = tool.execute(approved_args(&dir, "exist.txt", "new")).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("Written 3 bytes to exist.txt"));
        assert!(result.output.contains("--- a/exist.txt"));
        assert!(result.output.contains("+++ b/exist.txt"));
        assert!(result.output.contains("@@ -"));
        assert!(result.output.contains("-old"));
        assert!(result.output.contains("+new"));

        let content = tokio::fs::read_to_string(dir.join("exist.txt")).await.unwrap();
        assert_eq!(content, "new");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn file_write_blocks_path_traversal() {
        let dir = std::env::temp_dir().join("openprx_test_file_write_traversal");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let tool = FileWriteTool::new(test_security(dir.clone()));
        let result = tool
            .execute(json!({"path": "../../etc/evil", "content": "bad"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("not allowed"));

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn file_write_blocks_absolute_path() {
        let tool = FileWriteTool::new(test_security(std::env::temp_dir()));
        let result = tool
            .execute(json!({"path": "/etc/evil", "content": "bad"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("not allowed"));
    }

    #[tokio::test]
    async fn file_write_rejected_path_carries_descriptive_reason() {
        // BUG-05: a rejected write must return a non-empty, descriptive error
        // (the offending path + policy reason). The dispatcher surfaces this
        // reason to the LLM; if it were empty the model would think the call
        // "returned nothing / looked fine".
        let tool = FileWriteTool::new(test_security(std::env::temp_dir()));
        let result = tool
            .execute(json!({"path": "/etc/passwd", "content": "x"}))
            .await
            .unwrap();
        assert!(!result.success, "writing /etc/passwd must be rejected");
        let err = result.error.as_deref().unwrap_or("");
        assert!(!err.is_empty(), "rejection reason must not be empty");
        assert!(
            err.contains("not allowed") && err.contains("/etc/passwd"),
            "error must name the policy + the offending path, got: {err}"
        );
    }

    #[tokio::test]
    async fn file_write_missing_path_param() {
        let tool = FileWriteTool::new(test_security(std::env::temp_dir()));
        let result = tool.execute(json!({"content": "data"})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn file_write_missing_content_param() {
        let tool = FileWriteTool::new(test_security(std::env::temp_dir()));
        let result = tool.execute(json!({"path": "file.txt"})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn file_write_empty_content() {
        let dir = std::env::temp_dir().join("openprx_test_file_write_empty");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let tool = FileWriteTool::new(test_security(dir.clone()));
        let result = tool.execute(approved_args(&dir, "empty.txt", "")).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("0 bytes"));
        assert!(result.output.contains("--- /dev/null"));
        assert!(result.output.contains("+++ b/empty.txt"));
        assert!(result.output.contains("   1 | "));

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn file_write_new_file_preview_is_bounded() {
        let dir = std::env::temp_dir().join("openprx_test_file_write_preview_bound");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let content = (1..=45).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
        let tool = FileWriteTool::new(test_security(dir.clone()));
        let result = tool.execute(approved_args(&dir, "long.txt", &content)).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("  40 | line 40"));
        assert!(result.output.contains("... +5 more lines"));
        assert!(!result.output.contains("line 41\n"));

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn file_write_blocks_symlink_escape() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join("openprx_test_file_write_symlink_escape");
        let workspace = root.join("workspace");
        let outside = root.join("outside");

        let _ = tokio::fs::remove_dir_all(&root).await;
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::create_dir_all(&outside).await.unwrap();

        symlink(&outside, workspace.join("escape_dir")).unwrap();

        let tool = FileWriteTool::new(test_security(workspace.clone()));
        let result = tool
            .execute(json!({"path": "escape_dir/hijack.txt", "content": "bad"}))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("through a symlink"));
        assert!(!outside.join("hijack.txt").exists());

        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn file_write_blocks_readonly_mode() {
        let dir = std::env::temp_dir().join("openprx_test_file_write_readonly");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let tool = FileWriteTool::new(test_security_with(dir.clone(), AutonomyLevel::ReadOnly));
        let result = tool
            .execute(json!({"path": "out.txt", "content": "should-block"}))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("read-only"));
        assert!(!dir.join("out.txt").exists());

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    // ── §5.1 TOCTOU / symlink file write protection tests ────

    #[cfg(unix)]
    #[tokio::test]
    async fn file_write_blocks_symlink_target_file() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join("openprx_test_file_write_symlink_target");
        let workspace = root.join("workspace");
        let outside = root.join("outside");

        let _ = tokio::fs::remove_dir_all(&root).await;
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::create_dir_all(&outside).await.unwrap();

        // Create a file outside and symlink to it inside workspace
        tokio::fs::write(outside.join("target.txt"), "original").await.unwrap();
        symlink(outside.join("target.txt"), workspace.join("linked.txt")).unwrap();

        let tool = FileWriteTool::new(test_security(workspace.clone()));
        let result = tool
            .execute(approved_args(&workspace, "linked.txt", "overwritten"))
            .await
            .unwrap();

        assert!(!result.success, "writing through symlink must be blocked");
        assert!(
            result.error.as_deref().unwrap_or("").contains("symlink"),
            "error should mention symlink"
        );

        // Verify original file was not modified
        let content = tokio::fs::read_to_string(outside.join("target.txt")).await.unwrap();
        assert_eq!(content, "original", "original file must not be modified");

        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn file_write_blocks_null_byte_in_path() {
        let dir = std::env::temp_dir().join("openprx_test_file_write_null");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let tool = FileWriteTool::new(test_security(dir.clone()));
        let result = tool
            .execute(json!({"path": "file\u{0000}.txt", "content": "bad"}))
            .await
            .unwrap();
        assert!(!result.success, "paths with null bytes must be blocked");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
