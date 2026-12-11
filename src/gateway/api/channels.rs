use super::{AppState, authorize_operator_mutation};
use crate::channels::outbound_registry;
use crate::channels::traits::{Channel, ChannelMessage, SendMessage};
use crate::observability::awareness::{
    AckStatus, AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, ChannelConnectionState, ChannelStateSnapshot,
    DeliveryAckKind, ErasureTag, FlowDirection, FlowTerminalOutcome, MessageFlowSnapshot, MessageFlowStage,
    RedactedOperationalState,
};
use crate::security::policy::ResourceRiskLevel;
use crate::tools::MessageSendTool;
use crate::tools::message_send::{MESSAGE_SEND_EXECUTION_CONTEXT, MessageSendExecutionContext};
use crate::tools::traits::Tool;
use async_trait::async_trait;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Default, Deserialize)]
pub struct ChannelsStatusQuery {
    #[serde(default)]
    pub all: Option<bool>,
    #[serde(default)]
    pub include_unconfigured: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
struct ChannelStatus {
    name: String,
    enabled: bool,
    #[serde(rename = "type")]
    channel_type: String,
    status: String,
    connection_state: ChannelConnectionState,
    source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bound_agent: Option<String>,
    in_flight_turns: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    outbox_pending: Option<usize>,
    delivery_ack_supported: bool,
    recipient_read_supported: bool,
    observed_at_ms: i64,
    freshness_ttl_ms: u64,
    restart_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Serialize)]
pub(super) struct ChannelsStatusResponse {
    channels: Vec<ChannelStatus>,
}

fn channel_status_from_snapshot(
    name: String,
    channel_type: &str,
    enabled: bool,
    status: &str,
    snap: &ChannelStateSnapshot,
) -> ChannelStatus {
    ChannelStatus {
        name,
        enabled,
        channel_type: channel_type.to_owned(),
        status: status.to_owned(),
        connection_state: snap.state,
        source: snap.source.to_string(),
        account_label: snap.account_label.as_ref().map(ToString::to_string),
        bound_agent: snap.bound_agent.as_ref().map(ToString::to_string),
        in_flight_turns: snap.in_flight_turns,
        outbox_pending: snap.outbox_pending,
        delivery_ack_supported: snap.delivery_ack_supported,
        recipient_read_supported: snap.recipient_read_supported,
        observed_at_ms: snap.observed_at_ms,
        freshness_ttl_ms: snap.freshness_ttl_ms,
        restart_count: snap.restart_count,
        detail: snap.detail.clone(),
    }
}

pub async fn get_channels_status(
    State(state): State<AppState>,
    Query(query): Query<ChannelsStatusQuery>,
) -> Json<ChannelsStatusResponse> {
    build_channels_status_response(&state, AwarenessHub::global(), &query)
}

pub(super) fn build_channels_status_response(
    state: &AppState,
    hub: &AwarenessHub,
    query: &ChannelsStatusQuery,
) -> Json<ChannelsStatusResponse> {
    super::awareness::sync_baseline_instance_state(hub, state);
    let show_all = query.all.unwrap_or(false) || query.include_unconfigured.unwrap_or(false);
    let now_ms = Utc::now().timestamp_millis();
    let config = state.config.load_full();
    let live_map: BTreeMap<String, ChannelStateSnapshot> = hub
        .all_channel_snapshots(now_ms)
        .into_iter()
        .map(|(entity_id, snap)| (entity_id.to_string(), snap))
        .collect();

    let mut channels = Vec::new();
    let mut emitted_rf_entities = BTreeSet::new();

    let static_specs: [(&str, bool); 17] = [
        ("cli", config.channels_config.cli),
        ("telegram", config.channels_config.telegram.is_some()),
        ("discord", config.channels_config.discord.is_some()),
        ("slack", config.channels_config.slack.is_some()),
        ("mattermost", config.channels_config.mattermost.is_some()),
        ("webhook", config.channels_config.webhook.is_some()),
        ("imessage", config.channels_config.imessage.is_some()),
        ("signal", config.channels_config.signal.is_some()),
        ("whatsapp", config.channels_config.whatsapp.is_some()),
        ("wacli", config.channels_config.wacli.is_some()),
        ("linq", config.channels_config.linq.is_some()),
        ("nextcloud_talk", config.channels_config.nextcloud_talk.is_some()),
        ("email", config.channels_config.email.is_some()),
        ("irc", config.channels_config.irc.is_some()),
        ("lark", config.channels_config.lark.is_some()),
        ("dingtalk", config.channels_config.dingtalk.is_some()),
        ("qq", config.channels_config.qq.is_some()),
    ];

    for (name, configured) in static_specs {
        let entity_id = format!("channel:{name}");
        if configured {
            if let Some(snap) = live_map.get(&entity_id) {
                channels.push(channel_status_from_snapshot(
                    name.to_owned(),
                    name,
                    true,
                    "configured",
                    snap,
                ));
            } else {
                channels.push(ChannelStatus {
                    name: name.to_owned(),
                    enabled: true,
                    channel_type: name.to_owned(),
                    status: "configured".to_owned(),
                    connection_state: if name == "cli" {
                        ChannelConnectionState::Connected
                    } else {
                        ChannelConnectionState::Unknown
                    },
                    source: "config_inventory".to_owned(),
                    account_label: None,
                    bound_agent: None,
                    in_flight_turns: 0,
                    outbox_pending: None,
                    delivery_ack_supported: true,
                    recipient_read_supported: false,
                    observed_at_ms: now_ms,
                    freshness_ttl_ms: 60_000,
                    restart_count: 0,
                    detail: None,
                });
            }
        } else if show_all {
            channels.push(ChannelStatus {
                name: name.to_owned(),
                enabled: false,
                channel_type: name.to_owned(),
                status: "unconfigured".to_owned(),
                connection_state: ChannelConnectionState::Unconfigured,
                source: "config_inventory".to_owned(),
                account_label: None,
                bound_agent: None,
                in_flight_turns: 0,
                outbox_pending: None,
                delivery_ack_supported: true,
                recipient_read_supported: false,
                observed_at_ms: now_ms,
                freshness_ttl_ms: 0,
                restart_count: 0,
                detail: None,
            });
        }
    }

    // Configured Ramflux accounts (per named agent binding) + any live ramflux bridge instances.
    for (agent_name, agent_cfg) in &config.agents {
        let Some(rf_account) = agent_cfg.rf_account_id.as_deref().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let acc_hash = crate::security::ramflux_aead::id_hash(rf_account);
        let entity_id = format!("channel:ramflux:{acc_hash}");
        emitted_rf_entities.insert(entity_id.clone());
        let instance_name = format!("ramflux:{acc_hash}");
        let legacy_status = if agent_cfg.enabled { "configured" } else { "disabled" };
        if let Some(mut snap) = live_map.get(&entity_id).cloned() {
            if !agent_cfg.enabled {
                snap.state = ChannelConnectionState::Disabled;
            }
            if snap.bound_agent.is_none() {
                snap.bound_agent = Some(Arc::from(agent_name.as_str()));
            }
            channels.push(channel_status_from_snapshot(
                instance_name,
                "ramflux",
                agent_cfg.enabled,
                legacy_status,
                &snap,
            ));
        } else {
            let short_label: String = acc_hash.chars().take(12).collect();
            channels.push(ChannelStatus {
                name: instance_name,
                enabled: agent_cfg.enabled,
                channel_type: "ramflux".to_owned(),
                status: legacy_status.to_owned(),
                connection_state: if agent_cfg.enabled {
                    ChannelConnectionState::Unknown
                } else {
                    ChannelConnectionState::Disabled
                },
                source: "config_inventory".to_owned(),
                account_label: Some(short_label),
                bound_agent: Some(agent_name.clone()),
                in_flight_turns: 0,
                outbox_pending: None,
                delivery_ack_supported: true,
                recipient_read_supported: false,
                observed_at_ms: now_ms,
                freshness_ttl_ms: 60_000,
                restart_count: 0,
                detail: None,
            });
        }
    }

    for (entity_id, snap) in &live_map {
        if let Some(rf_hash) = entity_id.strip_prefix("channel:ramflux:")
            && emitted_rf_entities.insert(entity_id.clone())
        {
            let enabled = snap.state != ChannelConnectionState::Disabled;
            let legacy_status = if enabled { "configured" } else { "disabled" };
            channels.push(channel_status_from_snapshot(
                format!("ramflux:{rf_hash}"),
                "ramflux",
                enabled,
                legacy_status,
                snap,
            ));
        }
    }

    if show_all && emitted_rf_entities.is_empty() {
        channels.push(ChannelStatus {
            name: "ramflux".to_owned(),
            enabled: false,
            channel_type: "ramflux".to_owned(),
            status: "unconfigured".to_owned(),
            connection_state: ChannelConnectionState::Unconfigured,
            source: "config_inventory".to_owned(),
            account_label: None,
            bound_agent: None,
            in_flight_turns: 0,
            outbox_pending: None,
            delivery_ack_supported: true,
            recipient_read_supported: false,
            observed_at_ms: now_ms,
            freshness_ttl_ms: 0,
            restart_count: 0,
            detail: None,
        });
    }

    // Web Console operational surface (always live when gateway serves HTTP/WS).
    if let Some(snap) = live_map.get("channel:web_console") {
        channels.push(channel_status_from_snapshot(
            "web_console".to_owned(),
            "web_console",
            true,
            "configured",
            snap,
        ));
    }

    // Terminal (`prx chat`) operational surface when active or when `?all=true` is requested.
    if let Some(snap) = live_map.get("channel:terminal") {
        channels.push(channel_status_from_snapshot(
            "terminal".to_owned(),
            "terminal",
            true,
            "configured",
            snap,
        ));
    } else if show_all {
        channels.push(ChannelStatus {
            name: "terminal".to_owned(),
            enabled: true,
            channel_type: "terminal".to_owned(),
            status: "configured".to_owned(),
            connection_state: ChannelConnectionState::Disconnected,
            source: "terminal_heartbeat".to_owned(),
            account_label: None,
            bound_agent: Some("main".to_owned()),
            in_flight_turns: 0,
            outbox_pending: None,
            delivery_ack_supported: true,
            recipient_read_supported: false,
            observed_at_ms: now_ms,
            freshness_ttl_ms: 30_000,
            restart_count: 0,
            detail: None,
        });
    }

    channels.sort_by(|a, b| a.name.cmp(&b.name));
    Json(ChannelsStatusResponse { channels })
}

