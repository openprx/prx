//! Versioned event envelope, live entity snapshot models, and wire frames for `PRX-REQ-AWARE-01`.

use super::scope::{AwarenessEntityScope, sanitize_awareness_text, sanitize_optional_text};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Schema version for all awareness envelopes, snapshots, and WebSocket frames.
pub const SCHEMA_VERSION: u32 = 1;
/// Bounded ring-buffer capacity for replayable discrete operational transitions (`AWARE-04`).
pub const DEFAULT_RING_CAPACITY: usize = 2_048;
/// Maximum concurrent live subscriptions on one [`super::hub::AwarenessHub`].
pub const MAX_SUBSCRIBERS: usize = 64;
/// Per-subscriber bounded `tokio::sync::mpsc` frame buffer (`AW-T08`).
pub const SUBSCRIBER_QUEUE_CAPACITY: usize = 256;
/// Maximum concurrently tracked active message flows (LRU/TTL bounded).
pub const MAX_TRACKED_FLOWS: usize = 512;
/// Maximum recent terminal outcomes retained for bounded historical separation (`AWARE-03`).
pub const MAX_RECENT_HISTORY: usize = 64;
/// Maximum tracked replaceable entities per category (channels, workers, schedules, providers).
pub const MAX_ENTITIES_PER_CATEGORY: usize = 512;
/// Time-to-live (15 minutes) for inactive non-terminal message flows before LRU sweep.
pub const FLOW_TTL_MS: i64 = 15 * 60 * 1_000;
/// Minimum interval before an unchanged replaceable heartbeat emits a new ring event.
pub const REPLACEABLE_HEARTBEAT_EMIT_MS: i64 = 15_000;

/// Logical stream partition. Sequence numbers (`producer_seq`) are strictly monotonic
/// within `(stream_generation, stream)` without claiming false global causal ordering across streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwarenessStream {
    Channels,
    Flows,
    Runtime,
    Schedules,
    Providers,
    MemoryIndex,
    System,
    Pipeline,
}

impl AwarenessStream {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Channels => "channels",
            Self::Flows => "flows",
            Self::Runtime => "runtime",
            Self::Schedules => "schedules",
            Self::Providers => "providers",
            Self::MemoryIndex => "memory_index",
            Self::System => "system",
            Self::Pipeline => "pipeline",
        }
    }
}

/// Authoritative producer metadata inside the local PRX instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProducerRef {
    pub subsystem: Arc<str>,
    pub pid: u32,
}

impl ProducerRef {
    #[must_use]
    pub fn current_process(subsystem: impl Into<Arc<str>>) -> Self {
        Self {
            subsystem: subsystem.into(),
            pid: std::process::id(),
        }
    }
}

/// Event classification inside [`AwarenessEnvelope`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwarenessEventKind {
    ChannelStatusChanged,
    MessageFlowLifecycle,
    WorkerLifecycleChanged,
    ScheduleStateChanged,
    ProviderOutcomeRecorded,
    MemoryIndexUpdated,
    SystemStateChanged,
    PipelineHealthSampled,
}

/// Nine-state channel/account operational vocabulary (`AWARE-01`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelConnectionState {
    Connected,
    Connecting,
    Reconnecting,
    Degraded,
    Disconnected,
    Disabled,
    Unconfigured,
    Unknown,
    Stale,
}

/// Live operational snapshot for a configured channel or account (`AWARE-01`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelStateSnapshot {
    pub channel: Arc<str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_label: Option<Arc<str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_agent: Option<Arc<str>>,
    pub state: ChannelConnectionState,
    pub source: Arc<str>,
    pub observed_at_ms: i64,
    pub freshness_ttl_ms: u64,
    pub delivery_ack_supported: bool,
    pub recipient_read_supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_ok_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_inbound_ms_ago: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_outbound_ms_ago: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbox_pending: Option<usize>,
    pub in_flight_turns: usize,
    pub restart_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ChannelStateSnapshot {
    /// Degrade active or transitional connection states (`Connected`, `Connecting`,
    /// `Reconnecting`) to `Stale` when observation age exceeds two positive freshness periods (`AW-T06`).
    #[must_use]
    pub fn with_evaluated_freshness(mut self, now_ms: i64) -> Self {
        if matches!(
            self.state,
            ChannelConnectionState::Connected
                | ChannelConnectionState::Connecting
                | ChannelConnectionState::Reconnecting
        ) && self.freshness_ttl_ms > 0
        {
            let two_periods_ms = i64::try_from(self.freshness_ttl_ms.saturating_mul(2)).unwrap_or(i64::MAX);
            if now_ms.saturating_sub(self.observed_at_ms) > two_periods_ms {
                self.state = ChannelConnectionState::Stale;
            }
        }
        self
    }

    fn sanitize_in_place(&mut self) {
        self.detail = sanitize_optional_text(self.detail.as_deref());
    }
}

