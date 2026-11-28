//! # WacliChannel
//!
//! A WhatsApp channel that integrates with the **official** `steipete/wacli`
//! tool via its standard real-time interface:
//!
//! - **Inbound**: an axum HTTP server that receives the `sync --webhook`
//!   POST callbacks. The official `wacli sync --follow --webhook <URL>
//!   --webhook-secret <SECRET>` posts every successfully-stored real-time
//!   message as JSON, signed with `X-Wacli-Signature: sha256=<hex>`.
//! - **Outbound**: shelling out to `wacli send text --to <jid> --message <text>`
//!   via [`tokio::process::Command`] (argument array, never a shell string).
//!   Media markers (`[IMAGE:…]`, `[VIDEO:…]`, `[AUDIO:…]`, `[VOICE:…]`,
//!   `[DOCUMENT:…]`) become `wacli send file` / `wacli send voice` uploads.
//!
//! ## Outbound media security model
//!
//! A marker source is model output, i.e. untrusted. It is nevertheless **not**
//! confined to the workspace: an agent is expected to attach files from the
//! directories it actually works in, and the workspace restriction blocked that
//! in practice. This is a deliberate operator decision with a known cost — a
//! prompt-injected model can name any path the daemon can read. The
//! `outbound_media_workspace_only` key puts the old confinement back
//! (default `false`).
//!
//! Lifting the *directory* restriction removes nothing else. Every send still
//! enforces:
//!
//! - remote sources go through [`crate::media::MediaArtifactOwner::load`] and
//!   therefore the shared SSRF policy (no credentials in the URL, no loopback /
//!   private / link-local hosts, each redirect hop re-resolved and pinned, hop
//!   count bounded);
//! - local sources are resolved with `canonicalize()` and then opened
//!   `O_NOFOLLOW | O_NONBLOCK`: a canonical path holds no symlinks by
//!   construction, so `O_NOFOLLOW` never rejects a legitimate one and still
//!   catches the final component being swapped for a link between the resolve
//!   and the open, while `O_NONBLOCK` keeps a FIFO from wedging the open;
//! - only regular files are read — the check is an `fstat` on the descriptor
//!   that is about to be read, not a `stat` on the path;
//! - the per-category byte ceiling is checked against the file's own size
//!   before the read and against the bytes after it;
//! - the attachment type comes from [`crate::media::type_id`] and the bytes,
//!   never from the marker or the file name;
//! - the admitted bytes are copied into a private temp file
//!   (`tempfile::TempPath`, unlinked on drop) and *that* path is what wacli
//!   opens, so the model-supplied path is never handed to another process;
//! - every admitted attachment is logged at `INFO` with the resolved real path,
//!   its size, its detected class and the recipient. With the path restriction
//!   lifted that log is the audit trail, so it is not `debug`.
//!
//! This replaces the previous self-maintained JSON-RPC TCP daemon client
//! (the forked `openprx/wacli daemon`), which is no longer supported.
//!
//! ## Inbound security model
//!
//! 1. Read the **raw** request body ([`axum::body::Bytes`]).
//! 2. Verify `X-Wacli-Signature` (constant-time HMAC-SHA256) **before**
//!    deserialization, reusing the same verification approach as
//!    `crate::webhook`.
//! 3. Only then deserialize the PascalCase `wa.ParsedMessage` payload.
//!
//! Secure-by-default: when the channel is enabled the webhook secret is
//! mandatory; unsigned requests are only honored when `allow_unsigned_loopback`
//! is explicitly set and the server binds a loopback address.

use super::traits::{Channel, ChannelCapabilities, ChannelMessage, ChatKind, SendMessage, extract_outgoing_media};
use crate::media::{MediaArtifactOwner, MediaCategory, TypeHint};
use anyhow::{Context, Result};
use async_trait::async_trait;
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
};
use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};

mod media;
use media::{is_image_media, resolve_chat_title, resolve_inbound_image_marker};

// ── Tunables ────────────────────────────────────────────────────────────────

/// Maximum length (bytes) of a single outbound text message passed to
/// `wacli send`. Longer messages are truncated to avoid abusing the CLI / WA
/// limits. WhatsApp's own limit is ~65k chars; we cap well under that.
const MAX_OUTBOUND_TEXT_LEN: usize = 8192;

/// Timeout for a single `wacli send` invocation.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Bounded back-pressure timeout when forwarding into the agent channel. If the
/// queue stays full this long we drop the message and return 503 so the wacli
/// background worker is not blocked indefinitely.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(2);

/// The official wacli webhook is emitted before its asynchronous media worker
/// records `messages.local_path`. Keep this below wacli's five-second webhook
/// request timeout, including the separate forward timeout below.
const MEDIA_RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);

/// Poll interval for the read-only media lookup while wacli finishes download.
const MEDIA_RESOLVE_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// whatsmeow session store filename inside the wacli store directory. It owns
/// the only offline LID <-> phone-number mapping wacli keeps.
const WACLI_SESSION_DB_FILE: &str = "session.db";

/// Used only when a channel is constructed without the runtime multimodal
/// limit (primarily unit tests). Runtime construction overrides this value.
const DEFAULT_MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Replay/idempotency cache TTL. Messages whose key was seen within this window
/// are treated as duplicates and dropped (200, not forwarded).
const REPLAY_TTL: Duration = Duration::from_mins(5);

/// Maximum number of keys retained in the replay cache.
const REPLAY_MAX_KEYS: usize = 10_000;

/// Keep successful self-chat outbound message IDs long enough to reject their
/// webhook echoes even when WhatsApp reconnects or retries delivery.
const SELF_OUTBOUND_TTL: Duration = Duration::from_mins(10);

/// If a successful self-send cannot be decoded, briefly fail closed instead of
/// treating its echo as a fresh owner command and starting a reply loop.
const UNKNOWN_SELF_OUTBOUND_TTL: Duration = Duration::from_secs(30);

// ── Inbound payload (official wa.ParsedMessage, PascalCase) ──────────────────

/// Inbound media descriptor. The official payload marshals Go struct fields
/// with no JSON tags, so field names are PascalCase. Each is renamed
/// explicitly (NOT via `rename_all = "PascalCase"`, which mangles acronym
/// fields such as `ID`/`MimeType`).
#[derive(Debug, Deserialize)]
struct WacliMedia {
    #[serde(rename = "Type", default)]
    media_type: String,
    #[serde(rename = "Caption", default)]
    caption: String,
    #[serde(rename = "Filename", default)]
    _filename: String,
    #[serde(rename = "MimeType", default)]
    mime_type: String,
}

