//! Hardened read-only Git inspection tool (`git_inspect`).
//!
//! Executes strictly read-only `git` queries (`status`, `diff`, `log`, `show`,
//! `branch`) through `crate::security::git_launch::git_command` (stripped
//! environment, neutralized `.git/config` execution hooks, bounded pipe reads,
//! timeout + `kill_on_drop(true)`). Safe for parallel read-only scheduling and
//! Plan mode.

use super::traits::{Tool, ToolResult};
use crate::security::SecurityPolicy;
use crate::security::git_launch::{DIFF_SAFETY_ARGS, GitScope};
use async_trait::async_trait;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt as _;

const GIT_INSPECT_MAX_BYTES: usize = 32_768;
const GIT_INSPECT_STDERR_MAX_BYTES: usize = 8_192;
const GIT_INSPECT_TIMEOUT_SECS: u64 = 10;
const DEFAULT_LOG_LIMIT: usize = 15;
const HARD_LOG_LIMIT: usize = 100;

/// Hardened read-only Git inspection tool for autonomous code analysis and review.
pub struct GitInspectTool {
    security: Arc<SecurityPolicy>,
    working_root: Option<PathBuf>,
}

impl GitInspectTool {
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

fn validate_git_ref(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("git ref cannot be empty".to_owned());
    }
    if trimmed.starts_with('-') || trimmed.len() > 160 {
        return Err(format!("invalid git ref '{trimmed}'"));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-' | '~' | '^' | ':' | '@' | '{' | '}'))
    {
        return Err(format!("unsupported character in git ref '{trimmed}'"));
    }
    Ok(trimmed)
}

fn validate_rel_path(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.starts_with('/') || trimmed.contains("..") {
        return Err(format!("invalid relative path filter '{trimmed}'"));
    }
    Ok(trimmed)
}

async fn run_git_inspect_bounded(repo_dir: &Path, args: &[String]) -> Result<(bool, String, bool), String> {
    let mut command = crate::security::git_launch::git_command(GitScope::Repository(repo_dir))
        .await
        .map_err(|err| format!("git_inspect unavailable: {err}"))?;
    let mut child = command
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| format!("git_inspect failed to spawn git: {err}"))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "git_inspect failed to capture stdout".to_owned())?
        .take(u64::try_from(GIT_INSPECT_MAX_BYTES.saturating_add(1)).unwrap_or(u64::MAX));
    let mut stdout_bytes = Vec::new();
    stdout
        .read_to_end(&mut stdout_bytes)
        .await
        .map_err(|err| format!("git_inspect failed reading stdout: {err}"))?;
    let truncated = stdout_bytes.len() > GIT_INSPECT_MAX_BYTES;
    if truncated {
        stdout_bytes.truncate(GIT_INSPECT_MAX_BYTES);
        let _ = child.start_kill();
    }

    let mut stderr_bytes = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        let mut stderr = stderr.take(u64::try_from(GIT_INSPECT_STDERR_MAX_BYTES).unwrap_or(u64::MAX));
        let _ = stderr.read_to_end(&mut stderr_bytes).await;
    }

    let status = match tokio::time::timeout(Duration::from_secs(GIT_INSPECT_TIMEOUT_SECS), child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => return Err(format!("git_inspect wait failed: {err}")),
        Err(_) => {
            let _ = child.start_kill();
            return Err(format!("git_inspect timed out after {GIT_INSPECT_TIMEOUT_SECS}s"));
        }
    };

    if status.success() || truncated {
        let mut text = String::from_utf8_lossy(&stdout_bytes).into_owned();
        if truncated {
            text.push_str("\n... [git_inspect output truncated at 32 KiB; narrow path or stat=true]");
        }
        Ok((true, text, truncated))
    } else {
        let err_text = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        Ok((false, err_text, false))
    }
}

#[async_trait]
impl Tool for GitInspectTool {
    fn name(&self) -> &str {
        "git_inspect"
    }