/// Direction of an authorized message flow (`AWARE-02`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowDirection {
    Inbound,
    Outbound,
    Bidirectional,
}

/// Delivery acknowledgement tier (`AWARE-02`: transport acceptance vs recipient read).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryAckKind {
    TransportAccepted,
    RecipientRead,
}

/// Acknowledgement state for transport delivery or recipient read receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AckStatus {
    Accepted,
    LocalRendered,
    NotApplicable,
    Unknown,
}

/// Terminal disposition of a correlated message flow (`AWARE-02`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowTerminalOutcome {
    Completed,
    Failed,
    Cancelled,
    Dropped,
}

/// Correlated message-flow lifecycle stage (`AWARE-02`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum MessageFlowStage {
    InboundReceived,
    Routed,
    Queued,
    Processing,
    ResponseGenerated,
    OutboundSubmitted,
    DeliveryAck { kind: DeliveryAckKind },
    Retrying,
    TerminalOutcome { outcome: FlowTerminalOutcome },
}

impl MessageFlowStage {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::TerminalOutcome { .. })
    }
}

/// De-identified message-flow operational metadata (`AWARE-02`, `AWARE-05`).
///
/// Carries direction, opaque peer/correlation fingerprint, acknowledgement status, and
/// byte/latency/retry metrics ONLY — **never** message bodies, prompts, or raw PII.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageFlowSnapshot {
    pub channel: Arc<str>,
    pub direction: FlowDirection,
    pub stage: MessageFlowStage,
    pub peer_fingerprint: Arc<str>,
    pub transport_ack: AckStatus,
    pub recipient_read: AckStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    pub retry_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

impl MessageFlowSnapshot {
    fn sanitize_in_place(&mut self) {
        self.error_code = sanitize_optional_text(self.error_code.as_deref());
    }
}

/// Session / Agent / worker execution lifecycle status (`AWARE-03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerLifecycleStatus {
    Running,
    NeedsInput,
    Orphaned,
    Completed,
    Failed,
    Cancelled,
}

impl WorkerLifecycleStatus {
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::NeedsInput | Self::Orphaned)
    }
}

/// Session / Agent / background worker operational state (`AWARE-03`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerStateSnapshot {
    pub work_kind: Arc<str>,
    pub status: WorkerLifecycleStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<Arc<str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<Arc<str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<Arc<str>>,
    pub origin: Arc<str>,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl WorkerStateSnapshot {
    fn sanitize_in_place(&mut self) {
        self.detail = sanitize_optional_text(self.detail.as_deref());
    }
}

/// Scheduling subsystem (`AWARE-03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleEngine {
    Cron,
    Xin,
    Task,
}

/// Scheduled run / engine state (`AWARE-03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunStatus {
    Ready,
    Claimed,
    Running,
    Completed,
    Failed,
    Cancelled,
    Skipped,
    Paused,
    Disabled,
}

impl ScheduleRunStatus {
    #[must_use]
    pub const fn is_terminal_run(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled | Self::Skipped)
    }
}

/// Cron / Xin / scheduled task operational metadata (`AWARE-03`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleStateSnapshot {
    pub engine: ScheduleEngine,
    pub job_or_task_id: Arc<str>,
    pub status: ScheduleRunStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

impl ScheduleStateSnapshot {
    fn sanitize_in_place(&mut self) {
        self.error_code = sanitize_optional_text(self.error_code.as_deref());
    }
}

/// Circuit-breaker disposition for an upstream LLM provider (`AWARE-03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CircuitBreakerState {
    Closed,
    Open,
    HalfOpen,
}

/// Provider / model availability, circuit-breaker state, and request outcome/latency (`AWARE-03`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStateSnapshot {
    /// Always passed through `redact_endpoint_userinfo` and `redact_provider_text`.
    pub provider: String,
    pub model: String,
    pub circuit_state: CircuitBreakerState,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_outcome_ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    pub rate_limited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_in_ms: Option<u64>,
    pub consecutive_failures: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
}

impl ProviderStateSnapshot {
    fn sanitize_in_place(&mut self) {
        self.provider = sanitize_awareness_text(&self.provider);
        self.model = sanitize_awareness_text(&self.model);
        self.error_class = sanitize_optional_text(self.error_class.as_deref());
    }
}

