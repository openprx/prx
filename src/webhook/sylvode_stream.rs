//! Native Sylvode Server-Sent Events (SSE) stream connector, durable cursor and
//! deduplication store, project-key routing, and idempotent delegated action
//! writeback.
//!
//! Wire contract (`SV-52`, frozen against `sylvode.bot_event.v1` and
//! `sylvode.delegated_event.v2`):
//! - Bot stream: `GET <base_url>/api/v1/bot/events/stream`
//! - User OAuth stream: `GET <base_url>/api/v1/oauth/events/stream?spec=v2`
//! - Headers: `Authorization: Bearer <token>`, optional
//!   `X-Sylvode-Mcp-Surface: <surface>`, and optional `Last-Event-ID: <cursor>`.
//!   Tokens are never placed in query parameters.
//! - Frames: `event: sv.event` (with `id:` cursor), `event: sv.control`
//!   (`resync_required`, `lagged`, `revoked`, `reauth`), and `: keep-alive`
//!   comments.
//! - Idempotent action writeback: `POST <base_url>/api/v1/oauth/actions/execute`
//!   with `Authorization: Bearer <token>` and `Idempotency-Key: <key>`.

use crate::config::{SylvodeConnectorConfig, SylvodeStreamMode};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use fs2::FileExt as _;
use futures_util::StreamExt as _;
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::io::{Read as _, Write as _};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Canonical bot event types defined by the frozen Sylvode wire contract.
pub const CANONICAL_BOT_EVENT_TYPES: &[&str] = &[
    "task.assigned",
    "task.status_changed",
    "comment.mentioned",
    "notification.created",
    "approval.requested",
    "approval.resolved",
    "form.record_submitted",
    "alert.triggered",
    "ai.input_required",
];

/// Wire spec identifier for bot stream events.
pub const SPEC_BOT_EVENT_V1: &str = "sylvode.bot_event.v1";

/// Wire spec identifier for user OAuth delegated stream events.
pub const SPEC_DELEGATED_EVENT_V2: &str = "sylvode.delegated_event.v2";

/// Canonical delegated actions accepted by `POST /api/v1/oauth/actions/execute`.
pub const DELEGATED_ACTION_APPROVE_DRAFT: &str = "approve_draft";
pub const DELEGATED_ACTION_REJECT_DRAFT: &str = "reject_draft";
pub const DELEGATED_ACTION_TRANSITION_RECORD: &str = "transition_record";
pub const DELEGATED_ACTION_SUBMIT_TASK_INPUT: &str = "submit_task_input";

/// Maximum number of recent `event.id` values retained per connector for
/// idempotent deduplication across reconnects and process restarts.
pub const MAX_DEDUP_EVENT_IDS: usize = 2_048;

/// Maximum buffered size (in bytes) of a single SSE frame before failing closed.
const MAX_SSE_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Maximum size (in bytes) of the on-disk cursor state file.
const MAX_CURSOR_STATE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum size (in bytes) read from an action writeback response body.
const MAX_ACTION_RESPONSE_BYTES: usize = 1024 * 1024;

/// Schema version written into `sylvode-cursors.json`.
const CURSOR_STATE_SCHEMA_VERSION: u32 = 1;

/// Default initial reconnect delay when a server does not send `Retry-After`.
const DEFAULT_INITIAL_RECONNECT_BACKOFF: Duration = Duration::from_secs(1);

/// Default maximum reconnect delay cap.
const DEFAULT_MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(60);

/// Hard upper bound applied to server-supplied `Retry-After` delays.
const MAX_HONORED_RETRY_AFTER: Duration = Duration::from_secs(300);

/// Default connect timeout for outbound Sylvode HTTP requests.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Default request timeout for short action writeback calls.
const DEFAULT_ACTION_TIMEOUT: Duration = Duration::from_secs(30);

const HEADER_MCP_SURFACE: &str = "x-sylvode-mcp-surface";
const HEADER_LAST_EVENT_ID: &str = "last-event-id";
const HEADER_IDEMPOTENCY_KEY: &str = "idempotency-key";

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

// ── Wire Contract Types ──────────────────────────────────────────

/// Project metadata embedded in a Sylvode `sv.event` payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SylvodeProjectRef {
    pub id: String,
    pub key: String,
    pub name: String,
}

/// Actor metadata embedded in a Sylvode `sv.event` payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SylvodeActorRef {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// Deserialized payload of an `event: sv.event` SSE frame (`sylvode.bot_event.v1`
/// or `sylvode.delegated_event.v2`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SylvodeEventFrame {
    pub spec: String,
    pub id: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub occurred_at: String,
    pub workspace_id: String,
    #[serde(default)]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub project: Option<SylvodeProjectRef>,
    #[serde(default)]
    pub actor: Option<SylvodeActorRef>,
    #[serde(default)]
    pub subject: serde_json::Value,
    #[serde(default)]
    pub action_token: Option<String>,
    /// Additional version-specific fields preserved across minor schema extensions.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl std::fmt::Debug for SylvodeEventFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SylvodeEventFrame")
            .field("spec", &self.spec)
            .field("event_type", &self.event_type)
            .field("occurred_at", &self.occurred_at)
            .field("workspace_id", &self.workspace_id)
            .field("bot_id", &self.bot_id)
            .field("user_id", &self.user_id)
            .field("project", &self.project)
            .field("actor", &self.actor)
            .field("has_action_token", &self.action_token.is_some())
            .finish_non_exhaustive()
    }
}

/// Control frame directive carried by `event: sv.control`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SylvodeControlType {
    /// Initial handshake frame emitted on OAuth v2 streams with initial cursor metadata.
    Hello,
    /// Server cursor expired or is invalid; client clears cursor and resyncs.
    ResyncRequired,
    /// Server dropped intermediate events; client may continue or trigger catch-up.
    Lagged,
    /// Token was revoked; client stops reconnecting.
    Revoked,
    /// Re-authentication is required; client stops reconnecting.
    Reauth,
    /// Forward-compatible fallback for unrecognized non-terminal control frames.
    #[serde(other)]
    Unknown,
}

impl SylvodeControlType {
    /// Static label safe for structured telemetry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hello => "hello",
            Self::ResyncRequired => "resync_required",
            Self::Lagged => "lagged",
            Self::Revoked => "revoked",
            Self::Reauth => "reauth",
            Self::Unknown => "unknown",
        }
    }
}

/// Deserialized payload of an `event: sv.control` SSE frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SylvodeControlFrame {
    #[serde(rename = "type")]
    pub control_type: SylvodeControlType,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub retry_after_secs: Option<u64>,
}

/// Delivered `sv.event` enriched with its SSE cursor and resolved local PRX
/// project identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SylvodeRoutedEvent {
    /// SSE frame `id:` cursor (falls back to `event.id` if `id:` was omitted).
    pub cursor_id: String,
    /// Local PRX `project_id` resolved from `project_routes` via `event.project.key`.
    pub local_project_id: Option<String>,
    /// Deserialized event payload.
    pub event: SylvodeEventFrame,
}

/// Item yielded to the stream consumer callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SylvodeStreamItem {
    Event(Box<SylvodeRoutedEvent>),
    Control(SylvodeControlFrame),
}

/// Clean stop condition returned by [`SylvodeStreamClient::run`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SylvodeStreamStopReason {
    /// Caller cancelled the provided `CancellationToken`.
    Cancelled,
    /// Server emitted a terminal control frame (`revoked` or `reauth`).
    ControlStop(SylvodeControlType),
    /// Server rejected authentication with HTTP 401 or 403.
    AuthRejected(u16),
}

/// Request payload for idempotent `delegated_event.v2` action writeback
/// (`POST /api/v1/oauth/actions/execute`).
///
/// Matches Sylvode's frozen `#[serde(deny_unknown_fields)]` contract:
/// `{"action_token": "sva1...", "action": "approve_draft | reject_draft | transition_record | submit_task_input", "payload": {...}}`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegatedActionRequest {
    pub action_token: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

