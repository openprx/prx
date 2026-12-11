//! Approved local dependency manifest precheck and isolated scratch preparation (`AUTO-06`).
//!
//! Enforces zero network downloads, zero remote URLs, zero system/global package mutations,
//! and RAII cleanup of `<workspace_dir>/tmp/dep-prep-<uuid>` on any preparation failure.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::Config;
use crate::runtime::shell_process::{ShellProcessAdapter, ShellProcessRequest};

const MAX_VERSION_FILE_BYTES: u64 = 64 * 1024;

/// Single item from an approved local dependency manifest (`AUTO-06`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovedDepItem {
    pub name: String,
    pub required_version: String,
    #[serde(default)]
    pub probe_path: Option<String>,
    #[serde(default)]
    pub probe_kind: Option<String>,
    #[serde(default)]
    pub approved_local_source_dir: Option<String>,
}

/// Classification outcome for a dependency manifest check (`AUTO-06`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepCheckStatus {
    Present,
    Missing,
    VersionMismatch,
    UnapprovedSource,
}

impl DepCheckStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Missing => "missing",
            Self::VersionMismatch => "version_mismatch",
            Self::UnapprovedSource => "unapproved_source",
        }
    }
}

/// Per-item precheck report row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepItemCheckResult {
    pub name: String,
    pub required_version: String,
    pub status: DepCheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Aggregate report returned by `dep_precheck`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepPrecheckReport {
    pub total: usize,
    pub present_count: usize,
    pub missing_count: usize,
    pub version_mismatch_count: usize,
    pub unapproved_count: usize,
    pub all_ready: bool,
    pub items: Vec<DepItemCheckResult>,
}

/// Aggregate report returned by `dep_prepare_isolated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepPrepareReport {
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolated_dir: Option<String>,
    pub scratch_cleaned: bool,
    pub staged_items: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// RAII guard that removes its scratch directory on drop unless explicitly committed.
struct ScratchDirGuard {
    path: PathBuf,
    committed: bool,
}

