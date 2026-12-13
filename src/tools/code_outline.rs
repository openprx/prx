//! Pure-Rust read-only structural code outline tool (`code_outline`).
//!
//! Extracts top-level and nested declarations (functions, structs, enums,
//! traits, impls, modules, classes, interfaces, types) with exact 1-based line
//! numbers so autonomous coding sessions can map unfamiliar modules in one call
//! before doing line-ranged `file_read` inspections.

use super::traits::{Tool, ToolResult};
use crate::security::SecurityPolicy;
use async_trait::async_trait;
use serde_json::json;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const DEFAULT_MAX_SYMBOLS: usize = 200;
const HARD_MAX_SYMBOLS: usize = 1000;
const DEFAULT_MAX_FILES: usize = 40;
const HARD_MAX_FILES: usize = 200;
const MAX_FILE_BYTES: u64 = 1_048_576;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".next",
    ".nuxt",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
    ".pytest_cache",
    ".mypy_cache",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    TypeScriptJs,
    Python,
    Go,
    CStyle,
    Unknown,
}

impl Lang {
    fn from_path(path: &Path) -> Self {
        let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("rs") => Self::Rust,
            Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs") => Self::TypeScriptJs,
            Some("py" | "pyi") => Self::Python,
            Some("go") => Self::Go,
            Some("c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "java" | "kt" | "swift") => Self::CStyle,
            _ => Self::Unknown,
        }
    }
}

/// Pure-Rust read-only symbol outline tool for fast autonomous codebase mapping.
pub struct CodeOutlineTool {
    security: Arc<SecurityPolicy>,
    working_root: Option<PathBuf>,
}

impl CodeOutlineTool {
    #[must_use]
    pub const fn new(security: Arc<SecurityPolicy>) -> Self {
        Self {
            security,
            working_root: None,
        }
    }

    #[must_use]
    pub fn with_workdir(mut self, workdir: Option<PathBuf>) -> Self {
        self.working_root = workdir;
        self
    }

    fn working_root(&self) -> PathBuf {
        crate::security::path_policy::effective_root(self.working_root.as_deref(), &self.security).to_path_buf()
    }
}

fn should_skip_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name)
}

fn matches_glob(rel_path: &str, pattern: &str) -> bool {
    let trimmed = pattern.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return true;
    }
    if let Some(ext) = trimmed.strip_prefix("*.") {
        return rel_path.ends_with(&format!(".{ext}"));
    }
    glob_match(trimmed, rel_path)
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p.get(pi) == Some(&'?') || p.get(pi) == t.get(ti)) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p.get(pi) == Some(&'*') {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p.get(pi) == Some(&'*') {
        pi += 1;
    }
    pi == p.len()
}

fn collect_files(
    dir: &Path,
    base: &Path,
    glob: Option<&str>,
    max_files: usize,
    out: &mut Vec<PathBuf>,
    visited: &mut BTreeSet<PathBuf>,
) {
    if out.len() >= max_files {
        return;
    }
    let canonical = match std::fs::canonicalize(dir) {
        Ok(p) => p,
        Err(_) => return,
    };
    if !visited.insert(canonical) {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = read_dir.filter_map(|e| e.ok().map(|entry| entry.path())).collect();
    entries.sort();

    for path in entries {
        if out.len() >= max_files {
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if meta.is_dir() {
            if !should_skip_dir(name) {
                collect_files(&path, base, glob, max_files, out, visited);
            }
            continue;
        }
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            continue;
        }
        if Lang::from_path(&path) == Lang::Unknown {
            continue;
        }
        let rel = path
            .strip_prefix(base)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if let Some(g) = glob
            && !matches_glob(&rel, g)
        {
            continue;
        }
        out.push(path);
    }
}

fn extract_symbols(lang: Lang, content: &str) -> Vec<(usize, String)> {
    let mut symbols = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') || trimmed.starts_with("/*") {
            continue;
        }
        let indent_spaces = raw_line.len().saturating_sub(raw_line.trim_start().len());
        let matched = match lang {
            Lang::Rust => is_rust_symbol(trimmed, indent_spaces),
            Lang::TypeScriptJs => is_ts_js_symbol(trimmed, indent_spaces),
            Lang::Python => is_python_symbol(trimmed, indent_spaces),
            Lang::Go => is_go_symbol(trimmed, indent_spaces),
            Lang::CStyle => is_c_style_symbol(trimmed, indent_spaces),
            Lang::Unknown => false,
        };
        if matched {
            let mut summary = trimmed.split('{').next().unwrap_or(trimmed).trim_end().to_owned();
            if summary.len() > 120 {
                let cut = summary
                    .char_indices()
                    .map(|(i, _)| i)
                    .take_while(|&i| i <= 117)
                    .last()
                    .unwrap_or(0);
                summary.truncate(cut);
                summary.push_str("...");
            }
            symbols.push((idx + 1, summary));
        }
    }
    symbols
}