/// Official `wa.ParsedMessage` payload. Field names are PascalCase and renamed
/// per-field to preserve acronyms (`ID`, `SenderJID`, `ReplyToSenderJID`).
///
/// A migration-era `alias` is provided for a couple of fields so legacy
/// camelCase fork fixtures can still be parsed, but the official PascalCase
/// names are the authoritative path.
#[derive(Debug, Deserialize)]
struct WacliParsedMessage {
    #[serde(rename = "Chat", alias = "chatJid", default)]
    chat: String,
    #[serde(rename = "ChatName", alias = "chatName", default)]
    chat_name: String,
    #[serde(rename = "ID", alias = "id", default)]
    id: String,
    #[serde(rename = "SenderJID", alias = "senderJid", default)]
    sender_jid: String,
    #[serde(rename = "Timestamp", alias = "timestamp", default)]
    timestamp: Option<String>,
    #[serde(rename = "FromMe", alias = "fromMe", default)]
    from_me: bool,
    #[serde(rename = "Text", alias = "text", default)]
    text: String,
    #[serde(rename = "PushName", alias = "pushName", default)]
    push_name: String,
    #[serde(rename = "ReplyToSenderJID", alias = "replyToSenderJid", default)]
    reply_to_sender_jid: String,
    #[serde(rename = "Media", alias = "media", default)]
    media: Option<WacliMedia>,
}

// ── Replay cache ────────────────────────────────────────────────────────────

/// Bounded, TTL-based replay/idempotency cache. Keyed by
/// `Chat|ID|SenderJID|Timestamp`. Uses a sync `parking_lot::Mutex` because no
/// `.await` is held across the lock.
#[derive(Debug)]
struct ReplayCache {
    ttl: Duration,
    max_keys: usize,
    seen: Mutex<HashMap<String, Instant>>,
}

impl ReplayCache {
    fn new(ttl: Duration, max_keys: usize) -> Self {
        Self {
            ttl,
            max_keys: max_keys.max(1),
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// Returns `true` if `key` was seen within the TTL window (a duplicate).
    /// Also performs TTL cleanup on every call. Does NOT insert the key.
    fn is_duplicate(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut seen = self.seen.lock();
        seen.retain(|_, at| now.duration_since(*at) < self.ttl);
        seen.contains_key(key)
    }

    /// Record `key` as seen (with LRU eviction when at capacity).
    /// Should be called AFTER a message has been successfully forwarded so that
    /// a failed delivery leaves the key un-recorded and the next retry passes.
    fn mark_seen(&self, key: &str) {
        let now = Instant::now();
        let mut seen = self.seen.lock();
        if seen.len() >= self.max_keys {
            // Evict the oldest entry to keep the cache bounded.
            if let Some(oldest) = seen.iter().min_by_key(|(_, at)| **at).map(|(k, _)| k.clone()) {
                seen.remove(&oldest);
            }
        }
        seen.insert(key.to_string(), now);
    }
}

#[derive(Debug, Default)]
struct SelfOutboundState {
    in_flight: usize,
    sent_ids: HashMap<String, Instant>,
    suppress_unknown_until: Option<Instant>,
}

/// Correlates opt-in Message Yourself sends with their webhook echoes.
///
/// The webhook can race the `wacli send` subprocess response. While a send is
/// in flight, inbound self-chat requests wait for the returned message ID and
/// then classify against it. Unrelated phone-authored messages are released as
/// soon as the send completes.
#[derive(Debug, Default)]
struct SelfOutboundTracker {
    state: Mutex<SelfOutboundState>,
    changed: Notify,
}

impl SelfOutboundTracker {
    fn begin(self: &Arc<Self>) -> SelfSendPermit {
        let mut state = self.state.lock();
        state.in_flight = state.in_flight.saturating_add(1);
        drop(state);
        SelfSendPermit {
            tracker: Arc::clone(self),
            finished: false,
        }
    }

    fn finish(&self, sent_id: Option<&str>, suppress_unknown: bool) {
        let now = Instant::now();
        let mut state = self.state.lock();
        state
            .sent_ids
            .retain(|_, at| now.duration_since(*at) < SELF_OUTBOUND_TTL);
        if let Some(id) = sent_id.map(str::trim).filter(|id| !id.is_empty()) {
            if state.sent_ids.len() >= REPLAY_MAX_KEYS
                && let Some(oldest) = state
                    .sent_ids
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(id, _)| id.clone())
            {
                state.sent_ids.remove(&oldest);
            }
            state.sent_ids.insert(id.to_string(), now);
        } else if suppress_unknown {
            state.suppress_unknown_until = Some(now + UNKNOWN_SELF_OUTBOUND_TTL);
        }
        state.in_flight = state.in_flight.saturating_sub(1);
        drop(state);
        self.changed.notify_waiters();
    }

    async fn is_local_echo(&self, id: &str) -> bool {
        let deadline = tokio::time::Instant::now() + SEND_TIMEOUT;
        loop {
            let changed = self.changed.notified();
            {
                let now = Instant::now();
                let mut state = self.state.lock();
                state
                    .sent_ids
                    .retain(|_, at| now.duration_since(*at) < SELF_OUTBOUND_TTL);
                if state.sent_ids.contains_key(id.trim()) {
                    return true;
                }
                if state.suppress_unknown_until.is_some_and(|until| now < until) {
                    return true;
                }
                state.suppress_unknown_until = None;
                if state.in_flight == 0 {
                    return false;
                }
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                tracing::warn!("wacli: timed out waiting to classify an in-flight self-chat message");
                return true;
            }
        }
    }
}

struct SelfSendPermit {
    tracker: Arc<SelfOutboundTracker>,
    finished: bool,
}

impl SelfSendPermit {
    fn record(mut self, sent_id: &str) {
        self.tracker.finish(Some(sent_id), false);
        self.finished = true;
    }

