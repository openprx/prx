//! Durable storage for MCP usage counters in `<workspace_dir>/memory/mcp-usage.json`.
//!
//! Counting is strictly best-effort and fail-open: a missing, symlinked,
//! oversized, or corrupt file never refuses, delays, or fails an MCP request.
//! Every unexpected failure logs one warning (without file contents) and falls
//! back to empty counters on load or skips the write on save.

use super::usage::{Class, ServerUsage, Stats};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Filename inside `<workspace_dir>/memory/`.
pub(super) const USAGE_FILENAME: &str = "mcp-usage.json";

/// Current on-disk schema version.
pub(super) const PERSIST_VERSION: u32 = 1;

/// Maximum accepted file size on load (1 MiB).
const MAX_USAGE_FILE_BYTES: usize = 1024 * 1024;

/// Monotonic per-process suffix for sibling temp files (`mcp-usage.json.tmp.<pid>.<seq>`).
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Serialized form of [`Stats`], matching the JSON field names of `mcp_call status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct PersistedStats {
    #[serde(default)]
    calls: u64,
    #[serde(default)]
    ok: u64,
    #[serde(default)]
    tool_error: u64,
    #[serde(default)]
    protocol_error: u64,
    #[serde(default)]
    transport_error: u64,
    #[serde(default)]
    cancelled: u64,
    #[serde(default)]
    input_required: u64,
    #[serde(default)]
    task: u64,
    #[serde(default)]
    total_ms: u64,
    #[serde(default)]
    last_used_at: Option<DateTime<Utc>>,
}

impl PersistedStats {
    pub(super) fn from_stats(stats: &Stats) -> Self {
        Self {
            calls: stats.calls,
            ok: stats.class_count(Class::Ok),
            tool_error: stats.class_count(Class::ToolError),
            protocol_error: stats.class_count(Class::ProtocolError),
            transport_error: stats.class_count(Class::TransportError),
            cancelled: stats.class_count(Class::Cancelled),
            input_required: stats.class_count(Class::InputRequired),
            task: stats.class_count(Class::Task),
            total_ms: stats.total_ms,
            last_used_at: stats.last_used_at,
        }
    }

    pub(super) const fn into_stats(self) -> Stats {
        Stats::from_counts(
            self.calls,
            [
                self.ok,
                self.tool_error,
                self.protocol_error,
                self.transport_error,
                self.cancelled,
                self.input_required,
                self.task,
            ],
            self.total_ms,
            self.last_used_at,
        )
    }
}

/// Serialized form of [`ServerUsage`]. Carries only counts, names, timestamps,
/// protocol labels, and 12-hex session hashes — never arguments, results, or secrets.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct PersistedServerUsage {
    #[serde(default)]
    connects: u64,
    #[serde(default)]
    last_protocol: Option<String>,
    #[serde(default)]
    last_session: Option<String>,
    #[serde(default)]
    listen_opens: u64,
    #[serde(default)]
    late_responses: u64,
    #[serde(default)]
    background_polls: u64,
    #[serde(default)]
    notifications_in: BTreeMap<String, u64>,
    #[serde(default)]
    methods: BTreeMap<String, PersistedStats>,
    #[serde(default)]
    tools: BTreeMap<String, PersistedStats>,
    #[serde(default)]
    unlisted: PersistedStats,
    #[serde(default)]
    listed: BTreeSet<String>,
}

impl PersistedServerUsage {
    pub(super) fn from_usage(usage: &ServerUsage) -> Self {
        Self {
            connects: usage.connects,
            last_protocol: usage.last_protocol.clone(),
            last_session: usage.last_session.clone(),
            listen_opens: usage.listen_opens,
            late_responses: usage.late_responses,
            background_polls: usage.background_polls,
            notifications_in: usage.notifications_in.clone(),
            methods: usage
                .methods
                .iter()
                .map(|(method, stats)| (method.clone(), PersistedStats::from_stats(stats)))
                .collect(),
            tools: usage
                .tools
                .iter()
                .map(|(tool, stats)| (tool.clone(), PersistedStats::from_stats(stats)))
                .collect(),
            unlisted: PersistedStats::from_stats(&usage.unlisted),
            listed: usage.listed.clone(),
        }
    }

    pub(super) fn into_usage(self) -> ServerUsage {
        ServerUsage {
            connects: self.connects,
            last_protocol: self.last_protocol,
            last_session: self.last_session,
            listen_opens: self.listen_opens,
            late_responses: self.late_responses,
            background_polls: self.background_polls,
            notifications_in: self.notifications_in,
            methods: self
                .methods
                .into_iter()
                .map(|(method, stats)| (method, stats.into_stats()))
                .collect(),
            tools: self
                .tools
                .into_iter()
                .map(|(tool, stats)| (tool, stats.into_stats()))
                .collect(),
            unlisted: self.unlisted.into_stats(),
            listed: self.listed,
        }
    }
}

/// Top-level versioned snapshot persisted to `<workspace_dir>/memory/mcp-usage.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PersistedUsage {
    pub(super) version: u32,
    pub(super) since: DateTime<Utc>,
    #[serde(default)]
    pub(super) servers: BTreeMap<String, PersistedServerUsage>,
}

