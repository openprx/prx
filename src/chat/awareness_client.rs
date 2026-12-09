//! Live loopback `DaemonAwarenessClient` and in-memory `AwarenessViewState` for `prx chat` (`PRX-REQ-AWARE-01`).
//!
//! Consumes `/api/awareness/{snapshot,ws,terminal-heartbeat}` from a running local/configured
//! `prx daemon` using either `[chat.daemon]` or the zero-config `<config_dir>/runtime.json` and
//! `0600` `<config_dir>/awareness.token` pair (`AWARE-07`), with automatic `?cursor=<gen>:<seq>`
//! reconnect, `1s..15s` jittered exponential backoff, `pong`/`resync` control frames, and honest
//! `local_process` fallback via [`AwarenessHub::global`] when no daemon is reachable (`AWARE-04`, `AWARE-06`).

use crate::config::Config;
use crate::observability::awareness::{
    AwarenessCallerScope, AwarenessEnvelope, AwarenessHub, AwarenessSnapshot, ChannelConnectionState,
    MAX_RECENT_HISTORY, MessageFlowStage, PipelineSelfHealth, RedactedOperationalState, ResyncReason,
    ServerAwarenessFrame, format_awareness_cursor, sanitize_awareness_text,
};
use crate::runtime::host_bootstrap::{awareness_token_path, runtime_path};
use axum::http::{HeaderValue, header};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Environment variable that disables instance awareness for the current `prx chat` process (`AWARE-07`).
pub const DISABLE_AWARENESS_ENV: &str = "PRX_DISABLE_AWARENESS";

/// Maximum age (`30s` = `2 * 15s` WS heartbeat period) before a quiet `Live` daemon link degrades to `Stale`.
pub const DAEMON_STALE_THRESHOLD_MS: i64 = 30_000;

const TERMINAL_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const TERMINAL_HEARTBEAT_TTL_MS: u64 = 30_000;
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(4);
const HTTP_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(3);
const BACKOFF_MIN_MS: u64 = 1_000;
const BACKOFF_MAX_MS: u64 = 15_000;
const MAX_RUNTIME_JSON_BYTES: u64 = 16 * 1024;
const MAX_TOKEN_FILE_BYTES: u64 = 256;
const MAX_ENTITIES_TRACKED: usize = 512;

/// Pure parser for `PRX_DISABLE_AWARENESS` values (`"1"` or `"true"`, case-insensitive).
#[must_use]
pub fn parse_disable_awareness_env(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .is_some_and(|val| val == "1" || val.eq_ignore_ascii_case("true"))
}

/// Check whether `PRX_DISABLE_AWARENESS=1` (or `true`) disables awareness in this process.
#[must_use]
pub fn is_awareness_disabled_by_env() -> bool {
    let val = std::env::var(DISABLE_AWARENESS_ENV).ok();
    parse_disable_awareness_env(val.as_deref())
}

/// Why awareness is currently inactive in `prx chat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwarenessDisableReason {
    /// Disabled by `PRX_DISABLE_AWARENESS=1`.
    EnvOverride,
    /// Disabled by `[chat] awareness_enabled = false` (can be overridden in session via `/aware on`).
    ConfigDisabled,
    /// Disabled in the current session via `/aware off`.
    SessionOff,
    /// Disabled for non-interactive `-m` one-shot execution.
    OneShot,
}

/// Outcome of `/aware on` or `/aware off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwarenessToggleResult {
    Enabled,
    Disabled,
    BlockedByEnv,
    BlockedByOneShot,
}

/// Honest connection & freshness disposition of the daemon awareness stream (`AWARE-06`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonConnectionStatus {
    /// Active WS subscription with daemon contact within [`DAEMON_STALE_THRESHOLD_MS`].
    Live,
    /// WS open or recently seen, but last daemon frame exceeded [`DAEMON_STALE_THRESHOLD_MS`].
    Stale,
    /// Actively reconnecting or performing a snapshot resync after transient loss/lag.
    Resyncing,
    /// Daemon URL or `runtime.json` was configured/present, but the daemon is unreachable.
    Disconnected,
    /// Standalone `prx chat` with no `chat.daemon.url` and no `<config_dir>/runtime.json`;
    /// displays local in-process [`AwarenessHub::global`] state labeled `source=local_process`.
    OfflineLocal,
}

impl DaemonConnectionStatus {
    #[must_use]
    pub const fn badge_token(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Stale => "stale",
            Self::Resyncing => "resyncing",
            Self::Disconnected => "disconnected",
            Self::OfflineLocal => "offline",
        }
    }

    #[must_use]
    pub const fn is_healthy_live(self) -> bool {
        matches!(self, Self::Live)
    }
}

/// Read-only section filter tabs inside `FocusTarget::Awareness` (`Alt+A` / `/aware`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AwarenessSection {
    #[default]
    All,
    Channels,
    Flows,
    WorkersSchedules,
    ProvidersSystem,
}

impl AwarenessSection {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Channels,
        Self::Flows,
        Self::WorkersSchedules,
        Self::ProvidersSystem,
    ];

    #[must_use]
    pub const fn from_digit(ch: char) -> Option<Self> {
        match ch {
            '1' => Some(Self::All),
            '2' => Some(Self::Channels),
            '3' => Some(Self::Flows),
            '4' => Some(Self::WorkersSchedules),
            '5' => Some(Self::ProvidersSystem),
            _ => None,
        }
    }

    #[must_use]
    pub const fn number(self) -> u8 {
        match self {
            Self::All => 1,
            Self::Channels => 2,
            Self::Flows => 3,
            Self::WorkersSchedules => 4,
            Self::ProvidersSystem => 5,
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::Channels,
            Self::Channels => Self::Flows,
            Self::Flows => Self::WorkersSchedules,
            Self::WorkersSchedules => Self::ProvidersSystem,
            Self::ProvidersSystem => Self::All,
        }
    }

    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::All => Self::ProvidersSystem,
            Self::Channels => Self::All,
            Self::Flows => Self::Channels,
            Self::WorkersSchedules => Self::Flows,
            Self::ProvidersSystem => Self::WorkersSchedules,
        }
    }
}

/// Immutable point-in-time view consumed by TUI rendering (`RenderSource::Mirror` & `Snapshot`)
/// and by the turn-boundary operational delta formatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwarenessViewState {
    pub enabled: bool,
    /// Set when the operator explicitly enabled/pinned awareness in session (`/aware on`).
    pub ribbon_pinned: bool,
    pub daemon_status: DaemonConnectionStatus,
    /// Redacted daemon base URL (`redact_endpoint_userinfo`), if known.
    pub daemon_url: Option<String>,
    pub last_daemon_contact_ms: Option<i64>,
    pub observed_at_ms: i64,
    pub stream_generation: u64,
    pub watermark_hub_seq: u64,
    pub cursor: Option<String>,
    pub last_resync_reason: Option<ResyncReason>,
    pub lagged_frames_total: u64,
    pub local_fallback_active: bool,
    pub pipeline_health: PipelineSelfHealth,
    pub channels: Vec<AwarenessEnvelope>,
    pub active_flows: Vec<AwarenessEnvelope>,
    pub active_workers: Vec<AwarenessEnvelope>,
    pub schedules: Vec<AwarenessEnvelope>,
    pub providers: Vec<AwarenessEnvelope>,
    pub system: Option<AwarenessEnvelope>,
    pub recent_history: Vec<AwarenessEnvelope>,
}

impl AwarenessViewState {
    /// Evaluate daemon freshness against `now_ms`, degrading `Live` -> `Stale` when quiet > `30s` (`AW-T06`).
    #[must_use]
    pub const fn effective_daemon_status(&self, now_ms: i64) -> DaemonConnectionStatus {
        match self.daemon_status {
            DaemonConnectionStatus::Live => {
                if let Some(last_ms) = self.last_daemon_contact_ms {
                    if now_ms.saturating_sub(last_ms) > DAEMON_STALE_THRESHOLD_MS {
                        DaemonConnectionStatus::Stale
                    } else {
                        DaemonConnectionStatus::Live
                    }
                } else {
                    DaemonConnectionStatus::Stale
                }
            }
            other => other,
        }
    }

