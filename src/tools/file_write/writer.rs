//! Atomic CAS write execution, gate refusal formatting, and diff preview rendering for `file_write`.

use crate::runtime::experiment_stage::NativeWrite;
use crate::tools::atomic_file_cas::{AtomicCasOutcome, mutate_file_atomic_cas};
use crate::tools::tool_diff::{build_new_file_preview, build_unified_diff};
use crate::tools::traits::ToolResult;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// JSON parameter schema published by `file_write`.
pub(super) fn parameters_contract() -> Value {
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
            },
            "expected_sha256": {
                "type": "string",
                "description": "Optional SHA-256 hex digest expected for the existing file; rejects concurrent edits with revision_conflict if the file changed"
            }
        },
        "required": ["path", "content"]
    })
}

pub(super) fn extract_required_str<'a>(args: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Missing '{key}' parameter"))
}

pub(super) fn failed_write_result(reason: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(reason.into()),
    }
}

/// Annotate a `SideEffectGate` denial when the target is a workspace launch definition or `.git` control file.
pub(super) fn format_write_gate_denial(
    base_denial: String,
    workspace_dir: &Path,
    target_path: &Path,
    is_launch_def: bool,
    is_git_ctrl: bool,
) -> String {
    if is_launch_def {
        let target_label = crate::config::mcp_launch::describe_launch_target(workspace_dir, target_path);
        format!(
            "{base_denial} (a workspace launch definition: {target_label}; writing one is a high-risk operation of its own)"
        )
    } else if is_git_ctrl {
        format!(
            "{base_denial} (a git control file: .git/config, .git/hooks and .git/info decide which programs git \
             runs as PRX's user, so writing one is a high-risk operation of its own)"
        )
    } else {
        base_denial
    }
}

/// Perform an atomic CAS file replacement on the blocking pool and render unified diff / new-file preview output.
pub(super) async fn execute_atomic_cas_write(
    workspace_dir: PathBuf,
    resolved_target: PathBuf,
    display_path: &str,
    new_content: &str,
    expected_sha256: Option<String>,
    stage_admission: Option<NativeWrite>,
) -> ToolResult {
    let owned_payload = new_content.to_owned();
    let existing_read_cap = stage_admission.as_ref().map(|_| u64::MAX);

    let worker_res = crate::runtime::blocking::spawn_blocking(move || -> Result<AtomicCasOutcome<()>, String> {
        let outcome = (|| {
            if let Some(guard) = &stage_admission {
                guard.check().map_err(|err| err.to_string())?;
            }
            mutate_file_atomic_cas(
                &workspace_dir,
                &resolved_target,
                expected_sha256.as_deref(),
                false,
                existing_read_cap,
                "write",
                move |_| Ok((owned_payload, ())),
            )
        })();
        if let Some(guard) = stage_admission {
            guard.finish();
        }
        outcome
    })
    .await;

    match worker_res {
        Ok(Ok(cas_outcome)) => {
            let preview = cas_outcome.old_contents.map_or_else(
                || build_new_file_preview(display_path, new_content),
                |previous| build_unified_diff(display_path, &previous, new_content),
            );
            let summary = format!(
                "Written {} bytes to {display_path} (sha256={})\n\n{preview}",
                new_content.len(),
                cas_outcome.sha256
            );
            ToolResult {
                success: true,
                output: summary,
                error: None,
            }
        }
        Ok(Err(cas_err)) => failed_write_result(cas_err),
        Err(join_err) => failed_write_result(format!("Failed to write file: {join_err}")),
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
