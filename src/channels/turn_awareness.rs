//! Channel turn helper extraction and non-blocking `AwarenessHub` producers for
//! supervised channels and generic channel message flows (`AWARE-01`, `AWARE-02`, `AW-T03`).

use super::{Arc, Channel, ChannelRuntimeContext, Duration, activity, ramflux, traits};
use crate::observability::awareness::{
    AckStatus, AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, ChannelConnectionState, ChannelStateSnapshot,
    DeliveryAckKind, ErasureTag, FlowDirection, FlowTerminalOutcome, MAX_TRACKED_FLOWS, MessageFlowSnapshot,
    MessageFlowStage, RedactedOperationalState,
};
use chrono::Utc;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;

/// Live channel `HookManager` handles indexed by workspace id so out-of-turn
/// channel lifecycle events (such as Ramflux conversation erasure) can emit
/// `HookEvent::SessionEnded` without owning a second dispatcher.
static CHANNEL_HOOKS_BY_WORKSPACE: std::sync::LazyLock<
    Mutex<HashMap<String, std::sync::Weak<crate::hooks::HookManager>>>,
> = std::sync::LazyLock::new(Default::default);

/// Channel sessions that have already emitted `HookEvent::SessionOpened` under
/// a given `HookManager`, keyed by `(hooks_addr, workspace_id, session_key)`.
static OPENED_CHANNEL_SESSIONS: std::sync::LazyLock<Mutex<HashSet<(usize, String, String)>>> =
    std::sync::LazyLock::new(Default::default);

const MAX_TRACKED_OPENED_CHANNEL_SESSIONS: usize = 16_384;

pub(super) fn register_workspace_hooks(workspace_id: &str, hooks: &Arc<crate::hooks::HookManager>) {
    if workspace_id.is_empty() {
        return;
    }
    let mut map = CHANNEL_HOOKS_BY_WORKSPACE.lock();
    map.retain(|_, weak| weak.strong_count() > 0);
    map.insert(workspace_id.to_owned(), Arc::downgrade(hooks));
}

pub(super) fn workspace_hooks(workspace_id: &str) -> Option<Arc<crate::hooks::HookManager>> {
    let mut map = CHANNEL_HOOKS_BY_WORKSPACE.lock();
    let hooks = map.get(workspace_id).and_then(std::sync::Weak::upgrade);
    if hooks.is_none() {
        map.remove(workspace_id);
    }
    hooks
}

pub(super) fn mark_channel_session_opened(
    hooks: &Arc<crate::hooks::HookManager>,
    workspace_id: &str,
    session_key: &str,
) -> bool {
    if session_key.is_empty() {
        return false;
    }
    let mut opened = OPENED_CHANNEL_SESSIONS.lock();
    if opened.len() >= MAX_TRACKED_OPENED_CHANNEL_SESSIONS {
        opened.clear();
    }
    opened.insert((
        Arc::as_ptr(hooks) as usize,
        workspace_id.to_owned(),
        session_key.to_owned(),
    ))
}

pub(super) fn forget_channel_sessions(workspace_id: &str, session_keys: &[String]) {
    if session_keys.is_empty() {
        return;
    }
    let mut opened = OPENED_CHANNEL_SESSIONS.lock();
    opened.retain(|(_, ws, key)| !(ws == workspace_id && session_keys.iter().any(|ended| ended == key)));
}

/// Authenticated pending approval id returned by the execution ledger.
pub(super) fn decision_id_from_approval_reply(reply: &str) -> Option<String> {
    if let Some(id) = reply.strip_prefix("Error: awaiting approval: ") {
        let id = id.trim();
        crate::security::approval_ledger::keys::RunCallAuthority::parse_call_id(id).ok()?;
        return Some(id.to_owned());
    }
    let rest = reply.strip_prefix("Approval is required for decision ")?;
    let id = rest.split('.').next().map(str::trim).filter(|id| !id.is_empty())?;
    Some(id.to_string())
}

/// Provider waits queued for a turn's status; a wait that finds the queue
/// full is not shown (the provider still waits it out).
const PROVIDER_WAIT_STATUS_QUEUE: usize = 8;