/// Memory / document index operation kind (`AWARE-03`: counts & status only, zero content).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryIndexOperation {
    MemoryStored,
    MemoryForgotten,
    DocumentIndexed,
    RetentionTrimmed,
}

/// Outcome of a memory or document index metadata operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryIndexOutcome {
    Ok,
    Conflict,
    Error,
}

/// Memory & index operational event metadata (`AWARE-03`: zero content, zero query text).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryIndexSnapshot {
    pub operation: MemoryIndexOperation,
    pub items_affected: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_count: Option<usize>,
    pub duration_ms: u64,
    pub outcome: MemoryIndexOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_digest_prefix: Option<String>,
}

impl MemoryIndexSnapshot {
    fn sanitize_in_place(&mut self) {
        self.content_digest_prefix = sanitize_optional_text(self.content_digest_prefix.as_deref());
    }
}

/// System version, configuration generation, hot-reload, and daemon readiness metadata (`AWARE-03`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemStateSnapshot {
    pub prx_version: Arc<str>,
    pub pid: u32,
    pub active_config_generation: u64,
    pub config_revision_sha256_prefix: String,
    pub reload_status: String,
    pub reload_in_progress: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restart_required: Vec<String>,
    pub uptime_seconds: u64,
    pub health_ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl SystemStateSnapshot {
    fn sanitize_in_place(&mut self) {
        self.config_revision_sha256_prefix = sanitize_awareness_text(&self.config_revision_sha256_prefix);
        self.reload_status = sanitize_awareness_text(&self.reload_status);
        for item in &mut self.restart_required {
            *item = sanitize_awareness_text(item);
        }
        self.detail = sanitize_optional_text(self.detail.as_deref());
    }
}

/// Self-health metrics of the observation pipeline itself (`AWARE-04`, `AW-T08`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineSelfHealth {
    pub ring_capacity: usize,
    pub ring_len: usize,
    pub active_subscribers: usize,
    pub max_subscribers: usize,
    pub published_total: u64,
    pub coalesced_updates: u64,
    pub dropped_subscriber_frames: u64,
    pub resync_count: u64,
    pub ring_evicted_total: u64,
}

/// Redacted operational payload inside [`AwarenessEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "domain", rename_all = "snake_case")]
pub enum RedactedOperationalState {
    Channel(ChannelStateSnapshot),
    MessageFlow(MessageFlowSnapshot),
    Worker(WorkerStateSnapshot),
    Schedule(ScheduleStateSnapshot),
    Provider(ProviderStateSnapshot),
    MemoryIndex(MemoryIndexSnapshot),
    System(SystemStateSnapshot),
    PipelineHealth(PipelineSelfHealth),
}

/// Discrete fingerprint used to coalesce repeated identical status heartbeats without burning ring slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CoalesceFingerprint {
    Channel {
        state: ChannelConnectionState,
        in_flight_turns: usize,
        outbox_pending: Option<usize>,
        restart_count: u64,
        detail: Option<String>,
    },
    ScheduleEngine {
        status: ScheduleRunStatus,
        error_code: Option<String>,
    },
    Provider {
        provider: String,
        model: String,
        circuit_state: CircuitBreakerState,
        available: bool,
        last_outcome_ok: Option<bool>,
        rate_limited: bool,
        consecutive_failures: u32,
        error_class: Option<String>,
    },
    System {
        active_config_generation: u64,
        config_revision_sha256_prefix: String,
        reload_status: String,
        reload_in_progress: bool,
        restart_required: Vec<String>,
        health_ready: bool,
        detail: Option<String>,
    },
    PipelineHealth,
}

impl RedactedOperationalState {
    /// Enforce secret & URL userinfo redaction across all free-form string fields.
    pub fn sanitize_in_place(&mut self) {
        match self {
            Self::Channel(s) => s.sanitize_in_place(),
            Self::MessageFlow(s) => s.sanitize_in_place(),
            Self::Worker(s) => s.sanitize_in_place(),
            Self::Schedule(s) => s.sanitize_in_place(),
            Self::Provider(s) => s.sanitize_in_place(),
            Self::MemoryIndex(s) => s.sanitize_in_place(),
            Self::System(s) => s.sanitize_in_place(),
            Self::PipelineHealth(_) => {}
        }
    }

