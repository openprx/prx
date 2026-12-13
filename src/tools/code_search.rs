//! Pure-Rust recursive codebase content search tool (`code_search`).
//!
//! Provides fast, structured regex or fixed-string search with file glob filtering,
//! optional context lines, automatic build-artifact skipping (`.git`, `target`,
//! `node_modules`), and bounded line-numbered output without spawning shell processes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use regex::RegexBuilder;
use serde_json::{Value, json};

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::security::{AutonomyLevel, PathRefusal, PathRefusalReason, SecurityPolicy};

const TOOL_NAME: &str = "code_search";
const DEFAULT_MAX_RESULTS: usize = 50;
const HARD_MAX_RESULTS: usize = 200;
const MAX_CONTEXT_LINES: usize = 5;
const MAX_SCANNED_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SCANNED_FILES: usize = 20_000;
const MAX_LINE_CHARS: usize = 300;

const SKIP_DIR_NAMES: &[&str] = &[
    ".git",
    "target",
    ".targets-local",
    "node_modules",
    ".next",
    ".venv",
    "__pycache__",
];

/// Read-only recursive regex/literal code search tool.
pub struct CodeSearchTool {
    policy: Arc<SecurityPolicy>,
    working_root: Option<PathBuf>,
}

impl CodeSearchTool {
    #[must_use]
    pub const fn new(policy: Arc<SecurityPolicy>) -> Self {
        Self {
            policy,
            working_root: None,
        }
    }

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

    async fn resolve_search_root(&self, requested: Option<&str>) -> Result<PathBuf, String> {
        let base = self.working_root();
        let unrestricted =
            super::effective_autonomy::current() == Some(AutonomyLevel::Full) && !self.policy.evaluation_sandbox;
        let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
            return tokio::fs::canonicalize(&base)
                .await
                .map_err(|err| format!("failed resolving search root {}: {err}", base.display()));
        };

        if unrestricted {
            let candidate = crate::security::approval_operation::resolve_full_target(&base, raw)
                .await
                .map_err(|err| format!("invalid search path `{raw}`: {err}"))?;
            return tokio::fs::canonicalize(&candidate)
                .await
                .map_err(|err| format!("failed resolving search path `{raw}`: {err}"));
        }

        if let Err(reason) = self.policy.check_path_at(&base, raw) {
            return Err(PathRefusal::file(reason, raw).to_string());
        }
        let joined = crate::security::path_policy::resolve_request_path(&base, raw)
            .map_err(|_| PathRefusal::file(PathRefusalReason::InvalidPath, raw).to_string())?;
        let canonical = tokio::fs::canonicalize(&joined)
            .await
            .map_err(|err| format!("failed resolving search path `{raw}`: {err}"))?;
        if !self.policy.is_resolved_path_allowed(&canonical) {
            return Err(PathRefusal::file(PathRefusalReason::SymlinkEscape, raw).to_string());
        }
        Ok(canonical)
    }
}

struct SearchOptions {
    root: PathBuf,
    display_base: PathBuf,
    pattern: String,
    fixed_strings: bool,
    case_insensitive: bool,
    file_glob: Option<String>,
    context_lines: usize,
    max_results: usize,
}

