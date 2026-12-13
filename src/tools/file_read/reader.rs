//! Bounded UTF-8 file reading and memory-ACL path classification helpers for `file_read`.

use crate::tools::traits::ToolResult;
use serde_json::{Value, json};
use std::path::Path;
use tokio::io::AsyncReadExt as _;

/// Hard ceiling on single-file read size (10 MiB).
const FILE_READ_HARD_CAP_BYTES: u64 = 10 * 1024 * 1024;

const PROTECTED_ROOT_MARKDOWN: [&str; 2] = ["MEMORY.md", "MEMORY_SNAPSHOT.md"];
const PROTECTED_SQLITE_ARTIFACTS: [&str; 4] = ["brain.db", "brain.db-wal", "brain.db-shm", "brain.db-journal"];

/// JSON parameter schema published by `file_read`.
pub(super) fn parameters_contract() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "description": "File path, relative to the working directory or absolute when policy permits"
            },
            "start_line": {
                "type": "integer",
                "minimum": 1,
                "description": "Optional 1-based start line (inclusive) to read a focused slice of a large file"
            },
            "end_line": {
                "type": "integer",
                "minimum": 1,
                "description": "Optional 1-based end line (inclusive); defaults to start_line + 399 when start_line is set"
            },
            "with_line_numbers": {
                "type": "boolean",
                "description": "Prefix lines with 1-based line numbers (defaults to true when start_line/end_line is set, false otherwise)"
            },
            "max_bytes": {
                "type": "integer",
                "minimum": 0,
                "description": "Optional maximum bytes to return"
            }
        },
        "required": ["path"]
    })
}

pub(super) fn extract_required_path(args: &Value) -> anyhow::Result<&str> {
    args.get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Missing 'path' parameter"))
}

pub(super) fn failed_read_result(reason: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(reason.into()),
    }
}

const fn succeeded_read_result(body: String) -> ToolResult {
    ToolResult {
        success: true,
        output: body,
        error: None,
    }
}

/// Return `true` when ACL enforcement is active and `canonical_target` points to a protected memory store file.
pub(super) fn is_acl_protected_memory_file(acl_enabled: bool, workspace_dir: &Path, canonical_target: &Path) -> bool {
    if !acl_enabled {
        return false;
    }

    let canonical_workspace = workspace_dir
        .canonicalize()
        .unwrap_or_else(|_| workspace_dir.to_path_buf());
    let Ok(relative) = canonical_target.strip_prefix(canonical_workspace) else {
        return false;
    };

    if relative
        .file_name()
        .and_then(|os_name| os_name.to_str())
        .is_some_and(|file_name| {
            PROTECTED_ROOT_MARKDOWN
                .iter()
                .any(|protected| file_name.eq_ignore_ascii_case(protected))
        })
    {
        return true;
    }

    let segments: Vec<&str> = relative
        .components()
        .filter_map(|comp| comp.as_os_str().to_str())
        .collect();

    if let [dir_name, file_name] = segments.as_slice()
        && dir_name.eq_ignore_ascii_case("memory")
        && PROTECTED_SQLITE_ARTIFACTS
            .iter()
            .any(|db_file| file_name.eq_ignore_ascii_case(db_file))
    {
        return true;
    }

    let is_markdown = relative
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));

    is_markdown && segments.iter().any(|segment| segment.eq_ignore_ascii_case("memory"))
}

fn requested_byte_budget(args: &Value) -> Option<u64> {
    args.get("max_bytes")
        .and_then(Value::as_u64)
        .map(|requested| requested.min(FILE_READ_HARD_CAP_BYTES))
}

fn clamp_to_valid_utf8_prefix(mut buffer: Vec<u8>, max_len: usize) -> Vec<u8> {
    if buffer.len() <= max_len {
        return buffer;
    }
    buffer.truncate(max_len);
    while std::str::from_utf8(&buffer).is_err() && !buffer.is_empty() {
        buffer.pop();
    }
    buffer
}