    fn description(&self) -> &str {
        "Read-only hardened Git repository inspection (status, diff, log, show, branch). Parallel-safe, bounded output, neutralized repo hooks."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["status", "diff", "log", "show", "branch"],
                    "description": "Read-only Git query to execute"
                },
                "path": {
                    "type": "string",
                    "description": "Optional relative file/directory path inside the repository"
                },
                "staged": {
                    "type": "boolean",
                    "description": "For action='diff', inspect staged (--cached) changes (default: false)"
                },
                "stat": {
                    "type": "boolean",
                    "description": "For action='diff' or 'show', show concise --stat summary (default: false)"
                },
                "rev": {
                    "type": "string",
                    "description": "Optional revision or range (e.g. 'HEAD~3..HEAD' for diff/log, or commit SHA for show)"
                },
                "limit": {
                    "type": "integer",
                    "description": "For action='log', max commits to return (default: 15, max: 100)"
                }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let Some(action) = args.get("action").and_then(|v| v.as_str()).map(str::trim) else {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("Missing required 'action' parameter (status|diff|log|show|branch)".to_owned()),
            });
        };

        let path_filter = match args.get("path").and_then(|v| v.as_str()).map(str::trim) {
            Some(p) if !p.is_empty() && p != "." => match validate_rel_path(p) {
                Ok(valid) => Some(valid.to_owned()),
                Err(err) => {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(err),
                    });
                }
            },
            _ => None,
        };

        let rev = match args.get("rev").and_then(|v| v.as_str()).map(str::trim) {
            Some(r) if !r.is_empty() => match validate_git_ref(r) {
                Ok(valid) => Some(valid.to_owned()),
                Err(err) => {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(err),
                    });
                }
            },
            _ => None,
        };

        let staged = args.get("staged").and_then(|v| v.as_bool()).unwrap_or(false);
        let stat = args.get("stat").and_then(|v| v.as_bool()).unwrap_or(false);
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .and_then(|n| usize::try_from(n).ok())
            .map_or(DEFAULT_LOG_LIMIT, |n| n.clamp(1, HARD_LOG_LIMIT));

        // Always pass --no-optional-locks so read-only queries (especially `status`)
        // never refresh or rewrite `.git/index` or create `.git/index.lock`.
        let mut git_args: Vec<String> = vec!["--no-optional-locks".to_owned()];
        match action {
            "status" => {
                git_args.extend(["status".to_owned(), "--short".to_owned(), "--branch".to_owned()]);
            }
            "diff" => {
                git_args.push("diff".to_owned());
                git_args.extend(DIFF_SAFETY_ARGS.iter().map(|s| (*s).to_owned()));
                if staged {
                    git_args.push("--cached".to_owned());
                }
                if stat {
                    git_args.push("--stat".to_owned());
                }
                if let Some(r) = rev {
                    git_args.push(r);
                }
                // Always separate revision arguments from pathspecs so a file named
                // like a ref (e.g. `HEAD`) never triggers git ambiguity errors.
                git_args.push("--".to_owned());
            }
            "log" => {
                git_args.extend([
                    "log".to_owned(),
                    "--no-color".to_owned(),
                    format!("-n{limit}"),
                    "--oneline".to_owned(),
                    "--decorate".to_owned(),
                ]);
                if let Some(r) = rev {
                    git_args.push(r);
                }
                git_args.push("--".to_owned());
            }
            "show" => {
                git_args.push("show".to_owned());
                git_args.extend(DIFF_SAFETY_ARGS.iter().map(|s| (*s).to_owned()));
                if stat {
                    git_args.push("--stat".to_owned());
                }
                git_args.push(rev.unwrap_or_else(|| "HEAD".to_owned()));
                git_args.push("--".to_owned());
            }
            "branch" => {
                git_args.extend([
                    "branch".to_owned(),
                    "--list".to_owned(),
                    "--no-color".to_owned(),
                    "-v".to_owned(),
                ]);
            }
            other => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!(
                        "Unsupported git_inspect action '{other}'. Allowed: status, diff, log, show, branch."
                    )),
                });
            }
        }

        if let Some(path) = path_filter
            && action != "branch"
        {
            if action == "status" {
                git_args.push("--".to_owned());
            }
            git_args.push(path);
        }

        let repo_dir = self.working_root();
        match run_git_inspect_bounded(&repo_dir, &git_args).await {
            Ok((true, text, _)) => {
                let output = if text.trim().is_empty() {
                    format!("(git {action}: clean / empty output)")
                } else {
                    text
                };
                Ok(ToolResult {
                    success: true,
                    output,
                    error: None,
                })
            }
            Ok((false, err_text, _)) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(if err_text.is_empty() {
                    format!("git {action} failed")
                } else {
                    err_text
                }),
            }),
            Err(err) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(err),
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
    async fn git_inspect_reports_status_diff_and_log_and_rejects_flag_injection() {
        crate::security::git_launch::hermetic_git_for_tests();
        let dir = tempfile::tempdir().expect("tempdir");
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.name", "Test User"]);
        run_git(&["config", "user.email", "test@example.com"]);
        std::fs::write(dir.path().join("hello.txt"), "line1\n").expect("write");
        run_git(&["add", "hello.txt"]);
        run_git(&["commit", "-m", "initial commit"]);
        std::fs::write(dir.path().join("hello.txt"), "line1\nline2\n").expect("modify");

        let sec = Arc::new(SecurityPolicy {
            autonomy: AutonomyLevel::Full,
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = GitInspectTool::new(sec);

        let st = tool.execute(json!({"action": "status"})).await.expect("status");
        assert!(st.success, "{:?}", st.error);
        assert!(st.output.contains("hello.txt"));

        let diff = tool
            .execute(json!({"action": "diff", "path": "hello.txt"}))
            .await
            .expect("diff");
        assert!(diff.success, "{:?}", diff.error);
        assert!(diff.output.contains("+line2"));

        let log = tool.execute(json!({"action": "log", "limit": 5})).await.expect("log");
        assert!(log.success, "{:?}", log.error);
        assert!(log.output.contains("initial commit"));

        let injected = tool
            .execute(json!({"action": "diff", "rev": "--output=/tmp/pwn"}))
            .await
            .expect("injected");
        assert!(!injected.success);

        // R16-GIT-N1: status must never refresh or mutate .git/index.
        let index_path = dir.path().join(".git/index");
        let index_before = std::fs::read(&index_path).expect("read index before");
        // Touch hello.txt to make index stat-stale, then run git_inspect status.
        std::fs::write(dir.path().join("hello.txt"), "line1\n").expect("restore content");
        let st_ro = tool.execute(json!({"action": "status"})).await.expect("status ro");
        assert!(st_ro.success, "{:?}", st_ro.error);
        let index_after = std::fs::read(&index_path).expect("read index after");
        assert_eq!(
            index_before, index_after,
            "git_inspect status must not mutate .git/index"
        );

        // R16-GIT-N2: default show must stay unambiguous even when a file named `HEAD` exists.
        std::fs::write(dir.path().join("HEAD"), "not a ref\n").expect("write HEAD file");
        let show_default = tool
            .execute(json!({"action": "show", "stat": true}))
            .await
            .expect("show");
        assert!(show_default.success, "{:?}", show_default.error);
        assert!(show_default.output.contains("initial commit"));
    }
}