/// Return `<workspace_dir>/memory/mcp-usage.json`.
pub(super) fn usage_file_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("memory").join(USAGE_FILENAME)
}

/// Check that `path` is not a symlink. Returns `Ok(true)` if it exists and is
/// not a symlink, `Ok(false)` if it does not exist, and `Err` if it is a
/// symlink or could not be inspected.
fn check_not_symlink(path: &Path) -> Result<bool, &'static str> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err("symlink is not permitted"),
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("metadata inspection failed"),
    }
}

/// Check that `path`, if it exists, is a regular non-symlink file.
fn check_regular_if_present(path: &Path) -> Result<(), &'static str> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err("symlink is not permitted"),
        Ok(meta) if !meta.file_type().is_file() => Err("path is not a regular file"),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("metadata inspection failed"),
    }
}

/// Check that `dir`, if it exists, is a real non-symlink directory.
fn check_real_dir_if_present(dir: &Path) -> Result<bool, &'static str> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => Err("symlink is not permitted"),
        Ok(meta) if !meta.file_type().is_dir() => Err("path is not a directory"),
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("metadata inspection failed"),
    }
}

/// Load persisted MCP usage from `path`.
///
/// Missing files return `None` without warning. Symlinked directories/files,
/// non-regular files, oversized files (> 1 MiB), unsupported schema versions,
/// and corrupt JSON log one warning (without file contents) and return `None`.
pub(super) fn read_usage(path: &Path) -> Option<PersistedUsage> {
    let Some(parent) = path.parent() else {
        return None;
    };
    match check_real_dir_if_present(parent) {
        Ok(false) => return None,
        Ok(true) => {}
        Err(reason) => {
            tracing::warn!(
                path = %parent.display(),
                reason = reason,
                "refusing to read MCP usage directory; starting from zero counters"
            );
            return None;
        }
    }
    match check_not_symlink(path) {
        Ok(false) => return None,
        Ok(true) => {}
        Err(reason) => {
            tracing::warn!(
                path = %path.display(),
                reason = reason,
                "refusing to read MCP usage file; starting from zero counters"
            );
            return None;
        }
    }

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        #[cfg(unix)]
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
            tracing::warn!(
                path = %path.display(),
                "MCP usage file is a symlink; starting from zero counters"
            );
            return None;
        }
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "failed to open MCP usage file; starting from zero counters"
            );
            return None;
        }
    };

    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "failed to stat MCP usage file; starting from zero counters"
            );
            return None;
        }
    };
    if !metadata.is_file() {
        tracing::warn!(
            path = %path.display(),
            "MCP usage path is not a regular file; starting from zero counters"
        );
        return None;
    }

    let read_limit = u64::try_from(MAX_USAGE_FILE_BYTES.saturating_add(1)).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    if let Err(error) = file.take(read_limit).read_to_end(&mut bytes) {
        tracing::warn!(
            path = %path.display(),
            error = %error,
            "failed to read MCP usage file; starting from zero counters"
        );
        return None;
    }
    if bytes.len() > MAX_USAGE_FILE_BYTES {
        tracing::warn!(
            path = %path.display(),
            max_bytes = MAX_USAGE_FILE_BYTES,
            "MCP usage file exceeds size limit; starting from zero counters"
        );
        return None;
    }

    let parsed: PersistedUsage = match serde_json::from_slice(&bytes) {
        Ok(parsed) => parsed,
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                line = error.line(),
                column = error.column(),
                kind = ?error.classify(),
                "MCP usage file contains invalid JSON; starting from zero counters"
            );
            return None;
        }
    };
    if parsed.version != PERSIST_VERSION {
        tracing::warn!(
            path = %path.display(),
            version = parsed.version,
            expected = PERSIST_VERSION,
            "MCP usage file has unsupported version; starting from zero counters"
        );
        return None;
    }

    Some(parsed)
}