    /// Whether standalone `OfflineLocal` mode has local process operational rows worth surfacing in the 1-row ribbon.
    #[must_use]
    pub fn has_notable_local_activity(&self) -> bool {
        !self.channels.is_empty()
            || !self.active_flows.is_empty()
            || !self.active_workers.is_empty()
            || !self.schedules.is_empty()
            || self.providers.iter().any(|env| {
                matches!(
                    &env.redacted_state,
                    RedactedOperationalState::Provider(p) if !p.available || p.rate_limited
                )
            })
    }

    /// Whether the 1-row `INSTANCE` ribbon should be shown when viewport dimensions allow it.
    ///
    /// Hidden by default on startup (`ribbon_pinned == false`) so real-time status lives in
    /// `/status` and `Alt+A` / `/aware` without consuming top chrome rows; shown when pinned
    /// via `/aware on`.
    #[must_use]
    pub const fn should_show_ribbon(&self) -> bool {
        self.enabled && self.ribbon_pinned
    }
}

/// Follow-up action requested by [`AwarenessLiveModel::apply_server_frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameControlAction {
    None,
    SendPong,
    SendResync,
}

/// Pure deterministic client state machine folding `ServerAwarenessFrame`s and `local_process` fallbacks.
#[derive(Debug, Clone)]
pub struct AwarenessLiveModel {
    ribbon_pinned: bool,
    daemon_status: DaemonConnectionStatus,
    daemon_url: Option<String>,
    last_daemon_contact_ms: Option<i64>,
    observed_at_ms: i64,
    stream_generation: u64,
    watermark_hub_seq: u64,
    last_resync_reason: Option<ResyncReason>,
    lagged_frames_total: u64,
    local_fallback_active: bool,
    pipeline_health: PipelineSelfHealth,
    channels: BTreeMap<Arc<str>, AwarenessEnvelope>,
    active_flows: BTreeMap<Arc<str>, AwarenessEnvelope>,
    active_workers: BTreeMap<Arc<str>, AwarenessEnvelope>,
    schedules: BTreeMap<Arc<str>, AwarenessEnvelope>,
    providers: BTreeMap<Arc<str>, AwarenessEnvelope>,
    system: Option<AwarenessEnvelope>,
    recent_history: VecDeque<AwarenessEnvelope>,
}

impl Default for AwarenessLiveModel {
    fn default() -> Self {
        Self::new(false)
    }
}

impl AwarenessLiveModel {
    #[must_use]
    pub fn new(ribbon_pinned: bool) -> Self {
        Self {
            ribbon_pinned,
            daemon_status: DaemonConnectionStatus::OfflineLocal,
            daemon_url: None,
            last_daemon_contact_ms: None,
            observed_at_ms: Utc::now().timestamp_millis(),
            stream_generation: 0,
            watermark_hub_seq: 0,
            last_resync_reason: None,
            lagged_frames_total: 0,
            local_fallback_active: true,
            pipeline_health: PipelineSelfHealth::default(),
            channels: BTreeMap::new(),
            active_flows: BTreeMap::new(),
            active_workers: BTreeMap::new(),
            schedules: BTreeMap::new(),
            providers: BTreeMap::new(),
            system: None,
            recent_history: VecDeque::with_capacity(MAX_RECENT_HISTORY),
        }
    }

    pub const fn set_ribbon_pinned(&mut self, pinned: bool) {
        self.ribbon_pinned = pinned;
    }

    /// Resumable `<stream_generation>:<watermark_hub_seq>` cursor when a daemon generation is active.
    #[must_use]
    pub fn resume_cursor(&self) -> Option<String> {
        (self.stream_generation > 0).then(|| format_awareness_cursor(self.stream_generation, self.watermark_hub_seq))
    }

    /// Apply one [`ServerAwarenessFrame`] from `/api/awareness/ws`.
    pub fn apply_server_frame(
        &mut self,
        frame: ServerAwarenessFrame,
        daemon_url: &str,
        now_ms: i64,
    ) -> FrameControlAction {
        self.daemon_url = Some(crate::providers::redact_endpoint_userinfo(daemon_url).into_owned());
        self.daemon_status = DaemonConnectionStatus::Live;
        self.last_daemon_contact_ms = Some(now_ms);
        self.observed_at_ms = now_ms;
        self.local_fallback_active = false;
        self.channels.retain(|_, env| {
            !matches!(
                &env.redacted_state,
                RedactedOperationalState::Channel(ch) if ch.source.as_ref() == "local_process"
            )
        });

        match frame {
            ServerAwarenessFrame::ResyncSnapshot {
                resync_reason,
                stream_generation,
                watermark_hub_seq,
                snapshot,
                ..
            } => {
                self.replace_from_snapshot(*snapshot, stream_generation, watermark_hub_seq, resync_reason);
                FrameControlAction::None
            }
            ServerAwarenessFrame::Event { envelope } => {
                if self.stream_generation != 0 && envelope.stream_generation != self.stream_generation {
                    return FrameControlAction::SendResync;
                }
                if self.stream_generation == 0 {
                    self.stream_generation = envelope.stream_generation;
                }
                if envelope.hub_seq <= self.watermark_hub_seq {
                    // Idempotent replay deduplication across snapshot-to-stream handoff.
                    return FrameControlAction::None;
                }
                self.watermark_hub_seq = envelope.hub_seq;
                self.apply_envelope(*envelope);
                FrameControlAction::None
            }
            ServerAwarenessFrame::Lagged {
                skipped_frames,
                stream_generation,
                resync_recommended,
                ..
            } => {
                self.lagged_frames_total = self.lagged_frames_total.saturating_add(skipped_frames);
                if resync_recommended || (self.stream_generation != 0 && stream_generation != self.stream_generation) {
                    self.daemon_status = DaemonConnectionStatus::Resyncing;
                    FrameControlAction::SendResync
                } else {
                    FrameControlAction::None
                }
            }
            ServerAwarenessFrame::Heartbeat {
                stream_generation,
                watermark_hub_seq,
                observed_at_ms,
            } => {
                self.observed_at_ms = observed_at_ms.max(now_ms);
                if self.stream_generation != 0 && stream_generation != self.stream_generation {
                    self.daemon_status = DaemonConnectionStatus::Resyncing;
                    return FrameControlAction::SendResync;
                }
                if watermark_hub_seq > self.watermark_hub_seq && self.stream_generation == 0 {
                    self.stream_generation = stream_generation;
                }
                FrameControlAction::SendPong
            }
        }
    }

    fn replace_from_snapshot(
        &mut self,
        snapshot: AwarenessSnapshot,
        stream_generation: u64,
        watermark_hub_seq: u64,
        reason: ResyncReason,
    ) {
        self.stream_generation = stream_generation;
        self.watermark_hub_seq = watermark_hub_seq;
        self.last_resync_reason = Some(reason);
        self.pipeline_health = snapshot.pipeline_health;
        self.channels.clear();
        for env in snapshot.channels {
            Self::insert_capped(&mut self.channels, Arc::clone(&env.entity_id), env);
        }
        self.active_flows.clear();
        for env in snapshot.active_flows {
            Self::insert_capped(&mut self.active_flows, Arc::clone(&env.entity_id), env);
        }
        self.active_workers.clear();
        for env in snapshot.active_workers {
            Self::insert_capped(&mut self.active_workers, Arc::clone(&env.entity_id), env);
        }
        self.schedules.clear();
        for env in snapshot.schedules {
            Self::insert_capped(&mut self.schedules, Arc::clone(&env.entity_id), env);
        }
        self.providers.clear();
        for env in snapshot.providers {
            Self::insert_capped(&mut self.providers, Arc::clone(&env.entity_id), env);
        }
        self.system = snapshot.system;
        self.recent_history.clear();
        for env in snapshot.recent_history {
            self.push_recent_history(env);
        }
    }