fn is_rust_symbol(trimmed: &str, indent: usize) -> bool {
    if indent > 8 {
        return false;
    }
    let stripped = strip_rust_vis(trimmed);
    stripped.starts_with("fn ")
        || stripped.starts_with("async fn ")
        || stripped.starts_with("const fn ")
        || stripped.starts_with("unsafe fn ")
        || stripped.starts_with("struct ")
        || stripped.starts_with("enum ")
        || stripped.starts_with("trait ")
        || stripped.starts_with("impl ")
        || stripped.starts_with("impl<")
        || stripped.starts_with("mod ")
        || stripped.starts_with("type ")
        || (indent == 0 && (stripped.starts_with("const ") || stripped.starts_with("static ")))
}

fn strip_rust_vis(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("pub(")
        && let Some(pos) = rest.find(") ")
    {
        return rest.get(pos + 2..).unwrap_or(s).trim_start();
    }
    s.strip_prefix("pub ").unwrap_or(s).trim_start()
}

fn is_ts_js_symbol(trimmed: &str, indent: usize) -> bool {
    if indent > 4 {
        return false;
    }
    let s = trimmed
        .strip_prefix("export default ")
        .or_else(|| trimmed.strip_prefix("export "))
        .unwrap_or(trimmed);
    s.starts_with("function ")
        || s.starts_with("async function ")
        || s.starts_with("class ")
        || s.starts_with("abstract class ")
        || s.starts_with("interface ")
        || s.starts_with("type ")
        || s.starts_with("enum ")
        || (trimmed.starts_with("export ") && s.starts_with("const "))
}

fn is_python_symbol(trimmed: &str, indent: usize) -> bool {
    indent <= 4 && (trimmed.starts_with("def ") || trimmed.starts_with("async def ") || trimmed.starts_with("class "))
}

fn is_go_symbol(trimmed: &str, indent: usize) -> bool {
    indent == 0 && (trimmed.starts_with("func ") || trimmed.starts_with("type "))
}

fn is_c_style_symbol(trimmed: &str, indent: usize) -> bool {
    if indent > 4 {
        return false;
    }
    let s = trimmed
        .strip_prefix("public ")
        .or_else(|| trimmed.strip_prefix("private "))
        .or_else(|| trimmed.strip_prefix("protected "))
        .unwrap_or(trimmed);
    s.starts_with("class ")
        || s.starts_with("struct ")
        || s.starts_with("enum ")
        || s.starts_with("interface ")
        || s.starts_with("namespace ")
        || s.starts_with("func ")
}

#[async_trait]
impl Tool for CodeOutlineTool {
    fn name(&self) -> &str {
        "code_outline"
    }