/// Atomically persist `data` to `path` via a sibling `0600` temp file and rename.
///
/// Refuses symlinks on both the `memory/` directory and `mcp-usage.json`.
/// Returns `true` on success and `false` on any I/O or safety failure (after
/// logging a warning). Never blocks or fails an MCP request.
pub(super) fn write_usage(path: &Path, data: &PersistedUsage) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if let Err(reason) = check_real_dir_if_present(parent) {
        tracing::warn!(
            path = %parent.display(),
            reason = reason,
            "refusing to write MCP usage directory"
        );
        return false;
    }
    if let Err(reason) = check_regular_if_present(path) {
        tracing::warn!(
            path = %path.display(),
            reason = reason,
            "refusing to write MCP usage file"
        );
        return false;
    }

    if let Err(error) = crate::util::create_private_dir_all(parent) {
        tracing::warn!(
            path = %parent.display(),
            error = %error,
            "failed to create MCP usage directory"
        );
        return false;
    }

    if let Err(reason) = check_real_dir_if_present(parent) {
        tracing::warn!(
            path = %parent.display(),
            reason = reason,
            "refusing to write MCP usage directory"
        );
        return false;
    }
    if let Err(reason) = check_regular_if_present(path) {
        tracing::warn!(
            path = %path.display(),
            reason = reason,
            "refusing to write MCP usage file"
        );
        return false;
    }

    let mut payload = match serde_json::to_vec_pretty(data) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "failed to serialize MCP usage counters"
            );
            return false;
        }
    };
    payload.push(b'\n');

    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("{USAGE_FILENAME}.tmp.{}.{seq}", std::process::id());
    let tmp_path = parent.join(tmp_name);

    let write_result = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(&tmp_path)?;
        file.write_all(&payload)?;
        file.flush()?;
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        tracing::warn!(
            path = %tmp_path.display(),
            error = %error,
            "failed to write temporary MCP usage file"
        );
        return false;
    }

    if let Err(reason) = check_real_dir_if_present(parent) {
        let _ = std::fs::remove_file(&tmp_path);
        tracing::warn!(
            path = %parent.display(),
            reason = reason,
            "refusing to replace MCP usage file in symlinked directory"
        );
        return false;
    }
    if let Err(reason) = check_regular_if_present(path) {
        let _ = std::fs::remove_file(&tmp_path);
        tracing::warn!(
            path = %path.display(),
            reason = reason,
            "refusing to replace symlinked MCP usage file"
        );
        return false;
    }

    if let Err(error) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        tracing::warn!(
            path = %path.display(),
            error = %error,
            "failed to atomically replace MCP usage file"
        );
        return false;
    }

    true
}
