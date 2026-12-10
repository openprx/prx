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
    bearer_token: parking_lot::RwLock<Zeroizing<String>>,
    refresh_token: parking_lot::RwLock<Option<Zeroizing<String>>>,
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
            bearer_token: parking_lot::RwLock::new(token),
            refresh_token: parking_lot::RwLock::new(None),
            http,
            cursor_store,
            backoff,
        })
    }

    /// Attach an optional OAuth 2.1 `refresh_token` for automatic silent renewal
    /// on `sv.control: reauth` or HTTP 401.
    #[must_use]
    pub fn with_refresh_token(self, refresh_token: Option<Zeroizing<String>>) -> Self {
        *self.refresh_token.write() = refresh_token.filter(|value| !value.trim().is_empty());
        self
    }

    /// Silently exchange the configured OAuth 2.1 `refresh_token` for a fresh
    /// access token (and optional rotated refresh token). Returns `true` when a
    /// new access token was installed.
    pub async fn try_refresh_oauth_token(&self) -> bool {
        if self.config.mode != SylvodeStreamMode::OAuth {
            return false;
        }
        let current_refresh = self.refresh_token.read().clone();
        let Some(rt) = current_refresh else {
            return false;
        };
        let mut token_url = self.base_url.clone();
        if append_endpoint_path(&mut token_url, "api/v1/oauth/token").is_err() {
            return false;
        }
        token_url.set_query(None);
        let client_id = self
            .config
            .oauth_client_id
            .as_deref()
            .unwrap_or(super::sylvode_oauth::DEFAULT_SYLVODE_OAUTH_CLIENT_ID);
        let resource =
            super::sylvode_oauth::default_oauth_resource(&self.base_url, self.config.oauth_resource.as_deref());
        match super::sylvode_oauth::exchange_refresh_token(&self.http, token_url, client_id, &resource, rt.as_str())
            .await
        {
            Ok(refreshed) => {
                *self.bearer_token.write() = refreshed.access_token;
                if let Some(rotated) = refreshed.refresh_token {
                    *self.refresh_token.write() = Some(rotated);
                }
                tracing::info!(
                    connector_id = %self.config.connector_id,
                    "sylvode OAuth access token silently refreshed"
                );
                true
            }
            Err(error) => {
                tracing::warn!(
                    connector_id = %self.config.connector_id,
                    error = %error,
                    "sylvode OAuth silent refresh failed"
                );
                false
            }
        }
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
        let mut retried_after_refresh = false;
        loop {
            let mut headers = self.base_auth_headers(None)?;
            let idempotency_header = HeaderValue::from_str(trimmed_key)
                .map_err(|_| anyhow::anyhow!("invalid Idempotency-Key HTTP header value"))?;
            headers.insert(HeaderName::from_static(HEADER_IDEMPOTENCY_KEY), idempotency_header);
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

            let response = self
                .http
                .post(url.clone())
                .headers(headers)
                .timeout(DEFAULT_ACTION_TIMEOUT)
                .json(request)
                .send()
                .await
                .map_err(reqwest::Error::without_url)
                .context("sylvode delegated action request failed")?;

            let status = response.status();
            if status == StatusCode::UNAUTHORIZED && !retried_after_refresh && self.try_refresh_oauth_token().await {
                retried_after_refresh = true;
                continue;
            }
            let body_bytes = read_bounded_response_body(response, MAX_ACTION_RESPONSE_BYTES).await?;
            let parsed_body = if body_bytes.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::from_slice(&body_bytes)
                    .unwrap_or_else(|_| serde_json::json!({ "raw_bytes": body_bytes.len() }))
            };

            if !status.is_success() {
                return Err(DelegatedActionHttpError {
                    status_code: status.as_u16(),
                }
                .into());
            }

            return Ok(DelegatedActionResponse {
                status_code: status.as_u16(),
                body: parsed_body,
            });
        }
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
        let mut refreshed_without_connect = false;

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
                if status == StatusCode::UNAUTHORIZED
                    && !refreshed_without_connect
                    && self.try_refresh_oauth_token().await
                {
                    refreshed_without_connect = true;
                    current_backoff = self.backoff.initial;
                    continue;
                }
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
            refreshed_without_connect = false;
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
                StreamExit::TerminalControl(SylvodeControlType::Reauth) => {
                    if self.try_refresh_oauth_token().await {
                        refreshed_without_connect = true;
                        current_backoff = self.backoff.initial;
                        continue;
                    }
                    return Ok(SylvodeStreamStopReason::ControlStop(SylvodeControlType::Reauth));
                }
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

        let bearer = self.bearer_token.read().clone();
        let mut auth_val = HeaderValue::from_str(&format!("Bearer {}", bearer.as_str()))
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
#[path = "sylvode_stream_tests.rs"]
mod tests;
