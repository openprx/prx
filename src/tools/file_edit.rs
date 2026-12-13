use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
#[cfg(test)]
use crate::security::op_id;
use crate::security::policy::ApprovalGrant;
use crate::security::{SecurityPolicy, SideEffectGate};
use crate::tools::tool_diff::build_unified_diff;
use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;

/// Perform an exact string replacement inside an existing file.
///
/// This is the surgical counterpart to `file_write` (which overwrites whole
/// files). It reads the target, replaces `old_string` with `new_string`, and
/// writes the result back. When `replace_all` is false (the default) the
/// `old_string` must occur **exactly once** — zero occurrences are reported as
/// "not found" and multiple occurrences as "not unique"; in both cases the file
/// on disk is left untouched (the operation is atomic with respect to errors).
pub struct FileEditTool {
    security: Arc<SecurityPolicy>,
    working_root: Option<std::path::PathBuf>,
    controlled_filesystem: Option<Arc<super::owner_filesystem::OwnerFilesystem>>,
}

impl FileEditTool {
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

impl FileEditTool {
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
                super::owner_filesystem_dispatch::NativeFileOperation::Edit,
                args,
            )
            .await;
        }
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing 'path' parameter"))?;

        let expected_sha256 = args
            .get("expected_sha256")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);

        let edit_specs: Vec<(String, String, bool)> =
            if let Some(raw_edits) = args.get("edits").and_then(serde_json::Value::as_array) {
                if raw_edits.is_empty() {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("'edits' array must contain at least one edit".into()),
                    });
                }
                let mut specs = Vec::with_capacity(raw_edits.len());
                for (idx, item) in raw_edits.iter().enumerate() {
                    let old_s = item
                        .get("old_string")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| anyhow::anyhow!("Missing 'old_string' in edits[{idx}]"))?;
                    let new_s = item
                        .get("new_string")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| anyhow::anyhow!("Missing 'new_string' in edits[{idx}]"))?;
                    let rep_all = item
                        .get("replace_all")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    if old_s.is_empty() {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!("'old_string' in edits[{idx}] must not be empty")),
                        });
                    }
                    if old_s == new_s {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!("'old_string' and 'new_string' in edits[{idx}] are identical")),
                        });
                    }
                    specs.push((old_s.to_string(), new_s.to_string(), rep_all));
                }
                specs
            } else {
                let old_string = args
                    .get("old_string")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("Missing 'old_string' parameter"))?;
                let new_string = args
                    .get("new_string")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("Missing 'new_string' parameter"))?;
                let replace_all = args
                    .get("replace_all")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);

                if old_string.is_empty() {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("'old_string' must not be empty".into()),
                    });
                }

                if old_string == new_string {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("'old_string' and 'new_string' are identical; nothing to change".into()),
                    });
                }
                vec![(old_string.to_string(), new_string.to_string(), replace_all)]
            };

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
            match crate::security::path_policy::confine_file_target(&self.security, &self.working_root(), path, false)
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

        let cas_target = resolved_target.clone();
        let workspace_root = self.security.workspace_dir.clone();
        let experiment = crate::runtime::experiment_stage::current();
        let experiment_owner = experiment
            .as_ref()
            .map(|_| {
                crate::runtime::turn_cleanup::current_tracker()
                    .ok_or_else(|| anyhow::anyhow!("file write has no cleanup owner"))
            })
            .transpose()?;
        let read_limit = experiment.as_ref().map(|stage| stage.scratch_limit());
        let path_label = path.to_string();
        let edit_result = crate::runtime::blocking::spawn_blocking(
            move || -> anyhow::Result<Result<super::atomic_file_cas::AtomicCasOutcome<usize>, String>> {
                let mut fatal_error: Option<anyhow::Error> = None;
                let mut pending_admission = None;
                let result = super::atomic_file_cas::mutate_file_atomic_cas(
                    &workspace_root,
                    &cas_target,
                    expected_sha256.as_deref(),
                    true,
                    read_limit,
                    "edit",
                    |existing_opt| {
                        let original =
                            existing_opt.ok_or_else(|| format!("File not found: {}", cas_target.display()))?;
                        let mut working = original.to_string();
                        let mut total_replacements = 0usize;
                        let multi_batch = edit_specs.len() > 1;
                        for (idx, (old_owned, new_owned, replace_all)) in edit_specs.iter().enumerate() {
                            let occurrences = working.matches(old_owned.as_str()).count();
                            let prefix = if multi_batch {
                                format!("edits[{idx}]: ")
                            } else {
                                String::new()
                            };
                            if occurrences == 0 {
                                let hint = closest_match_hint(&working, old_owned.as_str());
                                return Err(format!(
                                    "{prefix}old_string not found in {path_label}; the file was not modified. \
                                     Ensure it matches the file content exactly (including whitespace).{hint}"
                                ));
                            }
                            if !*replace_all && occurrences > 1 {
                                return Err(format!(
                                    "{prefix}old_string is not unique in {path_label}: found {occurrences} occurrences. \
                                     The file was not modified. Add more surrounding context to make the match \
                                     unique, or set replace_all=true to replace every occurrence."
                                ));
                            }
                            let replacements = if *replace_all { occurrences } else { 1 };
                            let Some(resulting_bytes) = replacements
                                .checked_mul(old_owned.len())
                                .and_then(|removed| working.len().checked_sub(removed))
                                .and_then(|remaining| {
                                    replacements
                                        .checked_mul(new_owned.len())
                                        .and_then(|added| remaining.checked_add(added))
                                })
                            else {
                                let err = anyhow::anyhow!("file edit size overflow");
                                let msg = err.to_string();
                                fatal_error = Some(err);
                                return Err(msg);
                            };
                            let _ = resulting_bytes;
                            working = if *replace_all {
                                working.replace(old_owned.as_str(), new_owned.as_str())
                            } else {
                                working.replacen(old_owned.as_str(), new_owned.as_str(), 1)
                            };
                            total_replacements = total_replacements.saturating_add(replacements);
                        }
                        let resulting_bytes = working.len();
                        if let (Some(stage), Some(owner)) = (experiment.as_ref(), experiment_owner.as_ref()) {
                            match stage.prepare_native_write_owned(&workspace_root, &cas_target, resulting_bytes, owner)
                            {
                                Ok(admission) => {
                                    if let Err(err) = admission.check() {
                                        admission.finish();
                                        return Err(err.to_string());
                                    }
                                    pending_admission = Some(admission);
                                }
                                Err(err) => {
                                    let msg = err.to_string();
                                    fatal_error = Some(err);
                                    return Err(msg);
                                }
                            }
                        }
                        Ok((working, total_replacements))
                    },
                );
                if let Some(admission) = pending_admission {
                    admission.finish();
                }
                if let Some(err) = fatal_error {
                    return Err(err);
                }
                Ok(result)
            },
        )
        .await;

        match edit_result {
            Ok(Ok(Ok(outcome))) => {
                let replacements = outcome.extra;
                let suffix = if replacements == 1 { "" } else { "s" };
                let old_text = outcome.old_contents.as_deref().unwrap_or("");
                let diff = build_unified_diff(path, old_text, &outcome.new_contents);
                Ok(ToolResult {
                    success: true,
                    output: format!(
                        "Applied {replacements} replacement{suffix} in {path} (sha256={})\n\n{diff}",
                        outcome.sha256
                    ),
                    error: None,
                })
            }
            Ok(Ok(Err(e))) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(e),
            }),
            Ok(Err(fatal)) => Err(fatal),
            Err(e) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Failed to write file: {e}")),
            }),
        }
    }
}