fn run_search_sync(opts: &SearchOptions) -> Result<String, String> {
    let regex_src = if opts.fixed_strings {
        regex::escape(&opts.pattern)
    } else {
        opts.pattern.clone()
    };
    let regex = RegexBuilder::new(&regex_src)
        .case_insensitive(opts.case_insensitive)
        .build()
        .map_err(|err| format!("invalid search pattern `{}`: {err}", opts.pattern))?;

    let glob_regex = opts
        .file_glob
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(glob_to_regex)
        .transpose()?;

    let mut stack = vec![opts.root.clone()];
    let mut files_scanned = 0usize;
    let mut matched_files = BTreeSet::new();
    let mut total_matches = 0usize;
    let mut truncated = false;
    let mut output_lines = Vec::new();

    while let Some(current) = stack.pop() {
        if files_scanned >= MAX_SCANNED_FILES {
            truncated = true;
            break;
        }
        if current.is_file() {
            files_scanned = files_scanned.saturating_add(1);
            if scan_file(
                &current,
                &opts.display_base,
                &regex,
                glob_regex.as_ref(),
                opts.context_lines,
                opts.max_results,
                &mut total_matches,
                &mut matched_files,
                &mut output_lines,
            ) {
                truncated = true;
                break;
            }
            continue;
        }
        let Ok(read_dir) = std::fs::read_dir(&current) else {
            continue;
        };
        let mut children: Vec<PathBuf> = read_dir.filter_map(|entry| entry.ok().map(|e| e.path())).collect();
        // Sort descending because stack pops from the back -> ascending traversal order.
        children.sort();
        children.reverse();
        for child in children {
            let Ok(meta) = std::fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                let skip = child
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| SKIP_DIR_NAMES.contains(&name));
                if !skip {
                    stack.push(child);
                }
            } else if meta.is_file() {
                stack.push(child);
            }
        }
    }

    if output_lines.is_empty() {
        return Ok(format!(
            "No matches for `{}` (scanned {} files).",
            opts.pattern, files_scanned
        ));
    }

    let mut rendered = output_lines.join("\n");
    rendered.push_str(&format!(
        "\n\n[{} match(es) across {} file(s); scanned {} file(s); truncated={}]",
        total_matches,
        matched_files.len(),
        files_scanned,
        truncated
    ));
    Ok(rendered)
}

#[allow(clippy::too_many_arguments)]
fn scan_file(
    file_path: &Path,
    display_base: &Path,
    regex: &regex::Regex,
    glob_regex: Option<&regex::Regex>,
    context_lines: usize,
    max_results: usize,
    total_matches: &mut usize,
    matched_files: &mut BTreeSet<String>,
    output_lines: &mut Vec<String>,
) -> bool {
    let rel_path = file_path
        .strip_prefix(display_base)
        .unwrap_or(file_path)
        .to_string_lossy()
        .replace('\\', "/");

    if let Some(glob) = glob_regex {
        let file_name = file_path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if !glob.is_match(&rel_path) && !glob.is_match(file_name) {
            return false;
        }
    }

    let Ok(meta) = std::fs::metadata(file_path) else {
        return false;
    };
    if meta.len() > MAX_SCANNED_FILE_BYTES {
        return false;
    }

    let Ok(bytes) = std::fs::read(file_path) else {
        return false;
    };
    // Skip binary files containing NUL bytes in prefix.
    if bytes.iter().take(4096).any(|&b| b == 0) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };

    let lines: Vec<&str> = text.lines().collect();
    let mut emitted_line_indices = BTreeSet::new();
    for (idx, line) in lines.iter().enumerate() {
        if !regex.is_match(line) {
            continue;
        }
        *total_matches = total_matches.saturating_add(1);
        matched_files.insert(rel_path.clone());

        let start = idx.saturating_sub(context_lines);
        let end = idx.saturating_add(context_lines).min(lines.len().saturating_sub(1));
        for ctx_idx in start..=end {
            if !emitted_line_indices.insert(ctx_idx) {
                continue;
            }
            if let Some(raw_line) = lines.get(ctx_idx) {
                let marker = if ctx_idx == idx { ':' } else { '-' };
                let preview = truncate_line(raw_line, MAX_LINE_CHARS);
                output_lines.push(format!("{rel_path}:{}{marker} {preview}", ctx_idx.saturating_add(1)));
            }
        }

        if *total_matches >= max_results {
            return true;
        }
    }
    false
}

fn truncate_line(line: &str, max_chars: usize) -> String {
    let count = line.chars().count();
    if count <= max_chars {
        return line.to_string();
    }
    let prefix: String = line.chars().take(max_chars).collect();
    format!("{prefix}...")
}

fn glob_to_regex(glob: &str) -> Result<regex::Regex, String> {
    let mut expr = String::from("^");
    let mut chars = glob.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    expr.push_str(".*");
                } else {
                    expr.push_str("[^/]*");
                }
            }
            '?' => expr.push_str("[^/]"),
            other => expr.push_str(&regex::escape(&other.to_string())),
        }
    }
    expr.push('$');
    RegexBuilder::new(&expr)
        .case_insensitive(false)
        .build()
        .map_err(|err| format!("invalid file_glob `{glob}`: {err}"))
}