/// Run `work`, the model work of a channel turn, under a turn wait sink that
/// shows every provider wait as the rich channel's `provider_waiting` state
/// and emits `MessageFlowStage::Retrying` on generic channel turns.
pub(super) async fn with_provider_wait_status<F: Future>(
    channel: Option<&Arc<dyn Channel>>,
    conversation_id: &str,
    turn_id: &str,
    work: F,
) -> F::Output {
    let Some(channel) = channel.filter(|channel| channel.as_rich().is_some()) else {
        let sink: crate::runtime::operator_notice::ProviderWaitSink = Arc::new(|wait| {
            on_active_channel_provider_wait(wait.class.as_str());
        });
        return crate::runtime::operator_notice::with_turn_wait_sink(Some(sink), work).await;
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(u64, chrono::DateTime<chrono::Utc>)>(PROVIDER_WAIT_STATUS_QUEUE);
    let sink: crate::runtime::operator_notice::ProviderWaitSink = Arc::new(move |wait| {
        if tx.try_send((wait.wait_ms, wait.retry_at)).is_err() {
            tracing::debug!("provider wait status not shown: the turn's status queue is full or closed");
        }
    });
    let calls = Arc::new(crate::runtime::provider_activity::TurnProviderCalls::default());
    let work = crate::runtime::provider_activity::scope(
        Arc::clone(&calls),
        crate::runtime::operator_notice::with_turn_wait_sink(Some(sink), work),
    );
    tokio::pin!(work);
    let statuses = async {
        let mut resume_at: Option<tokio::time::Instant> = None;
        let mut shown_wait: Option<super::turn_keepalive::ShownWait> = None;
        let keepalive = channel.as_rich().map(|rich| super::turn_keepalive::TurnKeepalive {
            rich,
            conversation_id,
            turn_id,
            calls: &calls,
        });
        let mut keepalive_at = keepalive
            .as_ref()
            .and_then(super::turn_keepalive::TurnKeepalive::next_check);
        loop {
            tokio::select! {
                biased;
                wait = rx.recv() => {
                    let (Some((wait_ms, retry_at)), Some(rich)) = (wait, channel.as_rich()) else {
                        return;
                    };
                    if !rich.shows_provider_waits(conversation_id) {
                        continue;
                    }
                    if let Err(error) = rich.send_provider_wait(conversation_id, turn_id, wait_ms, retry_at).await {
                        tracing::warn!(%error, "provider wait status was not sent");
                    }
                    resume_at = tokio::time::Instant::now().checked_add(Duration::from_millis(wait_ms));
                    shown_wait = Some((wait_ms, retry_at));
                    keepalive_at = keepalive.as_ref().and_then(super::turn_keepalive::TurnKeepalive::next_check);
                }
                () = tokio::time::sleep_until(resume_at.unwrap_or_else(tokio::time::Instant::now)), if resume_at.is_some() => {
                    resume_at = None;
                    shown_wait = None;
                    crate::channels::rich_turn::emit_status(
                        channel.as_ref(),
                        conversation_id,
                        turn_id,
                        crate::channels::rich::TurnState::Thinking,
                    )
                    .await;
                    keepalive_at = keepalive.as_ref().and_then(super::turn_keepalive::TurnKeepalive::next_check);
                }
                () = calls.call_started(), if keepalive.is_some() => {
                    keepalive_at = keepalive.as_ref().and_then(super::turn_keepalive::TurnKeepalive::next_check);
                }
                () = tokio::time::sleep_until(keepalive_at.unwrap_or_else(tokio::time::Instant::now)),
                    if keepalive_at.is_some() =>
                {
                    keepalive_at = match keepalive.as_ref() {
                        Some(keepalive) => keepalive.tick(shown_wait).await,
                        None => None,
                    };
                }
            }
        }
    };
    tokio::pin!(statuses);
    tokio::select! {
        biased;
        () = &mut statuses => work.await,
        output = &mut work => output,
    }
}

pub(super) async fn ensure_notice_before_channel_output(
    ctx: &ChannelRuntimeContext,
    config_generation: &crate::config::ConfigGeneration,
    msg: &traits::ChannelMessage,
    target_channel: Option<&Arc<dyn Channel>>,
) -> bool {
    let Some(channel) = target_channel else {
        return true;
    };
    if channel.client_marks_ai() {
        return true;
    }
    let memory = crate::memory::active_view::select(&ctx.memory);
    if let Err(error) = crate::compliance::interaction_notice::ensure_interaction_notice(
        &config_generation.effective.compliance.interaction_notice,
        &memory,
        channel,
        &msg.channel,
        &msg.reply_target,
        msg.thread_ts.clone(),
    )
    .await
    {
        tracing::error!(
            channel = %msg.channel,
            error = %error,
            "required AI interaction notice could not be completed; rejecting turn"
        );
        return false;
    }
    true
}

// ── Supervised Channel & Generic Channel Message-Flow Awareness Producers ────

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PendingDispatchKey {
    channel: String,
    message_id: String,
    peer_fingerprint: String,
}

#[derive(Debug, Clone)]
struct PendingDispatchEntry {
    flow_id: Arc<str>,
    workspace_id: Arc<str>,
    started_ms: i64,
    payload_bytes: Option<u64>,
}

#[derive(Default)]
struct ChannelAwarenessState {
    pending_inbound: HashMap<PendingDispatchKey, PendingDispatchEntry>,
    pending_order: VecDeque<PendingDispatchKey>,
    in_flight_by_channel: HashMap<String, usize>,
}

static CHANNEL_AWARENESS: std::sync::LazyLock<Mutex<ChannelAwarenessState>> = std::sync::LazyLock::new(Mutex::default);

struct ActiveFlowMutable {
    transport_ack: AckStatus,
    payload_bytes: Option<u64>,
    retry_count: u32,
    settled: bool,
}

pub(crate) struct ActiveChannelFlow {
    flow_id: Arc<str>,
    channel: Arc<str>,
    peer_fingerprint: Arc<str>,
    scope: AwarenessEntityScope,
    started_ms: i64,
    state: Mutex<ActiveFlowMutable>,
}

tokio::task_local! {
    static ACTIVE_CHANNEL_FLOW: Arc<ActiveChannelFlow>;
}

fn channel_in_flight_turns(channel: &str) -> usize {
    CHANNEL_AWARENESS
        .lock()
        .in_flight_by_channel
        .get(channel)
        .copied()
        .unwrap_or(0)
}

/// Publish a 9-state operational snapshot for a supervised non-bridge channel listener (`AWARE-01`).
pub(crate) fn publish_supervised_channel_state(
    channel_name: &str,
    state: ChannelConnectionState,
    health_interval: Duration,
    restart_count: u64,
    detail: Option<String>,
    allow_coalesce: bool,
) {
    if ramflux::is_bridge_channel(channel_name) {
        return;
    }
    let hub = AwarenessHub::global();
    let now_ms = Utc::now().timestamp_millis();
    let entity_id = format!("channel:{channel_name}");
    let existing = hub.channel_snapshot(&entity_id);
    let act = activity::status(channel_name);
    let last_inbound_ms_ago = act
        .as_ref()
        .and_then(|a| a.last_inbound_age)
        .and_then(|d| u64::try_from(d.as_millis()).ok());
    let last_outbound_ms_ago = act
        .as_ref()
        .and_then(|a| a.last_outbound_age)
        .and_then(|d| u64::try_from(d.as_millis()).ok());
    let freshness_ttl_ms = u64::try_from(health_interval.as_millis().saturating_mul(2))
        .unwrap_or(60_000)
        .max(5_000);
    let last_ok_at_ms = if state == ChannelConnectionState::Connected {
        Some(now_ms)
    } else {
        existing.as_ref().and_then(|s| s.last_ok_at_ms)
    };
    let workspace_id = existing.as_ref().and_then(|_| None::<Arc<str>>);
    let snap = ChannelStateSnapshot {
        channel: Arc::from(channel_name),
        account_label: existing.as_ref().and_then(|s| s.account_label.clone()),
        bound_agent: existing.as_ref().and_then(|s| s.bound_agent.clone()),
        state,
        source: Arc::from("channel_supervisor"),
        observed_at_ms: now_ms,
        freshness_ttl_ms,
        delivery_ack_supported: true,
        recipient_read_supported: false,
        last_ok_at_ms,
        last_inbound_ms_ago,
        last_outbound_ms_ago,
        outbox_pending: None,
        in_flight_turns: channel_in_flight_turns(channel_name),
        restart_count,
        detail,
    };
    let mut input = AwarenessPublishInput::new(
        "channels",
        entity_id,
        AwarenessEntityScope::system_global(workspace_id),
        RedactedOperationalState::Channel(snap),
    );
    if !allow_coalesce {
        input = input.without_coalesce();
    }
    hub.publish(input);
}

fn refresh_supervised_turn_gauge(channel_name: &str) {
    if ramflux::is_bridge_channel(channel_name) {
        return;
    }
    let hub = AwarenessHub::global();
    let entity_id = format!("channel:{channel_name}");
    let Some(mut existing) = hub.channel_snapshot(&entity_id) else {
        return;
    };
    existing.in_flight_turns = channel_in_flight_turns(channel_name);
    existing.observed_at_ms = Utc::now().timestamp_millis();
    let source = Arc::clone(&existing.source);
    hub.publish(
        AwarenessPublishInput::new(
            source,
            entity_id,
            AwarenessEntityScope::system_global(None),
            RedactedOperationalState::Channel(existing),
        )
        .without_coalesce(),
    );
}

fn build_generic_flow_scope(
    workspace_id: &Arc<str>,
    channel: &str,
    reply_target: &str,
    message_id: &str,
    flow_id: &Arc<str>,
    turn_run_id: Option<&str>,
    session_key: Option<&str>,
) -> AwarenessEntityScope {
    let conv_fp = crate::security::op_id::ref_for_channel_recipient(channel, reply_target);
    let mut scope = AwarenessEntityScope::system_global(Some(Arc::clone(workspace_id)))
        .with_erasure_tag(ErasureTag::Conversation(Arc::from(conv_fp)))
        .with_erasure_tag(ErasureTag::Run(Arc::clone(flow_id)));
    if !message_id.is_empty() {
        scope = scope.with_erasure_tag(ErasureTag::Message(Arc::from(message_id)));
    }
    if let Some(run) = turn_run_id.filter(|s| !s.is_empty()) {
        scope = scope.with_erasure_tag(ErasureTag::Run(Arc::from(run)));
    }
    if let Some(sk) = session_key.filter(|s| !s.is_empty()) {
        let sk_arc: Arc<str> = Arc::from(sk);
        scope = scope
            .with_session(Arc::clone(&sk_arc))
            .with_erasure_tag(ErasureTag::Session(sk_arc));
    }
    scope
}

fn emit_channel_flow(flow: &ActiveChannelFlow, stage: MessageFlowStage, error_code: Option<String>) {
    let now_ms = Utc::now().timestamp_millis();
    let latency_ms = u64::try_from(now_ms.saturating_sub(flow.started_ms).max(0)).ok();
    let (transport_ack, payload_bytes, retry_count) = {
        let st = flow.state.lock();
        (st.transport_ack, st.payload_bytes, st.retry_count)
    };
    let snap = MessageFlowSnapshot {
        channel: Arc::clone(&flow.channel),
        direction: FlowDirection::Bidirectional,
        stage,
        peer_fingerprint: Arc::clone(&flow.peer_fingerprint),
        transport_ack,
        recipient_read: AckStatus::Unknown,
        payload_bytes,
        latency_ms,
        retry_count,
        error_code,
    };
    AwarenessHub::global().publish(
        AwarenessPublishInput::new(
            "channels",
            format!("flow:{}", flow.flow_id),
            flow.scope.clone(),
            RedactedOperationalState::MessageFlow(snap),
        )
        .with_correlation_id(Arc::clone(&flow.flow_id))
        .without_coalesce(),
    );
}

/// Emit `InboundReceived` at channel dispatch ingress for non-bridge channels (`AWARE-02`).
pub(super) fn on_dispatch_inbound(ctx: &ChannelRuntimeContext, msg: &traits::ChannelMessage) {
    let ws = ctx.config.pin().effective.workspace_id().into_owned();
    on_dispatch_inbound_for_workspace(&ws, msg);
}

pub(crate) fn on_dispatch_inbound_for_workspace(workspace_id_str: &str, msg: &traits::ChannelMessage) {
    if ramflux::is_bridge_channel(&msg.channel) {
        return;
    }
    let now_ms = Utc::now().timestamp_millis();
    let workspace_id: Arc<str> = Arc::from(workspace_id_str);
    let flow_id: Arc<str> = Arc::from(uuid::Uuid::new_v4().to_string());
    let peer_fp = crate::security::op_id::ref_for_channel_recipient(&msg.channel, &msg.sender);
    let payload_bytes = u64::try_from(msg.content.len()).ok();
    let scope = build_generic_flow_scope(
        &workspace_id,
        &msg.channel,
        &msg.reply_target,
        &msg.id,
        &flow_id,
        None,
        None,
    );
    let snap = MessageFlowSnapshot {
        channel: Arc::from(msg.channel.as_str()),
        direction: FlowDirection::Bidirectional,
        stage: MessageFlowStage::InboundReceived,
        peer_fingerprint: Arc::from(peer_fp.as_str()),
        transport_ack: AckStatus::Unknown,
        recipient_read: AckStatus::Unknown,
        payload_bytes,
        latency_ms: Some(0),
        retry_count: 0,
        error_code: None,
    };
    AwarenessHub::global().publish(
        AwarenessPublishInput::new(
            "channels",
            format!("flow:{flow_id}"),
            scope,
            RedactedOperationalState::MessageFlow(snap),
        )
        .with_correlation_id(Arc::clone(&flow_id))
        .without_coalesce(),
    );

    let key = PendingDispatchKey {
        channel: msg.channel.clone(),
        message_id: msg.id.clone(),
        peer_fingerprint: peer_fp,
    };
    let mut reg = CHANNEL_AWARENESS.lock();
    reg.pending_inbound.insert(
        key.clone(),
        PendingDispatchEntry {
            flow_id,
            workspace_id,
            started_ms: now_ms,
            payload_bytes,
        },
    );
    reg.pending_order.push_back(key);
    while reg.pending_inbound.len() > MAX_TRACKED_FLOWS {
        if let Some(old) = reg.pending_order.pop_front() {
            reg.pending_inbound.remove(&old);
        } else {
            break;
        }
    }
}

/// RAII guard for a non-bridge channel turn flow: tracks `in_flight_turns` and settles
/// dropped/aborted turns cleanly if no explicit terminal outcome was recorded.
pub(crate) struct ChannelFlowTurnGuard {
    flow: Option<Arc<ActiveChannelFlow>>,
}

impl ChannelFlowTurnGuard {
    #[must_use]
    pub(super) fn enter(ctx: &ChannelRuntimeContext, msg: &traits::ChannelMessage, turn_run_id: &str) -> Self {
        let ws = ctx.config.pin().effective.workspace_id().into_owned();
        Self::enter_for_workspace(&ws, msg, turn_run_id)
    }

    #[must_use]
    pub(crate) fn enter_for_workspace(workspace_id_str: &str, msg: &traits::ChannelMessage, turn_run_id: &str) -> Self {
        if ramflux::is_bridge_channel(&msg.channel) {
            return Self { flow: None };
        }
        let peer_fp = crate::security::op_id::ref_for_channel_recipient(&msg.channel, &msg.sender);
        let key = PendingDispatchKey {
            channel: msg.channel.clone(),
            message_id: msg.id.clone(),
            peer_fingerprint: peer_fp.clone(),
        };
        let (flow_id, workspace_id, started_ms, payload_bytes) = {
            let mut reg = CHANNEL_AWARENESS.lock();
            let count = reg.in_flight_by_channel.entry(msg.channel.clone()).or_insert(0);
            *count = count.saturating_add(1);
            if let Some(pending) = reg.pending_inbound.remove(&key) {
                (
                    pending.flow_id,
                    pending.workspace_id,
                    pending.started_ms,
                    pending.payload_bytes,
                )
            } else {
                (
                    Arc::from(turn_run_id),
                    Arc::from(workspace_id_str),
                    Utc::now().timestamp_millis(),
                    u64::try_from(msg.content.len()).ok(),
                )
            }
        };
        let scope = build_generic_flow_scope(
            &workspace_id,
            &msg.channel,
            &msg.reply_target,
            &msg.id,
            &flow_id,
            Some(turn_run_id),
            None,
        );
        let active = Arc::new(ActiveChannelFlow {
            flow_id,
            channel: Arc::from(msg.channel.as_str()),
            peer_fingerprint: Arc::from(peer_fp),
            scope,
            started_ms,
            state: Mutex::new(ActiveFlowMutable {
                transport_ack: AckStatus::Unknown,
                payload_bytes,
                retry_count: 0,
                settled: false,
            }),
        });
        emit_channel_flow(&active, MessageFlowStage::Routed, None);
        emit_channel_flow(&active, MessageFlowStage::Processing, None);
        refresh_supervised_turn_gauge(&msg.channel);
        Self { flow: Some(active) }
    }

    pub(crate) fn flow(&self) -> Option<Arc<ActiveChannelFlow>> {
        self.flow.clone()
    }
}

impl Drop for ChannelFlowTurnGuard {
    fn drop(&mut self) {
        let Some(flow) = self.flow.take() else {
            return;
        };
        {
            let mut reg = CHANNEL_AWARENESS.lock();
            if let Some(count) = reg.in_flight_by_channel.get_mut(flow.channel.as_ref()) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    reg.in_flight_by_channel.remove(flow.channel.as_ref());
                }
            }
        }
        let needs_drop_outcome = {
            let mut st = flow.state.lock();
            if st.settled {
                false
            } else {
                st.settled = true;
                true
            }
        };
        if needs_drop_outcome {
            emit_channel_flow(
                &flow,
                MessageFlowStage::TerminalOutcome {
                    outcome: FlowTerminalOutcome::Dropped,
                },
                None,
            );
        }
        refresh_supervised_turn_gauge(&flow.channel);
    }
}