impl std::fmt::Debug for DelegatedActionRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DelegatedActionRequest")
            .field("action_token", &"[REDACTED]")
            .field("action", &self.action)
            .field("has_payload", &self.payload.is_some())
            .finish()
    }
}

/// Non-2xx HTTP failure returned by [`SylvodeStreamClient::execute_delegated_action`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("sylvode delegated action failed with HTTP {status_code}")]
pub struct DelegatedActionHttpError {
    pub status_code: u16,
}

impl DelegatedActionHttpError {
    /// Whether the HTTP status represents a terminal 4xx client/token rejection
    /// (excluding 408 Request Timeout and 429 Too Many Requests).
    #[must_use]
    pub const fn is_terminal_client_error(self) -> bool {
        self.status_code >= 400 && self.status_code < 500 && self.status_code != 408 && self.status_code != 429
    }
}

/// Structured response returned by [`SylvodeStreamClient::execute_delegated_action`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegatedActionResponse {
    pub status_code: u16,
    pub body: serde_json::Value,
}

// ── Durable Cursor & Dedup Store ─────────────────────────────────

/// Per-connector persisted cursor and bounded deduplication ring.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorCursorState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_id: Option<String>,
    #[serde(default)]
    pub recent_event_ids: VecDeque<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CursorStateFile {
    #[serde(default = "default_cursor_state_version")]
    version: u32,
    #[serde(default)]
    connectors: BTreeMap<String, ConnectorCursorState>,
}

const fn default_cursor_state_version() -> u32 {
    CURSOR_STATE_SCHEMA_VERSION
}

impl Default for CursorStateFile {
    fn default() -> Self {
        Self {
            version: CURSOR_STATE_SCHEMA_VERSION,
            connectors: BTreeMap::new(),
        }
    }
}

/// File-backed durable cursor and bounded deduplication store living at
/// `<workspace_dir>/state/sylvode-cursors.json`.
///
/// Concurrency and crash safety are enforced via an exclusive `fs2` lock file,
/// `O_NOFOLLOW` + `0o600` file opens on Unix, `sync_all()`, and atomic rename.
#[derive(Debug, Clone)]
pub struct SylvodeCursorStore {
    state_path: PathBuf,
    lock_path: PathBuf,
    max_dedup_ids: usize,
}

impl SylvodeCursorStore {
    /// Construct a cursor store rooted under `<workspace_dir>/state/sylvode-cursors.json`.
    #[must_use]
    pub fn new(workspace_dir: impl AsRef<Path>) -> Self {
        Self::with_capacity(workspace_dir, MAX_DEDUP_EVENT_IDS)
    }

    /// Construct a cursor store with an explicit bounded deduplication ring size.
    #[must_use]
    pub fn with_capacity(workspace_dir: impl AsRef<Path>, max_dedup_ids: usize) -> Self {
        let state_dir = workspace_dir.as_ref().join("state");
        Self {
            state_path: state_dir.join("sylvode-cursors.json"),
            lock_path: state_dir.join("sylvode-cursors.lock"),
            max_dedup_ids: max_dedup_ids.max(1),
        }
    }

    /// Path to the persisted JSON state file.
    #[must_use]
    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    /// Read the persisted `Last-Event-ID` cursor for `connector_id`, if any.
    pub fn last_event_id(&self, connector_id: &str) -> Result<Option<String>> {
        self.with_lock(|state| {
            Ok((
                false,
                state
                    .connectors
                    .get(connector_id)
                    .and_then(|entry| entry.last_event_id.clone()),
            ))
        })
    }

    /// Return whether `event_id` is already present in `connector_id`'s bounded
    /// deduplication ring.
    pub fn is_duplicate(&self, connector_id: &str, event_id: &str) -> Result<bool> {
        let trimmed = event_id.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        self.with_lock(|state| {
            let duplicate = state
                .connectors
                .get(connector_id)
                .is_some_and(|entry| entry.recent_event_ids.iter().any(|existing| existing == trimmed));
            Ok((false, duplicate))
        })
    }

    /// Atomically persist `cursor_id` and record `event_id` in the bounded
    /// deduplication ring for `connector_id`.
    ///
    /// Returns `Ok(true)` when the event was newly recorded, or `Ok(false)` when
    /// `event_id` was already present.
    pub fn record_handled_event(&self, connector_id: &str, cursor_id: Option<&str>, event_id: &str) -> Result<bool> {
        let connector = normalize_connector_id(connector_id)?;
        let normalized_event_id = event_id.trim();
        if normalized_event_id.is_empty() {
            bail!("sylvode event id must not be empty");
        }
        let next_cursor = cursor_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(normalized_event_id);
        let cap = self.max_dedup_ids;

        self.with_lock(|state| {
            let entry = state.connectors.entry(connector.to_string()).or_default();
            if entry
                .recent_event_ids
                .iter()
                .any(|existing| existing == normalized_event_id)
            {
                return Ok((false, false));
            }
            entry.recent_event_ids.push_back(normalized_event_id.to_string());
            while entry.recent_event_ids.len() > cap {
                let _ = entry.recent_event_ids.pop_front();
            }
            entry.last_event_id = Some(next_cursor.to_string());
            Ok((true, true))
        })
    }

    /// Clear `last_event_id` for `connector_id` (used on `sv.control`
    /// `resync_required`) while preserving `recent_event_ids` so already-handled
    /// events remain deduplicated during resync replay.
    pub fn clear_cursor(&self, connector_id: &str) -> Result<()> {
        let connector = normalize_connector_id(connector_id)?;
        self.with_lock(|state| {
            let Some(entry) = state.connectors.get_mut(connector) else {
                return Ok((false, ()));
            };
            if entry.last_event_id.take().is_some() {
                Ok((true, ()))
            } else {
                Ok((false, ()))
            }
        })
    }

    fn with_lock<T>(&self, f: impl FnOnce(&mut CursorStateFile) -> Result<(bool, T)>) -> Result<T> {
        let parent = self
            .state_path
            .parent()
            .context("sylvode cursor store path is missing parent directory")?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create sylvode state directory {}", parent.display()))?;

        let lock_file = open_lock_file(&self.lock_path)?;
        lock_file
            .lock_exclusive()
            .with_context(|| format!("failed to acquire exclusive lock {}", self.lock_path.display()))?;

        let outcome = (|| -> Result<T> {
            let mut state = read_cursor_state_file(&self.state_path)?;
            let (dirty, value) = f(&mut state)?;
            if dirty {
                write_cursor_state_atomic(&self.state_path, &state)?;
            }
            Ok(value)
        })();

        let _ = lock_file.unlock();
        outcome
    }
}

fn normalize_connector_id(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("sylvode connector_id must not be empty");
    }
    Ok(trimmed)
}

fn open_lock_file(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options
        .open(path)
        .with_context(|| format!("failed to open sylvode cursor lock file {}", path.display()))
}

fn read_cursor_state_file(path: &Path) -> Result<CursorStateFile> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(CursorStateFile::default()),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to open sylvode cursor state {}", path.display()));
        }
    };

    let metadata = file
        .metadata()
        .with_context(|| format!("failed to stat sylvode cursor state {}", path.display()))?;
    if !metadata.is_file() {
        bail!("sylvode cursor state {} must be a regular file", path.display());
    }
    let max_bytes = u64::try_from(MAX_CURSOR_STATE_BYTES).unwrap_or(u64::MAX);
    if metadata.len() > max_bytes {
        bail!("sylvode cursor state exceeds maximum size of {MAX_CURSOR_STATE_BYTES} bytes");
    }

    let mut raw = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut raw)
        .with_context(|| format!("failed to read sylvode cursor state {}", path.display()))?;
    if raw.len() > MAX_CURSOR_STATE_BYTES {
        bail!("sylvode cursor state exceeds maximum size of {MAX_CURSOR_STATE_BYTES} bytes");
    }
    if raw.is_empty() {
        return Ok(CursorStateFile::default());
    }
    serde_json::from_slice(&raw)
        .map_err(|error| anyhow::anyhow!("sylvode cursor state JSON is malformed: {:?}", error.classify()))
}

