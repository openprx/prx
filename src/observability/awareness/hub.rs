//! Unified non-blocking `AwarenessHub` with gap-free watermark handoff, status coalescing,
//! bounded slow-observer backpressure, and synchronous erasure purge (`AWARE-04`, `AWARE-05`).

use super::scope::{AwarenessCallerScope, AwarenessEntityScope, ErasureTag};
use super::types::{
    AwarenessEnvelope, AwarenessPublishInput, AwarenessSnapshot, AwarenessStream, AwarenessSummaryCounts,
    ChannelStateSnapshot, CoalesceFingerprint, DEFAULT_RING_CAPACITY, FLOW_TTL_MS, MAX_ENTITIES_PER_CATEGORY,
    MAX_RECENT_HISTORY, MAX_SUBSCRIBERS, MAX_TRACKED_FLOWS, MessageFlowSnapshot, PipelineSelfHealth,
    ProviderStateSnapshot, REPLACEABLE_HEARTBEAT_EMIT_MS, RedactedOperationalState, ResyncReason, SCHEMA_VERSION,
    SUBSCRIBER_QUEUE_CAPACITY, format_awareness_cursor,
};
use super::types::{MessageFlowStage, ServerAwarenessFrame};
use chrono::Utc;
use parking_lot::Mutex;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};
use uuid::Uuid;

/// Error returned when a new subscription cannot be registered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubscribeError {
    #[error("awareness subscriber limit reached (max {max})")]
    MaxSubscribersReached { max: usize },
}

/// Outcome of publishing one operational event into [`AwarenessHub`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishOutcome {
    /// Appended as a discrete event to the ring buffer and fanned out to matching subscribers.
    Emitted(Box<AwarenessEnvelope>),
    /// Coalesced in place into the live entity state map without consuming a ring slot.
    Coalesced {
        stream_generation: u64,
        watermark_hub_seq: u64,
    },
}