    fn suppress_unknown(mut self) {
        self.tracker.finish(None, true);
        self.finished = true;
    }
}

impl Drop for SelfSendPermit {
    fn drop(&mut self) {
        if !self.finished {
            self.tracker.finish(None, false);
        }
    }
}

// ── Config ──────────────────────────────────────────────────────────────────

/// Runtime configuration for the wacli channel (webhook + CLI).
#[derive(Debug, Clone)]
pub struct WacliChannelConfig {
    /// Address the inbound webhook server binds to (default `127.0.0.1:16868`).
    pub webhook_listen: String,
    /// HTTP path the webhook server serves (default `/wacli`).
    pub webhook_path: String,
    /// HMAC-SHA256 secret shared with `wacli sync --webhook-secret`.
    pub webhook_secret: Option<String>,
    /// Allow processing unsigned requests (no secret) ONLY when bound to a
    /// loopback address. Defaults to `false` (signature required).
    pub allow_unsigned_loopback: bool,
    /// Sender-JID allowlist. `["*"]` means all senders are accepted.
    pub allowed_from: Vec<String>,
    /// Path to the `wacli` binary used for outbound sends. `None` => `wacli`
    /// (resolved from `PATH`).
    pub cli_path: Option<String>,
    /// wacli store directory (`--store`) for outbound sends and the read-only
    /// inbound chat-title fallback.
    pub store_dir: Option<String>,
    /// Bot's own JID, used for reply-to-bot mention detection.
    pub bot_jid: Option<String>,
    /// Bot's own phone number (digits), used for `@<number>` mention detection.
    pub bot_number: Option<String>,
    /// The bot's own WhatsApp LID (bare digits, or with the `@lid` domain).
    pub bot_lid: Option<String>,
    /// Accept operator-authored messages in WhatsApp's Message Yourself chat.
    /// Outbound replies use wacli's explicit experimental self-send flag and
    /// are correlated by message ID to prevent webhook reply loops.
    pub self_chat_mode: bool,
    /// Re-enable the workspace confinement for **outbound** media sources.
    ///
    /// `false` (default) lets a marker name any path the daemon can read, which
    /// is what an agent working in the operator's own directories needs. `true`
    /// restores the workspace-confined, `O_NOFOLLOW`-traversed loader, so a
    /// marker pointing outside `workspace_dir` degrades to literal text again.
    /// Every other outbound guard (SSRF, size caps, byte-derived typing, temp
    /// staging, audit log) is unaffected by this switch.
    pub outbound_media_workspace_only: bool,
}

impl Default for WacliChannelConfig {
    fn default() -> Self {
        Self {
            webhook_listen: default_webhook_listen(),
            webhook_path: default_webhook_path(),
            webhook_secret: None,
            allow_unsigned_loopback: false,
            allowed_from: vec!["*".to_string()],
            cli_path: None,
            store_dir: None,
            bot_jid: None,
            bot_number: None,
            bot_lid: None,
            self_chat_mode: false,
            outbound_media_workspace_only: false,
        }
    }
}

fn default_webhook_listen() -> String {
    "127.0.0.1:16868".to_string()
}

fn default_webhook_path() -> String {
    "/wacli".to_string()
}

// ── Shared webhook state ─────────────────────────────────────────────────────

#[derive(Clone)]
struct WebhookState {
    cfg: Arc<WacliChannelConfig>,
    /// Verified HMAC secret. `None` means unsigned-loopback mode was explicitly
    /// allowed (see [`WacliChannel::listen`]).
    secret: Option<Arc<str>>,
    tx: mpsc::Sender<ChannelMessage>,
    replay: Arc<ReplayCache>,
    self_outbound: Arc<SelfOutboundTracker>,
    artifact_owner: Option<Arc<MediaArtifactOwner>>,
    max_image_bytes: usize,
}

#[derive(Debug, Deserialize)]
struct WacliSendEnvelope {
    success: bool,
    data: Option<WacliSendData>,
}

#[derive(Debug, Deserialize)]
struct WacliSendData {
    id: String,
}

fn parse_wacli_send_id(stdout: &[u8]) -> Result<String> {
    let envelope: WacliSendEnvelope = serde_json::from_slice(stdout).context("decode wacli JSON send output")?;
    if !envelope.success {
        anyhow::bail!("wacli JSON send output reported failure");
    }
    envelope
        .data
        .map(|data| data.id.trim().to_string())
        .filter(|id| !id.is_empty())
        .context("wacli JSON send output did not contain data.id")
}

// ── Channel implementation ──────────────────────────────────────────────────

/// WhatsApp channel backed by the official `wacli sync --webhook` interface.
pub struct WacliChannel {
    config: Arc<WacliChannelConfig>,
    replay: Arc<ReplayCache>,
    self_outbound: Arc<SelfOutboundTracker>,
    artifact_owner: Option<Arc<MediaArtifactOwner>>,
    max_image_bytes: usize,
}

impl WacliChannel {
    /// Create a new `WacliChannel` from a full config.
    pub fn new(config: WacliChannelConfig) -> Self {
        Self {
            config: Arc::new(config),
            replay: Arc::new(ReplayCache::new(REPLAY_TTL, REPLAY_MAX_KEYS)),
            self_outbound: Arc::new(SelfOutboundTracker::default()),
            artifact_owner: None,
            max_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
        }
    }

    /// Configure workspace-owned admission for inbound images downloaded by
    /// wacli. The source remains outside the workspace and is never exposed to
    /// the model directly.
    pub fn with_media_artifacts(mut self, owner: Arc<MediaArtifactOwner>, max_image_bytes: usize) -> Self {
        self.artifact_owner = Some(owner);
        self.max_image_bytes = max_image_bytes.max(1);
        self
    }

    /// Resolved binary path for outbound `wacli` invocations.
    fn cli_binary(&self) -> &str {
        self.config.cli_path.as_deref().unwrap_or("wacli")
    }

    /// Publish a transient WhatsApp presence state through the official CLI.
    async fn set_presence(&self, recipient: &str, state: &str) -> Result<()> {
        if recipient.trim().is_empty() {
            anyhow::bail!("wacli presence: empty recipient");
        }

        let mut cmd = tokio::process::Command::new(self.cli_binary());
        cmd.arg("presence").arg(state).arg("--to").arg(recipient);
        if let Some(store) = self.config.store_dir.as_deref() {
            if !store.trim().is_empty() {
                cmd.arg("--store").arg(store);
            }
        }
        cmd.kill_on_drop(true);

        let output = tokio::time::timeout(SEND_TIMEOUT, cmd.output())
            .await
            .with_context(|| format!("timeout running '{} presence {state}'", self.cli_binary()))?
            .with_context(|| format!("failed to spawn '{}'", self.cli_binary()))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!(
                "wacli presence {state} failed (status {}): {}",
                output.status.code().unwrap_or(-1),
                stderr.trim()
            );
        }
        Ok(())
    }