fn write_cursor_state_atomic(path: &Path, state: &CursorStateFile) -> Result<()> {
    let parent = path
        .parent()
        .context("sylvode cursor state path is missing parent directory")?;
    let payload = serde_json::to_vec_pretty(state).context("failed to serialize sylvode cursor state")?;
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("sylvode-cursors.json.tmp.{}.{seq}", std::process::id());
    let tmp_path = parent.join(tmp_name);

    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = options
        .open(&tmp_path)
        .with_context(|| format!("failed to create temporary cursor state {}", tmp_path.display()))?;
    let write_res = file
        .write_all(&payload)
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(error).with_context(|| format!("failed to flush temporary cursor state {}", tmp_path.display()));
    }

    if let Err(error) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(error)
            .with_context(|| format!("failed to atomically replace sylvode cursor state {}", path.display()));
    }
    Ok(())
}

// ── Incremental SSE Frame Parser ─────────────────────────────────

/// Raw parsed Server-Sent Events frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSseFrame {
    pub id: Option<String>,
    pub event: Option<String>,
    pub data: String,
    pub retry_ms: Option<u64>,
}

/// Incremental WHATWG-compliant Server-Sent Events frame parser.
///
/// Handles arbitrary TCP chunk splits, `\n` and `\r\n` endings, multi-line
/// `data:` blocks, and `: keep-alive` comments within a strict byte ceiling.
#[derive(Debug, Default)]
pub struct SseFrameParser {
    line_buf: Vec<u8>,
    event: Option<String>,
    id: Option<String>,
    retry_ms: Option<u64>,
    data_lines: Vec<String>,
    frame_bytes: usize,
    has_data: bool,
}

impl SseFrameParser {
    /// Create a fresh parser with empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk of bytes from the HTTP response body and collect any
    /// completed SSE frames.
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Result<Vec<RawSseFrame>> {
        let mut frames = Vec::new();
        for &byte in chunk {
            if byte == b'\n' {
                if self.line_buf.last() == Some(&b'\r') {
                    let _ = self.line_buf.pop();
                }
                let line = std::str::from_utf8(&self.line_buf)
                    .context("sylvode SSE stream produced invalid UTF-8")?
                    .to_string();
                self.line_buf.clear();
                if let Some(frame) = self.process_line(&line)? {
                    frames.push(frame);
                }
            } else {
                if self.line_buf.len() >= MAX_SSE_FRAME_BYTES {
                    bail!("sylvode SSE line exceeded maximum size of {MAX_SSE_FRAME_BYTES} bytes");
                }
                self.line_buf.push(byte);
            }
        }
        Ok(frames)
    }

    /// Flush a trailing unterminated frame on clean EOF if data was buffered.
    pub fn finish(&mut self) -> Result<Option<RawSseFrame>> {
        if !self.line_buf.is_empty() {
            if self.line_buf.last() == Some(&b'\r') {
                let _ = self.line_buf.pop();
            }
            let line = std::str::from_utf8(&self.line_buf)
                .context("sylvode SSE stream ended with invalid UTF-8")?
                .to_string();
            self.line_buf.clear();
            if let Some(frame) = self.process_line(&line)? {
                return Ok(Some(frame));
            }
        }
        Ok(self.dispatch_frame())
    }

    fn process_line(&mut self, line: &str) -> Result<Option<RawSseFrame>> {
        if line.is_empty() {
            return Ok(self.dispatch_frame());
        }
        // Comment lines (e.g. `: keep-alive`) are ignored cleanly.
        if line.starts_with(':') {
            return Ok(None);
        }

        let (field, raw_value) = match line.split_once(':') {
            Some((field, rest)) => (field, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (line, ""),
        };

        self.frame_bytes = self.frame_bytes.saturating_add(line.len());
        if self.frame_bytes > MAX_SSE_FRAME_BYTES {
            bail!("sylvode SSE frame exceeded maximum size of {MAX_SSE_FRAME_BYTES} bytes");
        }

        match field {
            "event" => {
                self.event = Some(raw_value.to_string());
            }
            "data" => {
                self.has_data = true;
                self.data_lines.push(raw_value.to_string());
            }
            "id" => {
                if !raw_value.contains('\0') {
                    self.id = Some(raw_value.to_string());
                }
            }
            "retry" => {
                if let Ok(ms) = raw_value.trim().parse::<u64>() {
                    self.retry_ms = Some(ms);
                }
            }
            _ => {}
        }
        Ok(None)
    }

    fn dispatch_frame(&mut self) -> Option<RawSseFrame> {
        let event = self.event.take();
        let id = self.id.take();
        let retry_ms = self.retry_ms.take();
        let has_data = self.has_data;
        self.has_data = false;
        self.frame_bytes = 0;

        if !has_data {
            self.data_lines.clear();
            return None;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        Some(RawSseFrame {
            id,
            event,
            data,
            retry_ms,
        })
    }
}

// ── SSE Stream & Action Client ───────────────────────────────────

/// Reconnect backoff bounds for [`SylvodeStreamClient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SylvodeBackoffConfig {
    pub initial: Duration,
    pub max: Duration,
}

impl Default for SylvodeBackoffConfig {
    fn default() -> Self {
        Self {
            initial: DEFAULT_INITIAL_RECONNECT_BACKOFF,
            max: DEFAULT_MAX_RECONNECT_BACKOFF,
        }
    }
}

/// Native Sylvode SSE stream and delegated action writeback client.
pub struct SylvodeStreamClient {
    config: SylvodeConnectorConfig,
    base_url: reqwest::Url,
    bearer_token: Zeroizing<String>,
    http: reqwest::Client,
    cursor_store: SylvodeCursorStore,
    backoff: SylvodeBackoffConfig,
}

impl std::fmt::Debug for SylvodeStreamClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SylvodeStreamClient")
            .field("connector_id", &self.config.connector_id)
            .field("mode", &self.config.mode)
            .field("mcp_surface", &self.config.mcp_surface)
            .field("bearer_token", &"[REDACTED]")
            .field("has_custom_ca", &self.config.ca_cert_path.is_some())
            .finish_non_exhaustive()
    }
}

impl SylvodeStreamClient {
    /// Construct a new Sylvode SSE connector client using default backoff settings.
    pub fn new(
        config: SylvodeConnectorConfig,
        bearer_token: impl Into<String>,
        cursor_store: SylvodeCursorStore,
    ) -> Result<Self> {
        Self::with_backoff(config, bearer_token, cursor_store, SylvodeBackoffConfig::default())
    }

    /// Construct a new Sylvode SSE connector client with explicit reconnect
    /// backoff settings.
    pub fn with_backoff(
        config: SylvodeConnectorConfig,
        bearer_token: impl Into<String>,
        cursor_store: SylvodeCursorStore,
        backoff: SylvodeBackoffConfig,
    ) -> Result<Self> {
        let _ = normalize_connector_id(&config.connector_id)?;
        let token = Zeroizing::new(bearer_token.into().trim().to_string());
        if token.is_empty() {
            bail!("sylvode bearer token must not be empty");
        }
        let raw_base_url = config
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .context("webhook.sylvode.base_url must be configured")?;
        let base_url = validate_sylvode_base_url(raw_base_url)?;
        let http = build_sylvode_http_client(config.ca_cert_path.as_deref())?;

        Ok(Self {
            config,
            base_url,
            bearer_token: token,
            http,
            cursor_store,
            backoff,
        })
    }