    fn apply_envelope(&mut self, envelope: AwarenessEnvelope) {
        match &envelope.redacted_state {
            RedactedOperationalState::Channel(_) => {
                Self::insert_capped(&mut self.channels, Arc::clone(&envelope.entity_id), envelope);
            }
            RedactedOperationalState::MessageFlow(flow) => {
                if matches!(flow.stage, MessageFlowStage::TerminalOutcome { .. }) {
                    self.active_flows.remove(&envelope.entity_id);
                    self.push_recent_history(envelope);
                } else {
                    Self::insert_capped(&mut self.active_flows, Arc::clone(&envelope.entity_id), envelope);
                }
            }
            RedactedOperationalState::Worker(worker) => {
                if worker.status.is_active() {
                    Self::insert_capped(&mut self.active_workers, Arc::clone(&envelope.entity_id), envelope);
                } else {
                    self.active_workers.remove(&envelope.entity_id);
                    self.push_recent_history(envelope);
                }
            }
            RedactedOperationalState::Schedule(sched) => {
                if sched.status.is_terminal_run() {
                    self.schedules.remove(&envelope.entity_id);
                    self.push_recent_history(envelope);
                } else {
                    Self::insert_capped(&mut self.schedules, Arc::clone(&envelope.entity_id), envelope);
                }
            }
            RedactedOperationalState::Provider(prov) => {
                Self::insert_capped(&mut self.providers, Arc::clone(&envelope.entity_id), envelope.clone());
                if prov.latency_ms.is_some() || prov.last_outcome_ok == Some(false) {
                    self.push_recent_history(envelope);
                }
            }
            RedactedOperationalState::MemoryIndex(_) => {
                self.push_recent_history(envelope);
            }
            RedactedOperationalState::System(_) => {
                self.system = Some(envelope);
            }
            RedactedOperationalState::PipelineHealth(health) => {
                self.pipeline_health = *health;
            }
        }
    }

    fn insert_capped(map: &mut BTreeMap<Arc<str>, AwarenessEnvelope>, key: Arc<str>, env: AwarenessEnvelope) {
        if !map.contains_key(&key) && map.len() >= MAX_ENTITIES_TRACKED {
            if let Some(first_key) = map.keys().next().cloned() {
                map.remove(&first_key);
            }
        }
        map.insert(key, env);
    }

    fn push_recent_history(&mut self, env: AwarenessEnvelope) {
        if self.recent_history.len() >= MAX_RECENT_HISTORY {
            self.recent_history.pop_front();
        }
        self.recent_history.push_back(env);
    }

    /// Mark the daemon unreachable (`Resyncing`, `Disconnected`, or `OfflineLocal`), degrade any
    /// previously cached daemon-sourced `Connected` channels to `Stale` so no misleading green
    /// badge survives a dropped connection (`AWARE-06`), and fold in local in-process [`AwarenessHub`] items.
    pub fn mark_daemon_unreachable(
        &mut self,
        status: DaemonConnectionStatus,
        daemon_url: Option<&str>,
        local_snapshot: AwarenessSnapshot,
        now_ms: i64,
    ) {
        self.daemon_status = status;
        self.daemon_url = daemon_url.map(|u| crate::providers::redact_endpoint_userinfo(u).into_owned());
        self.observed_at_ms = now_ms;
        self.local_fallback_active = true;

        // Remove stale local_process entries before re-merging fresh local snapshot.
        self.channels.retain(|_, env| {
            !matches!(
                &env.redacted_state,
                RedactedOperationalState::Channel(ch) if ch.source.as_ref() == "local_process"
            )
        });

        for mut env in local_snapshot.channels {
            if let RedactedOperationalState::Channel(ch) = &mut env.redacted_state {
                ch.source = Arc::from("local_process");
            }
            Self::insert_capped(&mut self.channels, Arc::clone(&env.entity_id), env);
        }
        for env in local_snapshot.active_flows {
            Self::insert_capped(&mut self.active_flows, Arc::clone(&env.entity_id), env);
        }
        for env in local_snapshot.active_workers {
            Self::insert_capped(&mut self.active_workers, Arc::clone(&env.entity_id), env);
        }
        for env in local_snapshot.schedules {
            Self::insert_capped(&mut self.schedules, Arc::clone(&env.entity_id), env);
        }
        for env in local_snapshot.providers {
            Self::insert_capped(&mut self.providers, Arc::clone(&env.entity_id), env);
        }
        if self.system.is_none() {
            self.system = local_snapshot.system;
        }
        if self.stream_generation == 0 {
            self.pipeline_health = local_snapshot.pipeline_health;
            self.recent_history.clear();
            for env in local_snapshot.recent_history {
                self.push_recent_history(env);
            }
        }
    }

    #[must_use]
    pub fn snapshot_view(&self) -> Arc<AwarenessViewState> {
        let channels: Vec<AwarenessEnvelope> = self
            .channels
            .values()
            .map(|env| {
                let mut cloned = env.clone();
                if self.daemon_status != DaemonConnectionStatus::Live
                    && let RedactedOperationalState::Channel(ch) = &mut cloned.redacted_state
                    && ch.source.as_ref() != "local_process"
                    && matches!(
                        ch.state,
                        ChannelConnectionState::Connected | ChannelConnectionState::Connecting
                    )
                {
                    ch.state = ChannelConnectionState::Stale;
                }
                cloned
            })
            .collect();
        Arc::new(AwarenessViewState {
            enabled: true,
            ribbon_pinned: self.ribbon_pinned,
            daemon_status: self.daemon_status,
            daemon_url: self.daemon_url.clone(),
            last_daemon_contact_ms: self.last_daemon_contact_ms,
            observed_at_ms: self.observed_at_ms,
            stream_generation: self.stream_generation,
            watermark_hub_seq: self.watermark_hub_seq,
            cursor: self.resume_cursor(),
            last_resync_reason: self.last_resync_reason,
            lagged_frames_total: self.lagged_frames_total,
            local_fallback_active: self.local_fallback_active,
            pipeline_health: self.pipeline_health,
            channels,
            active_flows: self.active_flows.values().cloned().collect(),
            active_workers: self.active_workers.values().cloned().collect(),
            schedules: self.schedules.values().cloned().collect(),
            providers: self.providers.values().cloned().collect(),
            system: self.system.clone(),
            recent_history: self.recent_history.iter().cloned().collect(),
        })
    }
}

#[derive(Debug, Deserialize)]
struct RuntimeJsonDescriptor {
    api_base: String,
    #[serde(default)]
    owner_id: Option<String>,
}

struct ResolvedDaemonTarget {
    api_base: String,
    token: Option<Zeroizing<String>>,
    owner_id: Option<String>,
}

fn read_bounded_utf8(path: &std::path::Path, max_bytes: u64) -> Option<Zeroizing<String>> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Zeroizing::new(String::new());
    file.take(max_bytes.saturating_add(1)).read_to_string(&mut buf).ok()?;
    if (buf.len() as u64) > max_bytes {
        return None;
    }
    Some(buf)
}

fn resolve_daemon_target(config: &Config) -> Option<ResolvedDaemonTarget> {
    let configured_url = config.chat.daemon.url.trim();
    let runtime_desc = runtime_path(config)
        .ok()
        .and_then(|path| read_bounded_utf8(&path, MAX_RUNTIME_JSON_BYTES))
        .and_then(|raw| serde_json::from_str::<RuntimeJsonDescriptor>(&raw).ok());

    let api_base = if !configured_url.is_empty() {
        configured_url.trim_end_matches('/').to_string()
    } else if let Some(desc) = runtime_desc.as_ref() {
        let trimmed = desc.api_base.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return None;
        }
        trimmed.to_string()
    } else {
        return None;
    };

    let configured_token = config.chat.daemon.token.trim();
    let token = if !configured_token.is_empty() {
        Some(Zeroizing::new(configured_token.to_string()))
    } else if let Some(file_tok) = awareness_token_path(config)
        .ok()
        .and_then(|path| read_bounded_utf8(&path, MAX_TOKEN_FILE_BYTES))
        .and_then(|raw| {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| Zeroizing::new(trimmed.to_string()))
        })
    {
        Some(file_tok)
    } else {
        crate::chat::sessions::daemon::operator_token(config).map(Zeroizing::new)
    };

    Some(ResolvedDaemonTarget {
        api_base,
        token,
        owner_id: runtime_desc.and_then(|d| d.owner_id),
    })
}