    /// Send a plain-text message via `wacli send text`.
    ///
    /// Uses an argument array (no shell), enforces a timeout, captures stderr,
    /// and truncates over-long text. Does NOT enable `--message-escapes`.
    async fn send_text(&self, recipient: &str, message: &str) -> Result<()> {
        if recipient.trim().is_empty() {
            anyhow::bail!("wacli send: empty recipient");
        }

        // Truncate (char-boundary safe) to avoid abusing the CLI.
        let text: &str = if message.len() > MAX_OUTBOUND_TEXT_LEN {
            let mut end = MAX_OUTBOUND_TEXT_LEN;
            while end > 0 && !message.is_char_boundary(end) {
                end -= 1;
            }
            message.get(..end).unwrap_or("")
        } else {
            message
        };

        let self_send = self.config.self_chat_mode && bot_identity_matches(&self.config, recipient);
        let permit = self_send.then(|| self.self_outbound.begin());

        let mut cmd = tokio::process::Command::new(self.cli_binary());
        if self_send {
            cmd.arg("--json");
        }
        cmd.arg("send")
            .arg("text")
            .arg("--to")
            .arg(recipient)
            .arg("--message")
            .arg(text);
        if self_send {
            cmd.arg("--allow-self-send");
        }
        if let Some(store) = self.config.store_dir.as_deref() {
            if !store.trim().is_empty() {
                cmd.arg("--store").arg(store);
            }
        }
        cmd.kill_on_drop(true);

        let output = tokio::time::timeout(SEND_TIMEOUT, cmd.output())
            .await
            .with_context(|| format!("timeout running '{} send text'", self.cli_binary()))?
            .with_context(|| format!("failed to spawn '{}'", self.cli_binary()))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // Do not log the full message body, only metadata + stderr.
            anyhow::bail!(
                "wacli send failed (status {}): {}",
                output.status.code().unwrap_or(-1),
                stderr.trim()
            );
        }
        if let Some(permit) = permit {
            match parse_wacli_send_id(&output.stdout) {
                Ok(id) => permit.record(&id),
                Err(error) => {
                    permit.suppress_unknown();
                    return Err(error).context("wacli self-send succeeded without a usable message id");
                }
            }
        }
        Ok(())
    }

    /// Read one marker source into memory, honouring the outbound path policy.
    ///
    /// `data:` and `http(s):` sources always go through
    /// [`MediaArtifactOwner::load`] — that is where the SSRF policy lives and it
    /// is not affected by the path policy. A local path goes through the same
    /// loader only when `outbound_media_workspace_only` is set; otherwise it is
    /// read directly by [`read_outbound_local_file`], which drops the workspace
    /// confinement but keeps every other check.
    ///
    /// The media artifact owner is required in both modes: it supplies the
    /// remote fetcher and the base directory a relative marker source resolves
    /// against, so a channel wired without one does no outbound media at all.
    async fn load_outbound_source(&self, source: &str, max_bytes: usize) -> Result<OutboundSourceBytes> {
        let owner = self
            .artifact_owner
            .as_deref()
            .context("outbound media requires the workspace media artifact owner")?;

        let needs_loader = source.starts_with("data:")
            || source.starts_with("http://")
            || source.starts_with("https://")
            || self.config.outbound_media_workspace_only;
        if needs_loader {
            let loaded = owner
                .load(source, max_bytes, ALLOW_OUTBOUND_REMOTE_FETCH)
                .await
                .with_context(|| format!("refused outbound media source '{source}'"))?;
            let resolved = loaded
                .path_hint
                .as_deref()
                .map_or_else(|| source.to_string(), |path| path.display().to_string());
            return Ok(OutboundSourceBytes {
                bytes: loaded.bytes,
                content_type_hint: loaded.content_type_hint,
                resolved,
            });
        }

        let (bytes, resolved) = read_outbound_local_file(owner.workspace_dir(), source, max_bytes)
            .await
            .with_context(|| format!("refused outbound media source '{source}'"))?;
        Ok(OutboundSourceBytes {
            bytes,
            content_type_hint: None,
            resolved: resolved.display().to_string(),
        })
    }

    /// Stage one `[KIND:source]` marker into a temp file wacli can upload.
    ///
    /// `source` is model output and therefore untrusted, but by operator
    /// decision it is not restricted to the workspace — see the module docs for
    /// what that does and does not give up, and for the
    /// `outbound_media_workspace_only` switch that restores the confinement.
    /// The declared marker kind is only a hint: the attachment is classified
    /// from its own bytes.
    async fn prepare_outbound_media(&self, marker: &str, source: &str, recipient: &str) -> Result<PreparedMedia> {
        let source = source.trim();
        if source.is_empty() {
            anyhow::bail!("empty media source");
        }

        let marker_category = super::traits::outgoing_marker_category(marker);
        let load_cap = marker_category.map_or(MAX_OUTBOUND_DOCUMENT_BYTES, outbound_category_cap);
        let loaded = self.load_outbound_source(source, load_cap).await?;

        let name_hint = outbound_source_basename(source);
        let hint = TypeHint::new()
            .with_file_name(name_hint)
            .with_optional_mime(loaded.content_type_hint.as_deref());
        let resolved = crate::media::type_id::resolve(&hint, &loaded.bytes);
        let category = resolved.category;
        let mime = resolved.mime;
        let extension = if resolved.extension.trim().is_empty() {
            "bin".to_string()
        } else {
            resolved.extension.to_string()
        };

        if let Some(expected) = marker_category
            && expected != category
        {
            tracing::warn!(
                channel = "wacli",
                marker = %marker,
                detected = %category.as_str(),
                source = %source,
                resolved = %loaded.resolved,
                "outbound media marker disagrees with the file content; sending it as the detected type"
            );
        }

        let size_bytes = loaded.bytes.len();
        let cap = outbound_category_cap(category);
        if size_bytes > cap {
            anyhow::bail!(
                "outbound {} attachment is {size_bytes} bytes, over the {cap} byte limit",
                category.as_str()
            );
        }

        // Audit trail. With the workspace restriction lifted this is the only
        // record of which file on this host was read out for sending, so it is
        // `INFO` and it carries the resolved real path rather than the marker.
        tracing::info!(
            channel = "wacli",
            recipient = %recipient,
            marker = %marker,
            source = %source,
            resolved = %loaded.resolved,
            bytes = size_bytes,
            category = %category.as_str(),
            mime = mime.unwrap_or("application/octet-stream"),
            policy = self.outbound_path_policy(),
            "outbound media admitted"
        );

        // A voice note has to be an OGG/Opus stream; any other audio the model
        // labelled `[VOICE:…]` degrades to a regular audio attachment.
        let command = if marker.eq_ignore_ascii_case("VOICE") {
            if matches!(mime, Some("audio/ogg" | "audio/opus")) {
                WacliMediaCommand::Voice
            } else {
                tracing::info!(
                    channel = "wacli",
                    detected = %category.as_str(),
                    "voice marker is not OGG/Opus; sending it as a regular attachment"
                );
                WacliMediaCommand::File
            }
        } else {
            WacliMediaCommand::File
        };

        let filename = outbound_display_name(source, &extension);
        let resolved = loaded.resolved;
        let temp = stage_outbound_media(loaded.bytes, &extension).await?;
        Ok(PreparedMedia {
            temp,
            command,
            filename,
            mime,
            category,
            size_bytes,
            resolved,
        })
    }

    /// Label for the effective outbound path policy, used in audit logs.
    fn outbound_path_policy(&self) -> &'static str {
        if self.config.outbound_media_workspace_only {
            "workspace_only"
        } else {
            "unrestricted"
        }
    }

    /// Invoke `wacli send file|voice` for one staged attachment.
    async fn send_prepared_media(
        &self,
        recipient: &str,
        prepared: &PreparedMedia,
        caption: Option<&str>,
    ) -> Result<()> {
        let mut cmd = tokio::process::Command::new(self.cli_binary());
        cmd.arg("send")
            .arg(prepared.command.as_str())
            .arg("--to")
            .arg(recipient)
            .arg("--file")
            .arg(prepared.temp.as_os_str());
        if matches!(prepared.command, WacliMediaCommand::File) {
            cmd.arg("--filename").arg(&prepared.filename);
        }
        if let Some(mime) = prepared.mime {
            cmd.arg("--mime").arg(mime);
        }
        if let Some(caption) = caption {
            cmd.arg("--caption").arg(caption);
        }
        if let Some(store) = self.config.store_dir.as_deref()
            && !store.trim().is_empty()
        {
            cmd.arg("--store").arg(store);
        }
        cmd.kill_on_drop(true);

        let subcommand = prepared.command.as_str();
        let output = tokio::time::timeout(MEDIA_SEND_TIMEOUT, cmd.output())
            .await
            .with_context(|| format!("timeout running '{} send {subcommand}'", self.cli_binary()))?
            .with_context(|| format!("failed to spawn '{}'", self.cli_binary()))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!(
                "wacli send {subcommand} failed (status {}): {}",
                output.status.code().unwrap_or(-1),
                stderr.trim()
            );
        }
        Ok(())
    }

    /// Send a message whose content carried at least one media marker.
    ///
    /// Every attachment that can be staged and uploaded is sent as real media.
    /// Anything that cannot — denied path, oversized file, failed upload — is
    /// put back into a trailing text message in its original `[KIND:source]`
    /// form, which is exactly what this channel did before media send existed.
    /// Nothing is dropped silently and nothing is sent twice.
    async fn send_with_media(&self, message: &SendMessage, clean_text: &str, media: &[(String, String)]) -> Result<()> {
        if message.recipient.trim().is_empty() {
            anyhow::bail!("wacli send: empty recipient");
        }

        let caption_eligible = !clean_text.is_empty() && clean_text.chars().count() <= MAX_OUTBOUND_CAPTION_CHARS;
        let mut caption_used = false;
        let mut leftover: Vec<String> = Vec::new();

        for (marker, source) in media {
            match self.prepare_outbound_media(marker, source, &message.recipient).await {
                Ok(prepared) => {
                    let caption =
                        (caption_eligible && !caption_used && prepared.supports_caption()).then_some(clean_text);
                    match self.send_prepared_media(&message.recipient, &prepared, caption).await {
                        Ok(()) => {
                            caption_used |= caption.is_some();
                            tracing::info!(
                                channel = "wacli",
                                recipient = %message.recipient,
                                marker = %marker,
                                subcommand = prepared.command.as_str(),
                                category = %prepared.category.as_str(),
                                bytes = prepared.size_bytes,
                                resolved = %prepared.resolved,
                                "sent outbound media attachment"
                            );
                        }
                        Err(error) => {
                            tracing::warn!(
                                channel = "wacli",
                                recipient = %message.recipient,
                                marker = %marker,
                                resolved = %prepared.resolved,
                                error = %error,
                                "outbound media upload failed; falling back to the literal marker text"
                            );
                            leftover.push(format!("[{marker}:{source}]"));
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        channel = "wacli",
                        recipient = %message.recipient,
                        marker = %marker,
                        source = %source,
                        policy = self.outbound_path_policy(),
                        error = %error,
                        "outbound media rejected; falling back to the literal marker text"
                    );
                    leftover.push(format!("[{marker}:{source}]"));
                }
            }
        }

        let mut trailing = String::new();
        if !clean_text.is_empty() && !caption_used {
            trailing.push_str(clean_text);
        }
        for marker in &leftover {
            if !trailing.is_empty() {
                trailing.push(' ');
            }
            trailing.push_str(marker);
        }
        if !trailing.is_empty() {
            self.send_text(&message.recipient, &trailing).await?;
        }
        Ok(())
    }
}