    #[must_use]
    pub const fn stream(&self) -> AwarenessStream {
        match self {
            Self::Channel(_) => AwarenessStream::Channels,
            Self::MessageFlow(_) => AwarenessStream::Flows,
            Self::Worker(_) => AwarenessStream::Runtime,
            Self::Schedule(_) => AwarenessStream::Schedules,
            Self::Provider(_) => AwarenessStream::Providers,
            Self::MemoryIndex(_) => AwarenessStream::MemoryIndex,
            Self::System(_) => AwarenessStream::System,
            Self::PipelineHealth(_) => AwarenessStream::Pipeline,
        }
    }

    #[must_use]
    pub const fn default_event_kind(&self) -> AwarenessEventKind {
        match self {
            Self::Channel(_) => AwarenessEventKind::ChannelStatusChanged,
            Self::MessageFlow(_) => AwarenessEventKind::MessageFlowLifecycle,
            Self::Worker(_) => AwarenessEventKind::WorkerLifecycleChanged,
            Self::Schedule(_) => AwarenessEventKind::ScheduleStateChanged,
            Self::Provider(_) => AwarenessEventKind::ProviderOutcomeRecorded,
            Self::MemoryIndex(_) => AwarenessEventKind::MemoryIndexUpdated,
            Self::System(_) => AwarenessEventKind::SystemStateChanged,
            Self::PipelineHealth(_) => AwarenessEventKind::PipelineHealthSampled,
        }
    }

    #[must_use]
    pub(crate) fn coalesce_fingerprint(&self) -> Option<CoalesceFingerprint> {
        match self {
            Self::Channel(c) => Some(CoalesceFingerprint::Channel {
                state: c.state,
                in_flight_turns: c.in_flight_turns,
                outbox_pending: c.outbox_pending,
                restart_count: c.restart_count,
                detail: c.detail.clone(),
            }),
            Self::Schedule(s) if !s.status.is_terminal_run() => Some(CoalesceFingerprint::ScheduleEngine {
                status: s.status,
                error_code: s.error_code.clone(),
            }),
            Self::Provider(p) if p.latency_ms.is_none() => Some(CoalesceFingerprint::Provider {
                provider: p.provider.clone(),
                model: p.model.clone(),
                circuit_state: p.circuit_state,
                available: p.available,
                last_outcome_ok: p.last_outcome_ok,
                rate_limited: p.rate_limited,
                consecutive_failures: p.consecutive_failures,
                error_class: p.error_class.clone(),
            }),
            Self::System(sys) => Some(CoalesceFingerprint::System {
                active_config_generation: sys.active_config_generation,
                config_revision_sha256_prefix: sys.config_revision_sha256_prefix.clone(),
                reload_status: sys.reload_status.clone(),
                reload_in_progress: sys.reload_in_progress,
                restart_required: sys.restart_required.clone(),
                health_ready: sys.health_ready,
                detail: sys.detail.clone(),
            }),
            Self::PipelineHealth(_) => Some(CoalesceFingerprint::PipelineHealth),
            // Discrete flow stages, worker transitions, per-request provider outcomes, and memory writes never coalesce away.
            Self::MessageFlow(_) | Self::Worker(_) | Self::Schedule(_) | Self::Provider(_) | Self::MemoryIndex(_) => {
                None
            }
        }
    }

    #[must_use]
    pub fn worker_run_id(&self) -> Option<&str> {
        match self {
            Self::Worker(w) => w.run_id.as_deref(),
            _ => None,
        }
    }

    #[must_use]
    pub fn with_evaluated_freshness(self, now_ms: i64) -> Self {
        match self {
            Self::Channel(c) => Self::Channel(c.with_evaluated_freshness(now_ms)),
            other => other,
        }
    }
}

/// Versioned event envelope emitted by [`super::hub::AwarenessHub`] (`AWARE-04`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwarenessEnvelope {
    pub schema_version: u32,
    pub instance_id: Arc<str>,
    pub producer: ProducerRef,
    pub event_id: String,
    pub stream_generation: u64,
    pub stream: AwarenessStream,
    pub producer_seq: u64,
    pub hub_seq: u64,
    pub occurred_at_ms: i64,
    pub observed_at_ms: i64,
    pub kind: AwarenessEventKind,
    pub entity_id: Arc<str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<Arc<str>>,
    pub scope: AwarenessEntityScope,
    pub redacted_state: RedactedOperationalState,
}

impl AwarenessEnvelope {
    #[must_use]
    pub fn with_evaluated_freshness(mut self, now_ms: i64) -> Self {
        self.redacted_state = self.redacted_state.with_evaluated_freshness(now_ms);
        self
    }
}