fn ws_url_for_api_base(api_base: &str, resume_cursor: Option<&str>) -> Option<String> {
    let trimmed = api_base.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        return None;
    };
    match resume_cursor {
        Some(cursor) if !cursor.is_empty() => Some(format!(
            "{ws_base}/api/awareness/ws?cursor={}",
            urlencoding::encode(cursor)
        )),
        _ => Some(format!("{ws_base}/api/awareness/ws")),
    }
}

fn build_local_caller_scope(config: &Config, owner_hint: Option<&str>) -> AwarenessCallerScope {
    let workspace_id: Arc<str> = Arc::from(config.workspace_id().into_owned());
    let owner_id = owner_hint
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            crate::security::install_owner::load_or_create(&config.workspace_dir)
                .ok()
                .map(|id| id.to_string())
        })
        .unwrap_or_else(|| "local_process".to_string());
    AwarenessCallerScope::tier1_owner(workspace_id, owner_id)
}

fn jittered_backoff(min_ms: u64, attempt: u32) -> Duration {
    let shift = attempt.min(4);
    let base_ms = min_ms
        .max(25)
        .saturating_mul(1_u64.checked_shl(shift).unwrap_or(16))
        .min(BACKOFF_MAX_MS);
    let jitter_cap = (min_ms / 3).clamp(15, 350);
    let jitter_ms = u64::from(rand::random::<u16>()) % jitter_cap;
    Duration::from_millis(base_ms.saturating_add(jitter_ms).min(BACKOFF_MAX_MS))
}

#[derive(Debug, Clone)]
struct TerminalHeartbeatState {
    session_key: String,
    in_flight_turns: usize,
}

struct WorkerSlot {
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

struct ClientControlState {
    session_override: Option<bool>,
    ribbon_pinned: bool,
    worker: Option<WorkerSlot>,
}

/// Background loopback daemon awareness subscriber & terminal heartbeat reporter (`AWARE-04`, `AWARE-06`, `AWARE-07`).
pub struct DaemonAwarenessClient {
    config: Config,
    local_hub: Arc<AwarenessHub>,
    config_enabled: bool,
    env_disabled: bool,
    force_disabled: bool,
    backoff_min_ms: u64,
    control: Mutex<ClientControlState>,
    heartbeat_state: Arc<Mutex<TerminalHeartbeatState>>,
    heartbeat_notify: Arc<Notify>,
    view_tx: watch::Sender<Option<Arc<AwarenessViewState>>>,
    view_rx: watch::Receiver<Option<Arc<AwarenessViewState>>>,
}

impl DaemonAwarenessClient {
    /// Start the awareness client using [`AwarenessHub::global`] as the local in-process fallback.
    #[must_use]
    pub fn start(config: &Config, initial_session_key: &str, force_disabled: bool) -> Arc<Self> {
        Self::start_with_hub(
            config,
            initial_session_key,
            force_disabled,
            is_awareness_disabled_by_env(),
            Arc::clone(AwarenessHub::global()),
        )
    }

    /// Start the awareness client with an explicit local fallback [`AwarenessHub`] and env flag (for deterministic tests).
    #[must_use]
    pub fn start_with_hub(
        config: &Config,
        initial_session_key: &str,
        force_disabled: bool,
        env_disabled: bool,
        local_hub: Arc<AwarenessHub>,
    ) -> Arc<Self> {
        Self::start_with_options(
            config,
            initial_session_key,
            force_disabled,
            env_disabled,
            local_hub,
            BACKOFF_MIN_MS,
        )
    }

    #[must_use]
    fn start_with_options(
        config: &Config,
        initial_session_key: &str,
        force_disabled: bool,
        env_disabled: bool,
        local_hub: Arc<AwarenessHub>,
        backoff_min_ms: u64,
    ) -> Arc<Self> {
        let (view_tx, view_rx) = watch::channel(None);
        let client = Arc::new(Self {
            config: config.clone(),
            local_hub,
            config_enabled: config.chat.awareness_enabled,
            env_disabled,
            force_disabled,
            backoff_min_ms,
            control: Mutex::new(ClientControlState {
                session_override: None,
                ribbon_pinned: false,
                worker: None,
            }),
            heartbeat_state: Arc::new(Mutex::new(TerminalHeartbeatState {
                session_key: sanitize_session_key_for_heartbeat(initial_session_key),
                in_flight_turns: 0,
            })),
            heartbeat_notify: Arc::new(Notify::new()),
            view_tx,
            view_rx,
        });

        if client.is_enabled() {
            client.ensure_worker_running();
        }
        client
    }

    /// Whether instance awareness is currently active.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.disable_reason().is_none()
    }

    /// Return the active disablement reason, or `None` when awareness is running.
    #[must_use]
    pub fn disable_reason(&self) -> Option<AwarenessDisableReason> {
        if self.force_disabled {
            return Some(AwarenessDisableReason::OneShot);
        }
        if self.env_disabled {
            return Some(AwarenessDisableReason::EnvOverride);
        }
        let guard = self.control.lock();
        match guard.session_override {
            Some(true) => None,
            Some(false) => Some(AwarenessDisableReason::SessionOff),
            None if self.config_enabled => None,
            None => Some(AwarenessDisableReason::ConfigDisabled),
        }
    }

    /// Subscribe to immutable [`AwarenessViewState`] snapshots (`None` when disabled).
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<Option<Arc<AwarenessViewState>>> {
        self.view_rx.clone()
    }

    /// Borrow/clone the latest [`AwarenessViewState`], if enabled and initialized.
    #[must_use]
    pub fn current_view(&self) -> Option<Arc<AwarenessViewState>> {
        self.view_rx.borrow().clone()
    }

    /// Dynamically enable (`/aware on`) or disable (`/aware off`) awareness in the running chat session.
    pub fn set_session_enabled(self: &Arc<Self>, enabled: bool) -> AwarenessToggleResult {
        if self.force_disabled {
            return AwarenessToggleResult::BlockedByOneShot;
        }
        if self.env_disabled && enabled {
            return AwarenessToggleResult::BlockedByEnv;
        }

        if enabled {
            {
                let mut guard = self.control.lock();
                guard.session_override = Some(true);
                guard.ribbon_pinned = true;
            }
            match self.current_view() {
                Some(existing) if !existing.ribbon_pinned => {
                    let mut pinned = (*existing).clone();
                    pinned.ribbon_pinned = true;
                    let _ = self.view_tx.send(Some(Arc::new(pinned)));
                }
                Some(_) => {}
                None => {
                    let mut initial_model = AwarenessLiveModel::new(true);
                    let target = resolve_daemon_target(&self.config);
                    self.publish_unreachable_state(&mut initial_model, target.is_some(), target.as_ref());
                }
            }
            self.ensure_worker_running();
            self.heartbeat_notify.notify_one();
            AwarenessToggleResult::Enabled
        } else {
            let old_worker = {
                let mut guard = self.control.lock();
                guard.session_override = Some(false);
                guard.ribbon_pinned = false;
                guard.worker.take()
            };
            let _ = self.view_tx.send(None);
            if let Some(slot) = old_worker {
                slot.cancel.cancel();
                slot.handle.abort();
            }
            AwarenessToggleResult::Disabled
        }
    }

    /// Record turn start/end or session switch and trigger an immediate loopback terminal heartbeat.
    pub fn notify_turn_state(&self, session_key: &str, in_flight_turns: usize) {
        {
            let mut hb = self.heartbeat_state.lock();
            hb.session_key = sanitize_session_key_for_heartbeat(session_key);
            hb.in_flight_turns = in_flight_turns;
        }
        if self.is_enabled() {
            self.heartbeat_notify.notify_one();
        }
    }

