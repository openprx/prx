//! Pure-Rust recursive file discovery tool (`find_files`).
//!
//! Lists project files and optional directories with glob/substring filtering,
//! depth bounds, and automatic skipping of noisy build directories (`.git`,
//! `target`, `node_modules`) without spawning shell subprocesses.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use regex::RegexBuilder;
use serde_json::{Value, json};

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::security::{AutonomyLevel, PathRefusal, PathRefusalReason, SecurityPolicy};

const TOOL_NAME: &str = "find_files";
const DEFAULT_MAX_RESULTS: usize = 100;
const HARD_MAX_RESULTS: usize = 500;
const MAX_VISITED_ENTRIES: usize = 30_000;

const SKIP_DIR_NAMES: &[&str] = &[
    ".git",
    "target",
    ".targets-local",
    "node_modules",
    ".next",
    ".venv",
    "__pycache__",
];

/// Read-only recursive file and directory finder tool.
pub struct FindFilesTool {
    policy: Arc<SecurityPolicy>,
    working_root: Option<PathBuf>,
}

impl FindFilesTool {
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

    async fn resolve_root(&self, requested: Option<&str>) -> Result<PathBuf, String> {
        let base = self.working_root();
        let unrestricted =
            super::effective_autonomy::current() == Some(AutonomyLevel::Full) && !self.policy.evaluation_sandbox;
        let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
            return tokio::fs::canonicalize(&base)
                .await
                .map_err(|err| format!("failed resolving directory {}: {err}", base.display()));
        };

        if unrestricted {
            let candidate = crate::security::approval_operation::resolve_full_target(&base, raw)
                .await
                .map_err(|err| format!("invalid path `{raw}`: {err}"))?;
            return tokio::fs::canonicalize(&candidate)
                .await
                .map_err(|err| format!("failed resolving path `{raw}`: {err}"));
        }

        if let Err(reason) = self.policy.check_path_at(&base, raw) {
            return Err(PathRefusal::file(reason, raw).to_string());
        }
        let joined = crate::security::path_policy::resolve_request_path(&base, raw)
            .map_err(|_| PathRefusal::file(PathRefusalReason::InvalidPath, raw).to_string())?;
        let canonical = tokio::fs::canonicalize(&joined)
            .await
            .map_err(|err| format!("failed resolving path `{raw}`: {err}"))?;
        if !self.policy.is_resolved_path_allowed(&canonical) {
            return Err(PathRefusal::file(PathRefusalReason::SymlinkEscape, raw).to_string());
        }
        Ok(canonical)
    }
}

struct FindOptions {
    root: PathBuf,
    display_base: PathBuf,
    pattern: Option<String>,
    max_depth: Option<usize>,
    max_results: usize,
    include_dirs: bool,
}

fn run_find_sync(opts: &FindOptions) -> Result<String, String> {
    let matcher = opts
        .pattern
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(compile_matcher)
        .transpose()?;

    let mut stack: Vec<(PathBuf, usize)> = vec![(opts.root.clone(), 0)];
    let mut visited = 0usize;
    let mut truncated = false;
    let mut results: Vec<String> = Vec::new();

    while let Some((dir, depth)) = stack.pop() {
        if visited >= MAX_VISITED_ENTRIES {
            truncated = true;
            break;
        }
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = read_dir.filter_map(|entry| entry.ok().map(|e| e.path())).collect();
        children.sort();
        children.reverse();

        for child in children {
            visited = visited.saturating_add(1);
            let Ok(meta) = std::fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let rel = child
                .strip_prefix(&opts.display_base)
                .unwrap_or(&child)
                .to_string_lossy()
                .replace('\\', "/");
            let file_name = child.file_name().and_then(|n| n.to_str()).unwrap_or_default();

            if meta.is_dir() {
                if SKIP_DIR_NAMES.contains(&file_name) {
                    continue;
                }
                if opts.include_dirs && matches_pattern(&matcher, &rel, file_name) {
                    results.push(format!("{rel}/"));
                    if results.len() >= opts.max_results {
                        truncated = true;
                        break;
                    }
                }
                let next_depth = depth.saturating_add(1);
                if opts.max_depth.is_none_or(|limit| next_depth < limit) {
                    stack.push((child, next_depth));
                }
            } else if meta.is_file() && matches_pattern(&matcher, &rel, file_name) {
                results.push(format!("{rel} ({} B)", meta.len()));
                if results.len() >= opts.max_results {
                    truncated = true;
                    break;
                }
            }
        }
        if truncated {
            break;
        }
    }

    if results.is_empty() {
        return Ok(format!(
            "No matching entries under {} (visited {} entries).",
            opts.root.display(),
            visited
        ));
    }

    results.sort();
    let count = results.len();
    let mut out = results.join("\n");
    out.push_str(&format!(
        "\n\n[{count} entry(ies); visited {visited}; truncated={truncated}]"
    ));
    Ok(out)
}