/// Check canonical file metadata against the 10 MiB cap and read UTF-8 contents (honoring optional `max_bytes`).
pub(super) async fn read_verified_file(canonical_target: &Path, args: &Value) -> ToolResult {
    let meta = match tokio::fs::metadata(canonical_target).await {
        Ok(m) => m,
        Err(io_err) => return failed_read_result(format!("Failed to read file metadata: {io_err}")),
    };

    if meta.len() > FILE_READ_HARD_CAP_BYTES {
        return failed_read_result(format!(
            "File too large: {} bytes (limit: {FILE_READ_HARD_CAP_BYTES} bytes)",
            meta.len()
        ));
    }

    let start_line = args
        .get("start_line")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v >= 1);
    let end_line = args
        .get("end_line")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v >= 1);
    let line_slice_requested = start_line.is_some() || end_line.is_some();
    let with_line_numbers = args
        .get("with_line_numbers")
        .and_then(Value::as_bool)
        .unwrap_or(line_slice_requested);

    if line_slice_requested || with_line_numbers {
        let text = match tokio::fs::read_to_string(canonical_target).await {
            Ok(t) => t,
            Err(io_err) => return failed_read_result(format!("Failed to read file: {io_err}")),
        };
        let all_lines: Vec<&str> = text.lines().collect();
        let total_lines = all_lines.len();
        if total_lines == 0 {
            return succeeded_read_result("[empty file: 0 lines]".to_string());
        }
        let from_1 = start_line.unwrap_or(1).min(total_lines);
        let to_1 = end_line
            .unwrap_or_else(|| {
                if start_line.is_some() {
                    from_1.saturating_add(399)
                } else {
                    total_lines
                }
            })
            .min(total_lines);
        if to_1 < from_1 {
            return failed_read_result(format!(
                "Invalid line range: end_line ({to_1}) is less than start_line ({from_1})"
            ));
        }
        let mut out = format!("[lines {from_1}-{to_1} of {total_lines}]\n");
        for line_no in from_1..=to_1 {
            if let Some(content) = all_lines.get(line_no.saturating_sub(1)) {
                if with_line_numbers {
                    out.push_str(&format!("{line_no}: {content}\n"));
                } else {
                    out.push_str(content);
                    out.push('\n');
                }
            }
        }
        if let Some(budget) = requested_byte_budget(args) {
            let budget_usize = usize::try_from(budget).unwrap_or(usize::MAX);
            if out.len() > budget_usize {
                let aligned = clamp_to_valid_utf8_prefix(out.into_bytes(), budget_usize);
                out = String::from_utf8(aligned).unwrap_or_default();
                out.push_str(&format!("\n[content truncated: {budget} byte limit]"));
            }
        }
        return succeeded_read_result(out);
    }

    if let Some(budget) = requested_byte_budget(args) {
        let budget_usize = usize::try_from(budget).unwrap_or(usize::MAX);
        let probe_len = budget.saturating_add(1);

        let handle = match tokio::fs::File::open(canonical_target).await {
            Ok(f) => f,
            Err(io_err) => return failed_read_result(format!("Failed to read file: {io_err}")),
        };

        let mut raw_bytes = Vec::new();
        if let Err(io_err) = handle.take(probe_len).read_to_end(&mut raw_bytes).await {
            return failed_read_result(format!("Failed to read file: {io_err}"));
        }

        let was_truncated = raw_bytes.len() > budget_usize;
        let aligned = clamp_to_valid_utf8_prefix(raw_bytes, budget_usize);
        return match String::from_utf8(aligned) {
            Ok(mut text) => {
                if was_truncated {
                    text.push_str(&format!("\n[content truncated: {budget} byte limit]"));
                }
                succeeded_read_result(text)
            }
            Err(utf8_err) => failed_read_result(format!("Failed to read file as UTF-8: {utf8_err}")),
        };
    }

    match tokio::fs::read_to_string(canonical_target).await {
        Ok(text) => succeeded_read_result(text),
        Err(io_err) => failed_read_result(format!("Failed to read file: {io_err}")),
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