#[async_trait]
impl Tool for CodeSearchTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        "Search files recursively for a regex or literal text pattern with line numbers, optional context lines, and glob filtering (skips .git/target/node_modules)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Regular expression (or literal string when fixed_strings=true) to search for"
                },
                "path": {
                    "type": "string",
                    "description": "Optional directory or file path relative to the working root (or absolute when permitted)"
                },
                "fixed_strings": {
                    "type": "boolean",
                    "description": "Treat pattern as a literal substring instead of a regular expression (default false)"
                },
                "case_insensitive": {
                    "type": "boolean",
                    "description": "Perform case-insensitive matching (default false)"
                },
                "file_glob": {
                    "type": "string",
                    "description": "Optional filename/path glob filter such as '*.rs' or 'src/**/*.ts'"
                },
                "context_lines": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 5,
                    "description": "Optional number of surrounding context lines to include (0-5, default 0)"
                },
                "max_results": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 200,
                    "description": "Maximum matching lines to return (1-200, default 50)"
                }
            },
            "required": ["pattern"]
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::FileSystem]
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let Some(pattern) = args.get("pattern").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("Missing non-empty 'pattern' parameter".into()),
            });
        };

        let search_root = match self.resolve_search_root(args.get("path").and_then(Value::as_str)).await {
            Ok(root) => root,
            Err(reason) => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(reason),
                });
            }
        };
        let display_base = tokio::fs::canonicalize(self.working_root())
            .await
            .unwrap_or_else(|_| self.working_root());

        let fixed_strings = args.get("fixed_strings").and_then(Value::as_bool).unwrap_or(false);
        let case_insensitive = args.get("case_insensitive").and_then(Value::as_bool).unwrap_or(false);
        let file_glob = args.get("file_glob").and_then(Value::as_str).map(str::to_owned);
        let context_lines = args
            .get("context_lines")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0)
            .min(MAX_CONTEXT_LINES);
        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_MAX_RESULTS)
            .clamp(1, HARD_MAX_RESULTS);

        let opts = SearchOptions {
            root: search_root,
            display_base,
            pattern: pattern.to_string(),
            fixed_strings,
            case_insensitive,
            file_glob,
            context_lines,
            max_results,
        };

        match crate::runtime::blocking::spawn_blocking(move || run_search_sync(&opts)).await {
            Ok(Ok(output)) => Ok(ToolResult {
                success: true,
                output,
                error: None,
            }),
            Ok(Err(err)) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(err),
            }),
            Err(join_err) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("code_search worker failed: {join_err}")),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn code_search_finds_regex_and_globs_while_skipping_target_and_git() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("src");
        std::fs::create_dir_all(dir.path().join("target")).expect("target");
        std::fs::create_dir_all(dir.path().join(".git")).expect(".git");
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn alpha() {}\npub fn target_symbol() -> u32 {\n    42\n}\n",
        )
        .expect("lib.rs");
        std::fs::write(dir.path().join("src/notes.md"), "target_symbol in markdown\n").expect("notes.md");
        std::fs::write(dir.path().join("target/generated.rs"), "pub fn target_symbol() {}\n").expect("target");
        std::fs::write(dir.path().join(".git/HEAD"), "target_symbol\n").expect(".git");

        let policy = Arc::new(SecurityPolicy {
            autonomy: AutonomyLevel::Full,
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = CodeSearchTool::new(policy).with_workdir(Some(dir.path().to_path_buf()));

        let res = tool
            .execute(json!({
                "pattern": "fn target_symbol",
                "file_glob": "*.rs",
                "context_lines": 1
            }))
            .await
            .expect("execute");
        assert!(res.success, "error: {:?}", res.error);
        assert!(res.output.contains("src/lib.rs:2: pub fn target_symbol() -> u32 {"));
        assert!(res.output.contains("src/lib.rs:3-     42"));
        assert!(!res.output.contains("target/generated.rs"));
        assert!(!res.output.contains("notes.md"));
        assert!(!res.output.contains(".git/HEAD"));
    }
}