// ── Outbound send on behalf of a channel-less entry point ────────────────────

/// Channel name the operator plane sends *from*.
///
/// An HTTP send has no inbound conversation behind it, so there is no turn
/// channel to inherit. Naming the operator plane explicitly is what makes every
/// send through this endpoint a *cross-channel* send in the eyes of the outbound
/// scope rules: it is denied unless an operator opted in with `send_allow`,
/// exactly like any other cross-channel delivery. It is deliberately not a
/// [`Channel::name`] any implementation returns, so it can never collide with a
/// real destination.
pub(crate) const OPERATOR_PLANE_CHANNEL: &str = "api";

/// Longest channel name accepted from the request path. Names are compared
/// against a registry of short identifiers; anything longer is a mistake or an
/// attempt to stuff the error message, and is refused before it is echoed back.
const MAX_CHANNEL_NAME_LEN: usize = 64;
/// Longest recipient accepted. Comfortably above every platform identifier
/// (phone numbers, JIDs, room ids, e-mail addresses) the channels accept.
const MAX_RECIPIENT_LEN: usize = 512;
/// Longest message body accepted. Well past every platform's own limit, so the
/// destination's rejection — not this one — is what an operator normally sees.
const MAX_MESSAGE_LEN: usize = 64 * 1024;

/// The operator plane as a [`Channel`], purely so the outbound decision has a
/// concrete origin to name.
///
/// It never delivers: `send` is an error, because "the operator plane" is not a
/// place a message can arrive. Only its name is load-bearing.
struct OperatorPlaneChannel;

#[async_trait]
impl Channel for OperatorPlaneChannel {
    fn name(&self) -> &str {
        OPERATOR_PLANE_CHANNEL
    }

    async fn send(&self, _message: &SendMessage) -> anyhow::Result<()> {
        Err(anyhow::anyhow!(
            "the operator plane is not a deliverable channel; name a configured channel in the request path"
        ))
    }

    async fn listen(&self, _tx: tokio::sync::mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        Err(anyhow::anyhow!("the operator plane has no inbound side"))
    }
}

#[derive(Deserialize)]
pub(super) struct ChannelSendRequest {
    recipient: String,
    message: String,
    /// Carried so the refusal is explicit rather than a silent downgrade: a
    /// caller that asked for a voice note must be told it cannot travel here,
    /// not handed a plain-text send it did not ask for.
    #[serde(default)]
    as_voice: bool,
}

#[derive(Serialize)]
pub(super) struct ChannelSendResponse {
    channel: String,
    delivered: bool,
    detail: String,
}

fn refusal(status: StatusCode, detail: impl Into<String>) -> (StatusCode, Json<serde_json::Value>) {
    (status, Json(serde_json::json!({ "error": detail.into() })))
}

/// Validate one free-text field from the request boundary.
fn bounded(value: &str, field: &str, limit: usize) -> Result<String, (StatusCode, Json<serde_json::Value>)> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(refusal(StatusCode::BAD_REQUEST, format!("{field} must not be empty")));
    }
    if trimmed.len() > limit {
        return Err(refusal(
            StatusCode::BAD_REQUEST,
            format!("{field} must be at most {limit} bytes"),
        ));
    }
    Ok(trimmed.to_string())
}