/// Producer input handed to [`super::hub::AwarenessHub::publish`].
#[derive(Debug, Clone)]
pub struct AwarenessPublishInput {
    pub producer: ProducerRef,
    pub occurred_at_ms: Option<i64>,
    pub kind: Option<AwarenessEventKind>,
    pub entity_id: Arc<str>,
    pub correlation_id: Option<Arc<str>>,
    pub scope: AwarenessEntityScope,
    pub state: RedactedOperationalState,
    /// When `false`, forces a discrete ring emission even for replaceable heartbeat states.
    pub allow_coalesce: bool,
}

impl AwarenessPublishInput {
    #[must_use]
    pub fn new(
        subsystem: impl Into<Arc<str>>,
        entity_id: impl Into<Arc<str>>,
        scope: AwarenessEntityScope,
        state: RedactedOperationalState,
    ) -> Self {
        Self {
            producer: ProducerRef::current_process(subsystem),
            occurred_at_ms: None,
            kind: None,
            entity_id: entity_id.into(),
            correlation_id: None,
            scope,
            state,
            allow_coalesce: true,
        }
    }

    #[must_use]
    pub fn with_correlation_id(mut self, correlation_id: impl Into<Arc<str>>) -> Self {
        self.correlation_id = Some(correlation_id.into());
        self
    }

    #[must_use]
    pub const fn with_occurred_at_ms(mut self, occurred_at_ms: i64) -> Self {
        self.occurred_at_ms = Some(occurred_at_ms);
        self
    }

    #[must_use]
    pub const fn without_coalesce(mut self) -> Self {
        self.allow_coalesce = false;
        self
    }
}

/// Scoped visible item counts inside [`AwarenessSnapshot`].
///
/// Computed strictly AFTER caller scope filtering so protected entities belonging
/// to other principals never increment visible counts (`AWARE-05`, `AW-T07`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwarenessSummaryCounts {
    pub channels: usize,
    pub active_flows: usize,
    pub active_workers: usize,
    pub schedules: usize,
    pub providers: usize,
    pub recent_history: usize,
}

/// Point-in-time consistent operational snapshot (`GET /api/awareness/snapshot` & WS resync).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwarenessSnapshot {
    pub schema_version: u32,
    pub instance_id: Arc<str>,
    pub stream_generation: u64,
    pub watermark_hub_seq: u64,
    pub cursor: String,
    pub observed_at_ms: i64,
    pub summary_counts: AwarenessSummaryCounts,
    pub pipeline_health: PipelineSelfHealth,
    pub channels: Vec<AwarenessEnvelope>,
    pub active_flows: Vec<AwarenessEnvelope>,
    pub active_workers: Vec<AwarenessEnvelope>,
    pub schedules: Vec<AwarenessEnvelope>,
    pub providers: Vec<AwarenessEnvelope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<AwarenessEnvelope>,
    pub recent_history: Vec<AwarenessEnvelope>,
}

/// Reason why a subscription emitted a [`ServerAwarenessFrame::ResyncSnapshot`] (`AW-T04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResyncReason {
    Initial,
    GenerationChanged,
    CursorExpired,
    LaggedRecovery,
}

/// Server-to-client WebSocket / subscription frame emitted by [`super::hub::AwarenessSubscription`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerAwarenessFrame {
    ResyncSnapshot {
        resync_reason: ResyncReason,
        stream_generation: u64,
        watermark_hub_seq: u64,
        cursor: String,
        snapshot: Box<AwarenessSnapshot>,
    },
    Event {
        envelope: Box<AwarenessEnvelope>,
    },
    Lagged {
        skipped_frames: u64,
        latest_hub_seq: u64,
        stream_generation: u64,
        resync_recommended: bool,
    },
    Heartbeat {
        stream_generation: u64,
        watermark_hub_seq: u64,
        observed_at_ms: i64,
    },
}

/// Format `<stream_generation>:<hub_seq>` resumable cursor string.
#[must_use]
pub fn format_awareness_cursor(stream_generation: u64, hub_seq: u64) -> String {
    format!("{stream_generation}:{hub_seq}")
}

/// Parse `<stream_generation>:<hub_seq>` resumable cursor string.
#[must_use]
pub fn parse_awareness_cursor(cursor: &str) -> Option<(u64, u64)> {
    let (gen_part, seq_part) = cursor.trim().split_once(':')?;
    let generation = gen_part.parse::<u64>().ok()?;
    let seq = seq_part.parse::<u64>().ok()?;
    Some((generation, seq))
}
