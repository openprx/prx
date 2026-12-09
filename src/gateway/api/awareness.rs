//! HTTP & WebSocket endpoints for instance-wide operational awareness (`PRX-REQ-AWARE-01`):
//! - `GET  /api/awareness/snapshot`
//! - `GET  /api/awareness/ws` (`?stream_generation=<u64>&after_seq=<u64>` or `?cursor=<gen>:<seq>`)
//! - `POST /api/awareness/terminal-heartbeat`
//!
//! Authenticates either standard gateway bearer/cookie credentials OR the live per-boot `0600`
//! `<config_dir>/awareness.token` **strictly over loopback** (`IpAddr::is_loopback()`).

use super::{ApiPrincipal, AppState};
use crate::health::{ComponentHealth, ComponentState};
use crate::observability::awareness::{
    AwarenessCallerScope, AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, AwarenessSubscription,
    ChannelConnectionState, ChannelStateSnapshot, CircuitBreakerState, ErasureTag, ProducerRef, ProviderStateSnapshot,
    RedactedOperationalState, ScheduleEngine, ScheduleRunStatus, ScheduleStateSnapshot, ServerAwarenessFrame,
    SystemStateSnapshot, parse_awareness_cursor, sanitize_awareness_text,
};
use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    extract::{
        ConnectInfo, Query, Request, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use futures::SinkExt;
use serde::Deserialize;
use serde_json::json;
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

const MAX_HEARTBEAT_BODY_BYTES: usize = 4_096;
const MAX_WS_CLIENT_MESSAGE_BYTES: usize = 4_096;
const MAX_WS_SERVER_FRAME_BYTES: usize = 1_024 * 1_024;
const WS_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Clone)]
struct ResolvedAwarenessAuth {
    caller_scope: AwarenessCallerScope,
}

#[derive(Clone)]
struct HubHandle(Arc<AwarenessHub>);

/// Mount `/awareness/{snapshot,ws,terminal-heartbeat}` backed by [`AwarenessHub::global`].
pub(super) fn router(state: AppState) -> Router<AppState> {
    router_with_hub(state, Arc::clone(AwarenessHub::global()))
}

/// Mount `/awareness/{snapshot,ws,terminal-heartbeat}` backed by an explicit [`AwarenessHub`].
pub(super) fn router_with_hub(state: AppState, hub: Arc<AwarenessHub>) -> Router<AppState> {
    Router::new()
        .route("/awareness/snapshot", get(get_snapshot))
        .route("/awareness/ws", get(ws_upgrade))
        .route("/awareness/terminal-heartbeat", post(post_terminal_heartbeat))
        .layer(Extension(HubHandle(hub)))
        .route_layer(middleware::from_fn_with_state(state, awareness_auth_middleware))
}

fn forwarded_headers_indicate_non_loopback(headers: &HeaderMap) -> bool {
    for header_name in ["x-forwarded-for", "x-real-ip"] {
        if let Some(raw) = headers.get(header_name).and_then(|v| v.to_str().ok()) {
            for part in raw.split(',') {
                let candidate = part.trim();
                if candidate.is_empty() {
                    continue;
                }
                if candidate.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
                    continue;
                }
                return true;
            }
        }
    }
    false
}

fn resolve_awareness_principal(
    state: &AppState,
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
) -> Option<ApiPrincipal> {
    if let Some(principal) = super::authenticated_principal(state, headers) {
        return Some(principal);
    }
    let addr = peer_addr?;
    if !addr.ip().is_loopback() || forwarded_headers_indicate_non_loopback(headers) {
        return None;
    }
    let bearer = super::extract_bearer_auth_token(headers)?;
    let config = state.config.load_full();
    let owner_id = crate::runtime::host_bootstrap::verify_live_awareness_token(&config, addr.ip(), &bearer)?;
    let resolved_owner = state
        .pairing
        .install_owner()
        .map_or(owner_id, |install| install.as_str().to_owned());
    Some(ApiPrincipal {
        owner_id: resolved_owner,
    })
}

async fn awareness_auth_middleware(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    let peer_addr = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|value| value.0);
    let Some(principal) = resolve_awareness_principal(&state, request.headers(), peer_addr) else {
        let rate_key =
            crate::gateway::client_key_from_request(peer_addr, request.headers(), state.trust_forwarded_headers);
        if !state.rate_limiter.allow_api(&rate_key) {
            return super::rate_limited_response();
        }
        return super::unauthorized_response();
    };
    let workspace_id: Arc<str> = Arc::from(state.config.pin().effective.workspace_id().into_owned());
    let caller_scope = AwarenessCallerScope::tier1_owner(workspace_id, principal.owner_id.clone());
    request.extensions_mut().insert(principal);
    request.extensions_mut().insert(ResolvedAwarenessAuth { caller_scope });
    next.run(request).await
}

async fn get_snapshot(
    State(state): State<AppState>,
    Extension(HubHandle(hub)): Extension<HubHandle>,
    Extension(auth): Extension<ResolvedAwarenessAuth>,
) -> Response {
    sync_baseline_instance_state(&hub, &state);
    let snapshot = hub.snapshot(&auth.caller_scope);
    Json(snapshot).into_response()
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct WsResumeQuery {
    pub stream_generation: Option<u64>,
    pub after_seq: Option<u64>,
    pub cursor: Option<String>,
}

impl WsResumeQuery {
    fn parse_resume_cursor(&self) -> Result<Option<(u64, u64)>, &'static str> {
        if let Some(raw_cursor) = self.cursor.as_deref() {
            if raw_cursor.trim().is_empty() {
                return Ok(None);
            }
            return parse_awareness_cursor(raw_cursor)
                .map(Some)
                .ok_or("invalid cursor format; expected <stream_generation>:<hub_seq>");
        }
        match (self.stream_generation, self.after_seq) {
            (Some(generation), Some(seq)) => Ok(Some((generation, seq))),
            (None, None) => Ok(None),
            _ => Err("both stream_generation and after_seq are required when resuming"),
        }
    }
}