// ── Outbound media ───────────────────────────────────────────────────────────

/// Per-attachment ceiling for an outbound image, in bytes.
///
/// WhatsApp itself refuses larger photos, and the bytes are held in memory once
/// while they are staged, so the cap is enforced before the read completes.
const MAX_OUTBOUND_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// Per-attachment ceiling for outbound audio (including voice notes), in bytes.
const MAX_OUTBOUND_AUDIO_BYTES: usize = 16 * 1024 * 1024;

/// Per-attachment ceiling for an outbound video, in bytes.
const MAX_OUTBOUND_VIDEO_BYTES: usize = 64 * 1024 * 1024;

/// Per-attachment ceiling for any other outbound attachment, in bytes.
const MAX_OUTBOUND_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;

/// Longest text that may ride along as a `--caption`. Anything longer is sent
/// as its own text message instead of being truncated into the caption.
const MAX_OUTBOUND_CAPTION_CHARS: usize = 1024;

/// Longest display-name stem passed to `wacli send file --filename`.
const MAX_OUTBOUND_FILENAME_STEM_CHARS: usize = 96;

/// Timeout for one `wacli send file|voice` invocation. Media has to be uploaded
/// to WhatsApp first, so this matches wacli's own default `--timeout` (5m)
/// rather than the much tighter text-send budget.
const MEDIA_SEND_TIMEOUT: Duration = Duration::from_mins(5);

/// Outbound `[KIND:url]` markers are fetched through
/// [`MediaArtifactOwner::load`], which applies the same SSRF policy as every
/// other remote media fetch in the process. The `multimodal.allow_remote_fetch`
/// switch is deliberately not consulted here: it governs what may be pulled
/// *into* the model's context, while this path only pushes bytes back out to
/// the recipient the agent is already talking to.
const ALLOW_OUTBOUND_REMOTE_FETCH: bool = true;

/// The wacli subcommand chosen for one prepared attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WacliMediaCommand {
    /// `wacli send file` — images, video, documents, non-PTT audio.
    File,
    /// `wacli send voice` — an OGG/Opus voice note.
    Voice,
}

impl WacliMediaCommand {
    const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Voice => "voice",
        }
    }
}

/// An outbound attachment staged in a private temp file, ready for `wacli send`.
///
/// The bytes are always copied into a fresh temp file rather than handing wacli
/// the model-supplied path directly: the workspace check and the send would
/// otherwise be two separate `open()` calls on a path an attacker could swap in
/// between. `temp` is a [`tempfile::TempPath`], so the staged copy is removed
/// when this value drops — on the success path, on the error path, and while
/// unwinding from a panic.
struct PreparedMedia {
    temp: tempfile::TempPath,
    command: WacliMediaCommand,
    /// Display name the recipient sees; always carries the extension implied by
    /// the file's own bytes.
    filename: String,
    mime: Option<&'static str>,
    category: MediaCategory,
    size_bytes: usize,
    /// Real path (or URL) the bytes came from, kept for the audit log only.
    resolved: String,
}

impl PreparedMedia {
    /// Only `wacli send file` takes `--caption`, and WhatsApp drops captions on
    /// plain audio attachments.
    const fn supports_caption(&self) -> bool {
        matches!(self.command, WacliMediaCommand::File) && !matches!(self.category, MediaCategory::Audio)
    }
}

/// Byte ceiling for an attachment of `category`.
const fn outbound_category_cap(category: MediaCategory) -> usize {
    match category {
        MediaCategory::Image => MAX_OUTBOUND_IMAGE_BYTES,
        MediaCategory::Audio => MAX_OUTBOUND_AUDIO_BYTES,
        MediaCategory::Video => MAX_OUTBOUND_VIDEO_BYTES,
        MediaCategory::Document | MediaCategory::Archive | MediaCategory::Other => MAX_OUTBOUND_DOCUMENT_BYTES,
    }
}

/// Last path segment of a marker source, with any query string or fragment cut
/// off so URLs yield a usable name.
fn outbound_source_basename(source: &str) -> &str {
    let path_part = source.split(['?', '#']).next().unwrap_or(source);
    path_part.rsplit(['/', '\\']).next().unwrap_or(path_part)
}