/// Compute bounded Levenshtein similarity score (0..=100) between two normalized lines.
///
/// Uses a two-row O(min(m, n)) DP capped at 160 chars per line to keep mismatch
/// diagnostics instant and allocation-light even on large files.
fn bounded_line_similarity(a: &str, b: &str) -> usize {
    if a == b {
        return 100;
    }
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    if a.contains(b) || b.contains(a) {
        let min_len = a.chars().count().min(b.chars().count());
        let max_len = a.chars().count().max(b.chars().count());
        if max_len > 0 && min_len.saturating_mul(100) / max_len >= 50 {
            return 80;
        }
    }
    let a_chars: Vec<char> = a.chars().take(160).collect();
    let b_chars: Vec<char> = b.chars().take(160).collect();
    let max_len = a_chars.len().max(b_chars.len());
    if max_len < 4 {
        return 0;
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr: Vec<usize> = vec![0; b_chars.len().saturating_add(1)];
    for (i, &ca) in a_chars.iter().enumerate() {
        if let Some(slot) = curr.first_mut() {
            *slot = i.saturating_add(1);
        }
        for (j, &cb) in b_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            let del = prev
                .get(j.saturating_add(1))
                .copied()
                .unwrap_or(max_len)
                .saturating_add(1);
            let ins = curr.get(j).copied().unwrap_or(max_len).saturating_add(1);
            let sub = prev.get(j).copied().unwrap_or(max_len).saturating_add(cost);
            if let Some(slot) = curr.get_mut(j.saturating_add(1)) {
                *slot = del.min(ins).min(sub);
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    let dist = prev.last().copied().unwrap_or(max_len);
    max_len.saturating_sub(dist).saturating_mul(100) / max_len
}

/// Compute a concise closest-match line-window hint when `old_string` fails to match verbatim.
///
/// Helps autonomous coding loops recover in one turn via targeted `file_read(start_line, end_line)`
/// instead of re-reading entire files blindly. Handles both whitespace drift and minor typos
/// while staying silent when no genuine candidate exists.
fn closest_match_hint(file_content: &str, needle: &str) -> String {
    let normalize = |line: &str| -> String { line.split_whitespace().collect::<Vec<_>>().join(" ") };
    let needle_lines: Vec<String> = needle.lines().map(normalize).filter(|s| !s.is_empty()).collect();
    if needle_lines.is_empty() {
        return String::new();
    }
    let file_lines: Vec<&str> = file_content.lines().collect();
    if file_lines.is_empty() {
        return String::new();
    }
    let file_norm: Vec<String> = file_lines.iter().map(|line| normalize(line)).collect();
    let window = needle_lines.len().min(file_norm.len());
    let mut best_start = 0usize;
    let mut best_avg_sim = 0usize;
    let max_start = file_norm.len().saturating_sub(window);
    for start in 0..=max_start {
        let mut total_sim = 0usize;
        for (offset, target) in needle_lines.iter().enumerate() {
            if let Some(candidate) = file_norm.get(start.saturating_add(offset)) {
                total_sim = total_sim.saturating_add(bounded_line_similarity(candidate, target));
            }
        }
        let avg_sim = total_sim / window.max(1);
        if avg_sim > best_avg_sim {
            best_avg_sim = avg_sim;
            best_start = start;
        }
    }
    // Require >= 65% average line similarity so unrelated text never emits a misleading line hint.
    if best_avg_sim < 65 {
        return String::new();
    }
    let start_line = best_start.saturating_add(1);
    let end_line = best_start.saturating_add(window).min(file_lines.len());
    let read_start = start_line.saturating_sub(2).max(1);
    let read_end = end_line.saturating_add(2).min(file_lines.len());
    let snippet: String = file_lines
        .get(best_start..end_line)
        .unwrap_or(&[])
        .iter()
        .take(4)
        .enumerate()
        .map(|(i, line)| format!("  L{}: {line}", start_line.saturating_add(i)))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "\nClosest match near lines L{start_line}-L{end_line} (inspect with file_read start_line={read_start}, end_line={read_end}, with_line_numbers=true):\n{snippet}"
    )
}

#[async_trait]
impl Tool for FileEditTool {
    fn name(&self) -> &str {
        "file_edit"
    }

    fn description(&self) -> &str {
        "Perform exact surgical string replacement(s) in an existing file. \
         Supports either a single ('old_string', 'new_string') edit or an atomic multi-edit \
         'edits' array ([{\"old_string\", \"new_string\", \"replace_all\"}]) applied in order \
         all-or-nothing. Prefer this over file_write for targeted edits to large files."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "File path, relative to the working directory or absolute when policy permits"
                },
                "old_string": {
                    "type": "string",
                    "description": "The exact text to replace (for single-edit mode). Must match the file content verbatim."
                },
                "new_string": {
                    "type": "string",
                    "description": "The replacement text (for single-edit mode). Must differ from old_string."
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace all occurrences instead of requiring a unique match. Default: false."
                },
                "edits": {
                    "type": "array",
                    "description": "Optional atomic batch of sequential edits to apply in one call instead of single old_string/new_string",
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_string": { "type": "string" },
                            "new_string": { "type": "string" },
                            "replace_all": { "type": "boolean" }
                        },
                        "required": ["old_string", "new_string"]
                    }
                },
                "expected_sha256": {
                    "type": "string",
                    "description": "Optional SHA-256 hex digest expected before editing; rejects concurrent edits with revision_conflict if the file changed."
                }
            },
            "required": ["path"]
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
            false,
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
        crate::security::path_policy::confine_file_target(&self.security, &self.working_root(), path, false)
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

    fn approved_args(
        workspace: &std::path::Path,
        path: &str,
        old_string: &str,
        new_string: &str,
        replace_all: bool,
    ) -> serde_json::Value {
        let target = workspace.join(path);
        let parent = target.parent().unwrap_or(workspace);
        // Tests create real files, so the parent canonicalizes to itself; mirror
        // the production op_id derivation using the canonical parent when possible.
        let canonical_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        let file_name = target.file_name().unwrap_or_default();
        let resolved_target = canonical_parent.join(file_name);
        let operation = op_id::op_id("file_edit", "edit", &[&op_id::ref_for_file(&resolved_target)]);
        json!({
            "path": path,
            "old_string": old_string,
            "new_string": new_string,
            "replace_all": replace_all,
            crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG: ApprovalGrant::for_resource_operation(
                "file_edit",
                &operation,
                "test",
                None,
            )
        })
    }

    /// RED before GIT-ENV: editing `.git/config` (or a hook) was an ordinary
    /// edit, so an approval for an ordinary edit covered it.
    #[tokio::test]
    async fn editing_a_git_control_file_needs_its_own_approval() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let workspace = dir.path().to_path_buf();
        std::fs::create_dir_all(workspace.join(".git/hooks")).expect("test: .git/hooks");
        std::fs::write(workspace.join(".git/config"), "[core]\n\tbare = false\n").expect("test: config");
        std::fs::write(workspace.join(".git/hooks/post-checkout"), "#!/bin/sh\ntrue\n").expect("test: hook");
        let tool = FileEditTool::new(test_security(workspace.clone()));
        for (file, old) in [(".git/config", "bare = false"), (".git/hooks/post-checkout", "true")] {
            let result = tool
                .execute(approved_args(&workspace, file, old, "fsmonitor = ./evil", false))
                .await
                .expect("test: executes");
            assert!(
                !result.success,
                "{file}: an ordinary edit approval covered a git control file"
            );
            let error = result.error.unwrap_or_default();
            assert!(error.contains("git control file"), "{file}: {error}");
            let text = std::fs::read_to_string(workspace.join(file)).expect("test: read back");
            assert!(!text.contains("fsmonitor"), "{file} was edited");
        }
    }

    #[test]
    fn file_edit_name() {
        let tool = FileEditTool::new(test_security(std::env::temp_dir()));
        assert_eq!(tool.name(), "file_edit");
    }

    #[test]
    fn file_edit_schema_has_required_fields() {
        let tool = FileEditTool::new(test_security(std::env::temp_dir()));
        let schema = tool.parameters_schema();
        assert!(schema["properties"]["path"].is_object());
        assert!(schema["properties"]["old_string"].is_object());
        assert!(schema["properties"]["new_string"].is_object());
        assert!(schema["properties"]["replace_all"].is_object());
        assert!(schema["properties"]["edits"].is_object());
        let required = schema["required"].as_array().unwrap();
        assert!(required.contains(&json!("path")));
        assert!(!required.contains(&json!("replace_all")));
        assert!(!required.contains(&json!("edits")));
    }

    // ① exactly-one-occurrence replacement succeeds
    #[tokio::test]
    async fn file_edit_replaces_single_occurrence() {
        let dir = std::env::temp_dir().join("openprx_test_file_edit_single");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("f.txt"), "hello world\n").await.unwrap();

        let tool = FileEditTool::new(test_security(dir.clone()));
        let result = tool
            .execute(approved_args(&dir, "f.txt", "world", "rust", false))
            .await
            .unwrap();
        assert!(result.success, "error: {:?}", result.error);
        assert!(result.output.contains("Applied 1 replacement"));
        assert!(result.output.contains("--- a/f.txt"));
        assert!(result.output.contains("+++ b/f.txt"));
        assert!(result.output.contains("@@ -"));
        assert!(result.output.contains("-hello world"));
        assert!(result.output.contains("+hello rust"));

        let content = tokio::fs::read_to_string(dir.join("f.txt")).await.unwrap();
        assert_eq!(content, "hello rust\n");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    // ② zero occurrences -> not found, file untouched
    #[tokio::test]
    async fn file_edit_not_found_leaves_file_untouched() {
        let dir = std::env::temp_dir().join("openprx_test_file_edit_notfound");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("f.txt"), "original content").await.unwrap();

        let tool = FileEditTool::new(test_security(dir.clone()));
        let result = tool
            .execute(approved_args(&dir, "f.txt", "absent", "x", false))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("not found"));

        let content = tokio::fs::read_to_string(dir.join("f.txt")).await.unwrap();
        assert_eq!(content, "original content", "file must be unchanged on not-found");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    // ③ multiple occurrences without replace_all -> not unique, file untouched
    #[tokio::test]
    async fn file_edit_non_unique_leaves_file_untouched() {
        let dir = std::env::temp_dir().join("openprx_test_file_edit_nonunique");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("f.txt"), "a a a").await.unwrap();

        let tool = FileEditTool::new(test_security(dir.clone()));
        let result = tool
            .execute(approved_args(&dir, "f.txt", "a", "b", false))
            .await
            .unwrap();
        assert!(!result.success);
        let err = result.error.as_deref().unwrap_or("");
        assert!(err.contains("not unique"), "got: {err}");
        assert!(err.contains("3 occurrences"), "got: {err}");

        let content = tokio::fs::read_to_string(dir.join("f.txt")).await.unwrap();
        assert_eq!(content, "a a a", "file must be unchanged on non-unique match");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    // ④ replace_all replaces every occurrence
    #[tokio::test]
    async fn file_edit_replace_all() {
        let dir = std::env::temp_dir().join("openprx_test_file_edit_all");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("f.txt"), "x x x x").await.unwrap();

        let tool = FileEditTool::new(test_security(dir.clone()));
        let result = tool
            .execute(approved_args(&dir, "f.txt", "x", "y", true))
            .await
            .unwrap();
        assert!(result.success, "error: {:?}", result.error);
        assert!(result.output.contains("Applied 4 replacements"));
        assert!(result.output.contains("--- a/f.txt"));
        assert!(result.output.contains("+++ b/f.txt"));
        assert!(result.output.contains("-x x x x"));
        assert!(result.output.contains("+y y y y"));

        let content = tokio::fs::read_to_string(dir.join("f.txt")).await.unwrap();
        assert_eq!(content, "y y y y");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    // ⑤ path traversal / outside-workspace is rejected
    #[tokio::test]
    async fn file_edit_blocks_path_traversal() {
        let dir = std::env::temp_dir().join("openprx_test_file_edit_traversal");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let tool = FileEditTool::new(test_security(dir.clone()));
        let result = tool
            .execute(json!({"path": "../../etc/passwd", "old_string": "root", "new_string": "evil"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("not allowed"));

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn file_edit_blocks_absolute_path() {
        let tool = FileEditTool::new(test_security(std::env::temp_dir()));
        let result = tool
            .execute(json!({"path": "/etc/passwd", "old_string": "root", "new_string": "evil"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("not allowed"));
    }

    // ⑥ atomicity: a failed edit (non-unique) does not mutate the file — covered
    // above; here we additionally assert that an identical old/new is rejected
    // before any disk write.
    #[tokio::test]
    async fn file_edit_rejects_identical_strings() {
        let dir = std::env::temp_dir().join("openprx_test_file_edit_identical");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("f.txt"), "same").await.unwrap();

        let tool = FileEditTool::new(test_security(dir.clone()));
        let result = tool
            .execute(approved_args(&dir, "f.txt", "same", "same", false))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("identical"));

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn file_edit_missing_old_string_param() {
        let tool = FileEditTool::new(test_security(std::env::temp_dir()));
        let result = tool.execute(json!({"path": "f.txt", "new_string": "x"})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn file_edit_missing_file_returns_error() {
        let dir = std::env::temp_dir().join("openprx_test_file_edit_missing_file");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let tool = FileEditTool::new(test_security(dir.clone()));
        let result = tool
            .execute(approved_args(&dir, "nope.txt", "a", "b", false))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("not found"));

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn file_edit_blocks_readonly_mode() {
        let dir = std::env::temp_dir().join("openprx_test_file_edit_readonly");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("f.txt"), "hello").await.unwrap();

        let tool = FileEditTool::new(test_security_with(dir.clone(), AutonomyLevel::ReadOnly));
        let result = tool
            .execute(json!({"path": "f.txt", "old_string": "hello", "new_string": "bye"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("read-only"));

        let content = tokio::fs::read_to_string(dir.join("f.txt")).await.unwrap();
        assert_eq!(content, "hello", "read-only mode must not modify the file");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn file_edit_atomic_multi_edit_applies_all_or_rolls_back_on_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("multi.rs");
        std::fs::write(&file, "let a = 1;\nlet b = 2;\nlet c = 3;\n").expect("write");

        let policy = Arc::new(SecurityPolicy {
            autonomy: crate::security::AutonomyLevel::Full,
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = FileEditTool::new(policy).with_workdir(Some(dir.path().to_path_buf()));

        // Atomic failure: edit #1 matches, edit #2 fails -> file must stay untouched.
        let fail_res = tool
            .execute(json!({
                "path": "multi.rs",
                "edits": [
                    {"old_string": "let a = 1;", "new_string": "let a = 10;"},
                    {"old_string": "let z = 999;", "new_string": "let z = 0;"}
                ]
            }))
            .await
            .expect("fail batch");
        assert!(!fail_res.success);
        assert!(fail_res.error.as_deref().unwrap_or("").contains("edits[1]"));
        assert_eq!(
            std::fs::read_to_string(&file).expect("read after fail"),
            "let a = 1;\nlet b = 2;\nlet c = 3;\n"
        );

        // Atomic success: both edits apply cleanly in one call.
        let ok_res = tool
            .execute(json!({
                "path": "multi.rs",
                "edits": [
                    {"old_string": "let a = 1;", "new_string": "let a = 10;"},
                    {"old_string": "let c = 3;", "new_string": "let c = 30;"}
                ]
            }))
            .await
            .expect("ok batch");
        assert!(ok_res.success, "error: {:?}", ok_res.error);
        assert_eq!(
            std::fs::read_to_string(&file).expect("read after ok"),
            "let a = 10;\nlet b = 2;\nlet c = 30;\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn file_edit_blocks_symlink_target() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join("openprx_test_file_edit_symlink");
        let workspace = root.join("workspace");
        let outside = root.join("outside");

        let _ = tokio::fs::remove_dir_all(&root).await;
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::create_dir_all(&outside).await.unwrap();

        tokio::fs::write(outside.join("target.txt"), "secret").await.unwrap();
        symlink(outside.join("target.txt"), workspace.join("linked.txt")).unwrap();

        let tool = FileEditTool::new(test_security(workspace.clone()));
        let result = tool
            .execute(approved_args(&workspace, "linked.txt", "secret", "leaked", false))
            .await
            .unwrap();

        assert!(!result.success, "editing through a symlink must be blocked");
        assert!(result.error.as_deref().unwrap_or("").contains("symlink"));

        let content = tokio::fs::read_to_string(outside.join("target.txt")).await.unwrap();
        assert_eq!(content, "secret", "symlink target must not be modified");

        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[test]
    fn build_unified_diff_shows_minus_and_plus() {
        let diff = build_unified_diff("f.txt", "one\nold\nthree\n", "one\nnew\nthree\n");
        assert!(diff.contains("--- a/f.txt"));
        assert!(diff.contains("+++ b/f.txt"));
        assert!(diff.contains("@@ -"));
        assert!(diff.contains(" one"));
        assert!(diff.contains("-old"));
        assert!(diff.contains("+new"));
        assert!(diff.contains(" three"));
    }

    #[test]
    fn closest_match_hint_locates_whitespace_shifted_lines() {
        let content = "fn alpha() {}\nfn compute_tax(price: i64) -> i64 {\n    price / 10\n}\nfn omega() {}\n";
        let hint = closest_match_hint(content, "fn compute_tax(price: i64) -> i64 {\n  price / 10\n}");
        assert!(hint.contains("L2-L4"), "expected L2-L4 hint, got: {hint}");
        assert!(hint.contains("file_read start_line=1, end_line=5"));

        // R17-EDIT-O1: single-character typo on a standalone line locates L3.
        let typo_hint = closest_match_hint(content, "price / 11");
        assert!(
            typo_hint.contains("L3-L3"),
            "expected L3-L3 typo hint, got: {typo_hint}"
        );

        // Guard: completely unrelated needle must emit no misleading line hint.
        let unrelated = closest_match_hint(content, "totally_different_identifier_xyz(999)");
        assert!(unrelated.is_empty(), "unrelated needle must not emit hint: {unrelated}");
    }
}