async fn ws_upgrade(
    State(state): State<AppState>,
    Extension(HubHandle(hub)): Extension<HubHandle>,
    Extension(auth): Extension<ResolvedAwarenessAuth>,
    Query(query): Query<WsResumeQuery>,
    upgrade: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let resume_cursor = match query.parse_resume_cursor() {
        Ok(cursor) => cursor,
        Err(msg) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response();
        }
    };
    let Ok(upgrade) = upgrade else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "a WebSocket upgrade is required" })),
        )
            .into_response();
    };

    if resume_cursor.is_none() {
        sync_baseline_instance_state(&hub, &state);
    }

    let subscription = match hub.snapshot_and_subscribe(&auth.caller_scope, resume_cursor) {
        Ok(sub) => sub,
        Err(error) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": error.to_string() })),
            )
                .into_response();
        }
    };

    upgrade
        .max_message_size(MAX_WS_CLIENT_MESSAGE_BYTES)
        .max_frame_size(MAX_WS_CLIENT_MESSAGE_BYTES)
        .on_upgrade(move |socket| serve_ws(socket, state, hub, subscription))
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsClientControl {
    Ping,
    Pong,
    Resync,
}

async fn send_ws_frame(socket: &mut WebSocket, frame: &ServerAwarenessFrame) -> anyhow::Result<()> {
    let payload = serde_json::to_string(frame)?;
    anyhow::ensure!(payload.len() <= MAX_WS_SERVER_FRAME_BYTES, "awareness frame too large");
    tokio::time::timeout(Duration::from_secs(10), socket.send(Message::Text(payload.into()))).await??;
    Ok(())
}

async fn serve_ws(
    mut socket: WebSocket,
    state: AppState,
    hub: Arc<AwarenessHub>,
    mut subscription: AwarenessSubscription,
) {
    while let Some(frame) = subscription.try_recv() {
        if send_ws_frame(&mut socket, &frame).await.is_err() {
            return;
        }
    }

    let mut heartbeat = tokio::time::interval(WS_HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    heartbeat.tick().await;
    let mut missed_pongs = 0_u8;

    loop {
        tokio::select! {
            biased;
            inbound = socket.recv() => {
                match inbound {
                    Some(Ok(Message::Close(_))) => {
                        let _ = tokio::time::timeout(Duration::from_secs(2), socket.flush()).await;
                        return;
                    }
                    None => return,
                    Some(Ok(Message::Pong(_))) => {
                        missed_pongs = 0;
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        missed_pongs = 0;
                        if tokio::time::timeout(Duration::from_secs(5), socket.send(Message::Pong(payload)))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if text.len() > MAX_WS_CLIENT_MESSAGE_BYTES {
                            close_ws(&mut socket, 1009, "client frame too large").await;
                            return;
                        }
                        match serde_json::from_str::<WsClientControl>(&text) {
                            Ok(WsClientControl::Pong) => {
                                missed_pongs = 0;
                            }
                            Ok(WsClientControl::Ping) => {
                                missed_pongs = 0;
                                let hb = ServerAwarenessFrame::Heartbeat {
                                    stream_generation: hub.stream_generation(),
                                    watermark_hub_seq: hub.watermark_hub_seq(),
                                    observed_at_ms: Utc::now().timestamp_millis(),
                                };
                                if send_ws_frame(&mut socket, &hb).await.is_err() {
                                    return;
                                }
                            }
                            Ok(WsClientControl::Resync) => {
                                missed_pongs = 0;
                                sync_baseline_instance_state(&hub, &state);
                                let snap_frame = subscription.resync_snapshot_frame();
                                if send_ws_frame(&mut socket, &snap_frame).await.is_err() {
                                    return;
                                }
                            }
                            Err(_) => {
                                close_ws(&mut socket, 1008, "invalid control frame").await;
                                return;
                            }
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {
                        close_ws(&mut socket, 1008, "binary frames unsupported").await;
                        return;
                    }
                    Some(Err(_)) => {
                        close_ws(&mut socket, 1009, "client frame error").await;
                        return;
                    }
                }
            }
            next_frame = subscription.recv() => {
                let Some(frame) = next_frame else {
                    return;
                };
                if send_ws_frame(&mut socket, &frame).await.is_err() {
                    return;
                }
            }
            _ = heartbeat.tick() => {
                if missed_pongs >= 2 {
                    close_ws(&mut socket, 4408, "heartbeat timeout").await;
                    return;
                }
                sync_baseline_instance_state(&hub, &state);
                let hb = ServerAwarenessFrame::Heartbeat {
                    stream_generation: hub.stream_generation(),
                    watermark_hub_seq: hub.watermark_hub_seq(),
                    observed_at_ms: Utc::now().timestamp_millis(),
                };
                if send_ws_frame(&mut socket, &hb).await.is_err() {
                    return;
                }
                if tokio::time::timeout(Duration::from_secs(5), socket.send(Message::Ping( Default::default() )))
                    .await
                    .is_err()
                {
                    return;
                }
                missed_pongs = missed_pongs.saturating_add(1);
            }
        }
    }
}

async fn close_ws(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        socket.send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        }))),
    )
    .await;
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalHeartbeatRequest {
    #[serde(default)]
    session_key: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    in_flight_turns: Option<usize>,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    freshness_ttl_ms: Option<u64>,
}

