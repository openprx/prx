//! Authoritative non-blocking `AwarenessHub` producers for Ramflux Unix socket bridges
//! and correlated JSON-RPC message flows (`AWARE-01`, `AWARE-02`, `AW-T01`, `AW-T02`).
//!
//! Emits strictly de-identified metadata (`account_hash`, `peer_fingerprint` via
//! `op_id::ref_for_channel_recipient`, byte counts, outbox/in-flight gauges, and
//! transport-ack vs unknown recipient-read semantics) — **never** message text,
//! surface values, attachment bytes, or raw account/sender identifiers.

use super::Inner;
use super::crypto::id_hash;
use super::socket::{PING_FRESH_MS, unix_ms};
use crate::observability::awareness::{
    AckStatus, AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, ChannelConnectionState, ChannelStateSnapshot,
    DeliveryAckKind, ErasureTag, FlowDirection, FlowTerminalOutcome, MAX_TRACKED_FLOWS, MessageFlowSnapshot,
    MessageFlowStage, RedactedOperationalState,
};
use chrono::Utc;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Discrete lifecycle hint passed to [`sync_bridge_state`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BridgeStateHint {
    SocketBound,
    Accepted,
    HelloOk,
    Ping,
    ControlChanged,
    TurnOrOutboxChanged,
    BridgeLost,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PendingMsgKey {
    channel: String,
    conversation_id: String,
    message_id: String,
}

#[derive(Debug, Clone)]
struct RfFlowEntry {
    flow_id: Arc<str>,
    scope: AwarenessEntityScope,
    direction: FlowDirection,
    peer_fingerprint: Arc<str>,
    started_ms: i64,
    payload_bytes: Option<u64>,
    transport_ack: AckStatus,
    retry_count: u32,
    terminal_deferred: Option<(FlowTerminalOutcome, Option<String>)>,
}

#[derive(Debug, Clone)]
struct RfRpcEntry {
    turn_id: String,
    is_content_reply: bool,
    is_terminal_status: bool,
}

#[derive(Default)]
struct RfFlowRegistry {
    by_msg: HashMap<PendingMsgKey, RfFlowEntry>,
    msg_order: VecDeque<PendingMsgKey>,
    by_turn: HashMap<String, RfFlowEntry>,
    turn_order: VecDeque<String>,
    by_rpc: HashMap<(usize, String), RfRpcEntry>,
    rpc_order: VecDeque<(usize, String)>,
}

impl RfFlowRegistry {
    fn cap_insertion_queues(&mut self) {
        while self.by_msg.len() > MAX_TRACKED_FLOWS {
            if let Some(old) = self.msg_order.pop_front() {
                self.by_msg.remove(&old);
            } else {
                break;
            }
        }
        while self.by_turn.len() > MAX_TRACKED_FLOWS {
            if let Some(old) = self.turn_order.pop_front() {
                self.by_turn.remove(&old);
            } else {
                break;
            }
        }
        let max_rpc = MAX_TRACKED_FLOWS.saturating_mul(4);
        while self.by_rpc.len() > max_rpc {
            if let Some(old) = self.rpc_order.pop_front() {
                self.by_rpc.remove(&old);
            } else {
                break;
            }
        }
    }
}

static RF_FLOWS: std::sync::LazyLock<Mutex<RfFlowRegistry>> = std::sync::LazyLock::new(Mutex::default);

fn resolve_account_hash(inner: &Inner) -> Option<String> {
    if let Some(hash) = inner.name.strip_prefix("ramflux:").filter(|s| !s.is_empty()) {
        return Some(hash.to_owned());
    }
    inner.account_id.lock().as_deref().map(id_hash)
}

fn build_rf_channel_scope(
    inner: &Inner,
    acc_hash: Option<&str>,
    bound_agent: Option<&Arc<str>>,
) -> AwarenessEntityScope {
    let ws: Arc<str> = Arc::from(inner.workspace_id.as_str());
    let mut scope = AwarenessEntityScope::system_global(Some(ws));
    if let Some(hash) = acc_hash {
        let hash_arc: Arc<str> = Arc::from(hash);
        scope = scope
            .with_account_hash(Arc::clone(&hash_arc))
            .with_erasure_tag(ErasureTag::Account(hash_arc));
    }
    if let Some(agent) = bound_agent {
        scope = scope
            .with_agent(Arc::clone(agent))
            .with_erasure_tag(ErasureTag::Agent(Arc::clone(agent)));
    }
    scope
}

fn build_rf_flow_scope(
    inner: &Inner,
    acc_hash: Option<&str>,
    conversation_id: &str,
    message_id: Option<&str>,
    flow_id: &Arc<str>,
    turn_id: Option<&str>,
) -> AwarenessEntityScope {
    let ws: Arc<str> = Arc::from(inner.workspace_id.as_str());
    let mut scope = AwarenessEntityScope::system_global(Some(ws))
        .with_erasure_tag(ErasureTag::Conversation(Arc::from(id_hash(conversation_id))))
        .with_erasure_tag(ErasureTag::Run(Arc::clone(flow_id)));
    if let Some(hash) = acc_hash {
        let hash_arc: Arc<str> = Arc::from(hash);
        scope = scope
            .with_account_hash(Arc::clone(&hash_arc))
            .with_erasure_tag(ErasureTag::Account(hash_arc));
    }
    if let Some(mid) = message_id.filter(|s| !s.is_empty()) {
        scope = scope.with_erasure_tag(ErasureTag::Message(Arc::from(mid)));
    }
    if let Some(tid) = turn_id.filter(|s| !s.is_empty()) {
        scope = scope.with_erasure_tag(ErasureTag::Run(Arc::from(tid)));
    }
    scope
}

/// Synchronize this Ramflux bridge instance's live 9-state operational snapshot into
/// [`AwarenessHub::global`] and `crate::health` (`AWARE-01`, `AW-T01`).
pub(crate) fn sync_bridge_state(inner: &Inner, hint: BridgeStateHint) {
    sync_bridge_state_with_hub(AwarenessHub::global(), inner, hint);
}

pub(crate) fn sync_bridge_state_with_hub(hub: &AwarenessHub, inner: &Inner, hint: BridgeStateHint) {
    let now_ms = Utc::now().timestamp_millis();
    let acc_hash = resolve_account_hash(inner);
    let hash_key = acc_hash.as_deref().unwrap_or("unbound");
    let entity_id = format!("channel:ramflux:{hash_key}");
    let short_label: Option<Arc<str>> = acc_hash
        .as_deref()
        .map(|h| Arc::from(h.chars().take(12).collect::<String>()));

    let stopping = inner.stopping.load(Ordering::Acquire) || hint == BridgeStateHint::Stopped;
    let paused = inner.paused.load(Ordering::Acquire);
    let started = inner.started.load(Ordering::Acquire);
    let connection_open = inner.connection_open.load(Ordering::Acquire);
    let hello_done = inner.hello_done.load(Ordering::Acquire);
    let last_ping = inner.last_ping_ms.load(Ordering::Acquire);

    let in_flight_turns = inner
        .turns
        .lock()
        .values()
        .flatten()
        .filter(|slot| !slot.terminal)
        .count();
    let queued_turns = inner.queue.queued_count();
    let outbox_pending = inner.rpc.replayable_pending_count();

    let existing = hub.channel_snapshot(&entity_id);
    let ever_connected = existing
        .as_ref()
        .is_some_and(|s| s.last_ok_at_ms.is_some() || s.restart_count > 0);
    let bound_agent = existing.as_ref().and_then(|s| s.bound_agent.clone());
    let mut restart_count = existing.as_ref().map_or(0, |s| s.restart_count);
    if hint == BridgeStateHint::BridgeLost && !stopping {
        restart_count = restart_count.saturating_add(1);
    }

    let state = if stopping {
        ChannelConnectionState::Disconnected
    } else if paused {
        ChannelConnectionState::Disabled
    } else if hint == BridgeStateHint::BridgeLost {
        ChannelConnectionState::Reconnecting
    } else if connection_open && hello_done {
        if last_ping != 0 && unix_ms().saturating_sub(last_ping) > PING_FRESH_MS.saturating_mul(2) {
            ChannelConnectionState::Stale
        } else {
            ChannelConnectionState::Connected
        }
    } else if !started {
        ChannelConnectionState::Disconnected
    } else if ever_connected && !connection_open {
        ChannelConnectionState::Reconnecting
    } else {
        ChannelConnectionState::Connecting
    };

    let mut detail_parts = Vec::new();
    if hint == BridgeStateHint::BridgeLost && !stopping {
        detail_parts.push("bridge_lost".to_owned());
    }
    if outbox_pending > 0 {
        detail_parts.push(format!("outbox_pending={outbox_pending}"));
    }
    if queued_turns > 0 {
        detail_parts.push(format!("queued_turns={queued_turns}"));
    }
    let detail = (!detail_parts.is_empty()).then(|| detail_parts.join("; "));

    if let Some(hash) = acc_hash.as_deref() {
        let comp = format!("ramflux:{hash}");
        match state {
            ChannelConnectionState::Connected => {
                crate::health::mark_component_ok(&comp);
            }
            ChannelConnectionState::Connecting => {
                crate::health::mark_component_starting(&comp);
            }
            ChannelConnectionState::Reconnecting => {
                if hint == BridgeStateHint::BridgeLost {
                    crate::health::bump_component_restart(&comp);
                }
                crate::health::mark_component_error(
                    &comp,
                    detail
                        .as_deref()
                        .unwrap_or("bridge connection lost; awaiting reconnect"),
                );
            }
            ChannelConnectionState::Degraded | ChannelConnectionState::Stale => {
                crate::health::mark_component_degraded(
                    &comp,
                    detail.as_deref().unwrap_or("bridge ping stale or outbox backlog"),
                );
            }
            ChannelConnectionState::Disabled => {
                crate::health::register_component(
                    &comp,
                    "channels",
                    false,
                    Duration::from_secs(60),
                    crate::health::ComponentState::Disabled,
                );
            }
            ChannelConnectionState::Disconnected => {
                crate::health::mark_component_stopped(&comp);
            }
            ChannelConnectionState::Unconfigured | ChannelConnectionState::Unknown => {}
        }
    }

    let last_ok_at_ms = if state == ChannelConnectionState::Connected {
        Some(now_ms)
    } else {
        existing.as_ref().and_then(|s| s.last_ok_at_ms)
    };

    let snap = ChannelStateSnapshot {
        channel: Arc::from("ramflux"),
        account_label: short_label,
        bound_agent: bound_agent.clone(),
        state,
        source: Arc::from("ramflux_bridge"),
        observed_at_ms: now_ms,
        freshness_ttl_ms: PING_FRESH_MS,
        delivery_ack_supported: true,
        recipient_read_supported: false,
        last_ok_at_ms,
        last_inbound_ms_ago: existing.as_ref().and_then(|s| s.last_inbound_ms_ago),
        last_outbound_ms_ago: existing.as_ref().and_then(|s| s.last_outbound_ms_ago),
        outbox_pending: Some(outbox_pending),
        in_flight_turns,
        restart_count,
        detail,
    };

    let scope = build_rf_channel_scope(inner, acc_hash.as_deref(), bound_agent.as_ref());
    let mut input = AwarenessPublishInput::new("ramflux", entity_id, scope, RedactedOperationalState::Channel(snap));
    if hint != BridgeStateHint::Ping {
        input = input.without_coalesce();
    }
    hub.publish(input);
}

fn emit_flow_entry(hub: &AwarenessHub, entry: &RfFlowEntry, stage: MessageFlowStage, error_code: Option<String>) {
    let now_ms = Utc::now().timestamp_millis();
    let latency_ms = u64::try_from(now_ms.saturating_sub(entry.started_ms).max(0)).ok();
    let snap = MessageFlowSnapshot {
        channel: Arc::from("ramflux"),
        direction: entry.direction,
        stage,
        peer_fingerprint: Arc::clone(&entry.peer_fingerprint),
        transport_ack: entry.transport_ack,
        recipient_read: AckStatus::Unknown,
        payload_bytes: entry.payload_bytes,
        latency_ms,
        retry_count: entry.retry_count,
        error_code,
    };
    hub.publish(
        AwarenessPublishInput::new(
            "ramflux",
            format!("flow:{}", entry.flow_id),
            entry.scope.clone(),
            RedactedOperationalState::MessageFlow(snap),
        )
        .with_correlation_id(Arc::clone(&entry.flow_id))
        .without_coalesce(),
    );
}

/// Record inbound Ramflux message admission (`InboundReceived`, plus `Queued` when queued behind an active turn).
pub(crate) fn on_inbound_admitted(
    inner: &Inner,
    conversation_id: &str,
    message_id: &str,
    sender_principal_id: &str,
    payload_bytes: usize,
    is_queued: bool,
) {
    let now_ms = Utc::now().timestamp_millis();
    let acc_hash = resolve_account_hash(inner);
    let flow_id: Arc<str> = Arc::from(uuid::Uuid::new_v4().to_string());
    let peer_fingerprint: Arc<str> = Arc::from(crate::security::op_id::ref_for_channel_recipient(
        &inner.name,
        sender_principal_id,
    ));
    let scope = build_rf_flow_scope(
        inner,
        acc_hash.as_deref(),
        conversation_id,
        Some(message_id),
        &flow_id,
        None,
    );
    let entry = RfFlowEntry {
        flow_id,
        scope,
        direction: FlowDirection::Bidirectional,
        peer_fingerprint,
        started_ms: now_ms,
        payload_bytes: u64::try_from(payload_bytes).ok(),
        transport_ack: AckStatus::Unknown,
        retry_count: 0,
        terminal_deferred: None,
    };
    let hub = AwarenessHub::global();
    emit_flow_entry(hub, &entry, MessageFlowStage::InboundReceived, None);
    if is_queued {
        emit_flow_entry(hub, &entry, MessageFlowStage::Queued, None);
    }

    let key = PendingMsgKey {
        channel: inner.name.clone(),
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.to_owned(),
    };
    let mut reg = RF_FLOWS.lock();
    reg.by_msg.insert(key.clone(), entry);
    reg.msg_order.push_back(key);
    reg.cap_insertion_queues();
}

/// Bind an admitted Ramflux message to its minted `turn_id` (`Routed`), returning the correlated `flow_id`.
pub(crate) fn on_turn_claimed(inner: &Inner, conversation_id: &str, message_id: &str, turn_id: &str) -> Arc<str> {
    let acc_hash = resolve_account_hash(inner);
    let key = PendingMsgKey {
        channel: inner.name.clone(),
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.to_owned(),
    };
    let entry = {
        let mut reg = RF_FLOWS.lock();
        let mut entry = reg.by_msg.remove(&key).unwrap_or_else(|| {
            let flow_id: Arc<str> = Arc::from(turn_id);
            let peer_fingerprint: Arc<str> = Arc::from(crate::security::op_id::ref_for_channel_recipient(
                &inner.name,
                conversation_id,
            ));
            let scope = build_rf_flow_scope(
                inner,
                acc_hash.as_deref(),
                conversation_id,
                Some(message_id),
                &flow_id,
                Some(turn_id),
            );
            RfFlowEntry {
                flow_id,
                scope,
                direction: FlowDirection::Bidirectional,
                peer_fingerprint,
                started_ms: Utc::now().timestamp_millis(),
                payload_bytes: None,
                transport_ack: AckStatus::Unknown,
                retry_count: 0,
                terminal_deferred: None,
            }
        });
        entry.scope = entry.scope.with_erasure_tag(ErasureTag::Run(Arc::from(turn_id)));
        let cloned = entry.clone();
        reg.by_turn.insert(turn_id.to_owned(), entry);
        reg.turn_order.push_back(turn_id.to_owned());
        reg.cap_insertion_queues();
        cloned
    };
    emit_flow_entry(AwarenessHub::global(), &entry, MessageFlowStage::Routed, None);
    sync_bridge_state(inner, BridgeStateHint::TurnOrOutboxChanged);
    entry.flow_id
}

/// Register an unsolicited outbound Ramflux turn (`AW-T02`).
pub(crate) fn on_unsolicited_turn_started(inner: &Inner, conversation_id: &str, turn_id: &str, payload_bytes: usize) {
    let acc_hash = resolve_account_hash(inner);
    let flow_id: Arc<str> = Arc::from(turn_id);
    let peer_fingerprint: Arc<str> = Arc::from(crate::security::op_id::ref_for_channel_recipient(
        &inner.name,
        conversation_id,
    ));
    let scope = build_rf_flow_scope(
        inner,
        acc_hash.as_deref(),
        conversation_id,
        None,
        &flow_id,
        Some(turn_id),
    );
    let entry = RfFlowEntry {
        flow_id,
        scope,
        direction: FlowDirection::Outbound,
        peer_fingerprint,
        started_ms: Utc::now().timestamp_millis(),
        payload_bytes: u64::try_from(payload_bytes).ok(),
        transport_ack: AckStatus::Unknown,
        retry_count: 0,
        terminal_deferred: None,
    };
    {
        let mut reg = RF_FLOWS.lock();
        reg.by_turn.insert(turn_id.to_owned(), entry.clone());
        reg.turn_order.push_back(turn_id.to_owned());
        reg.cap_insertion_queues();
    }
    emit_flow_entry(AwarenessHub::global(), &entry, MessageFlowStage::Routed, None);
}

/// Look up the correlated `flow_id` for a bound Ramflux `turn_id`, if tracked.
#[cfg(test)]
#[must_use]
pub(crate) fn flow_id_for_turn(turn_id: &str) -> Option<Arc<str>> {
    RF_FLOWS.lock().by_turn.get(turn_id).map(|e| Arc::clone(&e.flow_id))
}

/// Emit `Processing` when `TurnState::Started` fires for `turn_id`.
pub(crate) fn on_turn_processing(inner: &Inner, turn_id: &str) {
    let entry = RF_FLOWS.lock().by_turn.get(turn_id).cloned();
    if let Some(entry) = entry {
        emit_flow_entry(AwarenessHub::global(), &entry, MessageFlowStage::Processing, None);
    }
    sync_bridge_state(inner, BridgeStateHint::TurnOrOutboxChanged);
}

/// Emit `Retrying` when a provider wait occurs on `turn_id`.
pub(crate) fn on_turn_provider_waiting(turn_id: &str) {
    let entry = {
        let mut reg = RF_FLOWS.lock();
        let Some(entry) = reg.by_turn.get_mut(turn_id) else {
            return;
        };
        entry.retry_count = entry.retry_count.saturating_add(1);
        entry.clone()
    };
    emit_flow_entry(
        AwarenessHub::global(),
        &entry,
        MessageFlowStage::Retrying,
        Some("provider_waiting".to_owned()),
    );
}

/// Emit `ResponseGenerated` and `OutboundSubmitted` when a final reply/surface/attachment is handed to `RpcHub`.
pub(crate) fn on_outbound_reply_submitted(inner: &Inner, turn_id: &str, payload_bytes: usize) {
    let entry = {
        let mut reg = RF_FLOWS.lock();
        let Some(entry) = reg.by_turn.get_mut(turn_id) else {
            return;
        };
        if let Ok(bytes) = u64::try_from(payload_bytes) {
            entry.payload_bytes = Some(bytes);
        }
        entry.clone()
    };
    let hub = AwarenessHub::global();
    if entry.direction == FlowDirection::Bidirectional {
        emit_flow_entry(hub, &entry, MessageFlowStage::ResponseGenerated, None);
    }
    emit_flow_entry(hub, &entry, MessageFlowStage::OutboundSubmitted, None);
    sync_bridge_state(inner, BridgeStateHint::TurnOrOutboxChanged);
}

/// Track a replayable JSON-RPC request frame (`prx-N`) in `RpcHub` so its peer response
/// emits `DeliveryAck { kind: TransportAccepted }` (`recipient_read = Unknown`).
pub(crate) fn on_rpc_replayable_queued(
    rpc_addr: usize,
    rpc_id: &str,
    turn_id: &str,
    is_content_reply: bool,
    is_terminal_status: bool,
) {
    let key = (rpc_addr, rpc_id.to_owned());
    let mut reg = RF_FLOWS.lock();
    reg.by_rpc.insert(
        key.clone(),
        RfRpcEntry {
            turn_id: turn_id.to_owned(),
            is_content_reply,
            is_terminal_status,
        },
    );
    reg.rpc_order.push_back(key);
    reg.cap_insertion_queues();
}

/// Handle JSON-RPC response completion in `RpcHub::complete` (`AW-T01`, `AW-T02`).
pub(crate) fn on_rpc_completed(
    rpc_addr: usize,
    rpc_id: &str,
    ok: bool,
    still_has_pending_for_turn: impl Fn(&str) -> bool,
) {
    let rpc_entry = {
        let mut reg = RF_FLOWS.lock();
        reg.by_rpc.remove(&(rpc_addr, rpc_id.to_owned()))
    };
    let Some(rpc_entry) = rpc_entry else {
        return;
    };
    let hub = AwarenessHub::global();
    if ok && rpc_entry.is_content_reply {
        let acked_entry = {
            let mut reg = RF_FLOWS.lock();
            if let Some(flow) = reg.by_turn.get_mut(&rpc_entry.turn_id) {
                flow.transport_ack = AckStatus::Accepted;
                Some(flow.clone())
            } else {
                None
            }
        };
        if let Some(entry) = acked_entry {
            emit_flow_entry(
                hub,
                &entry,
                MessageFlowStage::DeliveryAck {
                    kind: DeliveryAckKind::TransportAccepted,
                },
                None,
            );
        }
    }

    if !still_has_pending_for_turn(&rpc_entry.turn_id) {
        let deferred = {
            let mut reg = RF_FLOWS.lock();
            let has_deferred = reg
                .by_turn
                .get(&rpc_entry.turn_id)
                .is_some_and(|f| f.terminal_deferred.is_some());
            if has_deferred || (rpc_entry.is_terminal_status && !ok) {
                reg.by_turn.remove(&rpc_entry.turn_id)
            } else {
                None
            }
        };
        if let Some(mut entry) = deferred {
            let (outcome, err_code) = entry
                .terminal_deferred
                .take()
                .unwrap_or_else(|| (FlowTerminalOutcome::Failed, Some("rpc_error".to_owned())));
            emit_flow_entry(hub, &entry, MessageFlowStage::TerminalOutcome { outcome }, err_code);
        }
    }
}

/// Record terminal status or defer terminal completion when outbox replay is pending after disconnect.
pub(crate) fn on_turn_terminal(inner: &Inner, turn_id: &str, outcome: FlowTerminalOutcome, error_code: Option<&str>) {
    let has_unacked_outbox = inner.rpc.has_pending(turn_id);
    let hub = AwarenessHub::global();
    let err_owned = error_code.map(str::to_owned);
    if has_unacked_outbox {
        let retrying_entry = {
            let mut reg = RF_FLOWS.lock();
            if let Some(entry) = reg.by_turn.get_mut(turn_id) {
                entry.terminal_deferred = Some((outcome, err_owned));
                entry.retry_count = entry.retry_count.saturating_add(1);
                Some(entry.clone())
            } else {
                None
            }
        };
        if let Some(entry) = retrying_entry {
            emit_flow_entry(
                hub,
                &entry,
                MessageFlowStage::Retrying,
                Some("outbox_queued_for_replay".to_owned()),
            );
        }
    } else {
        let finished = RF_FLOWS.lock().by_turn.remove(turn_id);
        if let Some(entry) = finished {
            emit_flow_entry(hub, &entry, MessageFlowStage::TerminalOutcome { outcome }, err_owned);
        }
    }
    sync_bridge_state(inner, BridgeStateHint::TurnOrOutboxChanged);
}

/// Update active flows and channel state when the Unix socket peer disconnects (`on_bridge_lost`).
pub(crate) fn on_bridge_lost(inner: &Inner, lost_turn_ids: &[String], kept_turn_ids: &[String]) {
    let hub = AwarenessHub::global();
    for tid in lost_turn_ids {
        let removed = RF_FLOWS.lock().by_turn.remove(tid);
        if let Some(entry) = removed {
            emit_flow_entry(
                hub,
                &entry,
                MessageFlowStage::TerminalOutcome {
                    outcome: FlowTerminalOutcome::Failed,
                },
                Some("bridge_lost".to_owned()),
            );
        }
    }
    for tid in kept_turn_ids {
        let retrying = {
            let mut reg = RF_FLOWS.lock();
            if let Some(entry) = reg.by_turn.get_mut(tid) {
                entry.retry_count = entry.retry_count.saturating_add(1);
                Some(entry.clone())
            } else {
                None
            }
        };
        if let Some(entry) = retrying {
            emit_flow_entry(
                hub,
                &entry,
                MessageFlowStage::Retrying,
                Some("bridge_lost_outbox_replay".to_owned()),
            );
        }
    }
    sync_bridge_state(inner, BridgeStateHint::BridgeLost);
}

/// Purge erased turn flows when `RpcHub::fence_turns` or message/account erasure runs.
pub(crate) fn on_turns_fenced(rpc_addr: usize, turn_ids: &[String]) {
    if turn_ids.is_empty() {
        return;
    }
    let mut tags = Vec::with_capacity(turn_ids.len().saturating_mul(2));
    {
        let mut reg = RF_FLOWS.lock();
        for tid in turn_ids {
            tags.push(ErasureTag::Run(Arc::from(tid.as_str())));
            if let Some(removed) = reg.by_turn.remove(tid) {
                tags.push(ErasureTag::Run(removed.flow_id));
            }
        }
        reg.by_rpc
            .retain(|(addr, _), entry| !(*addr == rpc_addr && turn_ids.iter().any(|t| t == &entry.turn_id)));
    }
    AwarenessHub::global().purge_erased(&tags);
}