    /// Build the canonical SSE stream URL for this connector's mode and filters.
    ///
    /// Never places bearer credentials in query parameters.
    pub fn stream_url(&self) -> Result<reqwest::Url> {
        let mut url = self.base_url.clone();
        let endpoint = match self.config.mode {
            SylvodeStreamMode::Bot => "api/v1/bot/events/stream",
            SylvodeStreamMode::OAuth => "api/v1/oauth/events/stream",
        };
        append_endpoint_path(&mut url, endpoint)?;
        url.set_query(None);
        {
            let mut pairs = url.query_pairs_mut();
            if self.config.mode == SylvodeStreamMode::OAuth {
                pairs.append_pair("spec", "v2");
            }
            let event_types: Vec<&str> = self
                .config
                .types
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .collect();
            if !event_types.is_empty() {
                pairs.append_pair("types", &event_types.join(","));
            }
            if let Some(project_id) = self
                .config
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                pairs.append_pair("project_id", project_id);
            }
            if let Some(project_key) = self
                .config
                .project_key
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                pairs.append_pair("project_key", project_key);
            }
        }
        if url.query().is_some_and(str::is_empty) {
            url.set_query(None);
        }
        Ok(url)
    }

    /// Build the canonical idempotent action writeback URL
    /// (`POST <base_url>/api/v1/oauth/actions/execute`).
    pub fn action_execute_url(&self) -> Result<reqwest::Url> {
        let mut url = self.base_url.clone();
        append_endpoint_path(&mut url, "api/v1/oauth/actions/execute")?;
        url.set_query(None);
        Ok(url)
    }

    /// Resolve a local PRX `project_id` from `config.project_routes` using
    /// `event.project.key` (exact match first, then ASCII case-insensitive).
    #[must_use]
    pub fn resolve_local_project_id(&self, event: &SylvodeEventFrame) -> Option<String> {
        let project_key = event.project.as_ref()?.key.trim();
        if project_key.is_empty() {
            return None;
        }
        if let Some(mapped) = self.config.project_routes.get(project_key) {
            let trimmed = mapped.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        self.config
            .project_routes
            .iter()
            .find(|(key, _)| key.trim().eq_ignore_ascii_case(project_key))
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    /// Borrow the durable cursor store backing this client.
    #[must_use]
    pub const fn cursor_store(&self) -> &SylvodeCursorStore {
        &self.cursor_store
    }

    /// Execute an idempotent `delegated_event.v2` action writeback via
    /// `POST /api/v1/oauth/actions/execute`.
    pub async fn execute_delegated_action(
        &self,
        idempotency_key: &str,
        request: &DelegatedActionRequest,
    ) -> Result<DelegatedActionResponse> {
        let trimmed_key = idempotency_key.trim();
        if trimmed_key.is_empty() {
            bail!("sylvode action Idempotency-Key must not be empty");
        }
        if request.action_token.trim().is_empty() {
            bail!("sylvode action_token must not be empty");
        }
        if request.action.trim().is_empty() {
            bail!("sylvode action must not be empty");
        }

        let url = self.action_execute_url()?;
        let mut headers = self.base_auth_headers(None)?;
        let idempotency_header = HeaderValue::from_str(trimmed_key)
            .map_err(|_| anyhow::anyhow!("invalid Idempotency-Key HTTP header value"))?;
        headers.insert(HeaderName::from_static(HEADER_IDEMPOTENCY_KEY), idempotency_header);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let response = self
            .http
            .post(url)
            .headers(headers)
            .timeout(DEFAULT_ACTION_TIMEOUT)
            .json(request)
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("sylvode delegated action request failed")?;

        let status = response.status();
        let body_bytes = read_bounded_response_body(response, MAX_ACTION_RESPONSE_BYTES).await?;
        let parsed_body = if body_bytes.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice(&body_bytes).unwrap_or_else(|_| serde_json::json!({ "raw_bytes": body_bytes.len() }))
        };

        if !status.is_success() {
            return Err(DelegatedActionHttpError {
                status_code: status.as_u16(),
            }
            .into());
        }

        Ok(DelegatedActionResponse {
            status_code: status.as_u16(),
            body: parsed_body,
        })
    }

    /// Run the persistent SSE stream loop until `cancel` triggers, the server
    /// issues a terminal `revoked`/`reauth` control frame, authentication is
    /// rejected (HTTP 401/403), or `on_item` returns an error.
    pub async fn run<F, Fut>(&self, cancel: CancellationToken, mut on_item: F) -> Result<SylvodeStreamStopReason>
    where
        F: FnMut(SylvodeStreamItem) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let connector_id = normalize_connector_id(&self.config.connector_id)?.to_string();
        let stream_url = self.stream_url()?;
        let mut current_backoff = self.backoff.initial;

        loop {
            if cancel.is_cancelled() {
                return Ok(SylvodeStreamStopReason::Cancelled);
            }

            let last_event_id = self.cursor_store.last_event_id(&connector_id)?;
            let headers = self.base_auth_headers(last_event_id.as_deref())?;

            let response = tokio::select! {
                () = cancel.cancelled() => return Ok(SylvodeStreamStopReason::Cancelled),
                res = self.http.get(stream_url.clone()).headers(headers).send() => res,
            };

            let response = match response {
                Ok(resp) => resp,
                Err(error) => {
                    let clean_error = error.without_url();
                    tracing::warn!(
                        connector_id = %connector_id,
                        retry_delay_ms = current_backoff.as_millis(),
                        is_timeout = clean_error.is_timeout(),
                        is_connect = clean_error.is_connect(),
                        "sylvode SSE connect failed; scheduling reconnect"
                    );
                    if !sleep_or_cancel(current_backoff, &cancel).await {
                        return Ok(SylvodeStreamStopReason::Cancelled);
                    }
                    current_backoff = next_backoff(current_backoff, self.backoff.max);
                    continue;
                }
            };

            let status = response.status();
            let status_code = status.as_u16();
            if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                tracing::warn!(
                    connector_id = %connector_id,
                    status_code,
                    "sylvode SSE stream rejected credentials; stopping connector"
                );
                return Ok(SylvodeStreamStopReason::AuthRejected(status_code));
            }
            if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
                let wait = parse_retry_after(response.headers())
                    .map(|delay| delay.min(MAX_HONORED_RETRY_AFTER))
                    .unwrap_or(current_backoff);
                tracing::warn!(
                    connector_id = %connector_id,
                    status_code,
                    retry_delay_ms = wait.as_millis(),
                    "sylvode SSE stream throttled or unavailable; honoring backoff"
                );
                if !sleep_or_cancel(wait, &cancel).await {
                    return Ok(SylvodeStreamStopReason::Cancelled);
                }
                current_backoff = next_backoff(current_backoff, self.backoff.max);
                continue;
            }
            if !status.is_success() {
                tracing::warn!(
                    connector_id = %connector_id,
                    status_code,
                    retry_delay_ms = current_backoff.as_millis(),
                    "sylvode SSE stream returned unexpected HTTP status; scheduling reconnect"
                );
                if !sleep_or_cancel(current_backoff, &cancel).await {
                    return Ok(SylvodeStreamStopReason::Cancelled);
                }
                current_backoff = next_backoff(current_backoff, self.backoff.max);
                continue;
            }

            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            if !content_type.starts_with("text/event-stream") {
                if content_type.starts_with("application/json")
                    && let Ok(body_bytes) = response.bytes().await
                    && let Ok(envelope) = serde_json::from_slice::<serde_json::Value>(
                        body_bytes.get(..body_bytes.len().min(4096)).unwrap_or(&body_bytes),
                    )
                    && let Some(envelope_code) = envelope
                        .get("code")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|v| u16::try_from(v).ok())
                    && (envelope_code == 401 || envelope_code == 403)
                {
                    tracing::warn!(
                        connector_id = %connector_id,
                        http_status = status_code,
                        envelope_code,
                        "sylvode SSE stream rejected auth inside JSON envelope; stopping connector"
                    );
                    return Ok(SylvodeStreamStopReason::AuthRejected(envelope_code));
                }
                tracing::warn!(
                    connector_id = %connector_id,
                    status_code,
                    retry_delay_ms = current_backoff.as_millis(),
                    "sylvode SSE stream returned non-event-stream response; scheduling reconnect"
                );
                if !sleep_or_cancel(current_backoff, &cancel).await {
                    return Ok(SylvodeStreamStopReason::Cancelled);
                }
                current_backoff = next_backoff(current_backoff, self.backoff.max);
                continue;
            }

            // Connected cleanly; reset exponential backoff.
            current_backoff = self.backoff.initial;
            tracing::info!(
                connector_id = %connector_id,
                resumed = last_event_id.is_some(),
                "sylvode SSE stream connected"
            );

            match self
                .consume_response_stream(&connector_id, response, &cancel, &mut on_item)
                .await?
            {
                StreamExit::Cancelled => return Ok(SylvodeStreamStopReason::Cancelled),
                StreamExit::TerminalControl(control) => {
                    return Ok(SylvodeStreamStopReason::ControlStop(control));
                }
                StreamExit::Reconnect { wait } => {
                    let delay = wait.unwrap_or(current_backoff);
                    if !delay.is_zero() && !sleep_or_cancel(delay, &cancel).await {
                        return Ok(SylvodeStreamStopReason::Cancelled);
                    }
                    if wait.is_none() {
                        current_backoff = next_backoff(current_backoff, self.backoff.max);
                    }
                }
            }
        }
    }

    async fn consume_response_stream<F, Fut>(
        &self,
        connector_id: &str,
        response: reqwest::Response,
        cancel: &CancellationToken,
        on_item: &mut F,
    ) -> Result<StreamExit>
    where
        F: FnMut(SylvodeStreamItem) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let mut parser = SseFrameParser::new();
        let mut body = response.bytes_stream();
        let mut server_retry_hint: Option<Duration> = None;

        loop {
            let next_chunk = tokio::select! {
                () = cancel.cancelled() => return Ok(StreamExit::Cancelled),
                chunk = body.next() => chunk,
            };

            match next_chunk {
                Some(Ok(bytes)) => {
                    let frames = parser.push_chunk(&bytes)?;
                    for frame in frames {
                        if let Some(retry_ms) = frame.retry_ms {
                            server_retry_hint = Some(Duration::from_millis(retry_ms).min(MAX_HONORED_RETRY_AFTER));
                        }
                        if let Some(exit) = self.handle_raw_frame(connector_id, frame, on_item).await? {
                            return Ok(exit);
                        }
                    }
                }
                Some(Err(error)) => {
                    let clean_error = error.without_url();
                    tracing::warn!(
                        connector_id = %connector_id,
                        is_timeout = clean_error.is_timeout(),
                        is_body = clean_error.is_body(),
                        "sylvode SSE stream interrupted; reconnecting"
                    );
                    return Ok(StreamExit::Reconnect {
                        wait: server_retry_hint,
                    });
                }
                None => {
                    if let Some(frame) = parser.finish()?
                        && let Some(exit) = self.handle_raw_frame(connector_id, frame, on_item).await?
                    {
                        return Ok(exit);
                    }
                    tracing::debug!(
                        connector_id = %connector_id,
                        "sylvode SSE stream closed by peer; reconnecting"
                    );
                    return Ok(StreamExit::Reconnect {
                        wait: server_retry_hint,
                    });
                }
            }
        }
    }

    async fn handle_raw_frame<F, Fut>(
        &self,
        connector_id: &str,
        frame: RawSseFrame,
        on_item: &mut F,
    ) -> Result<Option<StreamExit>>
    where
        F: FnMut(SylvodeStreamItem) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let event_name = frame.event.as_deref().unwrap_or("sv.event").trim();
        match event_name {
            "sv.event" | "message" => {
                let parsed: SylvodeEventFrame = serde_json::from_str(&frame.data)
                    .map_err(|error| anyhow::anyhow!("malformed sylvode sv.event payload: {:?}", error.classify()))?;
                if parsed.spec != SPEC_BOT_EVENT_V1 && parsed.spec != SPEC_DELEGATED_EVENT_V2 {
                    bail!("unsupported sylvode event spec '{}'", parsed.spec.escape_default());
                }
                if parsed.id.trim().is_empty() {
                    bail!("sylvode sv.event payload is missing non-empty id");
                }
                if self.cursor_store.is_duplicate(connector_id, &parsed.id)? {
                    tracing::debug!(
                        connector_id = %connector_id,
                        event_type = %parsed.event_type,
                        dedup_hit = true,
                        "skipping duplicate sylvode event"
                    );
                    return Ok(None);
                }

                let cursor_id = frame
                    .id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or(parsed.id.as_str())
                    .to_string();
                let local_project_id = self.resolve_local_project_id(&parsed);
                let routed = SylvodeRoutedEvent {
                    cursor_id: cursor_id.clone(),
                    local_project_id,
                    event: parsed,
                };
                let event_id = routed.event.id.clone();
                on_item(SylvodeStreamItem::Event(Box::new(routed))).await?;
                let _ = self
                    .cursor_store
                    .record_handled_event(connector_id, Some(&cursor_id), &event_id)?;
                Ok(None)
            }
            "sv.control" => {
                let control: SylvodeControlFrame = serde_json::from_str(&frame.data)
                    .map_err(|error| anyhow::anyhow!("malformed sylvode sv.control payload: {:?}", error.classify()))?;
                tracing::info!(
                    connector_id = %connector_id,
                    control_type = control.control_type.as_str(),
                    "received sylvode stream control frame"
                );
                match control.control_type {
                    SylvodeControlType::ResyncRequired => {
                        self.cursor_store.clear_cursor(connector_id)?;
                        let wait = control
                            .retry_after_secs
                            .map(|secs| Duration::from_secs(secs).min(MAX_HONORED_RETRY_AFTER));
                        on_item(SylvodeStreamItem::Control(control)).await?;
                        Ok(Some(StreamExit::Reconnect { wait }))
                    }
                    SylvodeControlType::Hello | SylvodeControlType::Lagged | SylvodeControlType::Unknown => {
                        on_item(SylvodeStreamItem::Control(control)).await?;
                        Ok(None)
                    }
                    SylvodeControlType::Revoked | SylvodeControlType::Reauth => {
                        let stop = control.control_type;
                        on_item(SylvodeStreamItem::Control(control)).await?;
                        Ok(Some(StreamExit::TerminalControl(stop)))
                    }
                }
            }
            other => {
                tracing::debug!(
                    connector_id = %connector_id,
                    sse_event_kind = %other.escape_default(),
                    "ignoring unrecognized sylvode SSE event type"
                );
                Ok(None)
            }
        }
    }

    fn base_auth_headers(&self, last_event_id: Option<&str>) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(reqwest::header::ACCEPT, HeaderValue::from_static("text/event-stream"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));

        let mut auth_val = HeaderValue::from_str(&format!("Bearer {}", self.bearer_token.as_str()))
            .map_err(|_| anyhow::anyhow!("sylvode bearer token is not a valid HTTP header value"))?;
        auth_val.set_sensitive(true);
        headers.insert(AUTHORIZATION, auth_val);

        let surface = self.config.mcp_surface.trim();
        if !surface.is_empty() {
            let surface_val = HeaderValue::from_str(surface)
                .map_err(|_| anyhow::anyhow!("webhook.sylvode.mcp_surface is not a valid HTTP header value"))?;
            headers.insert(HeaderName::from_static(HEADER_MCP_SURFACE), surface_val);
        }

        if let Some(cursor) = last_event_id.map(str::trim).filter(|value| !value.is_empty()) {
            let mut cursor_val = HeaderValue::from_str(cursor)
                .map_err(|_| anyhow::anyhow!("persisted Last-Event-ID is not a valid HTTP header value"))?;
            cursor_val.set_sensitive(true);
            headers.insert(HeaderName::from_static(HEADER_LAST_EVENT_ID), cursor_val);
        }

        Ok(headers)
    }
}