enum PatternMatcher {
    Glob(regex::Regex),
    Substring(String),
}

fn compile_matcher(raw: &str) -> Result<PatternMatcher, String> {
    if raw.contains('*') || raw.contains('?') {
        let mut expr = String::from("^");
        let mut chars = raw.chars().peekable();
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
        let re = RegexBuilder::new(&expr)
            .case_insensitive(false)
            .build()
            .map_err(|err| format!("invalid pattern `{raw}`: {err}"))?;
        Ok(PatternMatcher::Glob(re))
    } else {
        Ok(PatternMatcher::Substring(raw.to_ascii_lowercase()))
    }
}

fn matches_pattern(matcher: &Option<PatternMatcher>, rel: &str, name: &str) -> bool {
    match matcher {
        None => true,
        Some(PatternMatcher::Glob(re)) => re.is_match(rel) || re.is_match(name),
        Some(PatternMatcher::Substring(needle)) => {
            rel.to_ascii_lowercase().contains(needle) || name.to_ascii_lowercase().contains(needle)
        }
    }
}

#[async_trait]
impl Tool for FindFilesTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        "Recursively list files (and optionally directories) matching a glob or substring pattern, skipping .git/target/node_modules."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Optional directory path relative to the working root (or absolute when permitted)"
                },
                "pattern": {
                    "type": "string",
                    "description": "Optional glob (e.g. '*.rs', 'src/**/*.ts') or case-insensitive substring filter"
                },
                "max_depth": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 20,
                    "description": "Optional maximum directory recursion depth (1 = direct children only)"
                },
                "max_results": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 500,
                    "description": "Maximum entries to return (1-500, default 100)"
                },
                "include_dirs": {
                    "type": "boolean",
                    "description": "Include matching directory entries with trailing '/' (default false)"
                }
            }
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::FileSystem]
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let root = match self.resolve_root(args.get("path").and_then(Value::as_str)).await {
            Ok(path) => path,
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
        let pattern = args.get("pattern").and_then(Value::as_str).map(str::to_owned);
        let max_depth = args
            .get("max_depth")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .map(|d| d.clamp(1, 20));
        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_MAX_RESULTS)
            .clamp(1, HARD_MAX_RESULTS);
        let include_dirs = args.get("include_dirs").and_then(Value::as_bool).unwrap_or(false);

        let opts = FindOptions {
            root,
            display_base,
            pattern,
            max_depth,
            max_results,
            include_dirs,
        };

        match crate::runtime::blocking::spawn_blocking(move || run_find_sync(&opts)).await {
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
                error: Some(format!("find_files worker failed: {join_err}")),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn find_files_filters_by_glob_depth_and_skips_build_dirs() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src/nested")).expect("src/nested");
        std::fs::create_dir_all(dir.path().join("target/debug")).expect("target");
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").expect("main.rs");
        std::fs::write(dir.path().join("src/nested/mod.rs"), "pub mod x;\n").expect("mod.rs");
        std::fs::write(dir.path().join("target/debug/out.rs"), "// skip\n").expect("out.rs");

        let policy = Arc::new(SecurityPolicy {
            autonomy: AutonomyLevel::Full,
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = FindFilesTool::new(policy).with_workdir(Some(dir.path().to_path_buf()));

        let all_rs = tool.execute(json!({"pattern": "*.rs"})).await.expect("find *.rs");
        assert!(all_rs.success);
        assert!(all_rs.output.contains("src/main.rs"));
        assert!(all_rs.output.contains("src/nested/mod.rs"));
        assert!(!all_rs.output.contains("target/debug/out.rs"));

        let shallow = tool
            .execute(json!({"path": "src", "pattern": "*.rs", "max_depth": 1}))
            .await
            .expect("shallow");
        assert!(shallow.success);
        assert!(shallow.output.contains("src/main.rs"));
        assert!(!shallow.output.contains("src/nested/mod.rs"));
    }
}