    /// Gracefully stop the background awareness task and emit a best-effort `"disconnected"` terminal heartbeat.
    pub async fn shutdown(&self) {
        let old_worker = {
            let mut guard = self.control.lock();
            guard.worker.take()
        };
        let _ = self.view_tx.send(None);
        if let Some(slot) = old_worker {
            slot.cancel.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(1), slot.handle).await;
        }
    }

    fn ensure_worker_running(self: &Arc<Self>) {
        let mut guard = self.control.lock();
        if guard
            .worker
            .as_ref()
            .is_some_and(|slot| !slot.handle.is_finished() && !slot.cancel.is_cancelled())
        {
            return;
        }
        let cancel = CancellationToken::new();
        let ribbon_pinned = guard.ribbon_pinned;
        let worker_client = Arc::clone(self);
        let worker_cancel = cancel.clone();
        let handle = tokio::spawn(async move {
            worker_client.run_worker_loop(worker_cancel, ribbon_pinned).await;
        });
        guard.worker = Some(WorkerSlot { cancel, handle });
    }

    fn current_ribbon_pinned(&self) -> bool {
        self.control.lock().ribbon_pinned
    }

    async fn run_worker_loop(self: Arc<Self>, cancel: CancellationToken, initial_pinned: bool) {
        let http_client = reqwest::Client::builder()
            .no_proxy()
            .timeout(HTTP_HEARTBEAT_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let mut model = AwarenessLiveModel::new(initial_pinned);
        let mut attempt: u32 = 0;
        let mut ever_had_daemon_target = false;
        let mut last_connected_target: Option<ResolvedDaemonTarget> = None;

        // Publish an immediate initial snapshot (local fallback until WS handshake succeeds)
        // so `/aware` and `Alt+A` have instant data on frame 1.
        self.publish_unreachable_state(&mut model, ever_had_daemon_target, None);

        loop {
            if cancel.is_cancelled() {
                break;
            }
            model.set_ribbon_pinned(self.current_ribbon_pinned());

            let Some(target) = resolve_daemon_target(&self.config) else {
                let status = if ever_had_daemon_target {
                    DaemonConnectionStatus::Disconnected
                } else {
                    DaemonConnectionStatus::OfflineLocal
                };
                let now_ms = Utc::now().timestamp_millis();
                let scope = build_local_caller_scope(&self.config, None);
                model.mark_daemon_unreachable(status, None, self.local_hub.snapshot(&scope), now_ms);
                let _ = self.view_tx.send(Some(model.snapshot_view()));

                let sleep_dur = jittered_backoff(self.backoff_min_ms, attempt.min(3));
                attempt = attempt.saturating_add(1);
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = self.heartbeat_notify.notified() => continue,
                    () = tokio::time::sleep(sleep_dur) => continue,
                }
            };

            ever_had_daemon_target = true;
            if attempt > 0 {
                let now_ms = Utc::now().timestamp_millis();
                let scope = build_local_caller_scope(&self.config, target.owner_id.as_deref());
                model.mark_daemon_unreachable(
                    DaemonConnectionStatus::Resyncing,
                    Some(&target.api_base),
                    self.local_hub.snapshot(&scope),
                    now_ms,
                );
                let _ = self.view_tx.send(Some(model.snapshot_view()));
            }

            let resume_cursor = model.resume_cursor();
            match connect_daemon_ws(&target, resume_cursor.as_deref()).await {
                Ok(mut ws_stream) => {
                    last_connected_target = Some(ResolvedDaemonTarget {
                        api_base: target.api_base.clone(),
                        token: target.token.clone(),
                        owner_id: target.owner_id.clone(),
                    });

                    // When resuming from a cursor with zero new ring events, prompt an immediate
                    // server Heartbeat frame so `daemon_status` returns to `Live` without waiting 15s.
                    if resume_cursor.is_some()
                        && send_ws_json_control(&mut ws_stream, r#"{"type":"ping"}"#)
                            .await
                            .is_err()
                    {
                        self.publish_unreachable_state(&mut model, true, Some(&target));
                        attempt = 1;
                        let backoff = jittered_backoff(self.backoff_min_ms, attempt);
                        tokio::select! {
                            () = cancel.cancelled() => break,
                            () = tokio::time::sleep(backoff) => continue,
                        }
                    }

                    // Send initial live terminal heartbeat so daemon observers see this TUI session immediately.
                    self.post_terminal_heartbeat(&http_client, &target, "connected").await;

                    let mut hb_interval = tokio::time::interval(TERMINAL_HEARTBEAT_INTERVAL);
                    hb_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    hb_interval.tick().await;

                    let mut freshness_tick = tokio::time::interval(Duration::from_secs(5));
                    freshness_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    freshness_tick.tick().await;

                    loop {
                        tokio::select! {
                            biased;
                            () = cancel.cancelled() => {
                                let _ = tokio::time::timeout(
                                    Duration::from_millis(250),
                                    ws_stream.close(None),
                                ).await;
                                break;
                            }
                            () = self.heartbeat_notify.notified() => {
                                let pinned = self.current_ribbon_pinned();
                                if model.ribbon_pinned != pinned {
                                    model.set_ribbon_pinned(pinned);
                                    let _ = self.view_tx.send(Some(model.snapshot_view()));
                                }
                                let state_word = if self.heartbeat_state.lock().in_flight_turns > 0 {
                                    "processing"
                                } else {
                                    "connected"
                                };
                                self.post_terminal_heartbeat(&http_client, &target, state_word).await;
                            }
                            inbound = ws_stream.next() => {
                                match inbound {
                                    Some(Ok(WsMessage::Text(text))) => {
                                        let Ok(frame) = serde_json::from_str::<ServerAwarenessFrame>(&text) else {
                                            break;
                                        };
                                        model.set_ribbon_pinned(self.current_ribbon_pinned());
                                        let action = model.apply_server_frame(
                                            frame,
                                            &target.api_base,
                                            Utc::now().timestamp_millis(),
                                        );
                                        let _ = self.view_tx.send(Some(model.snapshot_view()));
                                        match action {
                                            FrameControlAction::None => {}
                                            FrameControlAction::SendPong => {
                                                if send_ws_json_control(&mut ws_stream, r#"{"type":"pong"}"#)
                                                    .await
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            FrameControlAction::SendResync => {
                                                if send_ws_json_control(&mut ws_stream, r#"{"type":"resync"}"#)
                                                    .await
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    Some(Ok(WsMessage::Ping(payload))) => {
                                        if tokio::time::timeout(WS_SEND_TIMEOUT, ws_stream.send(WsMessage::Pong(payload)))
                                            .await
                                            .is_err()
                                        {
                                            break;
                                        }
                                    }
                                    Some(Ok(WsMessage::Pong(_))) => {}
                                    Some(Ok(WsMessage::Binary(_))) => {}
                                    Some(Ok(WsMessage::Frame(_))) => {}
                                    Some(Ok(WsMessage::Close(_)) | Err(_)) | None => {
                                        break;
                                    }
                                }
                            }
                            _ = hb_interval.tick() => {
                                let state_word = if self.heartbeat_state.lock().in_flight_turns > 0 {
                                    "processing"
                                } else {
                                    "connected"
                                };
                                self.post_terminal_heartbeat(&http_client, &target, state_word).await;
                            }
                            _ = freshness_tick.tick() => {
                                // Republish view when quiet > 30s so TUI flips `daemon:live` -> `daemon:stale` promptly.
                                let now_ms = Utc::now().timestamp_millis();
                                if model
                                    .last_daemon_contact_ms
                                    .is_some_and(|last| now_ms.saturating_sub(last) > DAEMON_STALE_THRESHOLD_MS)
                                {
                                    model.set_ribbon_pinned(self.current_ribbon_pinned());
                                    let _ = self.view_tx.send(Some(model.snapshot_view()));
                                }
                            }
                        }
                    }

                    if cancel.is_cancelled() {
                        break;
                    }
                    // Connection dropped unexpectedly: flip immediately to Disconnected (never stay green).
                    self.publish_unreachable_state(&mut model, true, Some(&target));
                    attempt = 1;
                }
                Err(_) => {
                    self.publish_unreachable_state(&mut model, true, Some(&target));
                    attempt = attempt.saturating_add(1);
                }
            }

            let backoff = jittered_backoff(self.backoff_min_ms, attempt);
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(backoff) => {}
            }
        }

        if let Some(target) = last_connected_target.as_ref() {
            let _ = tokio::time::timeout(
                Duration::from_millis(450),
                self.post_terminal_heartbeat(&http_client, target, "disconnected"),
            )
            .await;
        }
    }

    fn publish_unreachable_state(
        &self,
        model: &mut AwarenessLiveModel,
        had_daemon: bool,
        target: Option<&ResolvedDaemonTarget>,
    ) {
        model.set_ribbon_pinned(self.current_ribbon_pinned());
        let status = if had_daemon || target.is_some() {
            DaemonConnectionStatus::Disconnected
        } else {
            DaemonConnectionStatus::OfflineLocal
        };
        let scope = build_local_caller_scope(&self.config, target.and_then(|t| t.owner_id.as_deref()));
        model.mark_daemon_unreachable(
            status,
            target.map(|t| t.api_base.as_str()),
            self.local_hub.snapshot(&scope),
            Utc::now().timestamp_millis(),
        );
        let _ = self.view_tx.send(Some(model.snapshot_view()));
    }

    async fn post_terminal_heartbeat(
        &self,
        http_client: &reqwest::Client,
        target: &ResolvedDaemonTarget,
        state_word: &str,
    ) {
        let (session_key, in_flight_turns) = {
            let guard = self.heartbeat_state.lock();
            (
                guard.session_key.clone(),
                if state_word == "disconnected" {
                    0
                } else {
                    guard.in_flight_turns
                },
            )
        };
        let url = format!("{}/api/awareness/terminal-heartbeat", target.api_base);
        let mut req = http_client.post(url).json(&json!({
            "session_key": session_key,
            "state": state_word,
            "in_flight_turns": in_flight_turns,
            "pid": std::process::id(),
            "freshness_ttl_ms": TERMINAL_HEARTBEAT_TTL_MS,
        }));
        if let Some(tok) = target.token.as_ref() {
            req = req.bearer_auth(tok.as_str());
        }
        let _ = req.send().await;
    }
}

fn sanitize_session_key_for_heartbeat(raw: &str) -> String {
    let cleaned = sanitize_awareness_text(raw.trim());
    cleaned.chars().take(120).collect()
}

type DaemonWsStream = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_daemon_ws(
    target: &ResolvedDaemonTarget,
    resume_cursor: Option<&str>,
) -> anyhow::Result<DaemonWsStream> {
    let ws_url = ws_url_for_api_base(&target.api_base, resume_cursor)
        .ok_or_else(|| anyhow::anyhow!("invalid daemon api_base scheme"))?;
    let mut request = ws_url.into_client_request()?;
    if let Some(tok) = target.token.as_ref() {
        let header_val = HeaderValue::from_str(&format!("Bearer {}", tok.as_str()))?;
        request.headers_mut().insert(header::AUTHORIZATION, header_val);
    }
    let (stream, _) = tokio::time::timeout(WS_CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request)).await??;
    Ok(stream)
}

async fn send_ws_json_control(ws_stream: &mut DaemonWsStream, raw_json: &'static str) -> anyhow::Result<()> {
    tokio::time::timeout(WS_SEND_TIMEOUT, ws_stream.send(WsMessage::Text(raw_json.into()))).await??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observability::awareness::{
        AckStatus, AwarenessEntityScope, AwarenessPublishInput, ChannelStateSnapshot, FlowDirection,
        FlowTerminalOutcome, MessageFlowSnapshot, parse_awareness_cursor,
    };
    use crate::runtime::host_bootstrap::{RuntimeFile, verify_live_awareness_token};
    use axum::{
        Json, Router,
        body::{Body, to_bytes},
        extract::{
            ConnectInfo, Query, State,
            ws::{Message as AxumWsMessage, WebSocket, WebSocketUpgrade},
        },
        http::{HeaderMap, StatusCode},
        response::{IntoResponse, Response},
        routing::{get, post},
    };
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn disable_env_parser_recognizes_one_and_true_case_insensitively() {
        assert!(parse_disable_awareness_env(Some("1")));
        assert!(parse_disable_awareness_env(Some(" true ")));
        assert!(parse_disable_awareness_env(Some("TRUE")));
        assert!(!parse_disable_awareness_env(Some("0")));
        assert!(!parse_disable_awareness_env(Some("false")));
        assert!(!parse_disable_awareness_env(Some("")));
        assert!(!parse_disable_awareness_env(None));
    }

    #[test]
    fn live_model_deduplicates_replayed_events_moves_terminals_to_history_and_degrades_stale() -> anyhow::Result<()> {
        let hub = AwarenessHub::new();
        let scope = AwarenessCallerScope::tier1_owner("ws-test", "api:install:owner1");
        let entity_scope = AwarenessEntityScope::for_owner("ws-test", "api:install:owner1");

        hub.publish(AwarenessPublishInput::new(
            "ramflux",
            "channel:ramflux:acc1",
            entity_scope.clone(),
            RedactedOperationalState::Channel(ChannelStateSnapshot {
                channel: Arc::from("ramflux"),
                account_label: Some(Arc::from("acc1")),
                bound_agent: Some(Arc::from("main")),
                state: ChannelConnectionState::Connected,
                source: Arc::from("ramflux_bridge"),
                observed_at_ms: 1_000,
                freshness_ttl_ms: 15_000,
                delivery_ack_supported: true,
                recipient_read_supported: false,
                last_ok_at_ms: Some(1_000),
                last_inbound_ms_ago: None,
                last_outbound_ms_ago: None,
                outbox_pending: Some(0),
                in_flight_turns: 0,
                restart_count: 0,
                detail: None,
            }),
        ));

        let snap = hub.snapshot(&scope);
        let gen_id = snap.stream_generation;
        let watermark = snap.watermark_hub_seq;

        let mut model = AwarenessLiveModel::new(false);
        let action = model.apply_server_frame(
            ServerAwarenessFrame::ResyncSnapshot {
                resync_reason: ResyncReason::Initial,
                stream_generation: gen_id,
                watermark_hub_seq: watermark,
                cursor: snap.cursor.clone(),
                snapshot: Box::new(snap),
            },
            "http://user:secret@127.0.0.1:42800",
            10_000,
        );
        assert_eq!(action, FrameControlAction::None);

        // Userinfo in daemon_url must be redacted.
        let view0 = model.snapshot_view();
        assert_eq!(view0.daemon_status, DaemonConnectionStatus::Live);
        assert!(!view0.daemon_url.as_deref().unwrap_or("").contains("secret"));
        assert_eq!(view0.effective_daemon_status(25_000), DaemonConnectionStatus::Live);
        assert_eq!(view0.effective_daemon_status(45_000), DaemonConnectionStatus::Stale);

        // Publish active flow, then duplicate at same hub_seq, then terminal flow.
        let active_flow = hub
            .publish(AwarenessPublishInput::new(
                "ramflux",
                "flow:run-1",
                entity_scope.clone(),
                RedactedOperationalState::MessageFlow(MessageFlowSnapshot {
                    channel: Arc::from("ramflux"),
                    direction: FlowDirection::Inbound,
                    stage: MessageFlowStage::Processing,
                    peer_fingerprint: Arc::from("rf-peer-a1b2"),
                    transport_ack: AckStatus::Accepted,
                    recipient_read: AckStatus::Unknown,
                    payload_bytes: Some(128),
                    latency_ms: None,
                    retry_count: 0,
                    error_code: None,
                }),
            ))
            .hub_seq();
        let active_env = hub
            .snapshot(&scope)
            .active_flows
            .first()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("expected active flow"))?;
        model.apply_server_frame(
            ServerAwarenessFrame::Event {
                envelope: Box::new(active_env.clone()),
            },
            "http://127.0.0.1:42800",
            11_000,
        );
        assert_eq!(model.snapshot_view().active_flows.len(), 1);
        assert_eq!(model.snapshot_view().watermark_hub_seq, active_flow);

        // Replaying the exact same hub_seq is a no-op.
        model.apply_server_frame(
            ServerAwarenessFrame::Event {
                envelope: Box::new(active_env),
            },
            "http://127.0.0.1:42800",
            11_500,
        );
        assert_eq!(model.snapshot_view().active_flows.len(), 1);

        // Terminal transition moves flow from active_flows -> recent_history (never transcript!).
        let _ = hub.publish(AwarenessPublishInput::new(
            "ramflux",
            "flow:run-1",
            entity_scope,
            RedactedOperationalState::MessageFlow(MessageFlowSnapshot {
                channel: Arc::from("ramflux"),
                direction: FlowDirection::Outbound,
                stage: MessageFlowStage::TerminalOutcome {
                    outcome: FlowTerminalOutcome::Completed,
                },
                peer_fingerprint: Arc::from("rf-peer-a1b2"),
                transport_ack: AckStatus::Accepted,
                recipient_read: AckStatus::Unknown,
                payload_bytes: Some(256),
                latency_ms: Some(420),
                retry_count: 0,
                error_code: None,
            }),
        ));
        let terminal_env = hub
            .snapshot(&scope)
            .recent_history
            .first()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("expected recent history item"))?;
        model.apply_server_frame(
            ServerAwarenessFrame::Event {
                envelope: Box::new(terminal_env),
            },
            "http://127.0.0.1:42800",
            12_000,
        );
        let view1 = model.snapshot_view();
        assert_eq!(view1.active_flows.len(), 0);
        assert_eq!(view1.recent_history.len(), 1);

        // When daemon drops, cached daemon-sourced `Connected` channel must degrade to `Stale`.
        let local_hub = AwarenessHub::new();
        model.mark_daemon_unreachable(
            DaemonConnectionStatus::Disconnected,
            Some("http://127.0.0.1:42800"),
            local_hub.snapshot(&scope),
            13_000,
        );
        let view_disc = model.snapshot_view();
        assert_eq!(view_disc.daemon_status, DaemonConnectionStatus::Disconnected);
        let first_ch_env = view_disc
            .channels
            .first()
            .ok_or_else(|| anyhow::anyhow!("expected channel envelope"))?;
        let RedactedOperationalState::Channel(ch) = &first_ch_env.redacted_state else {
            anyhow::bail!("expected channel state");
        };
        assert_eq!(
            ch.state,
            ChannelConnectionState::Stale,
            "cached daemon channel must never stay green Connected when daemon is Disconnected"
        );
        Ok(())
    }

    #[derive(Clone)]
    struct TestDaemonState {
        config: Config,
        hub: Arc<AwarenessHub>,
        workspace_id: Arc<str>,
        drop_sockets: Arc<AtomicBool>,
        heartbeats: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    #[derive(Debug, Default, Deserialize)]
    struct TestWsQuery {
        cursor: Option<String>,
    }

    fn auth_loopback(state: &TestDaemonState, headers: &HeaderMap, peer: SocketAddr) -> Option<AwarenessCallerScope> {
        let auth = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
        let bearer = auth.strip_prefix("Bearer ")?.trim();
        let owner = verify_live_awareness_token(&state.config, peer.ip(), bearer)?;
        Some(AwarenessCallerScope::tier1_owner(
            Arc::clone(&state.workspace_id),
            owner,
        ))
    }

    async fn test_ws_handler(
        State(state): State<TestDaemonState>,
        ConnectInfo(peer): ConnectInfo<SocketAddr>,
        headers: HeaderMap,
        Query(query): Query<TestWsQuery>,
        upgrade: WebSocketUpgrade,
    ) -> Response {
        let Some(caller_scope) = auth_loopback(&state, &headers, peer) else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        if state.drop_sockets.load(Ordering::Acquire) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let resume = query.cursor.as_deref().and_then(parse_awareness_cursor);
        let Ok(sub) = state.hub.snapshot_and_subscribe(&caller_scope, resume) else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let drop_flag = Arc::clone(&state.drop_sockets);
        let ws_hub = Arc::clone(&state.hub);
        upgrade.on_upgrade(move |socket| drive_test_ws(socket, ws_hub, sub, drop_flag))
    }

    async fn drive_test_ws(
        mut socket: WebSocket,
        hub: Arc<AwarenessHub>,
        mut sub: crate::observability::awareness::AwarenessSubscription,
        drop_flag: Arc<AtomicBool>,
    ) {
        while let Some(frame) = sub.try_recv() {
            let Ok(txt) = serde_json::to_string(&frame) else {
                return;
            };
            if socket.send(AxumWsMessage::Text(txt.into())).await.is_err() {
                return;
            }
        }
        let mut check_drop = tokio::time::interval(Duration::from_millis(20));
        loop {
            tokio::select! {
                _ = check_drop.tick() => {
                    if drop_flag.load(Ordering::Acquire) {
                        let _ = socket.close().await;
                        return;
                    }
                }
                next_frame = sub.recv() => {
                    let Some(frame) = next_frame else { return; };
                    let Ok(txt) = serde_json::to_string(&frame) else { return; };
                    if socket.send(AxumWsMessage::Text(txt.into())).await.is_err() {
                        return;
                    }
                }
                inbound = socket.recv() => {
                    match inbound {
                        Some(Ok(AxumWsMessage::Text(text))) => {
                            if text.contains(r#""resync""#) {
                                let snap = sub.resync_snapshot_frame();
                                if let Ok(txt) = serde_json::to_string(&snap) {
                                    let _ = socket.send(AxumWsMessage::Text(txt.into())).await;
                                }
                            } else if text.contains(r#""ping""#) {
                                let hb = ServerAwarenessFrame::Heartbeat {
                                    stream_generation: hub.stream_generation(),
                                    watermark_hub_seq: hub.watermark_hub_seq(),
                                    observed_at_ms: Utc::now().timestamp_millis(),
                                };
                                if let Ok(txt) = serde_json::to_string(&hb) {
                                    let _ = socket.send(AxumWsMessage::Text(txt.into())).await;
                                }
                            }
                        }
                        Some(Ok(AxumWsMessage::Close(_)) | Err(_)) | None => return,
                        _ => {}
                    }
                }
            }
        }
    }

    async fn test_heartbeat_handler(
        State(state): State<TestDaemonState>,
        ConnectInfo(peer): ConnectInfo<SocketAddr>,
        headers: HeaderMap,
        body: Body,
    ) -> Response {
        if auth_loopback(&state, &headers, peer).is_none() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let Ok(bytes) = to_bytes(body, 4_096).await else {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        };
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            state.heartbeats.lock().push(val);
        }
        Json(json!({"ok": true})).into_response()
    }

    async fn wait_for_view(
        rx: &mut watch::Receiver<Option<Arc<AwarenessViewState>>>,
        predicate: impl Fn(&AwarenessViewState) -> bool,
    ) -> anyhow::Result<Arc<AwarenessViewState>> {
        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                if let Some(current) = rx.borrow().clone()
                    && predicate(&current)
                {
                    return Ok(current);
                }
                rx.changed()
                    .await
                    .map_err(|_| anyhow::anyhow!("awareness watch closed"))?;
            }
        })
        .await?
    }

    /// `AW-T04` & `AW-T09`: Zero-config `runtime.json` + `0600` `awareness.token` loopback discovery,
    /// live WS delta, transient disconnect + `?cursor=` resume, generation-change `ResyncSnapshot`
    /// recovery, terminal heartbeat reporting, `Disconnected` + `local_process` fallback, and `/aware off`.
    #[tokio::test]
    async fn daemon_awareness_client_discovers_loopback_token_resumes_cursor_and_recovers_generation()
    -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        let config = Config {
            config_path: dir.path().join("config.toml"),
            workspace_dir: dir.path().join("workspace"),
            ..Config::default()
        };
        std::fs::create_dir_all(&config.workspace_dir)?;

        let owner_id = crate::security::install_owner::InstallOwnerId::for_tests();
        let workspace_id: Arc<str> = Arc::from(config.workspace_id().into_owned());
        let daemon_hub = AwarenessHub::new();
        let local_hub = AwarenessHub::new();
        let drop_sockets = Arc::new(AtomicBool::new(false));
        let heartbeats = Arc::new(Mutex::new(Vec::new()));

        // Seed one channel on the daemon hub before chat connects.
        let entity_scope = AwarenessEntityScope::for_owner(Arc::clone(&workspace_id), owner_id.as_str());
        daemon_hub.publish(AwarenessPublishInput::new(
            "ramflux",
            "channel:ramflux:acc-live",
            entity_scope.clone(),
            RedactedOperationalState::Channel(ChannelStateSnapshot {
                channel: Arc::from("ramflux"),
                account_label: Some(Arc::from("acc-live")),
                bound_agent: Some(Arc::from("main")),
                state: ChannelConnectionState::Connected,
                source: Arc::from("ramflux_bridge"),
                observed_at_ms: Utc::now().timestamp_millis(),
                freshness_ttl_ms: 30_000,
                delivery_ack_supported: true,
                recipient_read_supported: false,
                last_ok_at_ms: Some(Utc::now().timestamp_millis()),
                last_inbound_ms_ago: None,
                last_outbound_ms_ago: None,
                outbox_pending: Some(0),
                in_flight_turns: 0,
                restart_count: 0,
                detail: None,
            }),
        ));

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let rt_guard = RuntimeFile::write(&config, port, owner_id.as_str())?;

        let state = TestDaemonState {
            config: config.clone(),
            hub: Arc::clone(&daemon_hub),
            workspace_id: Arc::clone(&workspace_id),
            drop_sockets: Arc::clone(&drop_sockets),
            heartbeats: Arc::clone(&heartbeats),
        };
        let app = Router::new()
            .route("/api/awareness/ws", get(test_ws_handler))
            .route("/api/awareness/terminal-heartbeat", post(test_heartbeat_handler))
            .with_state(state);
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });

        let client = DaemonAwarenessClient::start_with_options(
            &config,
            "chat:test-s1",
            false,
            false,
            Arc::clone(&local_hub),
            50,
        );
        let mut rx = client.subscribe();

        // 1. Initial connect via runtime.json + awareness.token -> Live + channel snapshot.
        let initial_view = wait_for_view(&mut rx, |v| {
            v.daemon_status == DaemonConnectionStatus::Live && v.channels.len() == 1
        })
        .await?;
        assert_eq!(initial_view.last_resync_reason, Some(ResyncReason::Initial));
        let gen1 = initial_view.stream_generation;

        // 2. Notify turn active -> posts terminal heartbeat with in_flight_turns=1.
        client.notify_turn_state("chat:test-s1", 1);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if heartbeats
                    .lock()
                    .iter()
                    .any(|v| v.get("in_flight_turns").and_then(serde_json::Value::as_u64) == Some(1))
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await?;

        // 3. Transient WS drop while daemon publishes a new event -> client reconnects with ?cursor= and catches up!
        drop_sockets.store(true, Ordering::Release);
        let disconnected_view = wait_for_view(&mut rx, |v| v.daemon_status != DaemonConnectionStatus::Live).await?;
        assert!(matches!(
            disconnected_view.daemon_status,
            DaemonConnectionStatus::Disconnected | DaemonConnectionStatus::Resyncing
        ));

        let missed_outcome = daemon_hub.publish(AwarenessPublishInput::new(
            "gateway",
            "channel:web_console",
            entity_scope.clone(),
            RedactedOperationalState::Channel(ChannelStateSnapshot {
                channel: Arc::from("web_console"),
                account_label: None,
                bound_agent: None,
                state: ChannelConnectionState::Connected,
                source: Arc::from("gateway_ws"),
                observed_at_ms: Utc::now().timestamp_millis(),
                freshness_ttl_ms: 30_000,
                delivery_ack_supported: true,
                recipient_read_supported: false,
                last_ok_at_ms: Some(Utc::now().timestamp_millis()),
                last_inbound_ms_ago: None,
                last_outbound_ms_ago: None,
                outbox_pending: None,
                in_flight_turns: 0,
                restart_count: 0,
                detail: None,
            }),
        ));
        drop_sockets.store(false, Ordering::Release);

        let resumed_view = wait_for_view(&mut rx, |v| {
            v.daemon_status == DaemonConnectionStatus::Live
                && v.watermark_hub_seq >= missed_outcome.hub_seq()
                && v.channels.len() == 2
        })
        .await?;
        assert_eq!(resumed_view.stream_generation, gen1);

        // 4. Drop WS, then bump daemon generation while disconnected -> client reconnects with stale cursor and recovers via ResyncSnapshot!
        drop_sockets.store(true, Ordering::Release);
        let _ = wait_for_view(&mut rx, |v| v.daemon_status != DaemonConnectionStatus::Live).await?;
        let gen2 = daemon_hub.bump_generation();
        drop_sockets.store(false, Ordering::Release);

        let gen2_view = wait_for_view(&mut rx, |v| {
            v.daemon_status == DaemonConnectionStatus::Live && v.stream_generation == gen2
        })
        .await?;
        assert_eq!(gen2_view.last_resync_reason, Some(ResyncReason::GenerationChanged));

        // 5. Stop daemon completely + remove runtime.json + publish local fallback channel -> Offline/Disconnected + source=local_process.
        server_task.abort();
        drop_sockets.store(true, Ordering::Release);
        drop(rt_guard);
        local_hub.publish(AwarenessPublishInput::new(
            "chat",
            "channel:local_cli",
            AwarenessEntityScope::system_global(Some(Arc::clone(&workspace_id))),
            RedactedOperationalState::Channel(ChannelStateSnapshot {
                channel: Arc::from("local_cli"),
                account_label: None,
                bound_agent: None,
                state: ChannelConnectionState::Connected,
                source: Arc::from("in_process"),
                observed_at_ms: Utc::now().timestamp_millis(),
                freshness_ttl_ms: 30_000,
                delivery_ack_supported: true,
                recipient_read_supported: false,
                last_ok_at_ms: None,
                last_inbound_ms_ago: None,
                last_outbound_ms_ago: None,
                outbox_pending: None,
                in_flight_turns: 0,
                restart_count: 0,
                detail: None,
            }),
        ));

        // Toggle off then on to verify zero-impact disablement (`AW-T09`) and instant local fallback publish.
        assert_eq!(client.set_session_enabled(false), AwarenessToggleResult::Disabled);
        assert!(!client.is_enabled());
        assert!(client.current_view().is_none());

        assert_eq!(client.set_session_enabled(true), AwarenessToggleResult::Enabled);
        let fallback_view = wait_for_view(&mut rx, |v| {
            v.local_fallback_active
                && v.daemon_status != DaemonConnectionStatus::Live
                && v.channels.iter().any(|c| c.entity_id.as_ref() == "channel:local_cli")
        })
        .await?;
        let local_ch = fallback_view
            .channels
            .iter()
            .find(|c| c.entity_id.as_ref() == "channel:local_cli")
            .and_then(|c| match &c.redacted_state {
                RedactedOperationalState::Channel(ch) => Some(ch),
                _ => None,
            });
        assert_eq!(local_ch.map(|c| c.source.as_ref()), Some("local_process"));

        client.shutdown().await;
        Ok(())
    }

    #[test]
    fn default_unpinned_view_hides_ribbon_until_pinned_by_aware_on() {
        let hub = AwarenessHub::new();
        let scope = AwarenessCallerScope::tier1_owner("ws-ribbon", "api:install:owner1");
        let snap = hub.snapshot(&scope);

        let mut model = AwarenessLiveModel::new(false);
        let _ = model.apply_server_frame(
            ServerAwarenessFrame::ResyncSnapshot {
                resync_reason: ResyncReason::Initial,
                stream_generation: snap.stream_generation,
                watermark_hub_seq: snap.watermark_hub_seq,
                cursor: snap.cursor.clone(),
                snapshot: Box::new(snap),
            },
            "http://127.0.0.1:42800",
            10_000,
        );
        let default_view = model.snapshot_view();
        assert_eq!(default_view.daemon_status, DaemonConnectionStatus::Live);
        assert!(
            !default_view.should_show_ribbon(),
            "default startup with ribbon_pinned=false must hide the 1-row top ribbon even when daemon is Live"
        );

        model.set_ribbon_pinned(true);
        let pinned_view = model.snapshot_view();
        assert!(
            pinned_view.should_show_ribbon(),
            "/aware on sets ribbon_pinned=true and shows the 1-row top ribbon"
        );

        let mut disabled_view = (*pinned_view).clone();
        disabled_view.enabled = false;
        assert!(
            !disabled_view.should_show_ribbon(),
            "disabled awareness never shows the top ribbon even if previously pinned"
        );
    }
}