async fn post_terminal_heartbeat(
    Extension(HubHandle(hub)): Extension<HubHandle>,
    Extension(auth): Extension<ResolvedAwarenessAuth>,
    body: Body,
) -> Response {
    let Ok(bytes) = to_bytes(body, MAX_HEARTBEAT_BODY_BYTES).await else {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "terminal heartbeat payload exceeds 4096 bytes" })),
        )
            .into_response();
    };
    let payload: TerminalHeartbeatRequest = if bytes.iter().all(u8::is_ascii_whitespace) {
        TerminalHeartbeatRequest::default()
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(parsed) => parsed,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid terminal heartbeat JSON payload" })),
                )
                    .into_response();
            }
        }
    };

    if payload.session_key.as_ref().is_some_and(|s| s.len() > 128)
        || payload.state.as_ref().is_some_and(|s| s.len() > 32)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "terminal heartbeat field length out of bounds" })),
        )
            .into_response();
    }

    let conn_state = match payload.state.as_deref().map(str::trim) {
        None | Some("" | "connected" | "ready" | "processing" | "active") => ChannelConnectionState::Connected,
        Some("connecting" | "starting") => ChannelConnectionState::Connecting,
        Some("degraded") => ChannelConnectionState::Degraded,
        Some("disconnected" | "closed" | "stopped") => ChannelConnectionState::Disconnected,
        Some(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "unsupported terminal heartbeat state" })),
            )
                .into_response();
        }
    };

    let now_ms = Utc::now().timestamp_millis();
    let freshness_ttl_ms = payload.freshness_ttl_ms.unwrap_or(30_000).clamp(5_000, 120_000);
    let client_pid = payload.pid.unwrap_or_else(std::process::id);
    let mut entity_scope = AwarenessEntityScope::for_owner(
        Arc::clone(&auth.caller_scope.workspace_id),
        Arc::clone(&auth.caller_scope.owner_id),
    );
    let account_label = payload.session_key.as_deref().map(|sk| {
        let clean = sanitize_awareness_text(sk);
        Arc::<str>::from(clean)
    });
    if let Some(sk) = account_label.as_ref() {
        entity_scope = entity_scope
            .with_session(Arc::clone(sk))
            .with_erasure_tag(ErasureTag::Session(Arc::clone(sk)));
    }

    let channel_snap = ChannelStateSnapshot {
        channel: Arc::from("terminal"),
        account_label,
        bound_agent: Some(Arc::from("main")),
        state: conn_state,
        source: Arc::from("terminal_heartbeat"),
        observed_at_ms: now_ms,
        freshness_ttl_ms,
        delivery_ack_supported: true,
        recipient_read_supported: false,
        last_ok_at_ms: (conn_state == ChannelConnectionState::Connected).then_some(now_ms),
        last_inbound_ms_ago: None,
        last_outbound_ms_ago: None,
        outbox_pending: None,
        in_flight_turns: payload.in_flight_turns.unwrap_or(0).min(64),
        restart_count: 0,
        detail: Some(format!("tui_pid={client_pid}")),
    };

    let mut input = AwarenessPublishInput::new(
        "terminal",
        "channel:terminal",
        entity_scope,
        RedactedOperationalState::Channel(channel_snap),
    );
    input.producer = ProducerRef {
        subsystem: Arc::from("terminal"),
        pid: client_pid,
    };
    let outcome = hub.publish(input);

    Json(json!({
        "ok": true,
        "stream_generation": hub.stream_generation(),
        "watermark_hub_seq": outcome.hub_seq(),
    }))
    .into_response()
}