/// Send one message on a configured channel, on behalf of an entry point that
/// holds no channel object of its own (`prx chat`, which must not open inbound
/// connections that would race the daemon's).
///
/// **Every decision here is the server's.** The request body carries a
/// recipient and a message and nothing else: the sending identity, the
/// originating channel and the policy verdict are all constructed here, so a
/// client cannot widen its own reach by claiming a scope, and cannot skip a
/// check by having "already run" it. The authoritative gate chain is
/// [`MessageSendTool::execute`] — the same code an in-process `message_send`
/// call runs, invoked with the operator plane pinned as the turn channel:
///
/// 1. resolve the named channel, erroring with the addressable set if unknown;
/// 2. authorize the destination against the outbound scope rules — always a
///    cross-channel decision here (see [`OPERATOR_PLANE_CHANNEL`]);
/// 3. refuse media, which cannot travel between channels.
///
/// The pre-flight checks below re-run those predicates for one purpose only:
/// choosing the HTTP status. The *verdict and its wording* always come from the
/// tool, so this endpoint cannot drift into a second, weaker policy.
pub async fn post_channel_send(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(request): Json<ChannelSendRequest>,
) -> Result<Json<ChannelSendResponse>, (StatusCode, Json<serde_json::Value>)> {
    authorize_operator_mutation(&state, "channel_send", ResourceRiskLevel::Medium)?;

    let channel_name = bounded(&name, "channel name", MAX_CHANNEL_NAME_LEN)?;
    let recipient = bounded(&request.recipient, "recipient", MAX_RECIPIENT_LEN)?;
    let message = bounded(&request.message, "message", MAX_MESSAGE_LEN)?;

    let config = state.config.load_full();
    let policy = crate::runtime::bootstrap::build_security_policy(&config);
    let registry = outbound_registry::snapshot();

    // Arguments are built here, from typed fields. Anything else the caller put
    // in the body — a `_prx_scope`, a `channel`, a claim of prior approval — is
    // not carried into the tool, so the identity behind this send is always the
    // unknown operator plane and only rules that match it can permit anything.
    // The one server-authored exception: the operator's own send carries the
    // grant an approval would mint for exactly this destination, so the
    // tool's gate does not refuse it at `supervised` for a missing runtime
    // grant. `read_only` and the outbound scope rules still refuse.
    let grant = crate::security::policy::ApprovalGrant::for_resource_operation(
        crate::tools::message_send::MESSAGE_SEND_TOOL_NAME,
        &crate::tools::message_send::message_send_operation(&channel_name, &recipient),
        "gateway_operator",
        None,
    );
    let grant = serde_json::to_value(grant).map_err(|_| {
        refusal(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the operator grant could not be encoded",
        )
    })?;
    let args = serde_json::json!({
        "action": "send",
        "channel": channel_name,
        "target": recipient,
        "message": message,
        "as_voice": request.as_voice,
        crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG: grant,
    });

    // Status classification only — see the doc comment.
    let unknown_channel = !registry.contains_key(&channel_name);
    // The daemon channel-send route serves the operator's TUI at Main's level.
    let denied_by_policy = !policy.is_outbound_allowed(
        policy.autonomy,
        UNKNOWN_IDENTITY,
        OPERATOR_PLANE_CHANNEL,
        UNKNOWN_IDENTITY,
        &channel_name,
        &recipient,
    );
    let media_refused = MessageSendTool::reject_cross_channel_media(&args, &channel_name).is_err();

    let operator_plane: Arc<dyn Channel> = Arc::new(OperatorPlaneChannel);
    let tool = MessageSendTool::new(Arc::clone(&operator_plane), policy).with_channels(Arc::new(registry));
    // Pin the turn channel to the operator plane for this call. Without it the
    // tool would read whatever task-local context happens to be in scope, and an
    // ambient turn's channel would silently become the *source* of this send —
    // turning a cross-channel decision into a same-channel one.
    let context = MessageSendExecutionContext::new(None, Arc::clone(&operator_plane));

    // Register the send itself, for exactly as long as it runs.
    //
    // Everything past this point is the destination's: a channel implementation
    // talking to a platform over a socket this process does not control. This
    // runtime has no wall clock, so a peer that accepts the connection and then
    // never answers parks the send with no upper bound — and until it was
    // registered, that parked send was invisible everywhere. It is not a turn
    // (there is no inbound conversation behind an operator-plane send), it is
    // not a job (this handler runs the work inline), and it never reached
    // `ToolExecutor::execute`, which is where every in-process tool call gets
    // its row. `prx tasks list` showed nothing at all while the caller hung.
    //
    // Once nothing expires by itself, being *seen* is the precondition for
    // being ended, and the token below is what turns the seen row into a
    // killable one: cancelling drops the send future, which drops the
    // channel's in-flight request, so a kill really stops the send instead of
    // just retiring its row while the socket stays busy.
    //
    // Registered as a plain tool call — a lineage *root* with no run id — and
    // deliberately not as a `register_delivery`: there is no target work item
    // here. Nothing is being handed to an already-registered run; the daemon is
    // originating an outbound message of its own, so it has no parent to hang
    // off and no run id to be confused with. Carrying a borrowed run id would
    // be actively harmful, because `registry::resolve_address` answers a run id
    // with that run's lineage root, and a kill aimed at this send would land on
    // unrelated live work. `w<id>` from the listing is its address.
    //
    // Scoped so a channel that shells out registers its child underneath this
    // row, which puts the child inside the cascade a kill of it performs.
    //
    // The row names the *channel* in the clear and the recipient only as the
    // fingerprint `op_id::ref_for_channel_recipient` produces. That is the same
    // function, over the same two inputs, that the outbound refusal on this
    // very send already uses, so one recipient reads identically wherever this
    // runtime mentions it. Writing the address out here instead would have made
    // the operator plane the one place a recipient leaks in plaintext —
    // `GET /api/runtime/tasks` hands the whole registry to any caller the
    // pairing check lets through, and that check is off by default — while the
    // refusal for the same send stayed redacted. The channel name is kept
    // readable on purpose: it is not sensitive, and without it the row could not
    // say *where* the parked send is going.
    //
    // MUTATION GUARD: drop the registration or the `select!` and
    // `a_wedged_outbound_send_is_listed_and_a_kill_really_stops_it` fails;
    // put the recipient back in the clear and
    // `a_registered_send_names_the_channel_but_fingerprints_the_recipient` fails.
    let send_cancel = tokio_util::sync::CancellationToken::new();
    let peer_fingerprint = crate::security::op_id::ref_for_channel_recipient(&channel_name, &recipient);
    let work_name = format!("channel_send → {channel_name} {peer_fingerprint}");
    let work = crate::runtime::registry::register_tool_call(&work_name, None, Some(send_cancel.clone()));
    let work_id = work.id();
    let flow_corr_id: Arc<str> = Arc::from(format!("channel_send:{work_id}"));
    let flow_entity_id: Arc<str> = Arc::from(format!("flow:{flow_corr_id}"));
    let workspace_id: Arc<str> = Arc::from(config.workspace_id().into_owned());
    let flow_scope = AwarenessEntityScope::system_global(Some(workspace_id))
        .with_erasure_tag(ErasureTag::Conversation(Arc::from(peer_fingerprint.as_str())))
        .with_erasure_tag(ErasureTag::Run(Arc::clone(&flow_corr_id)));
    let payload_bytes = u64::try_from(message.len()).ok();
    let send_started = Instant::now();
    let publish_send_flow = |stage: MessageFlowStage, ack: AckStatus, error_code: Option<&str>| {
        let latency_ms = u64::try_from(send_started.elapsed().as_millis()).ok();
        AwarenessHub::global().publish(
            AwarenessPublishInput::new(
                "gateway_channel_send",
                Arc::clone(&flow_entity_id),
                flow_scope.clone(),
                RedactedOperationalState::MessageFlow(MessageFlowSnapshot {
                    channel: Arc::from(channel_name.as_str()),
                    direction: FlowDirection::Outbound,
                    stage,
                    peer_fingerprint: Arc::from(peer_fingerprint.as_str()),
                    transport_ack: ack,
                    recipient_read: AckStatus::Unknown,
                    payload_bytes,
                    latency_ms,
                    retry_count: 0,
                    error_code: error_code.map(str::to_owned),
                }),
            )
            .with_correlation_id(Arc::clone(&flow_corr_id))
            .without_coalesce(),
        );
    };
    publish_send_flow(MessageFlowStage::OutboundSubmitted, AckStatus::Unknown, None);

    let settled = tokio::select! {
        biased;
        // A finished send wins a tie: once the channel has answered, the
        // message is already out of this process and reporting it as stopped
        // would invite the operator to send it again.
        outcome = crate::runtime::registry::scope_current(
            work_id,
            MESSAGE_SEND_EXECUTION_CONTEXT.scope(context, tool.execute(args)),
        ) => Some(outcome),
        () = send_cancel.cancelled() => None,
    };
    drop(work);

    let Some(outcome) = settled else {
        publish_send_flow(
            MessageFlowStage::TerminalOutcome {
                outcome: FlowTerminalOutcome::Cancelled,
            },
            AckStatus::Unknown,
            Some("operator_cancelled"),
        );
        // Deliberately not reported as "not sent". The send was interrupted
        // while the channel had it, so whether any bytes reached the platform
        // is unknowable from here, and claiming either way would be a lie the
        // operator could act on.
        return Err(refusal(
            StatusCode::CONFLICT,
            format!(
                "the send on channel '{channel_name}' was ended by an operator (work item '{work_id}') \
                 while the channel had it; whether the message left this process is unknown"
            ),
        ));
    };

    let result = match outcome {
        Ok(res) => res,
        Err(error) => {
            publish_send_flow(
                MessageFlowStage::TerminalOutcome {
                    outcome: FlowTerminalOutcome::Failed,
                },
                AckStatus::Unknown,
                Some("outbound_send_failed"),
            );
            return Err(refusal(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("outbound send failed: {error}"),
            ));
        }
    };

    if result.success {
        publish_send_flow(
            MessageFlowStage::DeliveryAck {
                kind: DeliveryAckKind::TransportAccepted,
            },
            AckStatus::Accepted,
            None,
        );
        publish_send_flow(
            MessageFlowStage::TerminalOutcome {
                outcome: FlowTerminalOutcome::Completed,
            },
            AckStatus::Accepted,
            None,
        );
        return Ok(Json(ChannelSendResponse {
            channel: channel_name,
            delivered: true,
            detail: result.output,
        }));
    }

    let detail = result
        .error
        .unwrap_or_else(|| "the channel refused the message without a reason".to_string());
    // The order mirrors the tool's gate order: an unknown destination is not a
    // policy question, and a policy refusal outranks a media one so a denied
    // send is never reported as a formatting problem.
    let (status, err_code) = if unknown_channel {
        (StatusCode::NOT_FOUND, "unknown_channel")
    } else if denied_by_policy {
        (StatusCode::FORBIDDEN, "denied_by_policy")
    } else if media_refused {
        (StatusCode::BAD_REQUEST, "media_refused")
    } else {
        (StatusCode::BAD_GATEWAY, "channel_refused")
    };
    publish_send_flow(
        MessageFlowStage::TerminalOutcome {
            outcome: FlowTerminalOutcome::Failed,
        },
        AckStatus::Unknown,
        Some(err_code),
    );
    Err(refusal(status, detail))
}