enum StreamExit {
    Cancelled,
    TerminalControl(SylvodeControlType),
    Reconnect { wait: Option<Duration> },
}

// ── HTTP / TLS / URL Helpers ─────────────────────────────────────

/// Validate `base_url` for the Sylvode connector.
///
/// Honors PRX's unrestricted-by-default Full autonomy rule: private WireGuard
/// (`10.72.*`), FluxPeer (`100.72.*`), LAN (`192.168.*`), and loopback endpoints
/// are permitted; only empty/non-HTTP URLs and unroutable unspecified or
/// multicast IP literals are refused.
fn validate_sylvode_base_url(raw: &str) -> Result<reqwest::Url> {
    if raw.chars().any(char::is_whitespace) {
        bail!("webhook.sylvode.base_url must not contain whitespace");
    }
    let parsed =
        reqwest::Url::parse(raw).map_err(|_| anyhow::anyhow!("webhook.sylvode.base_url is not a valid URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("webhook.sylvode.base_url must use http:// or https://");
    }
    let Some(host) = parsed.host_str().map(str::trim).filter(|value| !value.is_empty()) else {
        bail!("webhook.sylvode.base_url must include a host");
    };
    let unbracketed = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
    if let Ok(ip) = unbracketed.parse::<IpAddr>()
        && (ip.is_unspecified() || ip.is_multicast())
    {
        bail!("webhook.sylvode.base_url targets an unroutable host");
    }
    Ok(parsed)
}

fn append_endpoint_path(url: &mut reqwest::Url, endpoint: &str) -> Result<()> {
    let mut segments = url
        .path_segments_mut()
        .map_err(|()| anyhow::anyhow!("webhook.sylvode.base_url cannot be a base URL"))?;
    segments.pop_if_empty();
    for segment in endpoint.split('/').filter(|part| !part.is_empty()) {
        segments.push(segment);
    }
    Ok(())
}

/// Build the `reqwest` client for the Sylvode connector, honoring optional
/// `ca_cert_path` PEM root bundles and disabling redirects so bearer tokens
/// never cross origins.
fn build_sylvode_http_client(ca_cert_path: Option<&str>) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none());

    if let Some(path) = ca_cert_path.map(str::trim).filter(|value| !value.is_empty()) {
        let pem_bytes = crate::tools::mcp::read_ca_cert_pem_bytes(path)?;
        let certs = reqwest::Certificate::from_pem_bundle(&pem_bytes).map_err(|_| {
            anyhow::anyhow!("CA certificate bundle '{path}' is not valid PEM (certificate contents omitted)")
        })?;
        if certs.is_empty() {
            bail!("CA certificate bundle '{path}' contains no PEM certificates");
        }
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }

    builder
        .build()
        .map_err(|error| anyhow::anyhow!("failed to build sylvode HTTP client: {}", error.without_url()))
}