/// Build the `--filename` display name from the marker source.
///
/// The stem is sanitised to a conservative ASCII set (the value crosses a
/// process boundary and is rendered on the recipient's device) and the
/// extension always comes from [`crate::media::type_id`], never from the
/// caller-supplied name — a JPEG announced as `photo.jfif` is sent as
/// `photo.jpg`.
fn outbound_display_name(source: &str, extension: &str) -> String {
    let base = outbound_source_basename(source);
    let stem = base.rsplit_once('.').map_or(base, |(stem, _)| stem);
    let cleaned: String = stem
        .chars()
        .take(MAX_OUTBOUND_FILENAME_STEM_CHARS)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ' ') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches([' ', '-', '_']);
    if cleaned.is_empty() {
        format!("attachment.{extension}")
    } else {
        format!("{cleaned}.{extension}")
    }
}

/// Bytes admitted for one outbound attachment, plus where they came from.
struct OutboundSourceBytes {
    bytes: Vec<u8>,
    /// `Content-Type` reported by a remote source, if any.
    content_type_hint: Option<String>,
    /// The resolved real path, or the URL for a remote source. Audit only —
    /// nothing is re-opened from this value.
    resolved: String,
}

/// Read a local marker source with the workspace confinement lifted.
///
/// Relative sources still resolve against `base_dir` (the workspace): there is
/// no other stable base, and that keeps every marker that worked before working
/// unchanged. `~` is not expanded, here or anywhere else in PRX.
///
/// Dropping the confinement is not the same as dropping `O_NOFOLLOW`. The path
/// is first resolved with `canonicalize()`, which follows symlinks — a symlinked
/// document directory is ordinary, and refusing it bought nothing once every
/// directory is allowed. The *canonical* path is then opened `O_NOFOLLOW`: it
/// contains no symlinks by construction, so the flag can only fire when the
/// final component was swapped for a link between the resolve and the open,
/// which is exactly the TOCTOU it exists to catch. `O_NONBLOCK` keeps a FIFO
/// from wedging the open, and the regular-file check is an `fstat` on the
/// descriptor that is about to be read, not a `stat` on the path.
///
/// An intermediate directory component could still be swapped in that window.
/// With no directory restriction that is not an escalation — the attacker would
/// only redirect the read to another file the daemon may already read — and the
/// bytes are copied to a private temp file before wacli sees them, so the send
/// itself cannot be re-targeted.
async fn read_outbound_local_file(base_dir: &Path, source: &str, max_bytes: usize) -> Result<(Vec<u8>, PathBuf)> {
    let requested = Path::new(source);
    let joined = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        base_dir.join(requested)
    };
    crate::runtime::blocking::spawn_blocking(move || read_outbound_local_file_blocking(&joined, max_bytes))
        .await
        .context("wacli: outbound media read task failed")?
}

/// Blocking half of [`read_outbound_local_file`].
fn read_outbound_local_file_blocking(path: &Path, max_bytes: usize) -> Result<(Vec<u8>, PathBuf)> {
    use std::io::Read as _;

    let resolved = path
        .canonicalize()
        .with_context(|| format!("cannot resolve media path '{}'", path.display()))?;

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    }
    let file = options
        .open(&resolved)
        .with_context(|| format!("cannot open media path '{}'", resolved.display()))?;

    let metadata = file
        .metadata()
        .with_context(|| format!("cannot stat media path '{}'", resolved.display()))?;
    if !metadata.is_file() {
        anyhow::bail!("media path '{}' is not a regular file", resolved.display());
    }
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if metadata.len() > limit {
        anyhow::bail!(
            "media path '{}' is {} bytes, over the {max_bytes} byte limit",
            resolved.display(),
            metadata.len()
        );
    }

    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read media path '{}'", resolved.display()))?;
    if bytes.len() > max_bytes {
        anyhow::bail!("media path '{}' is over the {max_bytes} byte limit", resolved.display());
    }
    Ok((bytes, resolved))
}

/// Write `bytes` into a fresh 0600 temp file whose name ends in `extension`.
///
/// The returned [`tempfile::TempPath`] owns the file and unlinks it on drop.
async fn stage_outbound_media(bytes: Vec<u8>, extension: &str) -> Result<tempfile::TempPath> {
    let suffix = format!(".{extension}");
    crate::runtime::blocking::spawn_blocking(move || -> std::io::Result<tempfile::TempPath> {
        use std::io::Write as _;
        let mut file = tempfile::Builder::new()
            .prefix("prx-wacli-")
            .suffix(&suffix)
            .tempfile()?;
        file.write_all(&bytes)?;
        file.flush()?;
        Ok(file.into_temp_path())
    })
    .await
    .context("wacli: outbound media staging task failed")?
    .context("wacli: failed to stage outbound media in a temp file")
}

// ── Inbound webhook handler ──────────────────────────────────────────────────

/// Verify HMAC-SHA256 of `body` against a `sha256=<hex>` signature header.
///
/// Strict: only accepts the `sha256=` prefix followed by valid hex that decodes
/// to a 32-byte digest. Verification is constant-time (`Mac::verify_slice`).
fn verify_signature(secret: &str, body: &[u8], signature_header: &str) -> bool {
    use hmac::{Hmac, Mac};

    let Some(hex_part) = signature_header.trim().strip_prefix("sha256=") else {
        return false;
    };
    let Ok(provided) = hex::decode(hex_part) else {
        return false;
    };
    if provided.len() != 32 {
        return false;
    }
    let Ok(mut mac) = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&provided).is_ok()
}