/// Sender and chat type behind an operator-plane send.
///
/// There is no inbound message here, so there is no sender to speak of. Scope
/// rules that name a `user` or a `chat_type` therefore do not match this path;
/// rules for it are written against `channel = "api"`.
const UNKNOWN_IDENTITY: &str = "unknown";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::traits::ChannelCapabilities;
    use crate::config::{Config, ScopeRule};
    use crate::gateway::{GatewayRateLimiter, IdempotencyStore};
    use crate::hooks::HookManager;
    use crate::memory::SqliteMemory;
    use crate::observability::NoopObserver;
    use crate::providers::Provider;
    use crate::security::pairing::PairingGuard;
    use crate::security::policy::AutonomyLevel;
    use crate::tools::DaemonMessageSendTool;
    use serial_test::serial;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;
    use tokio::sync::broadcast;

    const TOKEN: &str = "prx_channel_send_test_token";
    const CHANNEL: &str = "fake-im";
    const RECIPIENT: &str = "+15550009999";

    /// Channel that keeps what it was handed, so a delivery can be proven
    /// rather than inferred from a 200.
    struct RecordingChannel {
        sent: tokio::sync::Mutex<Vec<SendMessage>>,
        fails: bool,
    }

    impl RecordingChannel {
        fn new(fails: bool) -> Arc<Self> {
            Arc::new(Self {
                sent: tokio::sync::Mutex::new(Vec::new()),
                fails,
            })
        }

        async fn deliveries(&self) -> Vec<(String, String)> {
            self.sent
                .lock()
                .await
                .iter()
                .map(|message| (message.recipient.clone(), message.content.clone()))
                .collect()
        }
    }

    #[async_trait]
    impl Channel for RecordingChannel {
        fn name(&self) -> &str {
            CHANNEL
        }

        async fn send(&self, message: &SendMessage) -> anyhow::Result<()> {
            if self.fails {
                return Err(anyhow::anyhow!("the fake channel is down"));
            }
            self.sent.lock().await.push(message.clone());
            Ok(())
        }

        async fn listen(&self, _tx: tokio::sync::mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
            Ok(())
        }

        fn capabilities(&self) -> ChannelCapabilities {
            ChannelCapabilities::default()
        }
    }

    /// Provider the gateway state needs but these tests never reach.
    struct UnusedProvider;

    #[async_trait]
    impl Provider for UnusedProvider {
        async fn chat_with_system(
            &self,
            _system: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: f64,
        ) -> anyhow::Result<String> {
            Err(anyhow::anyhow!("test: the provider is never called"))
        }

        async fn chat(
            &self,
            _request: crate::providers::ChatRequest<'_>,
            _model: &str,
            _temperature: f64,
        ) -> anyhow::Result<crate::providers::ChatResponse> {
            Err(anyhow::anyhow!("test: the provider is never called"))
        }
    }

    fn scoped_config(workspace: &std::path::Path, send_allow: &[&str], user: Option<&str>) -> Config {
        let mut config = Config::default();
        config.workspace_dir = workspace.to_path_buf();
        config.autonomy.level = AutonomyLevel::Full;
        if !send_allow.is_empty() {
            config.autonomy.scopes.rules = vec![ScopeRule {
                user: user.map(str::to_string),
                send_allow: send_allow.iter().map(|entry| (*entry).to_string()).collect(),
                ..ScopeRule::default()
            }];
        }
        config
    }

    fn test_app_state(config: Config) -> AppState {
        let workspace = config.workspace_dir.clone();
        let memory = SqliteMemory::new(&workspace).expect("test: sqlite memory");
        AppState {
            rf_streams: Default::default(),
            rf_approvals: Default::default(),
            console_diy: Default::default(),
            console_traces: Default::default(),
            browser_live: Default::default(),
            config: crate::config::new_shared(config),
            provider: Arc::new(UnusedProvider),
            model: "test-model".into(),
            temperature: 0.0,
            mem: Arc::new(memory),
            auto_save: false,
            tools_registry: Arc::new(vec![]),
            mcp_tool: None,
            turn_runtime: None,
            hooks: Arc::new(HookManager::new(workspace)),
            webhook_token_hash: None,
            webhook_signing_secret: None,
            pairing: Arc::new(
                PairingGuard::new(true, &[TOKEN.to_string()])
                    .with_install_owner(crate::security::install_owner::InstallOwnerId::for_tests()),
            ),
            trust_forwarded_headers: false,
            rate_limiter: Arc::new(GatewayRateLimiter::new(10_000, 10_000, 10_000, 10_000)),
            idempotency_store: Arc::new(IdempotencyStore::new(Duration::from_mins(5), 1000)),
            whatsapp: None,
            signal: None,
            whatsapp_app_secret: None,
            linq: None,
            linq_signing_secret: None,
            nextcloud_talk: None,
            nextcloud_talk_webhook_secret: None,
            observer: Arc::new(NoopObserver),
            start_time: Instant::now(),
            gateway_port: 0,
            logs_broadcast_tx: broadcast::channel(16).0,
            #[cfg(feature = "wasm-plugins")]
            plugin_runtime: None,
        }
    }

    /// Serve the real API router — same routes, same auth and rate-limit
    /// layers the daemon mounts — on an ephemeral port.
    async fn serve(state: AppState) -> (String, u16, tokio::task::JoinHandle<()>) {
        let app = axum::Router::new()
            .nest("/api", super::super::router(state.clone()))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: bind ephemeral port");
        let port = listener.local_addr().expect("test: local addr").port();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://127.0.0.1:{port}"), port, handle)
    }

    /// POST a body of the caller's choosing — including fields a well-behaved
    /// client would never send.
    async fn post_raw(base_url: &str, channel: &str, token: Option<&str>, body: serde_json::Value) -> (u16, String) {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("test: http client");
        let request = client
            .post(format!("{base_url}/api/channels/{channel}/send"))
            .json(&body);
        let request = match token {
            Some(token) => request.bearer_auth(token),
            None => request,
        };
        let response = request.send().await.expect("test: request");
        let status = response.status().as_u16();
        let body = response.text().await.expect("test: response body");
        (status, body)
    }

    fn published(channel: &Arc<RecordingChannel>) -> outbound_registry::OutboundChannelsPublication {
        let mut registry: HashMap<String, Arc<dyn Channel>> = HashMap::new();
        registry.insert(CHANNEL.to_string(), Arc::clone(channel) as Arc<dyn Channel>);
        outbound_registry::publish(Arc::new(registry))
    }

    /// Chat's own tool, pointed at the served daemon — the real client of this
    /// endpoint, not a hand-rolled request.
    fn chat_tool(base_url: &str, config: &Config) -> DaemonMessageSendTool {
        let mut chat_config = config.clone();
        chat_config.chat.daemon.url = base_url.to_string();
        chat_config.chat.daemon.token = TOKEN.to_string();
        let security = crate::runtime::bootstrap::build_security_policy(&Config::default());
        DaemonMessageSendTool::from_config(&chat_config, security)
    }

    // ── Evidence 1: a chat-side send reaches the named channel ──────────────

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn a_chat_send_reaches_the_named_channel_end_to_end() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(false);
        let _publication = published(&channel);
        let config = scoped_config(workspace.path(), &[&format!("{CHANNEL}:*")], None);
        let (base_url, _port, server) = serve(test_app_state(config.clone())).await;

        let result = chat_tool(&base_url, &config)
            .execute(serde_json::json!({
                "action": "send",
                "channel": CHANNEL,
                "target": RECIPIENT,
                "message": "hello from chat",
            }))
            .await
            .expect("test: the tool call must complete");

        assert!(result.success, "test: send failed: {:?}", result.error);
        assert_eq!(
            channel.deliveries().await,
            vec![(RECIPIENT.to_string(), "hello from chat".to_string())],
            "the named channel must actually receive the message"
        );
        server.abort();
    }

    // ── Evidence 2: authorization is the server's, and cannot be skipped ────

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn a_matching_rule_is_what_permits_the_send() {
        // Control for the test above: the same request with a rule the operator
        // plane genuinely matches goes through, so the refusal there is the
        // identity check and not an unconditional deny.
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(false);
        let _publication = published(&channel);
        let config = scoped_config(workspace.path(), &[&format!("{CHANNEL}:{RECIPIENT}")], None);
        let (base_url, _port, server) = serve(test_app_state(config)).await;

        let (status, body) = post_raw(
            &base_url,
            CHANNEL,
            Some(TOKEN),
            serde_json::json!({"recipient": RECIPIENT, "message": "permitted"}),
        )
        .await;

        assert_eq!(status, 200, "test: body was {body}");
        assert_eq!(
            channel.deliveries().await,
            vec![(RECIPIENT.to_string(), "permitted".to_string())]
        );
        server.abort();
    }

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn an_unauthenticated_send_never_reaches_a_channel() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(false);
        let _publication = published(&channel);
        let config = scoped_config(workspace.path(), &[&format!("{CHANNEL}:*")], None);
        let (base_url, _port, server) = serve(test_app_state(config)).await;

        let (status, _body) = post_raw(
            &base_url,
            CHANNEL,
            None,
            serde_json::json!({"recipient": RECIPIENT, "message": "unauthenticated"}),
        )
        .await;

        assert_eq!(status, 401);
        assert!(channel.deliveries().await.is_empty(), "expected an empty value");
        server.abort();
    }

    // ── Evidence 3: all three gates hold on the HTTP path ───────────────────

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn an_unknown_channel_is_refused_and_lists_the_addressable_ones() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(false);
        let _publication = published(&channel);
        let config = scoped_config(workspace.path(), &["*"], None);
        let (base_url, _port, server) = serve(test_app_state(config)).await;

        let (status, body) = post_raw(
            &base_url,
            "carrier-pigeon",
            Some(TOKEN),
            serde_json::json!({"recipient": RECIPIENT, "message": "nowhere"}),
        )
        .await;

        assert_eq!(status, 404, "test: body was {body}");
        assert!(
            body.contains("Unknown channel 'carrier-pigeon'"),
            "test: body was {body}"
        );
        assert!(body.contains("Available channels:"), "test: body was {body}");
        assert!(body.contains(CHANNEL), "test: body was {body}");
        assert!(channel.deliveries().await.is_empty(), "expected an empty value");
        server.abort();
    }

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn a_media_marker_is_refused_even_when_the_recipient_is_permitted() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(false);
        let _publication = published(&channel);
        let config = scoped_config(workspace.path(), &[&format!("{CHANNEL}:*")], None);
        let (base_url, _port, server) = serve(test_app_state(config)).await;

        let (status, body) = post_raw(
            &base_url,
            CHANNEL,
            Some(TOKEN),
            serde_json::json!({"recipient": RECIPIENT, "message": "look [IMAGE:/tmp/cat.png]"}),
        )
        .await;

        assert_eq!(status, 400, "test: body was {body}");
        assert!(body.contains("text-only"), "test: body was {body}");
        assert!(body.contains("[IMAGE:]"), "test: body was {body}");
        assert!(channel.deliveries().await.is_empty(), "expected an empty value");
        server.abort();
    }

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn as_voice_is_refused_rather_than_silently_downgraded() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(false);
        let _publication = published(&channel);
        let config = scoped_config(workspace.path(), &[&format!("{CHANNEL}:*")], None);
        let (base_url, _port, server) = serve(test_app_state(config.clone())).await;

        let (status, body) = post_raw(
            &base_url,
            CHANNEL,
            Some(TOKEN),
            serde_json::json!({"recipient": RECIPIENT, "message": "read this aloud", "as_voice": true}),
        )
        .await;

        assert_eq!(status, 400, "test: body was {body}");
        assert!(body.contains("as_voice"), "test: body was {body}");
        assert!(channel.deliveries().await.is_empty(), "no downgraded text may go out");

        // The chat tool forwards `as_voice` rather than dropping it, so the
        // model is told, not quietly served something else.
        let result = chat_tool(&base_url, &config)
            .execute(serde_json::json!({
                "action": "send",
                "channel": CHANNEL,
                "target": RECIPIENT,
                "message": "read this aloud",
                "as_voice": true,
            }))
            .await
            .expect("test: the tool call must complete");
        assert!(!result.success);
        assert!(
            result.error.as_deref().is_some_and(|error| error.contains("as_voice")),
            "test: {:?}",
            result.error
        );
        assert!(channel.deliveries().await.is_empty(), "expected an empty value");
        server.abort();
    }

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn an_unknown_channel_outranks_a_policy_refusal() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(false);
        let _publication = published(&channel);
        let config = scoped_config(workspace.path(), &[], None);
        let (base_url, _port, server) = serve(test_app_state(config)).await;

        let (status, body) = post_raw(
            &base_url,
            "carrier-pigeon",
            Some(TOKEN),
            serde_json::json!({"recipient": RECIPIENT, "message": "nowhere"}),
        )
        .await;

        assert_eq!(status, 404, "test: body was {body}");
        assert!(
            body.contains("Unknown channel 'carrier-pigeon'"),
            "test: body was {body}"
        );
        server.abort();
    }

    // ── Boundary and failure reporting ──────────────────────────────────────

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn a_channel_failure_is_reported_as_an_upstream_error() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(true);
        let _publication = published(&channel);
        let config = scoped_config(workspace.path(), &[&format!("{CHANNEL}:*")], None);
        let (base_url, _port, server) = serve(test_app_state(config)).await;

        let (status, body) = post_raw(
            &base_url,
            CHANNEL,
            Some(TOKEN),
            serde_json::json!({"recipient": RECIPIENT, "message": "will not land"}),
        )
        .await;

        assert_eq!(status, 502, "test: body was {body}");
        assert!(body.contains("the fake channel is down"), "test: body was {body}");
        server.abort();
    }

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn empty_and_oversized_fields_are_refused_at_the_boundary() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(false);
        let _publication = published(&channel);
        let config = scoped_config(workspace.path(), &["*"], None);
        let (base_url, _port, server) = serve(test_app_state(config)).await;

        for (body, expected) in [
            (serde_json::json!({"recipient": "  ", "message": "x"}), "recipient"),
            (serde_json::json!({"recipient": RECIPIENT, "message": " "}), "message"),
            (
                serde_json::json!({"recipient": "r".repeat(MAX_RECIPIENT_LEN + 1), "message": "x"}),
                "recipient",
            ),
            (
                serde_json::json!({"recipient": RECIPIENT, "message": "m".repeat(MAX_MESSAGE_LEN + 1)}),
                "message",
            ),
        ] {
            let (status, response) = post_raw(&base_url, CHANNEL, Some(TOKEN), body).await;
            assert_eq!(status, 400, "test: response was {response}");
            assert!(response.contains(expected), "test: response was {response}");
        }

        let (status, response) = post_raw(
            &base_url,
            &"c".repeat(MAX_CHANNEL_NAME_LEN + 1),
            Some(TOKEN),
            serde_json::json!({"recipient": RECIPIENT, "message": "x"}),
        )
        .await;
        assert_eq!(status, 400, "test: response was {response}");
        assert!(channel.deliveries().await.is_empty(), "expected an empty value");
        server.abort();
    }

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn read_only_autonomy_blocks_the_endpoint() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(false);
        let _publication = published(&channel);
        let mut config = scoped_config(workspace.path(), &["*"], None);
        config.autonomy.level = AutonomyLevel::ReadOnly;
        let (base_url, _port, server) = serve(test_app_state(config)).await;

        let (status, _body) = post_raw(
            &base_url,
            CHANNEL,
            Some(TOKEN),
            serde_json::json!({"recipient": RECIPIENT, "message": "blocked"}),
        )
        .await;

        assert_eq!(status, 403);
        assert!(channel.deliveries().await.is_empty(), "expected an empty value");
        server.abort();
    }

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn the_operator_plane_is_not_itself_addressable() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = RecordingChannel::new(false);
        let _publication = published(&channel);
        let config = scoped_config(workspace.path(), &["*"], None);
        let (base_url, _port, server) = serve(test_app_state(config)).await;

        let (status, body) = post_raw(
            &base_url,
            OPERATOR_PLANE_CHANNEL,
            Some(TOKEN),
            serde_json::json!({"recipient": RECIPIENT, "message": "nowhere"}),
        )
        .await;

        assert_eq!(status, 404, "test: body was {body}");
        server.abort();
    }

    // ── Evidence: a send the destination never answers is seen, and endable ──

    /// Channel that takes the message and then never answers.
    ///
    /// This is not a contrived shape: it is every peer that completes a TCP
    /// handshake and then stops — a wedged local bridge, a platform holding the
    /// connection open, a proxy that never replies. Nothing in this runtime
    /// expires, so the send waits forever, which is exactly the state an
    /// operator has to be able to see and end.
    struct WedgingChannel {
        entered: Arc<AtomicBool>,
        /// Set by a drop guard *inside* `send`, so "the kill really stopped it"
        /// is observed at the channel rather than inferred from the 409.
        abandoned: Arc<AtomicBool>,
        /// Only ever set if the send runs to completion, which it cannot here.
        completed: Arc<AtomicBool>,
    }

    /// Records that the send future was dropped mid-flight.
    struct AbandonedMidSend(Arc<AtomicBool>);

    impl Drop for AbandonedMidSend {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    impl WedgingChannel {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                entered: Arc::new(AtomicBool::new(false)),
                abandoned: Arc::new(AtomicBool::new(false)),
                completed: Arc::new(AtomicBool::new(false)),
            })
        }
    }

    #[async_trait]
    impl Channel for WedgingChannel {
        fn name(&self) -> &str {
            CHANNEL
        }

        async fn send(&self, _message: &SendMessage) -> anyhow::Result<()> {
            let _abandoned = AbandonedMidSend(Arc::clone(&self.abandoned));
            self.entered.store(true, Ordering::SeqCst);
            // No timeout, on purpose: an operator kill is the only way out.
            std::future::pending::<()>().await;
            self.completed.store(true, Ordering::SeqCst);
            Ok(())
        }

        async fn listen(&self, _tx: tokio::sync::mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
            Ok(())
        }

        fn capabilities(&self) -> ChannelCapabilities {
            ChannelCapabilities::default()
        }
    }

    fn publish_wedging(channel: &Arc<WedgingChannel>) -> outbound_registry::OutboundChannelsPublication {
        let mut registry: HashMap<String, Arc<dyn Channel>> = HashMap::new();
        registry.insert(CHANNEL.to_string(), Arc::clone(channel) as Arc<dyn Channel>);
        outbound_registry::publish(Arc::new(registry))
    }

    /// The registry row this endpoint registers for one in-flight send.
    fn outbound_row() -> Option<crate::runtime::registry::WorkSnapshot> {
        let needle = format!("channel_send → {CHANNEL} ");
        crate::runtime::registry::snapshot_all()
            .into_iter()
            .find(|snapshot| snapshot.name.starts_with(&needle))
    }

    async fn await_outbound_row() -> crate::runtime::registry::WorkSnapshot {
        for _ in 0..400 {
            if let Some(row) = outbound_row() {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("test: an in-flight outbound send never appeared in the work registry");
    }

    /// The blind spot this registration closes, end to end over the real route.
    ///
    /// A send whose destination never answers used to be invisible everywhere
    /// at once — no turn, no job, no tool-executor row — while the HTTP caller
    /// hung and no clock existed to end either side. Both halves are asserted
    /// here, because either alone is worthless: the row has to be *listed*
    /// (nothing can be aimed at what is not shown) and the kill has to reach
    /// the channel (retiring a row while the socket stays busy would be a
    /// visible lie rather than an invisible hang).
    ///
    /// MUTATION GUARD: delete the `register_tool_call` in `post_channel_send`
    /// and the listing assertion fails; delete the `select!` on the token and
    /// the kill no longer reaches the channel.
    #[tokio::test]
    #[serial(outbound_channels)]
    async fn a_wedged_outbound_send_is_listed_and_a_kill_really_stops_it() {
        let workspace = TempDir::new().expect("test: workspace");
        let channel = WedgingChannel::new();
        let _publication = publish_wedging(&channel);
        let config = scoped_config(workspace.path(), &[&format!("{CHANNEL}:*")], None);
        let (base_url, _port, server) = serve(test_app_state(config)).await;

        let caller = tokio::spawn(async move {
            post_raw(
                &base_url,
                CHANNEL,
                Some(TOKEN),
                serde_json::json!({"recipient": RECIPIENT, "message": "into the void"}),
            )
            .await
        });

        // Visible: the row exists while the send is parked in the channel.
        let row = await_outbound_row().await;
        assert!(
            channel.entered.load(Ordering::SeqCst),
            "test: the channel must actually be holding the send"
        );
        assert!(
            row.name
                .contains(&crate::security::op_id::ref_for_channel_recipient(CHANNEL, RECIPIENT)),
            "test: the row must say which send is parked, got: {}",
            row.name
        );
        assert!(
            row.run_id.is_none(),
            "test: this send belongs to no run, so it must not borrow a run id a kill could be aimed at"
        );

        // Endable: the address an operator reads out of the listing ends it.
        let killed = crate::runtime::registry::kill(row.id, true).await;
        assert!(
            killed.iter().any(|result| result.id == row.id
                && matches!(
                    result.outcome,
                    crate::runtime::registry::KillOutcome::Killed | crate::runtime::registry::KillOutcome::Requested
                )),
            "test: the kill must reach the send, got: {killed:?}"
        );

        // Bounded here and nowhere else: production has no clock, but a test
        // that hangs forever reports nothing. Exceeding this means the kill did
        // not reach the channel and the caller is still waiting on a send that
        // was reported ended — which is the failure worth naming.
        let (status, body) = tokio::time::timeout(Duration::from_secs(30), caller)
            .await
            .expect("test: the kill did not reach the channel; the caller is still waiting on the send")
            .expect("test: the caller task must finish");
        assert_eq!(status, 409, "test: body was {body}");
        assert!(body.contains("ended by an operator"), "test: body was {body}");
        assert!(
            body.contains("unknown"),
            "test: an interrupted send must not claim it was or was not delivered, body was {body}"
        );

        // The send really stopped: the channel's future was dropped mid-flight
        // and never completed.
        assert!(
            channel.abandoned.load(Ordering::SeqCst),
            "test: the channel's send future must have been dropped, not left running"
        );
        assert!(
            !channel.completed.load(Ordering::SeqCst),
            "test: a killed send must not go on to complete"
        );
        assert!(
            outbound_row().is_none(),
            "test: the row must be gone once the send is over"
        );

        server.abort();
    }

    /// The registry row and the refusal must name one recipient the same way.
    ///
    /// Being *visible* was bought at the price of being *readable*: the row this
    /// endpoint registers is handed out verbatim by `GET /api/runtime/tasks`,
    /// so whatever it names, the operator plane distributes. The refusal path
    /// for the very same send has always fingerprinted the recipient, and a row
    /// that spelled it out would have made one address plaintext in one place
    /// and redacted in the other — the same recipient, two answers, and the
    /// plaintext one on the surface with the wider reach.
    ///
    /// So the assertion is not "the row looks redacted" but "both sites agree",
    /// and it is written as a comparison against the refusal's own output rather
    /// than against a hard-coded digest: a second hand-rolled truncation that
    /// merely *looked* redacted is precisely how the two drifted apart, and only
    /// sharing the function keeps them together. The channel name stays legible
    /// in both — it is not sensitive, and it is what makes the row useful.
    ///
    /// MUTATION GUARD: interpolate `recipient` into `work_name` instead of its
    /// `ref_for_channel_recipient` and both halves below fail.
    #[tokio::test]
    #[serial(outbound_channels)]
    async fn a_registered_send_names_the_channel_but_fingerprints_the_recipient() {
        // Half one: what the refusal says about this recipient, taken from the
        // live route rather than assumed.
        let denied_workspace = TempDir::new().expect("test: workspace");
        let recorder = RecordingChannel::new(false);
        let denied_publication = published(&recorder);
        let mut denied_config = scoped_config(denied_workspace.path(), &[], None);
        denied_config.autonomy.scopes.rules = vec![ScopeRule {
            send_deny: vec![format!("{CHANNEL}:{RECIPIENT}")],
            ..ScopeRule::default()
        }];
        let (denied_url, _denied_port, denied_server) = serve(test_app_state(denied_config)).await;
        let (denied_status, refusal_body) = post_raw(
            &denied_url,
            CHANNEL,
            Some(TOKEN),
            serde_json::json!({"recipient": RECIPIENT, "message": "should not arrive"}),
        )
        .await;
        assert_eq!(denied_status, 403, "test: body was {refusal_body}");
        denied_server.abort();
        drop(denied_publication);

        // Half two: what the registry row says about the same recipient, while
        // a send to it is parked in the channel.
        let workspace = TempDir::new().expect("test: workspace");
        let channel = WedgingChannel::new();
        let _publication = publish_wedging(&channel);
        let config = scoped_config(workspace.path(), &[&format!("{CHANNEL}:*")], None);
        let (base_url, _port, server) = serve(test_app_state(config)).await;
        let caller = tokio::spawn(async move {
            post_raw(
                &base_url,
                CHANNEL,
                Some(TOKEN),
                serde_json::json!({"recipient": RECIPIENT, "message": "into the void"}),
            )
            .await
        });
        let row = await_outbound_row().await;

        // Not the plaintext address, in the row an unpaired reader can list.
        assert!(
            !row.name.contains(RECIPIENT),
            "test: the registry row must not carry the plaintext recipient, got: {}",
            row.name
        );
        // Still the channel, in the clear: a row that cannot say where the send
        // is going is not worth listing.
        assert!(
            row.name.contains(CHANNEL),
            "test: the row must still name the destination channel, got: {}",
            row.name
        );
        // And the *same* fingerprint the refusal used, which is the whole claim.
        let fingerprint = crate::security::op_id::ref_for_channel_recipient(CHANNEL, RECIPIENT);
        assert!(
            refusal_body.contains(&fingerprint),
            "test: the refusal must identify the recipient by fingerprint, body was {refusal_body}"
        );
        assert!(
            row.name.contains(&fingerprint),
            "test: the row must use the refusal's own fingerprint, got: {}",
            row.name
        );

        let killed = crate::runtime::registry::kill(row.id, true).await;
        assert!(!killed.is_empty(), "test: the parked send must be killable");
        let _ = tokio::time::timeout(Duration::from_secs(30), caller).await;
        server.abort();
    }

    #[tokio::test]
    #[serial(outbound_channels)]
    async fn channels_status_unifies_live_awareness_and_outbound_send_emits_correlated_flow() {
        use crate::config::{DelegateAgentConfig, TelegramConfig};
        use crate::observability::awareness::{
            AckStatus, AwarenessCallerScope, AwarenessEntityScope, AwarenessHub, AwarenessPublishInput,
            ChannelConnectionState, ChannelStateSnapshot, DeliveryAckKind, FlowTerminalOutcome, MessageFlowStage,
            RedactedOperationalState, ServerAwarenessFrame,
        };

        let workspace = TempDir::new().expect("test: workspace");
        let recorder = RecordingChannel::new(false);
        let _publication = published(&recorder);
        let mut config = scoped_config(workspace.path(), &[&format!("{CHANNEL}:*")], None);
        config.channels_config.telegram = Some(
            serde_json::from_value::<TelegramConfig>(serde_json::json!({
                "bot_token": "test-bot-token",
                "allowed_users": ["*"],
            }))
            .expect("test: deserialize TelegramConfig"),
        );
        let rf_acc = "rf-channels-api-acc-99";
        let rf_hash = crate::security::ramflux_aead::id_hash(rf_acc);
        let ops_agent_cfg: DelegateAgentConfig = serde_json::from_value(serde_json::json!({
            "provider": "openrouter",
            "model": "test-model",
            "enabled": true,
            "rf_account_id": rf_acc,
        }))
        .expect("test: deserialize DelegateAgentConfig");
        config.agents.insert("ops_agent".to_owned(), ops_agent_cfg);
        let ws_id = config.workspace_id().into_owned();

        // Seed live Ramflux channel state in AwarenessHub::global().
        let hub = AwarenessHub::global();
        let now_ms = chrono::Utc::now().timestamp_millis();
        hub.publish(AwarenessPublishInput::new(
            "ramflux",
            format!("channel:ramflux:{rf_hash}"),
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
                last_ok_at_ms: Some(now_ms),
                last_inbound_ms_ago: None,
                last_outbound_ms_ago: None,
                outbox_pending: Some(2),
                in_flight_turns: 1,
                restart_count: 3,
                detail: Some("bridge_lost; outbox_pending=2".to_owned()),
            }),
        ));

        let caller = AwarenessCallerScope::tier1_owner(ws_id, "api:install:chan-api-test");
        let mut sub = hub.snapshot_and_subscribe(&caller, None).expect("test: subscribe");
        let _ = sub.try_recv();

        let (base_url, _port, server) = serve(test_app_state(config)).await;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("test: client");

        // 1. Default GET /api/channels includes configured telegram + configured/live ramflux:<hash>, omitting unconfigured discord.
        let resp = client
            .get(format!("{base_url}/api/channels"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .expect("test: GET /api/channels");
        assert_eq!(resp.status().as_u16(), 200);
        let body_json: serde_json::Value = resp.json().await.expect("test: json");
        let rows = body_json
            .get("channels")
            .and_then(serde_json::Value::as_array)
            .expect("test: channels array");
        assert!(
            rows.iter().any(|r| {
                r.get("name").and_then(serde_json::Value::as_str) == Some("telegram")
                    && r.get("status").and_then(serde_json::Value::as_str) == Some("configured")
                    && r.get("enabled").and_then(serde_json::Value::as_bool) == Some(true)
            }),
            "expected configured telegram row in {rows:?}"
        );
        let rf_name = format!("ramflux:{rf_hash}");
        let rf_row = rows
            .iter()
            .find(|r| r.get("name").and_then(serde_json::Value::as_str) == Some(rf_name.as_str()))
            .expect("expected live ramflux row in GET /api/channels");
        assert_eq!(rf_row.get("type").and_then(serde_json::Value::as_str), Some("ramflux"));
        assert_eq!(
            rf_row.get("status").and_then(serde_json::Value::as_str),
            Some("configured")
        );
        assert_eq!(
            rf_row.get("connection_state").and_then(serde_json::Value::as_str),
            Some("reconnecting")
        );
        assert_eq!(
            rf_row.get("bound_agent").and_then(serde_json::Value::as_str),
            Some("ops_agent")
        );
        assert_eq!(
            rf_row.get("outbox_pending").and_then(serde_json::Value::as_u64),
            Some(2)
        );
        assert_eq!(
            rf_row.get("in_flight_turns").and_then(serde_json::Value::as_u64),
            Some(1)
        );
        assert_eq!(
            rf_row
                .get("delivery_ack_supported")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            rf_row
                .get("recipient_read_supported")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert!(
            !rows
                .iter()
                .any(|r| r.get("name").and_then(serde_json::Value::as_str) == Some("discord")),
            "default GET /api/channels must omit unconfigured channels for backward compatibility"
        );

        // 2. GET /api/channels?all=true surfaces unconfigured channels explicitly as `unconfigured`.
        let all_resp = client
            .get(format!("{base_url}/api/channels?all=true"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .expect("test: GET /api/channels?all=true");
        assert_eq!(all_resp.status().as_u16(), 200);
        let all_json: serde_json::Value = all_resp.json().await.expect("test: all json");
        let all_rows = all_json
            .get("channels")
            .and_then(serde_json::Value::as_array)
            .expect("test: all channels array");
        let discord_row = all_rows
            .iter()
            .find(|r| r.get("name").and_then(serde_json::Value::as_str) == Some("discord"))
            .expect("expected unconfigured discord row with ?all=true");
        assert_eq!(
            discord_row.get("enabled").and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            discord_row.get("status").and_then(serde_json::Value::as_str),
            Some("unconfigured")
        );
        assert_eq!(
            discord_row.get("connection_state").and_then(serde_json::Value::as_str),
            Some("unconfigured")
        );

        // 3. POST /api/channels/{name}/send emits correlated OutboundSubmitted -> DeliveryAck(TransportAccepted) -> Completed without PII/body leak!
        let secret_send_body = "SECRET_OPERATOR_OUTBOUND_BODY_6655";
        let raw_recipient = "+15559876543";
        let (send_status, _send_body) = post_raw(
            &base_url,
            CHANNEL,
            Some(TOKEN),
            serde_json::json!({"recipient": raw_recipient, "message": secret_send_body}),
        )
        .await;
        assert_eq!(send_status, 200);

        let expected_fp = crate::security::op_id::ref_for_channel_recipient(CHANNEL, raw_recipient);
        let mut stages = Vec::new();
        let mut envelopes = Vec::new();
        while let Some(frame) = sub.try_recv() {
            if let ServerAwarenessFrame::Event { envelope } = frame {
                if let RedactedOperationalState::MessageFlow(flow) = &envelope.redacted_state
                    && flow.channel.as_ref() == CHANNEL
                    && flow.peer_fingerprint.as_ref() == expected_fp
                {
                    assert_eq!(flow.recipient_read, AckStatus::Unknown);
                    stages.push(flow.stage.clone());
                }
                envelopes.push(envelope);
            }
        }
        for expected in [
            MessageFlowStage::OutboundSubmitted,
            MessageFlowStage::DeliveryAck {
                kind: DeliveryAckKind::TransportAccepted,
            },
            MessageFlowStage::TerminalOutcome {
                outcome: FlowTerminalOutcome::Completed,
            },
        ] {
            assert!(
                stages.contains(&expected),
                "missing operator send stage {expected:?} in {stages:?}"
            );
        }
        let dumped = serde_json::to_string(&envelopes).expect("test: serialize envelopes");
        assert!(!dumped.contains(raw_recipient));
        assert!(!dumped.contains(secret_send_body));

        server.abort();
    }
}