impl ScratchDirGuard {
    fn create(workspace_dir: &Path) -> Result<Self> {
        let base_tmp = workspace_dir.join("tmp");
        fs::create_dir_all(&base_tmp)
            .with_context(|| format!("Failed to create workspace tmp dir: {}", base_tmp.display()))?;
        let scratch_path = base_tmp.join(format!("dep-prep-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&scratch_path)
            .with_context(|| format!("Failed to create isolated scratch dir: {}", scratch_path.display()))?;
        Ok(Self {
            path: scratch_path,
            committed: false,
        })
    }

    fn commit(mut self) -> PathBuf {
        self.committed = true;
        self.path.clone()
    }
}

impl Drop for ScratchDirGuard {
    fn drop(&mut self) {
        if !self.committed && self.path.exists() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn contains_unapproved_remote_or_injection(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("git://")
        || lower.starts_with("ssh://")
        || lower.starts_with("ftp://")
        || lower.starts_with("file://")
        || lower.starts_with("git@")
        || lower.contains("://")
    {
        return true;
    }
    trimmed
        .chars()
        .any(|ch| matches!(ch, ';' | '|' | '&' | '$' | '`' | '\n' | '\r' | '\0'))
}

fn has_parent_traversal(path_str: &str) -> bool {
    Path::new(path_str)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
}

fn safe_dep_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !has_parent_traversal(trimmed)
        && !contains_unapproved_remote_or_injection(trimmed)
}

fn resolve_local_path(workspace_dir: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || contains_unapproved_remote_or_injection(trimmed) || has_parent_traversal(trimmed) {
        return None;
    }
    let candidate = Path::new(trimmed);
    if candidate.is_absolute() {
        Some(candidate.to_path_buf())
    } else {
        Some(workspace_dir.join(candidate))
    }
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_file() && fs::metadata(path).is_ok_and(|m| (m.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "exe" | "cmd" | "bat" | "ps1"))
}

fn looks_like_binary_or_script(path: &Path) -> bool {
    use std::io::Read as _;
    if is_executable_file(path) {
        return true;
    }
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut bytes = Vec::with_capacity(512);
    if file.take(512).read_to_end(&mut bytes).is_err() {
        return false;
    }
    bytes.contains(&0) || bytes.starts_with(b"#!")
}

fn extract_version_token(raw: &str) -> Option<String> {
    for line in raw.lines() {
        for word in line.split_whitespace() {
            let trimmed = word
                .trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | ';' | '"' | '\'' | ':'))
                .trim_start_matches('v')
                .trim_start_matches('V');
            let mut chars = trimmed.chars();
            let Some(first) = chars.next() else {
                continue;
            };
            if !first.is_ascii_digit() || !trimmed.contains('.') {
                continue;
            }
            let prefix: String = trimmed
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
                .collect();
            let clean = prefix.trim_end_matches(['.', '-', '+']);
            if clean
                .split('.')
                .take(2)
                .all(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit()))
            {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn shell_single_quote(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    if s.contains('\0') || s.contains('\n') || s.contains('\r') {
        return None;
    }
    Some(format!("'{}'", s.replace('\'', "'\\''")))
}

async fn probe_executable_version(config: &Config, exec_path: &Path, req: &str) -> Result<String> {
    if req.is_empty() || req == "*" || req.eq_ignore_ascii_case("present") || req.eq_ignore_ascii_case("any") {
        return Ok("present".to_string());
    }
    let Some(quoted) = shell_single_quote(exec_path) else {
        anyhow::bail!("non-UTF8 executable path cannot be probed: {}", exec_path.display());
    };
    let adapter = ShellProcessAdapter::from_config_filtered(config)?;
    let mut last_out = String::new();
    for flag in ["--version", "-V", "version"] {
        let cmd = format!("{quoted} {flag}");
        if let Ok(out) = adapter
            .execute_joined(ShellProcessRequest {
                command: &cmd,
                workspace_dir: &config.workspace_dir,
                timeout: Some(Duration::from_secs(3)),
                cancellation: None,
            })
            .await
        {
            let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim());
            if let Some(ver) = extract_version_token(&combined) {
                return Ok(ver);
            }
            if !combined.trim().is_empty() {
                last_out = combined.trim().lines().next().unwrap_or_default().trim().to_string();
            }
        }
    }
    if !last_out.is_empty() {
        Ok(last_out)
    } else {
        Ok("present".to_string())
    }
}

fn version_satisfies_requirement(detected: &str, req: &str) -> bool {
    if req.is_empty() || req == "*" || req.eq_ignore_ascii_case("present") || req.eq_ignore_ascii_case("any") {
        return true;
    }
    if detected == req {
        return true;
    }
    detected
        .strip_prefix(req)
        .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('-') || rest.starts_with('+'))
}

fn read_detected_version(path: &Path) -> Result<Option<String>> {
    let version_file = if path.is_dir() {
        let v_file = path.join("VERSION");
        if v_file.is_file() {
            v_file
        } else {
            let m_file = path.join("manifest.json");
            if m_file.is_file() {
                m_file
            } else {
                return Ok(Some("present".to_string()));
            }
        }
    } else if path.is_file() {
        path.to_path_buf()
    } else {
        return Ok(None);
    };

    let meta = fs::metadata(&version_file)?;
    if meta.len() > MAX_VERSION_FILE_BYTES {
        anyhow::bail!("version manifest exceeds 64 KiB limit: {}", version_file.display());
    }
    let raw = fs::read_to_string(&version_file)?;
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(ver) = val.get("version").and_then(serde_json::Value::as_str)
    {
        return Ok(Some(ver.trim().to_string()));
    }
    for line in trimmed.lines() {
        let clean = line.trim();
        if let Some(rest) = clean.strip_prefix("version") {
            let rest = rest.trim_start();
            if let Some(after_eq) = rest.strip_prefix('=').or_else(|| rest.strip_prefix(':')) {
                let unquoted = after_eq
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .trim_end_matches(',');
                if !unquoted.is_empty() {
                    return Ok(Some(unquoted.to_string()));
                }
            }
        }
    }
    Ok(Some(trimmed.to_string()))
}

/// Precheck an approved local dependency manifest or tool list without mutating any directory (`AUTO-06`).
pub async fn precheck_dependencies(config: &Config, items: &[ApprovedDepItem]) -> DepPrecheckReport {
    let workspace_dir = &config.workspace_dir;
    let mut results = Vec::with_capacity(items.len());
    let mut present_count = 0usize;
    let mut missing_count = 0usize;
    let mut version_mismatch_count = 0usize;
    let mut unapproved_count = 0usize;

    for item in items {
        let req = item.required_version.trim().to_string();
        let kind_lower = item
            .probe_kind
            .as_deref()
            .map(|k| k.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let force_manifest = matches!(kind_lower.as_str(), "manifest" | "file" | "version_file");
        let force_executable = matches!(kind_lower.as_str(), "binary" | "executable" | "tool" | "command");

        let bad_source = !safe_dep_name(&item.name)
            || contains_unapproved_remote_or_injection(&req)
            || item
                .probe_path
                .as_deref()
                .is_some_and(|p| contains_unapproved_remote_or_injection(p) || has_parent_traversal(p))
            || item
                .approved_local_source_dir
                .as_deref()
                .is_some_and(|s| contains_unapproved_remote_or_injection(s) || has_parent_traversal(s));

        if bad_source {
            unapproved_count += 1;
            results.push(DepItemCheckResult {
                name: item.name.clone(),
                required_version: req,
                status: DepCheckStatus::UnapprovedSource,
                detected_version: None,
                reason: Some("remote URL, path traversal, or unapproved source syntax rejected".to_string()),
            });
            continue;
        }

        let probe_target = if let Some(ref raw_probe) = item.probe_path {
            let Some(resolved) = resolve_local_path(workspace_dir, raw_probe) else {
                unapproved_count += 1;
                results.push(DepItemCheckResult {
                    name: item.name.clone(),
                    required_version: req,
                    status: DepCheckStatus::UnapprovedSource,
                    detected_version: None,
                    reason: Some("invalid probe_path".to_string()),
                });
                continue;
            };
            resolved
        } else if !force_manifest {
            match which::which(item.name.trim()) {
                Ok(found_bin) => found_bin,
                Err(_) => {
                    missing_count += 1;
                    results.push(DepItemCheckResult {
                        name: item.name.clone(),
                        required_version: req,
                        status: DepCheckStatus::Missing,
                        detected_version: None,
                        reason: Some(format!(
                            "executable '{}' not found on local PATH (and probe_path not configured)",
                            item.name.trim()
                        )),
                    });
                    continue;
                }
            }
        } else {
            missing_count += 1;
            results.push(DepItemCheckResult {
                name: item.name.clone(),
                required_version: req,
                status: DepCheckStatus::Missing,
                detected_version: None,
                reason: Some("probe_path not configured for manifest dependency".to_string()),
            });
            continue;
        };

        if !probe_target.exists() {
            missing_count += 1;
            results.push(DepItemCheckResult {
                name: item.name.clone(),
                required_version: req,
                status: DepCheckStatus::Missing,
                detected_version: None,
                reason: Some(format!("missing at {}", probe_target.display())),
            });
            continue;
        }

        let treat_as_executable = !force_manifest
            && probe_target.is_file()
            && (force_executable || looks_like_binary_or_script(&probe_target));

        let detected_res = if treat_as_executable {
            probe_executable_version(config, &probe_target, &req).await.map(Some)
        } else {
            read_detected_version(&probe_target)
        };

        match detected_res {
            Ok(Some(detected)) => {
                if version_satisfies_requirement(&detected, &req) {
                    present_count += 1;
                    results.push(DepItemCheckResult {
                        name: item.name.clone(),
                        required_version: req,
                        status: DepCheckStatus::Present,
                        detected_version: Some(detected),
                        reason: None,
                    });
                } else {
                    version_mismatch_count += 1;
                    results.push(DepItemCheckResult {
                        name: item.name.clone(),
                        required_version: req.clone(),
                        status: DepCheckStatus::VersionMismatch,
                        detected_version: Some(detected.clone()),
                        reason: Some(format!("expected version '{req}', found '{detected}'")),
                    });
                }
            }
            Ok(None) => {
                missing_count += 1;
                results.push(DepItemCheckResult {
                    name: item.name.clone(),
                    required_version: req,
                    status: DepCheckStatus::Missing,
                    detected_version: None,
                    reason: Some("probe target missing".to_string()),
                });
            }
            Err(err) => {
                version_mismatch_count += 1;
                results.push(DepItemCheckResult {
                    name: item.name.clone(),
                    required_version: req,
                    status: DepCheckStatus::VersionMismatch,
                    detected_version: None,
                    reason: Some(format!("probe unreadable or invalid version format: {err}")),
                });
            }
        }
    }

    let total = results.len();
    let all_ready = total == present_count;
    DepPrecheckReport {
        total,
        present_count,
        missing_count,
        version_mismatch_count,
        unapproved_count,
        all_ready,
        items: results,
    }
}

fn copy_dir_flat_or_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry_res in fs::read_dir(src)? {
        let entry = entry_res?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            anyhow::bail!(
                "symlink inside local dependency source rejected: {}",
                entry.path().display()
            );
        }
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_flat_or_recursive(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn is_forbidden_prep_command(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    for token in [
        "curl ",
        "wget ",
        "http://",
        "https://",
        "git://",
        "pip install",
        "pip3 install",
        "npm install",
        "pnpm add",
        "cargo install",
        "brew ",
        "apt ",
        "apt-get ",
        "apk ",
        "yum ",
        "sudo ",
    ] {
        if lower.contains(token) {
            return true;
        }
    }
    false
}

/// Stage approved local dependency artifacts inside an isolated scratch directory
/// `<workspace_dir>/tmp/dep-prep-<uuid>`. If any step fails, the RAII guard deletes the
/// entire scratch directory and leaves external directories 100% untouched (`AUTO-06`).
pub async fn prepare_isolated_dependencies(
    config: &Config,
    items: &[ApprovedDepItem],
    verify_command: Option<&str>,
) -> Result<DepPrepareReport> {
    if items.is_empty() {
        return Ok(DepPrepareReport {
            success: false,
            isolated_dir: None,
            scratch_cleaned: true,
            staged_items: Vec::new(),
            error: Some("dep_prepare_isolated: manifest items must not be empty".to_string()),
        });
    }
    if let Some(cmd) = verify_command
        && is_forbidden_prep_command(cmd)
    {
        return Ok(DepPrepareReport {
            success: false,
            isolated_dir: None,
            scratch_cleaned: true,
            staged_items: Vec::new(),
            error: Some("unapproved_source: network or global package command prohibited".to_string()),
        });
    }

    let guard = ScratchDirGuard::create(&config.workspace_dir)?;
    let scratch_snapshot_path = guard.path.clone();
    let mut staged_items = Vec::with_capacity(items.len());

    let stage_res: Result<()> = (|| {
        for item in items {
            if !safe_dep_name(&item.name) || contains_unapproved_remote_or_injection(&item.required_version) {
                anyhow::bail!("unapproved_source: invalid dependency name or version '{}'", item.name);
            }
            let Some(ref raw_src) = item.approved_local_source_dir else {
                anyhow::bail!(
                    "unapproved_source: missing approved_local_source_dir for '{}'",
                    item.name
                );
            };
            let Some(src_dir) = resolve_local_path(&config.workspace_dir, raw_src) else {
                anyhow::bail!(
                    "unapproved_source: rejected source path '{raw_src}' for '{}'",
                    item.name
                );
            };
            if !src_dir.is_dir() {
                anyhow::bail!(
                    "dependency_source_missing: '{}' not found at {}",
                    item.name,
                    src_dir.display()
                );
            }
            let detected = read_detected_version(&src_dir)?.unwrap_or_default();
            let req = item.required_version.trim();
            if !req.is_empty() && req != "*" && detected != req {
                anyhow::bail!(
                    "version_mismatch: '{}' required '{}', local source has '{detected}'",
                    item.name,
                    req
                );
            }
            let dst_dir = guard.path.join(item.name.trim());
            copy_dir_flat_or_recursive(&src_dir, &dst_dir)?;
            staged_items.push(item.name.trim().to_string());
        }
        Ok(())
    })();

    if let Err(err) = stage_res {
        drop(guard);
        return Ok(DepPrepareReport {
            success: false,
            isolated_dir: None,
            scratch_cleaned: !scratch_snapshot_path.exists(),
            staged_items: Vec::new(),
            error: Some(err.to_string()),
        });
    }

    if let Some(cmd) = verify_command.map(str::trim).filter(|s| !s.is_empty()) {
        let adapter = ShellProcessAdapter::from_config_filtered(config)?;
        let exec_res = adapter
            .execute_joined(ShellProcessRequest {
                command: cmd,
                workspace_dir: &guard.path,
                timeout: Some(Duration::from_secs(30)),
                cancellation: None,
            })
            .await;
        match exec_res {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let msg = format!(
                    "isolated_verify_failed: status={} stderr={}",
                    out.status,
                    out.stderr.trim()
                );
                drop(guard);
                return Ok(DepPrepareReport {
                    success: false,
                    isolated_dir: None,
                    scratch_cleaned: !scratch_snapshot_path.exists(),
                    staged_items: Vec::new(),
                    error: Some(msg),
                });
            }
            Err(err) => {
                let msg = format!("isolated_verify_error: {err}");
                drop(guard);
                return Ok(DepPrepareReport {
                    success: false,
                    isolated_dir: None,
                    scratch_cleaned: !scratch_snapshot_path.exists(),
                    staged_items: Vec::new(),
                    error: Some(msg),
                });
            }
        }
    }

    let committed_path = guard.commit();
    Ok(DepPrepareReport {
        success: true,
        isolated_dir: Some(committed_path.display().to_string()),
        scratch_cleaned: false,
        staged_items,
        error: None,
    })
}