/// Parse an RFC3339 timestamp into unix seconds. On failure, warn and fall back
/// to "now" (never panics).
fn parse_timestamp(raw: Option<&str>) -> u64 {
    if let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        match chrono::DateTime::parse_from_rfc3339(s) {
            Ok(dt) => return dt.timestamp().max(0) as u64,
            Err(e) => {
                tracing::warn!("wacli: failed to parse RFC3339 timestamp {s:?}: {e}; using now");
            }
        }
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Normalise a JID/LID down to its bare local part.
///
/// Examples:
/// - `"263767598346470@lid"` → `"263767598346470"`
/// - `"263767598346470@lid:3"` → `"263767598346470"`
/// - `"995551518602@s.whatsapp.net"` → `"995551518602"`
/// - `"263767598346470"` → `"263767598346470"`
/// - `""` -> `""` (an empty value is returned unchanged)
fn normalize_jid_local(jid: &str) -> &str {
    let trimmed = jid.trim();
    let local = match trimmed.split_once('@') {
        Some((l, _)) => l,
        None => trimmed,
    };
    match local.split_once(':') {
        Some((l, _)) => l,
        None => local,
    }
}

fn bot_identity_matches(cfg: &WacliChannelConfig, jid: &str) -> bool {
    let candidate = normalize_jid_local(jid);
    !candidate.is_empty()
        && [
            cfg.bot_jid.as_deref(),
            cfg.bot_number.as_deref(),
            cfg.bot_lid.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(normalize_jid_local)
        .any(|identity| !identity.is_empty() && identity == candidate)
}

fn is_self_chat_message(cfg: &WacliChannelConfig, msg: &WacliParsedMessage) -> bool {
    cfg.self_chat_mode
        && msg.from_me
        && bot_identity_matches(cfg, msg.chat.trim())
        && bot_identity_matches(cfg, msg.sender_jid.trim())
}

/// Heuristic mention detection (the official payload has no `mentionedJids`).
///
/// Checks:
/// - text `@bot_number` mention (phone number)
/// - text `@<bot_lid local>` mention (LID, e.g. `@263767598346470`)
/// - reply-to-bot via JID or LID match
fn detect_mention(cfg: &WacliChannelConfig, text: &str, reply_to_sender_jid: &str) -> bool {
    let bot_num = cfg.bot_number.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let bot_lid_local = cfg
        .bot_lid
        .as_deref()
        .map(normalize_jid_local)
        .filter(|s| !s.is_empty());
    let bot_jid = cfg.bot_jid.as_deref().map(str::trim).filter(|s| !s.is_empty());

    // Textual @mention detection (phone number or LID local part).
    let by_text = bot_num.is_some_and(|num| text.contains(&format!("@{num}")))
        || bot_lid_local.is_some_and(|lid| text.contains(&format!("@{lid}")));

    // reply-to detection: a reply's sender can be in LID or standard JID form.
    let reply_jid_local = normalize_jid_local(reply_to_sender_jid.trim());
    let has_reply = !reply_to_sender_jid.trim().is_empty();
    let by_reply = has_reply
        && (bot_jid.is_some_and(|jid| normalize_jid_local(jid) == reply_jid_local)
            || bot_lid_local.is_some_and(|lid| lid == reply_jid_local));

    by_text || by_reply
}

/// Return true if `sender` is in the allowlist (or the allowlist is `["*"]`).
fn sender_allowed(allowed_from: &[String], sender: &str) -> bool {
    allowed_from.iter().any(|entry| entry == "*" || entry == sender)
}

/// Extract `@<digits>` mention targets from text (best-effort).
fn extract_mentioned_numbers(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    let mut after_at = false;
    for ch in text.chars() {
        if after_at && ch.is_ascii_digit() {
            current.get_or_insert_with(String::new).push(ch);
            continue;
        }
        // Sequence of digits ended; flush any accumulated number.
        if let Some(num) = current.take() {
            out.push(num);
        }
        after_at = ch == '@';
    }
    if let Some(num) = current.take() {
        out.push(num);
    }
    out
}

async fn handle_wacli_webhook(
    State(state): State<WebhookState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    // 1. Signature verification on the RAW body, BEFORE deserialization.
    if let Some(ref secret) = state.secret {
        // Reject missing / duplicate / malformed signature headers.
        let mut sig_values = headers.get_all("X-Wacli-Signature").iter();
        let first = sig_values.next();
        let has_extra = sig_values.next().is_some();
        let signature = first.and_then(|v| v.to_str().ok());
        let valid = match (signature, has_extra) {
            (Some(sig), false) => verify_signature(secret, &body, sig),
            _ => false,
        };
        if !valid {
            tracing::warn!("wacli: rejecting webhook with missing/invalid HMAC signature");
            return StatusCode::UNAUTHORIZED;
        }
    }

    // 2. Deserialize the PascalCase payload (fail-closed on parse error).
    let msg: WacliParsedMessage = match serde_json::from_slice(&body) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("wacli: failed to deserialize webhook payload: {e}");
            // Drop silently; do not 5xx (avoids retry storms from wacli worker).
            return StatusCode::BAD_REQUEST;
        }
    };

    // 3. Required-field check (fail-closed).
    if msg.chat.trim().is_empty() || msg.id.trim().is_empty() || msg.sender_jid.trim().is_empty() {
        tracing::warn!("wacli: dropping payload missing Chat/ID/SenderJID");
        return StatusCode::BAD_REQUEST;
    }

    // 4. Skip ordinary messages sent by the linked account. In explicit
    // Message Yourself mode, phone-authored self-chat messages are owner input,
    // while message IDs returned by our own wacli sends remain loop-suppressed.
    let self_chat = is_self_chat_message(state.cfg.as_ref(), &msg);
    if msg.from_me && !self_chat {
        tracing::debug!("wacli: skipping FromMe message outside self-chat mode");
        return StatusCode::OK;
    }
    if self_chat && state.self_outbound.is_local_echo(&msg.id).await {
        tracing::debug!("wacli: dropping local self-chat reply echo");
        return StatusCode::OK;
    }

    // 5. Allowlist on the sender JID.
    let cfg = state.cfg.as_ref();
    if !self_chat && !sender_allowed(&cfg.allowed_from, msg.sender_jid.trim()) {
        tracing::debug!("wacli: dropping message from non-allowlisted sender");
        return StatusCode::OK;
    }

    // 6. Drop empty messages and reject known replays before performing media
    // polling or copying files into the workspace.
    let text = msg.text.trim();
    if text.is_empty() && msg.media.is_none() {
        tracing::debug!("wacli: empty message (no text/media), skipping");
        return StatusCode::OK;
    }
    let replay_key = format!(
        "{}|{}|{}|{}",
        msg.chat.trim(),
        msg.id.trim(),
        msg.sender_jid.trim(),
        msg.timestamp.as_deref().unwrap_or("")
    );
    if state.replay.is_duplicate(&replay_key) {
        tracing::debug!("wacli: duplicate message {replay_key}, skipping");
        return StatusCode::OK;
    }

    // 7. Resolve an inbound image after wacli's asynchronous downloader records
    // its local path, then import it into the workspace-owned artifact store.
    let image_advertised = msg.media.as_ref().is_some_and(is_image_media);
    let image_marker =
        resolve_inbound_image_marker(&msg, cfg, state.artifact_owner.as_ref(), state.max_image_bytes).await;

    // Build a human-readable media description (if any) and pair it with a
    // machine-readable multimodal marker when image admission succeeded.
    let mut media_desc = msg.media.as_ref().map(|m| {
        let kind = if m.media_type.trim().is_empty() {
            "file"
        } else {
            m.media_type.trim()
        };
        match (m.mime_type.trim(), m.caption.trim()) {
            ("", "") => format!("[{kind}]"),
            (mime, "") => format!("[{kind}: {mime}]"),
            ("", cap) => format!("[{kind} — {cap}]"),
            (mime, cap) => format!("[{kind}: {mime} — {cap}]"),
        }
    });
    if image_advertised {
        let resolved_image_markers = usize::from(image_marker.is_some());
        let status = if image_marker.is_some() { "ready" } else { "unavailable" };
        let meta = format!(
            "[wacli-meta image_attachments=1 resolved_image_markers={resolved_image_markers} vision_required=true media_status={status}]"
        );
        if let Some(marker) = image_marker {
            media_desc = Some(media_desc.map_or_else(
                || format!("{marker}\n{meta}"),
                |description| format!("{description}\n{marker}\n{meta}"),
            ));
        } else {
            media_desc = Some(media_desc.map_or_else(|| meta.clone(), |description| format!("{description}\n{meta}")));
        }
    }

    // 8. Assemble the ChannelMessage.
    let is_group = msg.chat.trim().ends_with("@g.us");
    let chat_title = resolve_chat_title(&msg, cfg, is_group).await;
    let sender_display = if msg.push_name.trim().is_empty() {
        msg.sender_jid.trim()
    } else {
        msg.push_name.trim()
    };

    let body_content = match (text.is_empty(), &media_desc) {
        (true, Some(m)) => m.clone(),
        (false, Some(m)) => format!("{text}\n{m}"),
        (false, None) => text.to_string(),
        // (true, None) already handled above.
        (true, None) => String::new(),
    };

    // Keep the transport prefix stable; the resolved group title is carried in
    // ChannelMessage::chat_title for conversation context and profile metadata.
    let content = if is_group {
        format!("[WhatsApp Group] {sender_display}: {body_content}")
    } else {
        format!("{sender_display}: {body_content}")
    };

    let mentioned = detect_mention(cfg, &msg.text, &msg.reply_to_sender_jid);
    let mentioned_uuids = extract_mentioned_numbers(&msg.text);
    let timestamp = parse_timestamp(msg.timestamp.as_deref());

    let channel_msg = ChannelMessage {
        id: msg.id.trim().to_string(),
        sender: msg.sender_jid.trim().to_string(),
        reply_target: msg.chat.trim().to_string(),
        content,
        channel: "wacli".to_string(),
        timestamp,
        thread_ts: None,
        chat_kind: if is_group { ChatKind::Group } else { ChatKind::Dm },
        chat_title,
        sender_display: (!sender_display.trim().is_empty()).then(|| sender_display.to_string()),
        mentioned_uuids,
        mentioned,
        is_group_hint: is_group,
        sender_is_bot: false,
    };

    tracing::debug!(
        sender = %channel_msg.sender,
        chat = %channel_msg.reply_target,
        group = is_group,
        mentioned = mentioned,
        content_len = channel_msg.content.len(),
        "wacli: inbound message"
    );

    // 9. Back-pressure-aware forward (bounded wait, then 503).
    match tokio::time::timeout(FORWARD_TIMEOUT, state.tx.send(channel_msg)).await {
        Ok(Ok(())) => {
            // Record AFTER successful forward so failed/retried deliveries are not
            // permanently dropped. Known trade-off: two identical messages arriving
            // concurrently may both pass is_duplicate() and both be forwarded once;
            // that is preferable to permanent message loss.
            state.replay.mark_seen(&replay_key);
            StatusCode::OK
        }
        Ok(Err(e)) => {
            tracing::warn!("wacli: agent channel closed, cannot forward: {e}");
            StatusCode::SERVICE_UNAVAILABLE
        }
        Err(_) => {
            tracing::warn!("wacli: agent channel full, dropping message (back-pressure)");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

#[async_trait]
impl Channel for WacliChannel {
    fn name(&self) -> &str {
        "wacli"
    }

    fn bot_identity(&self) -> Option<String> {
        self.config
            .bot_jid
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                self.config
                    .bot_number
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            })
            .map(str::to_string)
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        let cfg = self.config.clone();

        // Resolve the HMAC secret with secure-by-default semantics.
        let trimmed_secret = cfg
            .webhook_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| Arc::<str>::from(s.to_string()));

        let bind: std::net::SocketAddr = cfg
            .webhook_listen
            .parse()
            .with_context(|| format!("invalid wacli webhook_listen address: {}", cfg.webhook_listen))?;

        let is_loopback = bind.ip().is_loopback();
        let secret = match (&trimmed_secret, cfg.allow_unsigned_loopback, is_loopback) {
            (Some(_), _, _) => trimmed_secret.clone(),
            (None, true, true) => {
                tracing::warn!(
                    "wacli: running webhook WITHOUT HMAC verification (allow_unsigned_loopback=true on {bind})"
                );
                None
            }
            (None, true, false) => {
                anyhow::bail!(
                    "wacli: allow_unsigned_loopback=true but webhook_listen ({bind}) is not a loopback address; refusing to run unsigned on a non-loopback bind"
                );
            }
            (None, false, _) => {
                anyhow::bail!(
                    "wacli: webhook_secret is required when the channel is enabled (set allow_unsigned_loopback=true only for loopback testing)"
                );
            }
        };

        let path = if cfg.webhook_path.starts_with('/') {
            cfg.webhook_path.clone()
        } else {
            format!("/{}", cfg.webhook_path)
        };

        let state = WebhookState {
            cfg: cfg.clone(),
            secret,
            tx,
            replay: self.replay.clone(),
            self_outbound: self.self_outbound.clone(),
            artifact_owner: self.artifact_owner.clone(),
            max_image_bytes: self.max_image_bytes,
        };

        let app = Router::new().route(&path, post(handle_wacli_webhook)).with_state(state);

        let listener = TcpListener::bind(bind)
            .await
            .with_context(|| format!("wacli: failed to bind webhook server at {bind}"))?;
        let local = listener.local_addr().unwrap_or(bind);
        tracing::info!("wacli: webhook server listening on http://{local}{path}");

        super::webhook_server::serve_until_dropped(listener, app)
            .await
            .context("wacli webhook server stopped unexpectedly")?;
        Ok(())
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        // Media markers (`[IMAGE:...]`, `[VOICE:...]`, …) become real WhatsApp
        // attachments via `wacli send file` / `wacli send voice`. A message
        // without markers keeps the plain `wacli send text` path, and anything
        // that cannot be attached falls back to the literal marker text so no
        // information is lost.
        let (clean_text, media) = extract_outgoing_media(&message.content)?;
        if media.is_empty() {
            return self.send_text(&message.recipient, &message.content).await;
        }
        self.send_with_media(message, &clean_text, &media).await
    }

    async fn health_check(&self) -> bool {
        // The webhook server liveness is supervised by the listener loop. As a
        // lightweight readiness signal, verify the outbound CLI is invocable.
        let mut cmd = tokio::process::Command::new(self.cli_binary());
        cmd.arg("--version").kill_on_drop(true);
        match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
            Ok(Ok(output)) => output.status.success(),
            Ok(Err(e)) => {
                tracing::debug!(
                    "wacli health_check: failed to run '{} --version': {e}",
                    self.cli_binary()
                );
                false
            }
            Err(_) => {
                tracing::debug!("wacli health_check: '{} --version' timed out", self.cli_binary());
                false
            }
        }
    }

    async fn start_typing(&self, recipient: &str) -> Result<()> {
        self.set_presence(recipient, "typing").await
    }

    async fn stop_typing(&self, recipient: &str) -> Result<()> {
        self.set_presence(recipient, "paused").await
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            edit: false,
            delete: false,
            thread: false,
            react: false,
        }
    }
}

#[cfg(test)]
mod tests;

/// Outbound media send: marker → `wacli send file|voice` argv, workspace
/// confinement, text fallback, and temp-file lifetime.
///
/// Every case drives a fake `wacli` binary that records the real `argv` it was
/// spawned with, so the assertions cover the process boundary rather than a
/// string built in Rust.
#[cfg(all(test, unix))]
mod outbound_media_tests;