/// Merge `crate::health::snapshot()`, configured channels, provider circuits, and active config
/// generation into `hub` so baseline daemon components (`gateway`, `daemon`, `channels`,
/// `ramflux:*`, `xin`, `scheduler`) are immediately visible in `/api/awareness/snapshot` (`AWARE-01`, `AWARE-03`).
pub(super) fn sync_baseline_instance_state(hub: &AwarenessHub, state: &AppState) {
    let now_ms = Utc::now().timestamp_millis();
    let health_snap = crate::health::snapshot();
    let readiness = crate::health::readiness_from_snapshot(&health_snap);
    let generation = state.config.pin();
    let generation_status = state.config.status();
    let config = generation.effective.as_ref();
    let workspace_id: Arc<str> = Arc::from(config.workspace_id().into_owned());
    let global_scope = AwarenessEntityScope::system_global(Some(Arc::clone(&workspace_id)));

    let mut component_summaries = Vec::new();
    let mut seen_channels = std::collections::BTreeSet::new();

    for (name, comp) in &health_snap.components {
        component_summaries.push(format!("{name}={}", comp.status));
        if let Some(channel_name) = name.strip_prefix("channel:") {
            seen_channels.insert(channel_name.to_owned());
            let entity_id = format!("channel:{channel_name}");
            if hub.has_live_channel(&entity_id) {
                continue;
            }
            let mapped = map_health_to_channel_state(comp);
            let snap = build_channel_from_health(channel_name, None, None, mapped, comp, now_ms);
            hub.publish(AwarenessPublishInput::new(
                "health",
                entity_id,
                global_scope.clone(),
                RedactedOperationalState::Channel(snap),
            ));
        } else if let Some(rf_hash) = name.strip_prefix("ramflux:") {
            let key = format!("ramflux:{rf_hash}");
            seen_channels.insert(key);
            let entity_id = format!("channel:ramflux:{rf_hash}");
            if hub.has_live_channel(&entity_id) {
                continue;
            }
            let short_label: String = rf_hash.chars().take(12).collect();
            let mapped = map_health_to_channel_state(comp);
            let snap = build_channel_from_health("ramflux", Some(Arc::from(short_label)), None, mapped, comp, now_ms);
            hub.publish(AwarenessPublishInput::new(
                "health",
                entity_id,
                global_scope.clone().with_account_hash(rf_hash.to_owned()),
                RedactedOperationalState::Channel(snap),
            ));
        } else if name == "channels" {
            let entity_id = "channel:channels";
            if !hub.has_live_channel(entity_id) {
                let mapped = map_health_to_channel_state(comp);
                let snap = build_channel_from_health("channels_supervisor", None, None, mapped, comp, now_ms);
                hub.publish(AwarenessPublishInput::new(
                    "health",
                    entity_id,
                    global_scope.clone(),
                    RedactedOperationalState::Channel(snap),
                ));
            }
        } else if name == "scheduler" || name == "xin" {
            let engine = if name == "scheduler" {
                ScheduleEngine::Cron
            } else {
                ScheduleEngine::Xin
            };
            let status = match comp.state {
                ComponentState::Ready if comp.fresh => ScheduleRunStatus::Ready,
                ComponentState::Starting => ScheduleRunStatus::Claimed,
                ComponentState::Disabled => ScheduleRunStatus::Disabled,
                ComponentState::Stopping | ComponentState::Stopped => ScheduleRunStatus::Paused,
                ComponentState::Degraded | ComponentState::Failed | ComponentState::Ready => ScheduleRunStatus::Failed,
            };
            let sched_snap = ScheduleStateSnapshot {
                engine,
                job_or_task_id: Arc::from(format!("engine:{name}")),
                status,
                duration_ms: None,
                next_run_at_ms: None,
                error_code: comp.last_error.clone(),
            };
            hub.publish(AwarenessPublishInput::new(
                "health",
                format!("schedule:engine:{name}"),
                global_scope.clone(),
                RedactedOperationalState::Schedule(sched_snap),
            ));
        }
    }

    // Always project Web Console operational availability from the running gateway
    // without clobbering richer live StreamHub WS client counts or stream_gap state.
    if !seen_channels.contains("web_console") && !hub.has_live_channel("channel:web_console") {
        let console_snap = ChannelStateSnapshot {
            channel: Arc::from("web_console"),
            account_label: None,
            bound_agent: Some(Arc::from("main")),
            state: ChannelConnectionState::Connected,
            source: Arc::from("gateway"),
            observed_at_ms: now_ms,
            freshness_ttl_ms: 60_000,
            delivery_ack_supported: true,
            recipient_read_supported: false,
            last_ok_at_ms: Some(now_ms),
            last_inbound_ms_ago: None,
            last_outbound_ms_ago: None,
            outbox_pending: None,
            in_flight_turns: 0,
            restart_count: 0,
            detail: None,
        };
        hub.publish(AwarenessPublishInput::new(
            "gateway",
            "channel:web_console",
            global_scope.clone(),
            RedactedOperationalState::Channel(console_snap),
        ));
    }

    // Project configured Ramflux agent bridges not yet present in hub, or backfill `bound_agent`
    // onto an existing live `ramflux_bridge` snapshot without overwriting its live fields.
    for (agent_name, agent_cfg) in &config.agents {
        if let Some(rf_account) = agent_cfg.rf_account_id.as_deref().filter(|s| !s.trim().is_empty()) {
            let acc_hash = crate::security::ramflux_aead::id_hash(rf_account);
            let key = format!("ramflux:{acc_hash}");
            let entity_id = format!("channel:ramflux:{acc_hash}");
            let rf_scope = global_scope
                .clone()
                .with_agent(agent_name.as_str())
                .with_account_hash(acc_hash.clone())
                .with_erasure_tag(ErasureTag::Agent(Arc::from(agent_name.as_str())))
                .with_erasure_tag(ErasureTag::Account(Arc::from(acc_hash.clone())));
            if hub.has_live_channel(&entity_id)
                && let Some(mut existing) = hub.channel_snapshot(&entity_id)
            {
                seen_channels.insert(key);
                if existing.bound_agent.is_none() {
                    existing.bound_agent = Some(Arc::from(agent_name.as_str()));
                    let source_tag = Arc::clone(&existing.source);
                    hub.publish(AwarenessPublishInput::new(
                        source_tag,
                        entity_id,
                        rf_scope,
                        RedactedOperationalState::Channel(existing),
                    ));
                }
                continue;
            }
            if seen_channels.insert(key) {
                let short_label: String = acc_hash.chars().take(12).collect();
                let rf_state = if agent_cfg.enabled {
                    ChannelConnectionState::Unknown
                } else {
                    ChannelConnectionState::Disabled
                };
                let rf_snap = ChannelStateSnapshot {
                    channel: Arc::from("ramflux"),
                    account_label: Some(Arc::from(short_label)),
                    bound_agent: Some(Arc::from(agent_name.as_str())),
                    state: rf_state,
                    source: Arc::from("config_inventory"),
                    observed_at_ms: now_ms,
                    freshness_ttl_ms: 60_000,
                    delivery_ack_supported: true,
                    recipient_read_supported: false,
                    last_ok_at_ms: None,
                    last_inbound_ms_ago: None,
                    last_outbound_ms_ago: None,
                    outbox_pending: None,
                    in_flight_turns: 0,
                    restart_count: 0,
                    detail: None,
                };
                hub.publish(AwarenessPublishInput::new(
                    "config",
                    entity_id,
                    rf_scope,
                    RedactedOperationalState::Channel(rf_snap),
                ));
            }
        }
    }

    // Project configured channels not yet in health::snapshot() or live producers.
    for configured_name in super::configured_channel_names(config) {
        if configured_name == "cli" {
            continue;
        }
        let entity_id = format!("channel:{configured_name}");
        if hub.has_live_channel(&entity_id) {
            seen_channels.insert(configured_name);
            continue;
        }
        if seen_channels.insert(configured_name.clone()) {
            let chan_snap = ChannelStateSnapshot {
                channel: Arc::from(configured_name.as_str()),
                account_label: None,
                bound_agent: None,
                state: ChannelConnectionState::Unknown,
                source: Arc::from("config_inventory"),
                observed_at_ms: now_ms,
                freshness_ttl_ms: 60_000,
                delivery_ack_supported: true,
                recipient_read_supported: false,
                last_ok_at_ms: None,
                last_inbound_ms_ago: None,
                last_outbound_ms_ago: None,
                outbox_pending: None,
                in_flight_turns: 0,
                restart_count: 0,
                detail: None,
            };
            hub.publish(AwarenessPublishInput::new(
                "config",
                entity_id,
                global_scope.clone(),
                RedactedOperationalState::Channel(chan_snap),
            ));
        }
    }

    // Project provider circuit breakers while preserving richer live AwarenessObserver latency/outcome fields.
    let default_model = config.default_model.clone().unwrap_or_else(|| state.model.clone());
    for (provider_label, row) in crate::providers::circuit_breaker::snapshot() {
        let circuit_state = match row.state {
            "open" => CircuitBreakerState::Open,
            "half_open" => CircuitBreakerState::HalfOpen,
            _ => CircuitBreakerState::Closed,
        };
        let sanitized_key = sanitize_awareness_text(&provider_label);
        let entity_id = format!("provider:{sanitized_key}");
        let existing = hub.provider_snapshot(&entity_id);
        let prov_snap = ProviderStateSnapshot {
            provider: sanitized_key.clone(),
            model: existing
                .as_ref()
                .filter(|prev| !prev.model.is_empty() && prev.model != "unknown")
                .map_or_else(|| default_model.clone(), |prev| prev.model.clone()),
            circuit_state,
            available: circuit_state != CircuitBreakerState::Open,
            last_outcome_ok: existing.as_ref().and_then(|prev| prev.last_outcome_ok),
            latency_ms: existing.as_ref().and_then(|prev| prev.latency_ms),
            rate_limited: existing.as_ref().is_some_and(|prev| prev.rate_limited),
            retry_in_ms: row.retry_in_ms,
            consecutive_failures: row.consecutive_failures,
            error_class: existing.and_then(|prev| prev.error_class),
        };
        hub.publish(AwarenessPublishInput::new(
            "circuit_breaker",
            entity_id,
            global_scope.clone(),
            RedactedOperationalState::Provider(prov_snap),
        ));
    }

    // Project system version, config generation, uptime, and health summary.
    let reload_status = generation_status.last_failure.as_ref().map_or_else(
        || {
            generation_status
                .last_report
                .as_ref()
                .map_or("idle", crate::config::ConfigApplyReport::status)
                .to_owned()
        },
        |_| "failed".to_owned(),
    );
    let restart_required = generation_status
        .last_report
        .as_ref()
        .map_or_else(Vec::new, |report| report.restart_required.clone());
    let revision_prefix: String = generation.source_revision.fingerprint_sha256.chars().take(12).collect();
    let detail = (!component_summaries.is_empty()).then(|| format!("components: {}", component_summaries.join(", ")));

    let sys_snap = SystemStateSnapshot {
        prx_version: Arc::from(env!("CARGO_PKG_VERSION")),
        pid: health_snap.pid,
        active_config_generation: generation.id.0,
        config_revision_sha256_prefix: revision_prefix,
        reload_status,
        reload_in_progress: generation_status.reload_in_progress,
        restart_required,
        uptime_seconds: state.start_time.elapsed().as_secs().max(health_snap.uptime_seconds),
        health_ready: readiness.ready,
        detail,
    };
    hub.publish(AwarenessPublishInput::new(
        "gateway",
        "system:instance",
        global_scope,
        RedactedOperationalState::System(sys_snap),
    ));
}