pub(crate) async fn scope_channel_flow<F: Future>(flow: Option<Arc<ActiveChannelFlow>>, fut: F) -> F::Output {
    match flow {
        Some(active) => ACTIVE_CHANNEL_FLOW.scope(active, fut).await,
        None => fut.await,
    }
}

fn on_active_channel_provider_wait(reason_class: &str) {
    let Ok(flow) = ACTIVE_CHANNEL_FLOW.try_with(Arc::clone) else {
        return;
    };
    {
        let mut st = flow.state.lock();
        if st.settled {
            return;
        }
        st.retry_count = st.retry_count.saturating_add(1);
    }
    emit_channel_flow(&flow, MessageFlowStage::Retrying, Some(reason_class.to_owned()));
}

pub(crate) fn on_active_channel_response_generated(response_bytes: usize) {
    let Ok(flow) = ACTIVE_CHANNEL_FLOW.try_with(Arc::clone) else {
        return;
    };
    {
        let mut st = flow.state.lock();
        if st.settled {
            return;
        }
        if let Ok(bytes) = u64::try_from(response_bytes) {
            st.payload_bytes = Some(bytes);
        }
    }
    emit_channel_flow(&flow, MessageFlowStage::ResponseGenerated, None);
}

pub(crate) fn on_active_channel_outbound_submitted(channel_name: &str, payload_bytes: usize) {
    if ramflux::is_bridge_channel(channel_name) {
        return;
    }
    let Ok(flow) = ACTIVE_CHANNEL_FLOW.try_with(Arc::clone) else {
        return;
    };
    {
        let mut st = flow.state.lock();
        if st.settled {
            return;
        }
        if let Ok(bytes) = u64::try_from(payload_bytes) {
            st.payload_bytes = Some(bytes);
        }
    }
    emit_channel_flow(&flow, MessageFlowStage::OutboundSubmitted, None);
}

pub(crate) fn on_active_channel_outbound_result(channel_name: &str, ok: bool) {
    if ramflux::is_bridge_channel(channel_name) || !ok {
        return;
    }
    let Ok(flow) = ACTIVE_CHANNEL_FLOW.try_with(Arc::clone) else {
        return;
    };
    {
        let mut st = flow.state.lock();
        if st.settled {
            return;
        }
        st.transport_ack = AckStatus::Accepted;
    }
    emit_channel_flow(
        &flow,
        MessageFlowStage::DeliveryAck {
            kind: DeliveryAckKind::TransportAccepted,
        },
        None,
    );
}

pub(crate) fn finish_active_channel_flow(outcome: FlowTerminalOutcome, error_code: Option<&str>) {
    let Ok(flow) = ACTIVE_CHANNEL_FLOW.try_with(Arc::clone) else {
        return;
    };
    {
        let mut st = flow.state.lock();
        if st.settled {
            return;
        }
        st.settled = true;
    }
    emit_channel_flow(
        &flow,
        MessageFlowStage::TerminalOutcome { outcome },
        error_code.map(str::to_owned),
    );
}