impl PublishOutcome {
    #[must_use]
    pub fn hub_seq(&self) -> u64 {
        match self {
            Self::Emitted(env) => env.hub_seq,
            Self::Coalesced { watermark_hub_seq, .. } => *watermark_hub_seq,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ScopeCounterKey {
    workspace_id: Option<Arc<str>>,
    owner_id: Option<Arc<str>>,
    project_id: Option<Arc<str>>,
    account_hash: Option<Arc<str>>,
    session_key: Option<Arc<str>>,
}

impl ScopeCounterKey {
    fn from_scope(scope: &AwarenessEntityScope) -> Self {
        Self {
            workspace_id: scope.workspace_id.clone(),
            owner_id: scope.owner_id.clone(),
            project_id: scope.project_id.clone(),
            account_hash: scope.account_hash.clone(),
            session_key: scope.session_key.clone(),
        }
    }

    fn as_entity_scope(&self) -> AwarenessEntityScope {
        AwarenessEntityScope {
            workspace_id: self.workspace_id.clone(),
            owner_id: self.owner_id.clone(),
            project_id: self.project_id.clone(),
            account_hash: self.account_hash.clone(),
            session_key: self.session_key.clone(),
            agent_id: None,
            erasure_tags: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ScopeBucketCounters {
    published_total: u64,
    coalesced_updates: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct OwnerPipelineCounters {
    dropped_subscriber_frames: u64,
    resync_count: u64,
}

#[derive(Debug, Default)]
struct SubscriberLagShared {
    pending_skipped_frames: AtomicU64,
    latest_skipped_hub_seq: AtomicU64,
}

struct SubscriberSlot {
    id: u64,
    scope: AwarenessCallerScope,
    tx: mpsc::Sender<ServerAwarenessFrame>,
    lag: Arc<SubscriberLagShared>,
}

struct ReplaceableRecord {
    envelope: AwarenessEnvelope,
    fingerprint: Option<CoalesceFingerprint>,
    last_ring_emit_ms: i64,
}

struct HubInner {
    instance_id: Arc<str>,
    stream_generation: u64,
    watermark_hub_seq: u64,
    ring_floor_hub_seq: u64,
    stream_seqs: BTreeMap<AwarenessStream, u64>,
    ring_capacity: usize,
    max_subscribers: usize,
    ring: VecDeque<AwarenessEnvelope>,

    // Replaceable live entity maps
    channels: BTreeMap<Arc<str>, ReplaceableRecord>,
    active_flows: BTreeMap<Arc<str>, AwarenessEnvelope>,
    flow_order: VecDeque<(Arc<str>, i64)>,
    active_workers: BTreeMap<Arc<str>, AwarenessEnvelope>,
    schedules: BTreeMap<Arc<str>, ReplaceableRecord>,
    providers: BTreeMap<Arc<str>, ReplaceableRecord>,
    system: Option<ReplaceableRecord>,
    recent_history: VecDeque<AwarenessEnvelope>,

    // Live subscribers
    next_subscriber_id: u64,
    subscribers: BTreeMap<u64, SubscriberSlot>,

    // Raw process-level pipeline self-health counters
    published_total: u64,
    coalesced_updates: u64,
    dropped_subscriber_frames: u64,
    resync_count: u64,
    ring_evicted_total: u64,

    // Scoped counters so unauthorized scopes never observe counter side-channels (`AWARE-05`)
    scope_counters: BTreeMap<ScopeCounterKey, ScopeBucketCounters>,
    owner_counters: BTreeMap<Arc<str>, OwnerPipelineCounters>,
}

impl HubInner {
    fn new(ring_capacity: usize, max_subscribers: usize) -> Self {
        let seed_ms = u64::try_from(Utc::now().timestamp_millis().max(1)).unwrap_or(1);
        Self {
            instance_id: Arc::from(Uuid::new_v4().to_string()),
            stream_generation: seed_ms,
            watermark_hub_seq: 0,
            ring_floor_hub_seq: 1,
            stream_seqs: BTreeMap::new(),
            ring_capacity: ring_capacity.max(1),
            max_subscribers: max_subscribers.max(1),
            ring: VecDeque::with_capacity(ring_capacity.min(DEFAULT_RING_CAPACITY)),
            channels: BTreeMap::new(),
            active_flows: BTreeMap::new(),
            flow_order: VecDeque::new(),
            active_workers: BTreeMap::new(),
            schedules: BTreeMap::new(),
            providers: BTreeMap::new(),
            system: None,
            recent_history: VecDeque::with_capacity(MAX_RECENT_HISTORY),
            next_subscriber_id: 1,
            subscribers: BTreeMap::new(),
            published_total: 0,
            coalesced_updates: 0,
            dropped_subscriber_frames: 0,
            resync_count: 0,
            ring_evicted_total: 0,
            scope_counters: BTreeMap::new(),
            owner_counters: BTreeMap::new(),
        }
    }

    fn prune_closed_subscribers(&mut self) {
        self.subscribers.retain(|_, slot| !slot.tx.is_closed());
    }

    fn record_scope_publish(&mut self, scope: &AwarenessEntityScope, coalesced: bool) {
        const MAX_SCOPE_BUCKETS: usize = 512;
        let key = ScopeCounterKey::from_scope(scope);
        if !self.scope_counters.contains_key(&key) && self.scope_counters.len() >= MAX_SCOPE_BUCKETS {
            if let Some(first_key) = self.scope_counters.keys().next().cloned() {
                self.scope_counters.remove(&first_key);
            }
        }
        let entry = self.scope_counters.entry(key).or_default();
        if coalesced {
            entry.coalesced_updates = entry.coalesced_updates.saturating_add(1);
        } else {
            entry.published_total = entry.published_total.saturating_add(1);
        }
    }

    fn record_owner_drop(&mut self, owner_id: &Arc<str>) {
        self.dropped_subscriber_frames = self.dropped_subscriber_frames.saturating_add(1);
        if self.owner_counters.len() < 256 || self.owner_counters.contains_key(owner_id) {
            let entry = self.owner_counters.entry(Arc::clone(owner_id)).or_default();
            entry.dropped_subscriber_frames = entry.dropped_subscriber_frames.saturating_add(1);
        }
    }

    fn record_owner_resync(&mut self, owner_id: &Arc<str>) {
        self.resync_count = self.resync_count.saturating_add(1);
        if self.owner_counters.len() < 256 || self.owner_counters.contains_key(owner_id) {
            let entry = self.owner_counters.entry(Arc::clone(owner_id)).or_default();
            entry.resync_count = entry.resync_count.saturating_add(1);
        }
    }

    const fn can_replay_from(&self, generation: u64, after_seq: u64) -> bool {
        generation == self.stream_generation
            && after_seq <= self.watermark_hub_seq
            && after_seq >= self.ring_floor_hub_seq.saturating_sub(1)
    }

    fn push_recent_history(&mut self, envelope: AwarenessEnvelope) {
        if self.recent_history.len() >= MAX_RECENT_HISTORY {
            self.recent_history.pop_front();
        }
        self.recent_history.push_back(envelope);
    }

    fn sweep_active_flows(&mut self, now_ms: i64) {
        let cutoff_ms = now_ms.saturating_sub(FLOW_TTL_MS);
        while let Some((front_id, stamp_ms)) = self.flow_order.front().cloned() {
            let stale_or_replaced = self
                .active_flows
                .get(&front_id)
                .is_none_or(|env| env.observed_at_ms != stamp_ms || env.observed_at_ms < cutoff_ms);
            if stale_or_replaced {
                self.flow_order.pop_front();
                if self
                    .active_flows
                    .get(&front_id)
                    .is_some_and(|env| env.observed_at_ms < cutoff_ms)
                {
                    self.active_flows.remove(&front_id);
                }
            } else {
                break;
            }
        }
        while self.active_flows.len() > MAX_TRACKED_FLOWS {
            if let Some((evict_id, _)) = self.flow_order.pop_front() {
                self.active_flows.remove(&evict_id);
            } else if let Some(first_key) = self.active_flows.keys().next().cloned() {
                self.active_flows.remove(&first_key);
            } else {
                break;
            }
        }
    }

    fn cap_map<V>(map: &mut BTreeMap<Arc<str>, V>, key: &Arc<str>) {
        if !map.contains_key(key) && map.len() >= MAX_ENTITIES_PER_CATEGORY {
            if let Some(first_key) = map.keys().next().cloned() {
                map.remove(&first_key);
            }
        }
    }

    fn try_coalesce_in_place(
        &mut self,
        entity_id: &Arc<str>,
        scope: &AwarenessEntityScope,
        state: &RedactedOperationalState,
        observed_at_ms: i64,
        occurred_at_ms: i64,
    ) -> bool {
        let Some(new_fp) = state.coalesce_fingerprint() else {
            return false;
        };
        let record_opt = match state {
            RedactedOperationalState::Channel(_) => self.channels.get_mut(entity_id),
            RedactedOperationalState::Schedule(_) => self.schedules.get_mut(entity_id),
            RedactedOperationalState::Provider(_) => self.providers.get_mut(entity_id),
            RedactedOperationalState::System(_) => self.system.as_mut(),
            RedactedOperationalState::PipelineHealth(_)
            | RedactedOperationalState::MessageFlow(_)
            | RedactedOperationalState::Worker(_)
            | RedactedOperationalState::MemoryIndex(_) => None,
        };
        let Some(record) = record_opt else {
            return false;
        };
        if record.envelope.scope != *scope || record.fingerprint.as_ref() != Some(&new_fp) {
            return false;
        }
        if observed_at_ms.saturating_sub(record.last_ring_emit_ms) >= REPLACEABLE_HEARTBEAT_EMIT_MS {
            return false;
        }
        record.envelope.observed_at_ms = observed_at_ms;
        record.envelope.occurred_at_ms = occurred_at_ms;
        record.envelope.redacted_state = state.clone();
        self.coalesced_updates = self.coalesced_updates.saturating_add(1);
        self.record_scope_publish(scope, true);
        true
    }

    fn apply_live_entity(&mut self, envelope: &AwarenessEnvelope, fingerprint: Option<CoalesceFingerprint>) {
        match &envelope.redacted_state {
            RedactedOperationalState::Channel(_) => {
                Self::cap_map(&mut self.channels, &envelope.entity_id);
                self.channels.insert(
                    Arc::clone(&envelope.entity_id),
                    ReplaceableRecord {
                        envelope: envelope.clone(),
                        fingerprint,
                        last_ring_emit_ms: envelope.observed_at_ms,
                    },
                );
            }
            RedactedOperationalState::MessageFlow(flow) => {
                if matches!(flow.stage, MessageFlowStage::TerminalOutcome { .. }) {
                    self.active_flows.remove(&envelope.entity_id);
                    self.push_recent_history(envelope.clone());
                } else {
                    self.active_flows
                        .insert(Arc::clone(&envelope.entity_id), envelope.clone());
                    self.flow_order
                        .push_back((Arc::clone(&envelope.entity_id), envelope.observed_at_ms));
                    self.sweep_active_flows(envelope.observed_at_ms);
                }
            }
            RedactedOperationalState::Worker(worker) => {
                if worker.status.is_active() {
                    Self::cap_map(&mut self.active_workers, &envelope.entity_id);
                    self.active_workers
                        .insert(Arc::clone(&envelope.entity_id), envelope.clone());
                } else {
                    self.active_workers.remove(&envelope.entity_id);
                    self.push_recent_history(envelope.clone());
                }
            }
            RedactedOperationalState::Schedule(sched) => {
                if sched.status.is_terminal_run() {
                    self.schedules.remove(&envelope.entity_id);
                    self.push_recent_history(envelope.clone());
                } else {
                    Self::cap_map(&mut self.schedules, &envelope.entity_id);
                    self.schedules.insert(
                        Arc::clone(&envelope.entity_id),
                        ReplaceableRecord {
                            envelope: envelope.clone(),
                            fingerprint,
                            last_ring_emit_ms: envelope.observed_at_ms,
                        },
                    );
                }
            }
            RedactedOperationalState::Provider(_) => {
                Self::cap_map(&mut self.providers, &envelope.entity_id);
                self.providers.insert(
                    Arc::clone(&envelope.entity_id),
                    ReplaceableRecord {
                        envelope: envelope.clone(),
                        fingerprint,
                        last_ring_emit_ms: envelope.observed_at_ms,
                    },
                );
            }
            RedactedOperationalState::MemoryIndex(_) => {
                self.push_recent_history(envelope.clone());
            }
            RedactedOperationalState::System(_) => {
                self.system = Some(ReplaceableRecord {
                    envelope: envelope.clone(),
                    fingerprint,
                    last_ring_emit_ms: envelope.observed_at_ms,
                });
            }
            RedactedOperationalState::PipelineHealth(_) => {}
        }
    }

    fn fanout_envelope(&mut self, envelope: &AwarenessEnvelope) {
        let mut closed_ids = Vec::new();
        let mut dropped_owners = Vec::new();
        for (id, slot) in &self.subscribers {
            if !slot.scope.permits(&envelope.scope) {
                continue;
            }
            if slot.lag.pending_skipped_frames.load(Ordering::Acquire) > 0 {
                slot.lag
                    .latest_skipped_hub_seq
                    .store(envelope.hub_seq, Ordering::Release);
                slot.lag.pending_skipped_frames.fetch_add(1, Ordering::AcqRel);
                dropped_owners.push(Arc::clone(&slot.scope.owner_id));
                continue;
            }
            let frame = ServerAwarenessFrame::Event {
                envelope: Box::new(envelope.clone()),
            };
            match slot.tx.try_send(frame) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    slot.lag
                        .latest_skipped_hub_seq
                        .store(envelope.hub_seq, Ordering::Release);
                    slot.lag.pending_skipped_frames.fetch_add(1, Ordering::AcqRel);
                    dropped_owners.push(Arc::clone(&slot.scope.owner_id));
                }
                Err(TrySendError::Closed(_)) => {
                    closed_ids.push(*id);
                }
            }
        }
        for id in closed_ids {
            self.subscribers.remove(&id);
        }
        for owner in dropped_owners {
            self.record_owner_drop(&owner);
        }
    }

    fn scoped_pipeline_health(&self, caller: &AwarenessCallerScope) -> PipelineSelfHealth {
        let ring_len = self.ring.iter().filter(|env| caller.permits(&env.scope)).count();
        let active_subscribers = self
            .subscribers
            .values()
            .filter(|slot| {
                !slot.tx.is_closed()
                    && slot.scope.workspace_id == caller.workspace_id
                    && slot.scope.owner_id == caller.owner_id
                    && (caller.project_id.is_none() || slot.scope.project_id == caller.project_id)
                    && (caller.allowed_accounts.is_none() || slot.scope.allowed_accounts == caller.allowed_accounts)
                    && (caller.allowed_sessions.is_none() || slot.scope.allowed_sessions == caller.allowed_sessions)
            })
            .count();

        let mut published_total = 0_u64;
        let mut coalesced_updates = 0_u64;
        for (key, bucket) in &self.scope_counters {
            if caller.permits(&key.as_entity_scope()) {
                published_total = published_total.saturating_add(bucket.published_total);
                coalesced_updates = coalesced_updates.saturating_add(bucket.coalesced_updates);
            }
        }

        let is_unrestricted_owner =
            caller.project_id.is_none() && caller.allowed_accounts.is_none() && caller.allowed_sessions.is_none();
        let (dropped_subscriber_frames, resync_count) = if is_unrestricted_owner {
            self.owner_counters
                .get(&caller.owner_id)
                .map_or((0, 0), |c| (c.dropped_subscriber_frames, c.resync_count))
        } else {
            (0, 0)
        };

        let ring_evicted_total = if is_unrestricted_owner && caller.include_system_global {
            self.ring_evicted_total
        } else {
            0
        };

        PipelineSelfHealth {
            ring_capacity: self.ring_capacity,
            ring_len,
            active_subscribers,
            max_subscribers: self.max_subscribers,
            published_total,
            coalesced_updates,
            dropped_subscriber_frames,
            resync_count,
            ring_evicted_total,
        }
    }

    fn build_snapshot(&self, caller: &AwarenessCallerScope, now_ms: i64) -> AwarenessSnapshot {
        let channels: Vec<AwarenessEnvelope> = self
            .channels
            .values()
            .filter(|r| caller.permits(&r.envelope.scope))
            .map(|r| r.envelope.clone().with_evaluated_freshness(now_ms))
            .collect();

        let cutoff_ms = now_ms.saturating_sub(FLOW_TTL_MS);
        let active_flows: Vec<AwarenessEnvelope> = self
            .active_flows
            .values()
            .filter(|env| env.observed_at_ms >= cutoff_ms && caller.permits(&env.scope))
            .cloned()
            .collect();

        let active_workers: Vec<AwarenessEnvelope> = self
            .active_workers
            .values()
            .filter(|env| caller.permits(&env.scope))
            .cloned()
            .collect();

        let schedules: Vec<AwarenessEnvelope> = self
            .schedules
            .values()
            .filter(|r| caller.permits(&r.envelope.scope))
            .map(|r| r.envelope.clone())
            .collect();

        let providers: Vec<AwarenessEnvelope> = self
            .providers
            .values()
            .filter(|r| caller.permits(&r.envelope.scope))
            .map(|r| r.envelope.clone())
            .collect();

        let system = self
            .system
            .as_ref()
            .filter(|r| caller.permits(&r.envelope.scope))
            .map(|r| r.envelope.clone());

        let recent_history: Vec<AwarenessEnvelope> = self
            .recent_history
            .iter()
            .filter(|env| caller.permits(&env.scope))
            .cloned()
            .collect();

        let summary_counts = AwarenessSummaryCounts {
            channels: channels.len(),
            active_flows: active_flows.len(),
            active_workers: active_workers.len(),
            schedules: schedules.len(),
            providers: providers.len(),
            recent_history: recent_history.len(),
        };

        let cursor = format_awareness_cursor(self.stream_generation, self.watermark_hub_seq);
        AwarenessSnapshot {
            schema_version: SCHEMA_VERSION,
            instance_id: Arc::clone(&self.instance_id),
            stream_generation: self.stream_generation,
            watermark_hub_seq: self.watermark_hub_seq,
            cursor,
            observed_at_ms: now_ms,
            summary_counts,
            pipeline_health: self.scoped_pipeline_health(caller),
            channels,
            active_flows,
            active_workers,
            schedules,
            providers,
            system,
            recent_history,
        }
    }
}

/// Process-wide and per-instance bounded operational awareness service (`PRX-REQ-AWARE-01`).
pub struct AwarenessHub {
    inner: Mutex<HubInner>,
}

static GLOBAL_AWARENESS_HUB: OnceLock<Arc<AwarenessHub>> = OnceLock::new();

impl Default for AwarenessHub {
    fn default() -> Self {
        Self {
            inner: Mutex::new(HubInner::new(DEFAULT_RING_CAPACITY, MAX_SUBSCRIBERS)),
        }
    }
}

impl AwarenessHub {
    /// Construct an isolated hub with default bounds (`2,048` ring, `64` max subscribers).
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Construct an isolated hub with custom ring capacity and subscriber cap (useful for deterministic tests).
    #[must_use]
    pub fn with_capacity(ring_capacity: usize, max_subscribers: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(HubInner::new(ring_capacity, max_subscribers)),
        })
    }

    /// Shared process-level instance awareness hub.
    #[must_use]
    pub fn global() -> &'static Arc<Self> {
        GLOBAL_AWARENESS_HUB.get_or_init(Self::new)
    }

    #[must_use]
    pub fn instance_id(&self) -> Arc<str> {
        Arc::clone(&self.inner.lock().instance_id)
    }

    #[must_use]
    pub fn stream_generation(&self) -> u64 {
        self.inner.lock().stream_generation
    }

    #[must_use]
    pub fn watermark_hub_seq(&self) -> u64 {
        self.inner.lock().watermark_hub_seq
    }

    /// Return the current live [`ChannelStateSnapshot`] for `entity_id`, if present.
    #[must_use]
    pub fn channel_snapshot(&self, entity_id: &str) -> Option<ChannelStateSnapshot> {
        let inner = self.inner.lock();
        match &inner.channels.get(entity_id)?.envelope.redacted_state {
            RedactedOperationalState::Channel(snap) => Some(snap.clone()),
            _ => None,
        }
    }

    /// Return the producer `source` tag of a tracked channel entity (e.g. `"ramflux_bridge"`,
    /// `"stream_hub"`, `"channel_supervisor"`, `"health_registry"`, `"config_inventory"`).
    #[must_use]
    pub fn channel_source(&self, entity_id: &str) -> Option<Arc<str>> {
        self.channel_snapshot(entity_id).map(|snap| snap.source)
    }

    /// Whether `entity_id` is currently backed by a live runtime channel producer rather than
    /// a coarse baseline backfill (`"health_registry"`, `"config_inventory"`, or `"gateway"`).
    #[must_use]
    pub fn has_live_channel(&self, entity_id: &str) -> bool {
        self.channel_source(entity_id)
            .is_some_and(|src| !matches!(src.as_ref(), "health_registry" | "config_inventory" | "gateway"))
    }

    /// Return all tracked channel snapshots with staleness evaluated at `now_ms`.
    #[must_use]
    pub fn all_channel_snapshots(&self, now_ms: i64) -> Vec<(Arc<str>, ChannelStateSnapshot)> {
        let inner = self.inner.lock();
        inner
            .channels
            .iter()
            .filter_map(|(entity_id, rec)| match &rec.envelope.redacted_state {
                RedactedOperationalState::Channel(snap) => {
                    Some((Arc::clone(entity_id), snap.clone().with_evaluated_freshness(now_ms)))
                }
                _ => None,
            })
            .collect()
    }

    /// Return the current live [`ProviderStateSnapshot`] for `entity_id`, if present.
    #[must_use]
    pub fn provider_snapshot(&self, entity_id: &str) -> Option<ProviderStateSnapshot> {
        let inner = self.inner.lock();
        match &inner.providers.get(entity_id)?.envelope.redacted_state {
            RedactedOperationalState::Provider(snap) => Some(snap.clone()),
            _ => None,
        }
    }

    /// Return the current active [`MessageFlowSnapshot`] for `entity_id`, if non-terminal.
    #[must_use]
    pub fn active_flow_snapshot(&self, entity_id: &str) -> Option<MessageFlowSnapshot> {
        let inner = self.inner.lock();
        match &inner.active_flows.get(entity_id)?.redacted_state {
            RedactedOperationalState::MessageFlow(snap) => Some(snap.clone()),
            _ => None,
        }
    }

    /// Process-level observation-pipeline self-health metrics (`AWARE-04`, `AW-T08`).
    #[must_use]
    pub fn raw_pipeline_health(&self) -> PipelineSelfHealth {
        let mut inner = self.inner.lock();
        inner.prune_closed_subscribers();
        PipelineSelfHealth {
            ring_capacity: inner.ring_capacity,
            ring_len: inner.ring.len(),
            active_subscribers: inner.subscribers.len(),
            max_subscribers: inner.max_subscribers,
            published_total: inner.published_total,
            coalesced_updates: inner.coalesced_updates,
            dropped_subscriber_frames: inner.dropped_subscriber_frames,
            resync_count: inner.resync_count,
            ring_evicted_total: inner.ring_evicted_total,
        }
    }

    /// Synchronous, non-blocking publish (`0 .await`, brief in-memory lock only).
    ///
    /// Automatically sanitizes all strings via `redact_endpoint_userinfo` and `redact_secrets`,
    /// coalesces unchanged replaceable heartbeats, bounds the event ring, and fans out via `try_send`.
    pub fn publish(&self, mut input: AwarenessPublishInput) -> PublishOutcome {
        input.state.sanitize_in_place();
        let observed_at_ms = now_ms();
        let occurred_at_ms = input.occurred_at_ms.unwrap_or(observed_at_ms);
        let stream = input.state.stream();
        let kind = input.kind.unwrap_or_else(|| input.state.default_event_kind());
        let fingerprint = input.state.coalesce_fingerprint();

        let mut inner = self.inner.lock();
        inner.prune_closed_subscribers();

        if input.allow_coalesce
            && inner.try_coalesce_in_place(
                &input.entity_id,
                &input.scope,
                &input.state,
                observed_at_ms,
                occurred_at_ms,
            )
        {
            return PublishOutcome::Coalesced {
                stream_generation: inner.stream_generation,
                watermark_hub_seq: inner.watermark_hub_seq,
            };
        }

        inner.watermark_hub_seq = inner.watermark_hub_seq.saturating_add(1);
        let hub_seq = inner.watermark_hub_seq;
        let producer_seq = {
            let entry = inner.stream_seqs.entry(stream).or_insert(0);
            *entry = entry.saturating_add(1);
            *entry
        };
        let stream_generation = inner.stream_generation;
        let event_id = format!("aw-{stream_generation}-{}-{producer_seq}-{hub_seq}", stream.as_str());

        let envelope = AwarenessEnvelope {
            schema_version: SCHEMA_VERSION,
            instance_id: Arc::clone(&inner.instance_id),
            producer: input.producer,
            event_id,
            stream_generation,
            stream,
            producer_seq,
            hub_seq,
            occurred_at_ms,
            observed_at_ms,
            kind,
            entity_id: input.entity_id,
            correlation_id: input.correlation_id,
            scope: input.scope,
            redacted_state: input.state,
        };

        inner.published_total = inner.published_total.saturating_add(1);
        inner.record_scope_publish(&envelope.scope, false);
        inner.apply_live_entity(&envelope, fingerprint);

        if inner.ring.len() >= inner.ring_capacity {
            if let Some(evicted) = inner.ring.pop_front() {
                inner.ring_floor_hub_seq = evicted.hub_seq.saturating_add(1);
            }
            inner.ring_evicted_total = inner.ring_evicted_total.saturating_add(1);
        }
        inner.ring.push_back(envelope.clone());
        inner.fanout_envelope(&envelope);

        PublishOutcome::Emitted(Box::new(envelope))
    }

    /// Point-in-time scoped operational snapshot (`GET /api/awareness/snapshot`).
    #[must_use]
    pub fn snapshot(&self, scope: &AwarenessCallerScope) -> AwarenessSnapshot {
        let now = now_ms();
        let mut inner = self.inner.lock();
        inner.prune_closed_subscribers();
        inner.sweep_active_flows(now);
        inner.build_snapshot(scope, now)
    }

    /// Atomic gap-free snapshot / cursor replay + live subscription handoff (`AW-T04`).
    ///
    /// Executed under a single brief lock acquisition so concurrent producers cannot slip
    /// events between snapshot/replay construction and live subscriber registration.
    pub fn snapshot_and_subscribe(
        self: &Arc<Self>,
        scope: &AwarenessCallerScope,
        after_hub_seq: Option<(u64, u64)>,
    ) -> Result<AwarenessSubscription, SubscribeError> {
        let now = now_ms();
        let mut inner = self.inner.lock();
        inner.prune_closed_subscribers();
        inner.sweep_active_flows(now);

        if inner.subscribers.len() >= inner.max_subscribers {
            return Err(SubscribeError::MaxSubscribersReached {
                max: inner.max_subscribers,
            });
        }

        let current_gen = inner.stream_generation;
        let current_watermark = inner.watermark_hub_seq;
        let mut initial_frames = VecDeque::new();

        match after_hub_seq {
            Some((req_gen, after_seq)) if inner.can_replay_from(req_gen, after_seq) => {
                for env in &inner.ring {
                    if env.hub_seq > after_seq && env.hub_seq <= current_watermark && scope.permits(&env.scope) {
                        initial_frames.push_back(ServerAwarenessFrame::Event {
                            envelope: Box::new(env.clone()),
                        });
                    }
                }
            }
            other => {
                let resync_reason = match other {
                    None => ResyncReason::Initial,
                    Some((req_gen, _)) if req_gen != current_gen => {
                        inner.record_owner_resync(&scope.owner_id);
                        ResyncReason::GenerationChanged
                    }
                    Some(_) => {
                        inner.record_owner_resync(&scope.owner_id);
                        ResyncReason::CursorExpired
                    }
                };
                let snapshot = inner.build_snapshot(scope, now);
                initial_frames.push_back(ServerAwarenessFrame::ResyncSnapshot {
                    resync_reason,
                    stream_generation: current_gen,
                    watermark_hub_seq: current_watermark,
                    cursor: snapshot.cursor.clone(),
                    snapshot: Box::new(snapshot),
                });
            }
        }

        let (tx, rx) = mpsc::channel(SUBSCRIBER_QUEUE_CAPACITY);
        let lag = Arc::new(SubscriberLagShared::default());
        let id = inner.next_subscriber_id;
        inner.next_subscriber_id = inner.next_subscriber_id.saturating_add(1);

        inner.subscribers.insert(
            id,
            SubscriberSlot {
                id,
                scope: scope.clone(),
                tx,
                lag: Arc::clone(&lag),
            },
        );

        Ok(AwarenessSubscription {
            id,
            hub: Arc::clone(self),
            scope: scope.clone(),
            initial_frames,
            rx,
            lag,
            last_delivered_hub_seq: current_watermark,
        })
    }

    /// Advance `stream_generation` (simulating daemon restart / stream epoch reset) and push
    /// `GenerationChanged` resnapshots to active subscribers (`AW-T04`).
    pub fn bump_generation(&self) -> u64 {
        let now = now_ms();
        let mut inner = self.inner.lock();
        inner.prune_closed_subscribers();
        inner.stream_generation = inner.stream_generation.saturating_add(1);
        inner.watermark_hub_seq = 0;
        inner.ring_floor_hub_seq = 1;
        inner.stream_seqs.clear();
        inner.ring.clear();

        let current_gen = inner.stream_generation;
        let subscriber_scopes: Vec<(u64, AwarenessCallerScope)> = inner
            .subscribers
            .values()
            .map(|slot| (slot.id, slot.scope.clone()))
            .collect();

        for (sub_id, scope) in subscriber_scopes {
            inner.record_owner_resync(&scope.owner_id);
            let snapshot = inner.build_snapshot(&scope, now);
            let frame = ServerAwarenessFrame::ResyncSnapshot {
                resync_reason: ResyncReason::GenerationChanged,
                stream_generation: current_gen,
                watermark_hub_seq: 0,
                cursor: snapshot.cursor.clone(),
                snapshot: Box::new(snapshot),
            };
            if let Some(slot) = inner.subscribers.get(&sub_id) {
                if let Err(TrySendError::Full(_)) = slot.tx.try_send(frame) {
                    slot.lag.latest_skipped_hub_seq.store(0, Ordering::Release);
                    slot.lag.pending_skipped_frames.fetch_add(1, Ordering::AcqRel);
                }
            }
        }
        current_gen
    }

    /// Synchronously purge all live entities, flows, history rows, ring events, and scoped counters
    /// matching any [`ErasureTag`] in `tags` (`AWARE-05`, `AW-T07`).
    ///
    /// Emits zero residual metadata or tombstones revealing erased identifiers.
    pub fn purge_erased(&self, tags: &[ErasureTag]) -> usize {
        if tags.is_empty() {
            return 0;
        }
        let mut purged = 0_usize;
        let mut inner = self.inner.lock();

        let matches_env = |env: &AwarenessEnvelope| -> bool {
            env.scope.matches_any_erasure_tag(
                tags,
                &env.entity_id,
                env.correlation_id.as_deref(),
                env.redacted_state.worker_run_id(),
            )
        };

        let before_channels = inner.channels.len();
        inner.channels.retain(|_, rec| !matches_env(&rec.envelope));
        purged = purged.saturating_add(before_channels.saturating_sub(inner.channels.len()));

        let before_flows = inner.active_flows.len();
        inner.active_flows.retain(|_, env| !matches_env(env));
        purged = purged.saturating_add(before_flows.saturating_sub(inner.active_flows.len()));
        {
            let HubInner {
                flow_order,
                active_flows,
                ..
            } = &mut *inner;
            flow_order.retain(|(id, _)| active_flows.contains_key(id));
        }

        let before_workers = inner.active_workers.len();
        inner.active_workers.retain(|_, env| !matches_env(env));
        purged = purged.saturating_add(before_workers.saturating_sub(inner.active_workers.len()));

        let before_schedules = inner.schedules.len();
        inner.schedules.retain(|_, rec| !matches_env(&rec.envelope));
        purged = purged.saturating_add(before_schedules.saturating_sub(inner.schedules.len()));

        let before_providers = inner.providers.len();
        inner.providers.retain(|_, rec| !matches_env(&rec.envelope));
        purged = purged.saturating_add(before_providers.saturating_sub(inner.providers.len()));

        if inner.system.as_ref().is_some_and(|rec| matches_env(&rec.envelope)) {
            inner.system = None;
            purged = purged.saturating_add(1);
        }

        let before_history = inner.recent_history.len();
        inner.recent_history.retain(|env| !matches_env(env));
        purged = purged.saturating_add(before_history.saturating_sub(inner.recent_history.len()));

        let before_ring = inner.ring.len();
        inner.ring.retain(|env| !matches_env(env));
        purged = purged.saturating_add(before_ring.saturating_sub(inner.ring.len()));

        inner
            .scope_counters
            .retain(|key, _| !key.as_entity_scope().matches_any_erasure_tag(tags, "", None, None));

        purged
    }

    fn unsubscribe(&self, subscriber_id: u64) {
        self.inner.lock().subscribers.remove(&subscriber_id);
    }

    fn recover_lagged_subscriber(
        &self,
        _subscriber_id: u64,
        scope: &AwarenessCallerScope,
        rx: &mut mpsc::Receiver<ServerAwarenessFrame>,
        lag: &SubscriberLagShared,
        last_delivered_hub_seq: &mut u64,
        out: &mut VecDeque<ServerAwarenessFrame>,
    ) {
        let now = now_ms();
        let mut inner = self.inner.lock();
        // Drain any frames already buffered in `rx` while holding `inner.lock()` so `rx` is empty
        // when we clear `pending_skipped_frames`.
        while let Ok(frame) = rx.try_recv() {
            Self::advance_delivered_seq(&frame, last_delivered_hub_seq);
            out.push_back(frame);
        }
        let skipped = lag.pending_skipped_frames.swap(0, Ordering::AcqRel);
        if skipped == 0 {
            return;
        }
        let current_gen = inner.stream_generation;
        let current_watermark = inner.watermark_hub_seq;
        let can_replay = inner.can_replay_from(current_gen, *last_delivered_hub_seq);
        let resync_recommended = !can_replay;

        out.push_back(ServerAwarenessFrame::Lagged {
            skipped_frames: skipped,
            latest_hub_seq: current_watermark,
            stream_generation: current_gen,
            resync_recommended,
        });

        if can_replay {
            for env in &inner.ring {
                if env.hub_seq > *last_delivered_hub_seq
                    && env.hub_seq <= current_watermark
                    && scope.permits(&env.scope)
                {
                    out.push_back(ServerAwarenessFrame::Event {
                        envelope: Box::new(env.clone()),
                    });
                }
            }
        } else {
            inner.record_owner_resync(&scope.owner_id);
            let snapshot = inner.build_snapshot(scope, now);
            out.push_back(ServerAwarenessFrame::ResyncSnapshot {
                resync_reason: ResyncReason::LaggedRecovery,
                stream_generation: current_gen,
                watermark_hub_seq: current_watermark,
                cursor: snapshot.cursor.clone(),
                snapshot: Box::new(snapshot),
            });
        }
        *last_delivered_hub_seq = current_watermark;
    }

    fn advance_delivered_seq(frame: &ServerAwarenessFrame, last_delivered_hub_seq: &mut u64) {
        match frame {
            ServerAwarenessFrame::Event { envelope } => {
                *last_delivered_hub_seq = envelope.hub_seq;
            }
            ServerAwarenessFrame::ResyncSnapshot { watermark_hub_seq, .. }
            | ServerAwarenessFrame::Heartbeat { watermark_hub_seq, .. } => {
                *last_delivered_hub_seq = *watermark_hub_seq;
            }
            ServerAwarenessFrame::Lagged { latest_hub_seq, .. } => {
                *last_delivered_hub_seq = *latest_hub_seq;
            }
        }
    }
}

/// Live scoped awareness stream handle with automatic unsubscribe on `Drop` and built-in lag recovery.
pub struct AwarenessSubscription {
    id: u64,
    hub: Arc<AwarenessHub>,
    scope: AwarenessCallerScope,
    initial_frames: VecDeque<ServerAwarenessFrame>,
    rx: mpsc::Receiver<ServerAwarenessFrame>,
    lag: Arc<SubscriberLagShared>,
    last_delivered_hub_seq: u64,
}

impl AwarenessSubscription {
    #[must_use]
    pub const fn subscriber_id(&self) -> u64 {
        self.id
    }

    #[must_use]
    pub const fn scope(&self) -> &AwarenessCallerScope {
        &self.scope
    }

    /// Non-blocking poll of the next available frame, triggering `Lagged` + catch-up/resnapshot
    /// recovery automatically once the bounded channel drains after backpressure.
    pub fn try_recv(&mut self) -> Option<ServerAwarenessFrame> {
        if let Some(frame) = self.initial_frames.pop_front() {
            AwarenessHub::advance_delivered_seq(&frame, &mut self.last_delivered_hub_seq);
            return Some(frame);
        }
        match self.rx.try_recv() {
            Ok(frame) => {
                AwarenessHub::advance_delivered_seq(&frame, &mut self.last_delivered_hub_seq);
                Some(frame)
            }
            Err(TryRecvError::Empty) => {
                if self.lag.pending_skipped_frames.load(Ordering::Acquire) > 0 {
                    self.hub.recover_lagged_subscriber(
                        self.id,
                        &self.scope,
                        &mut self.rx,
                        &self.lag,
                        &mut self.last_delivered_hub_seq,
                        &mut self.initial_frames,
                    );
                    if let Some(frame) = self.initial_frames.pop_front() {
                        AwarenessHub::advance_delivered_seq(&frame, &mut self.last_delivered_hub_seq);
                        return Some(frame);
                    }
                }
                None
            }
            Err(TryRecvError::Disconnected) => None,
        }
    }

    /// Await the next scoped frame from this subscription.
    pub async fn recv(&mut self) -> Option<ServerAwarenessFrame> {
        if let Some(frame) = self.try_recv() {
            return Some(frame);
        }
        let frame = self.rx.recv().await?;
        AwarenessHub::advance_delivered_seq(&frame, &mut self.last_delivered_hub_seq);
        Some(frame)
    }

    /// Force an explicit fresh resnapshot frame on demand (e.g. client `{"type":"resync"}`).
    #[must_use]
    pub fn resync_snapshot_frame(&self) -> ServerAwarenessFrame {
        let snap = self.hub.snapshot(&self.scope);
        ServerAwarenessFrame::ResyncSnapshot {
            resync_reason: ResyncReason::LaggedRecovery,
            stream_generation: snap.stream_generation,
            watermark_hub_seq: snap.watermark_hub_seq,
            cursor: snap.cursor.clone(),
            snapshot: Box::new(snap),
        }
    }
}

impl Drop for AwarenessSubscription {
    fn drop(&mut self) {
        self.hub.unsubscribe(self.id);
    }
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}