fn map_health_to_channel_state(comp: &ComponentHealth) -> ChannelConnectionState {
    match comp.state {
        ComponentState::Ready if !comp.fresh => ChannelConnectionState::Stale,
        ComponentState::Ready if comp.activity.is_some_and(|a| a.stalled) => ChannelConnectionState::Degraded,
        ComponentState::Ready => ChannelConnectionState::Connected,
        ComponentState::Starting => ChannelConnectionState::Connecting,
        ComponentState::Degraded => ChannelConnectionState::Degraded,
        ComponentState::Disabled => ChannelConnectionState::Disabled,
        ComponentState::Failed if comp.restart_count > 0 => ChannelConnectionState::Reconnecting,
        ComponentState::Failed | ComponentState::Stopping | ComponentState::Stopped => {
            ChannelConnectionState::Disconnected
        }
    }
}

fn build_channel_from_health(
    channel: &str,
    account_label: Option<Arc<str>>,
    bound_agent: Option<Arc<str>>,
    state: ChannelConnectionState,
    comp: &ComponentHealth,
    now_ms: i64,
) -> ChannelStateSnapshot {
    let last_ok_at_ms = comp
        .last_ok
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis());
    let last_inbound_ms_ago = comp
        .activity
        .and_then(|a| a.last_inbound_seconds_ago)
        .map(|secs| secs.saturating_mul(1_000));
    let last_outbound_ms_ago = comp
        .activity
        .and_then(|a| a.last_outbound_seconds_ago)
        .map(|secs| secs.saturating_mul(1_000));

    ChannelStateSnapshot {
        channel: Arc::from(channel),
        account_label,
        bound_agent,
        state,
        source: Arc::from("health_registry"),
        observed_at_ms: now_ms,
        freshness_ttl_ms: comp.freshness_ttl_seconds.saturating_mul(1_000),
        delivery_ack_supported: true,
        recipient_read_supported: false,
        last_ok_at_ms,
        last_inbound_ms_ago,
        last_outbound_ms_ago,
        outbox_pending: None,
        in_flight_turns: 0,
        restart_count: comp.restart_count,
        detail: comp.last_error.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::observability::awareness::{AwarenessSnapshot, ResyncReason};
    use crate::runtime::host_bootstrap::{RuntimeFile, awareness_token_path};
    use axum::http::{HeaderValue, Method, Request as HttpRequest, header};
    use futures::StreamExt;
    use std::net::Ipv4Addr;
    use tower::ServiceExt;

    fn build_isolated_app(config: Config, hub: Arc<AwarenessHub>) -> (AppState, Router) {
        let state = super::super::test_support::app_state(config);
        let app = Router::new()
            .nest("/api", router_with_hub(state.clone(), hub))
            .with_state(state.clone());
        (state, app)
    }

    #[tokio::test]
    async fn loopback_awareness_token_authenticates_snapshot_and_heartbeat_and_rejects_non_loopback()
    -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        let mut config = Config {
            config_path: dir.path().join("config.toml"),
            workspace_dir: dir.path().join("workspace"),
            ..Config::default()
        };
        config.gateway.require_pairing = true;

        let owner_id = crate::security::install_owner::InstallOwnerId::for_tests();
        let rt_guard = RuntimeFile::write(&config, 43111, owner_id.as_str())?;
        let tok_path = awareness_token_path(&config)?;
        let token = std::fs::read_to_string(&tok_path)?;

        let hub = AwarenessHub::new();
        let (_state, app) = build_isolated_app(config, Arc::clone(&hub));

        // 1. Loopback peer + valid awareness.token -> 200 OK on /api/awareness/snapshot
        let mut req = HttpRequest::builder()
            .method(Method::GET)
            .uri("/api/awareness/snapshot")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())?;
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 50123))));
        let resp = app.clone().oneshot(req).await?;
        assert_eq!(resp.status(), StatusCode::OK);
        let snap_bytes = to_bytes(resp.into_body(), 256 * 1024).await?;
        let snap: AwarenessSnapshot = serde_json::from_slice(&snap_bytes)?;
        assert!(snap.system.is_some(), "baseline system state should be projected");
        assert!(
            snap.channels
                .iter()
                .any(|c| c.entity_id.as_ref() == "channel:web_console"),
            "web_console baseline channel should be projected"
        );

        // 2. Loopback peer + valid awareness.token -> 200 OK on POST /api/awareness/terminal-heartbeat
        let mut hb_req = HttpRequest::builder()
            .method(Method::POST)
            .uri("/api/awareness/terminal-heartbeat")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&json!({
                "session_key": "chat:tui-test-1",
                "state": "connected",
                "in_flight_turns": 1
            }))?))?;
        hb_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 50124))));
        let hb_resp = app.clone().oneshot(hb_req).await?;
        assert_eq!(hb_resp.status(), StatusCode::OK);

        // Verify channel:terminal now appears in snapshot
        let mut req2 = HttpRequest::builder()
            .method(Method::GET)
            .uri("/api/awareness/snapshot")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())?;
        req2.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 50125))));
        let resp2 = app.clone().oneshot(req2).await?;
        assert_eq!(resp2.status(), StatusCode::OK);
        let snap2: AwarenessSnapshot = serde_json::from_slice(&to_bytes(resp2.into_body(), 256 * 1024).await?)?;
        assert!(
            snap2
                .channels
                .iter()
                .any(|c| c.entity_id.as_ref() == "channel:terminal"),
            "terminal heartbeat must register channel:terminal live presence"
        );

        // 3. Non-loopback peer IP with the EXACT SAME valid awareness.token -> 401 Unauthorized
        let mut remote_req = HttpRequest::builder()
            .method(Method::GET)
            .uri("/api/awareness/snapshot")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())?;
        remote_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::new(198, 51, 100, 42), 50126))));
        let remote_resp = app.clone().oneshot(remote_req).await?;
        assert_eq!(remote_resp.status(), StatusCode::UNAUTHORIZED);

        // 4. Loopback peer behind reverse proxy forwarding non-loopback X-Forwarded-For -> 401 Unauthorized
        let mut proxied_req = HttpRequest::builder()
            .method(Method::GET)
            .uri("/api/awareness/snapshot")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header("x-forwarded-for", HeaderValue::from_static("203.0.113.19"))
            .body(Body::empty())?;
        proxied_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 50127))));
        let proxied_resp = app.clone().oneshot(proxied_req).await?;
        assert_eq!(proxied_resp.status(), StatusCode::UNAUTHORIZED);

        // 5. Loopback peer with wrong token -> 401 Unauthorized
        let mut wrong_req = HttpRequest::builder()
            .method(Method::GET)
            .uri("/api/awareness/snapshot")
            .header(header::AUTHORIZATION, format!("Bearer {}", "a".repeat(64)))
            .body(Body::empty())?;
        wrong_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 50128))));
        let wrong_resp = app.clone().oneshot(wrong_req).await?;
        assert_eq!(wrong_resp.status(), StatusCode::UNAUTHORIZED);

        // 6. After RuntimeFile drops, awareness.token is unlinked and rejected even on loopback -> 401
        drop(rt_guard);
        assert!(!tok_path.exists());
        let mut stale_req = HttpRequest::builder()
            .method(Method::GET)
            .uri("/api/awareness/snapshot")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())?;
        stale_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 50129))));
        let stale_resp = app.oneshot(stale_req).await?;
        assert_eq!(stale_resp.status(), StatusCode::UNAUTHORIZED);

        Ok(())
    }

    #[tokio::test]
    async fn awareness_ws_streams_initial_snapshot_and_resumes_cursor_over_loopback_token() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        let mut config = Config {
            config_path: dir.path().join("config.toml"),
            workspace_dir: dir.path().join("workspace"),
            ..Config::default()
        };
        config.gateway.require_pairing = true;

        let owner_id = crate::security::install_owner::InstallOwnerId::for_tests();
        let _rt_guard = RuntimeFile::write(&config, 0, owner_id.as_str())?;
        let token = std::fs::read_to_string(awareness_token_path(&config)?)?;

        let hub = AwarenessHub::new();
        let (_state, app) = build_isolated_app(config.clone(), Arc::clone(&hub));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });

        let ws_url = format!("ws://127.0.0.1:{port}/api/awareness/ws");
        let mut ws_req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(ws_url)?;
        ws_req.headers_mut().insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}"))?,
        );
        let (mut ws_stream, _) = tokio_tungstenite::connect_async(ws_req).await?;

        // First frame on initial connect must be ResyncSnapshot { resync_reason: Initial }.
        let first_msg = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
            .await?
            .ok_or_else(|| anyhow::anyhow!("ws closed unexpectedly"))??;
        let tokio_tungstenite::tungstenite::Message::Text(first_text) = first_msg else {
            anyhow::bail!("expected text frame");
        };
        let first_frame: ServerAwarenessFrame = serde_json::from_str(&first_text)?;
        let (gen_id, watermark) = match first_frame {
            ServerAwarenessFrame::ResyncSnapshot {
                resync_reason,
                stream_generation,
                watermark_hub_seq,
                ..
            } => {
                assert_eq!(resync_reason, ResyncReason::Initial);
                (stream_generation, watermark_hub_seq)
            }
            other => anyhow::bail!("expected ResyncSnapshot, got {other:?}"),
        };
        let _ = ws_stream.close(None).await;

        // Publish one scoped event while disconnected, then reconnect with ?stream_generation=&after_seq=
        let entity_scope = AwarenessEntityScope::for_owner(config.workspace_id().into_owned(), owner_id.as_str());
        let emitted = hub.publish(AwarenessPublishInput::new(
            "terminal",
            "channel:terminal",
            entity_scope,
            RedactedOperationalState::Channel(ChannelStateSnapshot {
                channel: Arc::from("terminal"),
                account_label: None,
                bound_agent: Some(Arc::from("main")),
                state: ChannelConnectionState::Connected,
                source: Arc::from("test"),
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
        let expected_seq = emitted.hub_seq();

        let resume_url =
            format!("ws://127.0.0.1:{port}/api/awareness/ws?stream_generation={gen_id}&after_seq={watermark}");
        let mut resume_req =
            tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(resume_url)?;
        resume_req.headers_mut().insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}"))?,
        );
        let (mut ws_resumed, _) = tokio_tungstenite::connect_async(resume_req).await?;

        let delta_msg = tokio::time::timeout(Duration::from_secs(5), ws_resumed.next())
            .await?
            .ok_or_else(|| anyhow::anyhow!("ws closed on resume"))??;
        let tokio_tungstenite::tungstenite::Message::Text(delta_text) = delta_msg else {
            anyhow::bail!("expected text delta frame");
        };
        let delta_frame: ServerAwarenessFrame = serde_json::from_str(&delta_text)?;
        match delta_frame {
            ServerAwarenessFrame::Event { envelope } => {
                assert_eq!(envelope.hub_seq, expected_seq);
                assert_eq!(envelope.entity_id.as_ref(), "channel:terminal");
            }
            other => anyhow::bail!("expected replayed Event frame, got {other:?}"),
        }

        let _ = ws_resumed.close(None).await;
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn baseline_sync_preserves_live_ramflux_stream_hub_and_observer_fields_and_web_console_flows()
    -> anyhow::Result<()> {
        use crate::config::DelegateAgentConfig;
        use crate::observability::awareness::{
            AckStatus, AwarenessCallerScope, CircuitBreakerState, DeliveryAckKind, FlowTerminalOutcome,
            MessageFlowStage, ProviderStateSnapshot,
        };
        use crate::runtime::envelope::RuntimeEnvelope;

        let dir = tempfile::TempDir::new()?;
        let mut config = Config {
            config_path: dir.path().join("config.toml"),
            workspace_dir: dir.path().join("workspace"),
            ..Config::default()
        };
        let rf_raw_acc = "rf-live-preserve-acc-1";
        let rf_hash = crate::security::ramflux_aead::id_hash(rf_raw_acc);
        let agent_cfg: DelegateAgentConfig = serde_json::from_value(json!({
            "provider": "openrouter",
            "model": "test-model",
            "enabled": true,
            "rf_account_id": rf_raw_acc,
        }))?;
        config.agents.insert("researcher".to_owned(), agent_cfg);
        let ws_id = config.workspace_id().into_owned();

        let hub = AwarenessHub::new();
        let (state, _app) = build_isolated_app(config, Arc::clone(&hub));

        // 1. Seed richer live `ramflux_bridge` snapshot (`outbox_pending = Some(4)`, `in_flight_turns = 2`, `bound_agent = None`)
        // and live `stream_hub` web_console snapshot (`detail = Some("ws_clients=2")`), plus live observer provider latency.
        let rf_entity = format!("channel:ramflux:{rf_hash}");
        let now_ms = Utc::now().timestamp_millis();
        hub.publish(AwarenessPublishInput::new(
            "ramflux",
            rf_entity.clone(),
            AwarenessEntityScope::system_global(Some(Arc::from(ws_id.as_str()))),
            RedactedOperationalState::Channel(ChannelStateSnapshot {
                channel: Arc::from("ramflux"),
                account_label: Some(Arc::from(rf_hash.chars().take(12).collect::<String>())),
                bound_agent: None,
                state: ChannelConnectionState::Reconnecting,
                source: Arc::from("ramflux_bridge"),
                observed_at_ms: now_ms,
                freshness_ttl_ms: 30_000,
                delivery_ack_supported: true,
                recipient_read_supported: false,
                last_ok_at_ms: Some(now_ms - 1_000),
                last_inbound_ms_ago: None,
                last_outbound_ms_ago: None,
                outbox_pending: Some(4),
                in_flight_turns: 2,
                restart_count: 1,
                detail: Some("bridge_lost; outbox_pending=4".to_owned()),
            }),
        ));
        hub.publish(AwarenessPublishInput::new(
            "stream_hub",
            "channel:web_console",
            AwarenessEntityScope::system_global(None),
            RedactedOperationalState::Channel(ChannelStateSnapshot {
                channel: Arc::from("web_console"),
                account_label: None,
                bound_agent: Some(Arc::from("main")),
                state: ChannelConnectionState::Connected,
                source: Arc::from("stream_hub"),
                observed_at_ms: now_ms,
                freshness_ttl_ms: 30_000,
                delivery_ack_supported: true,
                recipient_read_supported: false,
                last_ok_at_ms: Some(now_ms),
                last_inbound_ms_ago: None,
                last_outbound_ms_ago: None,
                outbox_pending: None,
                in_flight_turns: 1,
                restart_count: 0,
                detail: Some("ws_clients=2".to_owned()),
            }),
        ));
        hub.publish(AwarenessPublishInput::new(
            "observer",
            "provider:openrouter",
            AwarenessEntityScope::system_global(None),
            RedactedOperationalState::Provider(ProviderStateSnapshot {
                provider: "openrouter".to_owned(),
                model: "anthropic/claude-sonnet-4".to_owned(),
                circuit_state: CircuitBreakerState::Closed,
                available: true,
                last_outcome_ok: Some(true),
                latency_ms: Some(93),
                rate_limited: false,
                retry_in_ms: None,
                consecutive_failures: 0,
                error_class: None,
            }),
        ));

        // Run baseline sync -> MUST NOT overwrite `source`, `outbox_pending`, `in_flight_turns`, or `ws_clients=2`,
        // AND MUST backfill `bound_agent = Some("researcher")` onto the live Ramflux entry!
        sync_baseline_instance_state(&hub, &state);

        let rf_after = hub
            .channel_snapshot(&rf_entity)
            .ok_or_else(|| anyhow::anyhow!("missing rf channel after baseline sync"))?;
        assert_eq!(rf_after.source.as_ref(), "ramflux_bridge");
        assert_eq!(rf_after.state, ChannelConnectionState::Reconnecting);
        assert_eq!(rf_after.outbox_pending, Some(4));
        assert_eq!(rf_after.in_flight_turns, 2);
        assert_eq!(rf_after.bound_agent.as_deref(), Some("researcher"));

        let wc_after = hub
            .channel_snapshot("channel:web_console")
            .ok_or_else(|| anyhow::anyhow!("missing web_console after baseline sync"))?;
        assert_eq!(wc_after.source.as_ref(), "stream_hub");
        assert_eq!(wc_after.in_flight_turns, 1);
        assert_eq!(wc_after.detail.as_deref(), Some("ws_clients=2"));

        let prov_after = hub
            .provider_snapshot("provider:openrouter")
            .ok_or_else(|| anyhow::anyhow!("missing openrouter provider after baseline sync"))?;
        assert_eq!(prov_after.latency_ms, Some(93));
        assert_eq!(prov_after.last_outcome_ok, Some(true));

        // 2. Verify global `StreamHub` Web Console `Connected` -> `Degraded` on `stream_gap` + Web Console session flow correlation!
        let global_hub = AwarenessHub::global();
        let owner_id = "api:install:wc-awt02";
        let caller = AwarenessCallerScope::tier1_owner(ws_id.clone(), owner_id);
        let mut sub = global_hub.snapshot_and_subscribe(&caller, None)?;
        let _ = sub.try_recv();

        let stream_hub = Arc::new(crate::gateway::live_frames::StreamHub::default());
        let queue = stream_hub.connect(owner_id);
        let wc_connected = global_hub
            .channel_snapshot("channel:web_console")
            .ok_or_else(|| anyhow::anyhow!("StreamHub::connect must publish channel:web_console"))?;
        assert_eq!(wc_connected.source.as_ref(), "stream_hub");
        assert_eq!(wc_connected.state, ChannelConnectionState::Connected);
        assert_eq!(wc_connected.detail.as_deref(), Some("ws_clients=1"));
        stream_hub.disconnect(owner_id, &queue);

        let mut env = RuntimeEnvelope::console(ws_id, "console-sess-awt02");
        env.owner_id = Some(owner_id.to_owned());
        env.run_id = Some("console-run-awt02".to_owned());
        super::super::sessions::drive_console_awareness_flow_for_test(&env, 64, true, 256);

        let mut console_stages = Vec::new();
        while let Some(frame) = sub.try_recv() {
            if let ServerAwarenessFrame::Event { envelope } = frame
                && envelope.entity_id.as_ref() == "flow:console-run-awt02"
                && let RedactedOperationalState::MessageFlow(flow) = &envelope.redacted_state
            {
                assert_eq!(flow.channel.as_ref(), "web_console");
                assert_eq!(flow.recipient_read, AckStatus::Unknown);
                console_stages.push(flow.stage.clone());
            }
        }
        for stage in [
            MessageFlowStage::InboundReceived,
            MessageFlowStage::Routed,
            MessageFlowStage::Queued,
            MessageFlowStage::Processing,
            MessageFlowStage::ResponseGenerated,
            MessageFlowStage::OutboundSubmitted,
            MessageFlowStage::DeliveryAck {
                kind: DeliveryAckKind::TransportAccepted,
            },
            MessageFlowStage::TerminalOutcome {
                outcome: FlowTerminalOutcome::Completed,
            },
        ] {
            assert!(
                console_stages.contains(&stage),
                "missing Web Console flow stage {stage:?} in {console_stages:?}"
            );
        }

        Ok(())
    }
}