async fn read_bounded_response_body(mut response: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)
        .context("failed to read sylvode response body")?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            bail!("sylvode response body exceeded maximum size of {max_bytes} bytes");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Parse an HTTP `Retry-After` header (either integer delta-seconds or RFC 2822
/// HTTP-date).
pub fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let target = DateTime::parse_from_rfc2822(raw).ok()?.with_timezone(&Utc);
    let delta = target.signed_duration_since(Utc::now());
    let secs = u64::try_from(delta.num_seconds()).unwrap_or(0);
    Some(Duration::from_secs(secs))
}

fn next_backoff(current: Duration, max: Duration) -> Duration {
    if current.is_zero() {
        return Duration::from_millis(50).min(max);
    }
    current.saturating_mul(2).min(max)
}

async fn sleep_or_cancel(delay: Duration, cancel: &CancellationToken) -> bool {
    tokio::select! {
        () = cancel.cancelled() => false,
        () = tokio::time::sleep(delay) => true,
    }
}

// ── Tests ────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        request_line: String,
        headers: BTreeMap<String, String>,
        body: String,
    }

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> RecordedRequest {
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        reader
            .read_line(&mut request_line)
            .await
            .expect("test: read request line");
        let request_line = request_line.trim().to_string();

        let mut headers = BTreeMap::new();
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            let read = reader.read_line(&mut line).await.expect("test: read header line");
            if read == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                let key = name.trim().to_ascii_lowercase();
                let val = value.trim().to_string();
                if key == "content-length" {
                    content_length = val.parse::<usize>().unwrap_or(0).min(64 * 1024);
                }
                headers.insert(key, val);
            }
        }

        let mut body_bytes = vec![0_u8; content_length];
        if content_length > 0 {
            reader
                .read_exact(&mut body_bytes)
                .await
                .expect("test: read request body");
        }
        let body = String::from_utf8(body_bytes).expect("test: utf-8 body");
        RecordedRequest {
            request_line,
            headers,
            body,
        }
    }

    fn sample_event_json(spec: &str, id: &str, event_type: &str, project_key: Option<&str>) -> String {
        let project = project_key.map_or(serde_json::Value::Null, |key| {
            serde_json::json!({
                "id": "11111111-1111-4111-8111-111111111111",
                "key": key,
                "name": "OpenPRX"
            })
        });
        serde_json::json!({
            "spec": spec,
            "id": id,
            "type": event_type,
            "occurred_at": "2026-12-05T20:00:00Z",
            "workspace_id": "22222222-2222-4222-8222-222222222222",
            "bot_id": "33333333-3333-4333-8333-333333333333",
            "project": project,
            "actor": {
                "id": "44444444-4444-4444-8444-444444444444",
                "name": "PRXOperator"
            },
            "subject": {
                "task_id": "PRX-129"
            }
        })
        .to_string()
    }

    fn base_connector_config(base_url: String) -> SylvodeConnectorConfig {
        let mut routes = BTreeMap::new();
        routes.insert("PRX".to_string(), "proj-prx-local".to_string());
        SylvodeConnectorConfig {
            enabled: true,
            connector_id: "prx-bot-main".to_string(),
            base_url: Some(base_url),
            token: None,
            mode: SylvodeStreamMode::Bot,
            mcp_surface: "mcp_http".to_string(),
            ca_cert_path: None,
            types: vec!["task.assigned".to_string(), "approval.requested".to_string()],
            project_id: None,
            project_key: Some("PRX".to_string()),
            project_routes: routes,
            ramflux_channel: None,
            ramflux_conversation_id: None,
        }
    }

    #[test]
    fn stream_url_supports_bot_and_oauth_modes_without_token_query() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let store = SylvodeCursorStore::new(dir.path());
        let bot_cfg = base_connector_config("https://10.72.0.10:8443/sv/".to_string());
        let bot_client =
            SylvodeStreamClient::new(bot_cfg, "svb_secret_token", store.clone()).expect("test: bot client");
        let bot_url = bot_client.stream_url().expect("test: bot stream url");
        assert_eq!(bot_url.path(), "/sv/api/v1/bot/events/stream");
        let bot_query = bot_url.query().unwrap_or_default();
        assert!(
            bot_query.contains("types=task.assigned%2Capproval.requested"),
            "missing types query param: {bot_query}"
        );
        assert!(
            bot_query.contains("project_key=PRX"),
            "missing project_key query param: {bot_query}"
        );
        assert!(
            !bot_query.contains("token") && !bot_query.contains("svb_"),
            "token must never appear in query string: {bot_query}"
        );

        let mut oauth_cfg = base_connector_config("https://100.72.0.20".to_string());
        oauth_cfg.mode = SylvodeStreamMode::OAuth;
        oauth_cfg.project_id = Some("11111111-1111-4111-8111-111111111111".to_string());
        let oauth_client = SylvodeStreamClient::new(oauth_cfg, "sva_secret_token", store).expect("test: oauth client");
        let oauth_url = oauth_client.stream_url().expect("test: oauth stream url");
        assert_eq!(oauth_url.path(), "/api/v1/oauth/events/stream");
        let oauth_query = oauth_url.query().unwrap_or_default();
        assert!(
            oauth_query.contains("spec=v2"),
            "oauth stream must pass spec=v2: {oauth_query}"
        );
        assert!(
            oauth_query.contains("project_id=11111111-1111-4111-8111-111111111111"),
            "missing project_id query param: {oauth_query}"
        );
    }

    #[test]
    fn sse_parser_handles_chunk_splits_multiline_data_and_keepalive_comments() {
        let mut parser = SseFrameParser::new();
        let payload = concat!(
            ": keep-alive\r\n\r\n",
            "id: cur_001\r\n",
            "event: sv.event\r\n",
            "data: {\"part\":\r\n",
            "data: 1}\r\n\r\n",
            ": keep-alive\n\n"
        );
        let mut collected = Vec::new();
        for chunk in payload.as_bytes().chunks(7) {
            collected.extend(parser.push_chunk(chunk).expect("test: parse chunk"));
        }
        if let Some(tail) = parser.finish().expect("test: finish parser") {
            collected.push(tail);
        }
        assert_eq!(collected.len(), 1, "keep-alive comments must not yield frames");
        let frame = collected.first().expect("test: single frame");
        assert_eq!(frame.id.as_deref(), Some("cur_001"));
        assert_eq!(frame.event.as_deref(), Some("sv.event"));
        assert_eq!(frame.data, "{\"part\":\n1}");
    }

    #[test]
    fn cursor_store_persists_atomically_deduplicates_and_bounds_ring() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let store = SylvodeCursorStore::with_capacity(dir.path(), 3);

        assert!(
            store
                .record_handled_event("c1", Some("cur-1"), "evt-1")
                .expect("test: record 1")
        );
        assert!(
            !store
                .record_handled_event("c1", Some("cur-1"), "evt-1")
                .expect("test: duplicate 1"),
            "replayed event id must be deduplicated"
        );
        assert!(
            store
                .record_handled_event("c1", Some("cur-2"), "evt-2")
                .expect("test: record 2")
        );
        assert!(
            store
                .record_handled_event("c1", Some("cur-3"), "evt-3")
                .expect("test: record 3")
        );
        assert!(
            store
                .record_handled_event("c1", Some("cur-4"), "evt-4")
                .expect("test: record 4")
        );

        // Fresh store instance simulates a process restart.
        let reloaded = SylvodeCursorStore::with_capacity(dir.path(), 3);
        assert_eq!(
            reloaded.last_event_id("c1").expect("test: read last cursor").as_deref(),
            Some("cur-4")
        );
        assert!(
            !reloaded.is_duplicate("c1", "evt-1").expect("test: evicted check"),
            "oldest event should be evicted once ring capacity is exceeded"
        );
        assert!(
            reloaded.is_duplicate("c1", "evt-4").expect("test: retained check"),
            "recent event must survive restart"
        );

        reloaded.clear_cursor("c1").expect("test: clear cursor");
        assert_eq!(
            reloaded.last_event_id("c1").expect("test: cleared cursor"),
            None,
            "clear_cursor must drop Last-Event-ID"
        );
        assert!(
            reloaded.is_duplicate("c1", "evt-4").expect("test: dedup kept"),
            "clear_cursor must retain dedup history for resync safety"
        );
    }

    #[test]
    fn custom_ca_pem_loads_and_invalid_pem_fails_without_leaking_contents() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let store = SylvodeCursorStore::new(dir.path());

        let mut params = rcgen::CertificateParams::new(vec!["sylvode.local".to_string()]).expect("test: cert params");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key_pair = rcgen::KeyPair::generate().expect("test: key pair");
        let cert = params.self_signed(&key_pair).expect("test: self-signed cert");
        let ca_path = dir.path().join("sv-ca.pem");
        std::fs::write(&ca_path, cert.pem()).expect("test: write CA PEM");

        let mut cfg = base_connector_config("https://10.72.0.10:8443".to_string());
        cfg.ca_cert_path = Some(ca_path.to_string_lossy().into_owned());
        let client = SylvodeStreamClient::new(cfg.clone(), "svb_test_token", store.clone())
            .expect("test: valid CA PEM builds client");
        let debug_out = format!("{client:?}");
        assert!(
            !debug_out.contains("svb_test_token"),
            "Debug must redact bearer token: {debug_out}"
        );

        let sentinel = "SYLVODE_CA_SECRET_SENTINEL";
        let bad_ca = dir.path().join("bad-ca.pem");
        std::fs::write(&bad_ca, format!("not pem {sentinel}\n")).expect("test: write invalid CA");
        cfg.ca_cert_path = Some(bad_ca.to_string_lossy().into_owned());
        let err = SylvodeStreamClient::new(cfg, "svb_test_token", store)
            .expect_err("test: invalid CA PEM must fail")
            .to_string();
        assert!(!err.contains(sentinel), "CA error must never leak file contents: {err}");
    }

    #[tokio::test]
    async fn sse_loopback_handles_headers_routing_dedup_retry_after_resync_and_revoked() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: bind loopback sse server");
        let addr = listener.local_addr().expect("test: local addr");
        let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);

        let server = tokio::spawn(async move {
            // Attempt 1: HTTP 429 with Retry-After: 0 to verify backoff path without slow waits.
            let (mut s1, _) = listener.accept().await.expect("test: accept 1");
            let req1 = read_http_request(&mut s1).await;
            recorded.lock().await.push(req1);
            s1.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\n\r\n")
                .await
                .expect("test: write 429");
            drop(s1);

            // Attempt 2: Stream keep-alive + task.assigned + replayed duplicate + approval.requested, then EOF.
            let (mut s2, _) = listener.accept().await.expect("test: accept 2");
            let req2 = read_http_request(&mut s2).await;
            recorded.lock().await.push(req2);
            let evt1 = sample_event_json(SPEC_BOT_EVENT_V1, "evt-1", "task.assigned", Some("PRX"));
            let evt2 = sample_event_json(SPEC_BOT_EVENT_V1, "evt-2", "approval.requested", Some("PRX"));
            let body2 = format!(
                ": keep-alive\n\n\
                 id: sealed_cur_1\nevent: sv.event\ndata: {evt1}\n\n\
                 id: sealed_cur_1\nevent: sv.event\ndata: {evt1}\n\n\
                 id: sealed_cur_2\nevent: sv.event\ndata: {evt2}\n\n"
            );
            let resp2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body2}",
                body2.len()
            );
            s2.write_all(resp2.as_bytes()).await.expect("test: write stream 2");
            drop(s2);

            // Attempt 3: Client reconnects with Last-Event-ID: sealed_cur_2; server emits resync_required.
            let (mut s3, _) = listener.accept().await.expect("test: accept 3");
            let req3 = read_http_request(&mut s3).await;
            recorded.lock().await.push(req3);
            let body3 = "event: sv.control\ndata: {\"type\":\"resync_required\",\"reason\":\"cursor_expired\",\"retry_after_secs\":0}\n\n";
            let resp3 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body3}",
                body3.len()
            );
            s3.write_all(resp3.as_bytes()).await.expect("test: write stream 3");
            drop(s3);

            // Attempt 4: Client reconnects without Last-Event-ID; server replays evt-2 (deduped!) then sends revoked.
            let (mut s4, _) = listener.accept().await.expect("test: accept 4");
            let req4 = read_http_request(&mut s4).await;
            recorded.lock().await.push(req4);
            let body4 = format!(
                "id: sealed_cur_2\nevent: sv.event\ndata: {evt2}\n\n\
                 event: sv.control\ndata: {{\"type\":\"revoked\",\"reason\":\"token_rotated\"}}\n\n"
            );
            let resp4 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body4}",
                body4.len()
            );
            s4.write_all(resp4.as_bytes()).await.expect("test: write stream 4");
            drop(s4);
        });

        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let store = SylvodeCursorStore::new(dir.path());
        let cfg = base_connector_config(format!("http://{addr}"));
        let client = SylvodeStreamClient::with_backoff(
            cfg,
            "svb_live_loopback_token",
            store.clone(),
            SylvodeBackoffConfig {
                initial: Duration::from_millis(10),
                max: Duration::from_millis(50),
            },
        )
        .expect("test: stream client");

        let received: Arc<Mutex<Vec<SylvodeStreamItem>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        let cancel = CancellationToken::new();

        let stop = tokio::time::timeout(
            Duration::from_secs(5),
            client.run(cancel, move |item| {
                let sink = Arc::clone(&sink);
                async move {
                    sink.lock().await.push(item);
                    Ok(())
                }
            }),
        )
        .await
        .expect("test: stream run must complete within deadline")
        .expect("test: stream run result");

        assert_eq!(
            stop,
            SylvodeStreamStopReason::ControlStop(SylvodeControlType::Revoked),
            "revoked control frame must stop reconnect loop cleanly"
        );
        server.await.expect("test: mock server join");

        let reqs = requests.lock().await;
        assert_eq!(reqs.len(), 4, "expected 4 HTTP connections across retry/resync/revoked");
        for req in reqs.iter() {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer svb_live_loopback_token"),
                "every request must carry Authorization Bearer header"
            );
            assert_eq!(
                req.headers.get("x-sylvode-mcp-surface").map(String::as_str),
                Some("mcp_http"),
                "every request must carry X-Sylvode-Mcp-Surface header"
            );
            assert!(
                !req.request_line.contains("token="),
                "token must never be passed in query string: {}",
                req.request_line
            );
        }
        assert_eq!(
            reqs.get(2)
                .and_then(|req| req.headers.get("last-event-id"))
                .map(String::as_str),
            Some("sealed_cur_2"),
            "attempt 3 must send persisted Last-Event-ID"
        );
        assert_eq!(
            reqs.get(3).and_then(|req| req.headers.get("last-event-id")),
            None,
            "attempt 4 must omit Last-Event-ID after resync_required cleared cursor"
        );

        let items = received.lock().await;
        assert_eq!(
            items.len(),
            4,
            "expected 2 deduplicated events + resync_required + revoked, got {items:?}"
        );
        match items.first() {
            Some(SylvodeStreamItem::Event(routed)) => {
                assert_eq!(routed.event.id, "evt-1");
                assert_eq!(routed.event.event_type, "task.assigned");
                assert_eq!(routed.local_project_id.as_deref(), Some("proj-prx-local"));
                assert_eq!(routed.cursor_id, "sealed_cur_1");
            }
            other => panic!("expected first item to be routed task.assigned event, got {other:?}"),
        }
        match items.get(1) {
            Some(SylvodeStreamItem::Event(routed)) => {
                assert_eq!(routed.event.id, "evt-2");
                assert_eq!(routed.event.event_type, "approval.requested");
                assert_eq!(routed.local_project_id.as_deref(), Some("proj-prx-local"));
            }
            other => panic!("expected second item to be routed approval.requested event, got {other:?}"),
        }
        assert!(matches!(
            items.get(2),
            Some(SylvodeStreamItem::Control(SylvodeControlFrame {
                control_type: SylvodeControlType::ResyncRequired,
                ..
            }))
        ));
        assert!(matches!(
            items.get(3),
            Some(SylvodeStreamItem::Control(SylvodeControlFrame {
                control_type: SylvodeControlType::Revoked,
                ..
            }))
        ));

        // Verify dedup state survived the resync and persists on disk.
        let reloaded = SylvodeCursorStore::new(dir.path());
        assert!(
            reloaded
                .is_duplicate("prx-bot-main", "evt-2")
                .expect("test: persisted dedup"),
            "evt-2 must remain in durable dedup store"
        );
    }

    #[tokio::test]
    async fn execute_delegated_action_sends_idempotency_key_and_payload() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: bind loopback action server");
        let addr = listener.local_addr().expect("test: local addr");
        let captured: Arc<Mutex<Option<RecordedRequest>>> = Arc::new(Mutex::new(None));
        let captured_slot = Arc::clone(&captured);

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("test: accept action");
            let req = read_http_request(&mut socket).await;
            *captured_slot.lock().await = Some(req);
            let body = r#"{"ok":true,"action_id":"act-9001"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(resp.as_bytes())
                .await
                .expect("test: write action resp");
        });

        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let store = SylvodeCursorStore::new(dir.path());
        let mut cfg = base_connector_config(format!("http://{addr}"));
        cfg.mode = SylvodeStreamMode::OAuth;
        let client = SylvodeStreamClient::new(cfg, "sva_oauth_token", store).expect("test: oauth client");

        let action_req = DelegatedActionRequest {
            action_token: "sva1.secret_action_payload".to_string(),
            action: DELEGATED_ACTION_APPROVE_DRAFT.to_string(),
            payload: Some(serde_json::json!({ "comment": "Approved by PRX" })),
        };
        let debug_req = format!("{action_req:?}");
        assert!(
            !debug_req.contains("sva1.secret_action_payload"),
            "DelegatedActionRequest Debug must redact action_token: {debug_req}"
        );

        let resp = tokio::time::timeout(
            Duration::from_secs(5),
            client.execute_delegated_action("idem-key-42", &action_req),
        )
        .await
        .expect("test: action writeback deadline")
        .expect("test: action writeback succeeded");

        server.await.expect("test: action server join");

        assert_eq!(resp.status_code, 200);
        assert_eq!(
            resp.body.get("action_id").and_then(serde_json::Value::as_str),
            Some("act-9001")
        );

        let req = captured.lock().await.clone().expect("test: captured request");
        assert_eq!(req.request_line, "POST /api/v1/oauth/actions/execute HTTP/1.1");
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer sva_oauth_token")
        );
        assert_eq!(
            req.headers.get("idempotency-key").map(String::as_str),
            Some("idem-key-42")
        );
        let parsed_body: serde_json::Value = serde_json::from_str(&req.body).expect("test: parse json body");
        let obj = parsed_body.as_object().expect("test: json object body");
        assert_eq!(obj.len(), 3, "only action_token, action, payload allowed: {obj:?}");
        assert_eq!(
            obj.get("action_token").and_then(serde_json::Value::as_str),
            Some("sva1.secret_action_payload")
        );
        assert_eq!(
            obj.get("action").and_then(serde_json::Value::as_str),
            Some("approve_draft")
        );
        assert_eq!(
            obj.get("payload")
                .and_then(|value| value.get("comment"))
                .and_then(serde_json::Value::as_str),
            Some("Approved by PRX")
        );
        assert!(obj.get("decision").is_none(), "legacy decision field must not be sent");

        let bare_req = DelegatedActionRequest {
            action_token: "sva1.bare".to_string(),
            action: DELEGATED_ACTION_REJECT_DRAFT.to_string(),
            payload: None,
        };
        let bare_json = serde_json::to_value(&bare_req).expect("test: serialize bare req");
        assert!(
            bare_json.get("payload").is_none(),
            "payload: None should be omitted on the wire"
        );
    }

    #[test]
    fn actor_ref_defaults_handle_partial_or_null_actors_and_sva_svb_tokens() {
        for actor_json in [
            serde_json::Value::Null,
            serde_json::json!({}),
            serde_json::json!({ "id": "u-1" }),
            serde_json::json!({ "name": "Alice" }),
        ] {
            let raw = serde_json::json!({
                "spec": SPEC_DELEGATED_EVENT_V2,
                "id": "evt-actor-1",
                "type": "approval.requested",
                "occurred_at": "2026-12-07T12:00:00Z",
                "workspace_id": "22222222-2222-4222-8222-222222222222",
                "actor": actor_json,
                "subject": { "draft_id": "dr-1" },
                "action_token": "sva1.tok"
            });
            let frame: SylvodeEventFrame =
                serde_json::from_value(raw).expect("test: partial or null actor must deserialize cleanly");
            assert_eq!(frame.event_type, "approval.requested");
        }

        let hello: SylvodeControlFrame = serde_json::from_str(
            r#"{"cursor":"cur-hello","grant_id":"g-1","server_time":"2026-12-07T16:19:14Z","type":"hello","workspace_id":"w-1"}"#,
        )
        .expect("test: sv.control hello frame must deserialize cleanly");
        assert_eq!(hello.control_type, SylvodeControlType::Hello);
        assert_eq!(hello.cursor.as_deref(), Some("cur-hello"));

        let unknown: SylvodeControlFrame =
            serde_json::from_str(r#"{"type":"future_control_hint","extra":true}"#).expect("test: unknown control");
        assert_eq!(unknown.control_type, SylvodeControlType::Unknown);
    }
}