    fn description(&self) -> &str {
        "Extract structural code symbols (functions, structs, traits, impls, classes, interfaces) with exact 1-based line numbers for a file or directory. Read-only, parallel-safe, skips .git/target/node_modules."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Relative file or directory path within the workspace (default: '.')"
                },
                "glob": {
                    "type": "string",
                    "description": "Optional filename/path glob filter when path is a directory (e.g. '*.rs', '*.ts', '*.py')"
                },
                "max_files": {
                    "type": "integer",
                    "description": "Maximum number of source files to inspect (default: 40, max: 200)"
                },
                "max_symbols": {
                    "type": "integer",
                    "description": "Maximum number of symbol lines to return (default: 200, max: 1000)"
                }
            }
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let rel_path = args
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".")
            .to_owned();
        let glob = args
            .get("glob")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let max_files = args
            .get("max_files")
            .and_then(|v| v.as_u64())
            .and_then(|n| usize::try_from(n).ok())
            .map_or(DEFAULT_MAX_FILES, |n| n.clamp(1, HARD_MAX_FILES));
        let max_symbols = args
            .get("max_symbols")
            .and_then(|v| v.as_u64())
            .and_then(|n| usize::try_from(n).ok())
            .map_or(DEFAULT_MAX_SYMBOLS, |n| n.clamp(1, HARD_MAX_SYMBOLS));

        let root = self.working_root();
        let target = if rel_path == "." {
            root.clone()
        } else {
            if !self.security.is_path_allowed(&rel_path) {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("Path not allowed by security policy: {rel_path}")),
                });
            }
            let p = Path::new(&rel_path);
            if p.is_absolute() { p.to_path_buf() } else { root.join(p) }
        };

        let resolved = match tokio::fs::canonicalize(&target).await {
            Ok(p) => p,
            Err(err) => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("Failed to resolve path '{rel_path}': {err}")),
                });
            }
        };
        if !self.security.is_resolved_path_allowed(&resolved) {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!(
                    "Resolved path not allowed by security policy: {}",
                    resolved.display()
                )),
            });
        }

        let base = tokio::fs::canonicalize(&root).await.unwrap_or(root);
        let outcome = tokio::task::spawn_blocking(move || -> Result<String, String> {
            let mut files = Vec::new();
            if resolved.is_file() {
                files.push(resolved.clone());
            } else if resolved.is_dir() {
                let mut visited = BTreeSet::new();
                collect_files(&resolved, &base, glob.as_deref(), max_files, &mut files, &mut visited);
            } else {
                return Err(format!("Path is neither a regular file nor directory: {rel_path}"));
            }

            let mut out = String::new();
            let mut total_symbols = 0usize;
            let mut truncated = false;
            let mut files_with_symbols = 0usize;

            for file in &files {
                let lang = Lang::from_path(file);
                if lang == Lang::Unknown {
                    continue;
                }
                let Ok(content) = std::fs::read_to_string(file) else {
                    continue;
                };
                let syms = extract_symbols(lang, &content);
                if syms.is_empty() {
                    continue;
                }
                files_with_symbols += 1;
                let rel = file
                    .strip_prefix(&base)
                    .unwrap_or(file)
                    .to_string_lossy()
                    .replace('\\', "/");
                let _ = writeln!(out, "## {rel}");
                for (line_no, sig) in syms {
                    if total_symbols >= max_symbols {
                        truncated = true;
                        break;
                    }
                    let _ = writeln!(out, "  L{line_no}: {sig}");
                    total_symbols += 1;
                }
                if truncated {
                    break;
                }
            }

            if total_symbols == 0 {
                return Ok(format!(
                    "No structural symbols found in '{}' ({} source file(s) scanned).",
                    rel_path,
                    files.len()
                ));
            }
            if truncated {
                let _ = writeln!(
                    out,
                    "... [truncated at max_symbols={max_symbols}; narrow path or glob to see more]"
                );
            }
            let _ = write!(
                out,
                "Summary: {total_symbols} symbol(s) across {files_with_symbols}/{} scanned file(s).",
                files.len()
            );
            Ok(out)
        })
        .await;

        match outcome {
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
                error: Some(format!("code_outline worker failed: {join_err}")),
            }),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::security::AutonomyLevel;

    #[tokio::test]
    async fn code_outline_extracts_rust_and_python_symbols_with_line_numbers() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
        std::fs::create_dir_all(dir.path().join("target")).expect("mkdir target");
        std::fs::write(
            dir.path().join("src/engine.rs"),
            "pub struct Engine {\n    x: usize,\n}\n\nimpl Engine {\n    pub async fn run(&self) -> bool {\n        true\n    }\n}\n",
        )
        .expect("write rs");
        std::fs::write(
            dir.path().join("src/helper.py"),
            "class Calc:\n    def add(self, a, b):\n        return a + b\n",
        )
        .expect("write py");
        std::fs::write(dir.path().join("target/generated.rs"), "pub fn ignored_symbol() {}\n").expect("write target");

        let sec = Arc::new(SecurityPolicy {
            autonomy: AutonomyLevel::Full,
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = CodeOutlineTool::new(sec);
        let res = tool.execute(json!({"path": "."})).await.expect("execute");
        assert!(res.success, "{:?}", res.error);
        assert!(res.output.contains("src/engine.rs"));
        assert!(res.output.contains("L1: pub struct Engine"));
        assert!(res.output.contains("L5: impl Engine"));
        assert!(res.output.contains("L6: pub async fn run(&self) -> bool"));
        assert!(res.output.contains("src/helper.py"));
        assert!(res.output.contains("L1: class Calc:"));
        assert!(res.output.contains("L2: def add(self, a, b):"));
        assert!(!res.output.contains("ignored_symbol"));
    }
}
