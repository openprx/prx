//! Inbound bridge methods.
//!
//! `bridge.hello` and `bridge.ping` maintain the session. Messages, surface
//! actions, and task events are handed to the rich listener. Control events
//! cancel or pause turns. Approval decisions complete waiters and are never
//! inferred from chat text. Message bodies are not logged.

use super::Inner;
use super::protocol::{
    self, ApprovalDecisionParams, BridgeHello, BridgeHelloAck, ControlParams, Envelope, HelloAuthorization,
    InboundMessageParams, MessageDeletedParams, RpcErrorBody, SurfaceActionParams, TaskEventParams, TurnCancelParams,
};
use super::socket::unix_ms;
use crate::channels::rich::{
    ChatRoomKind, ControlInbound, ControlKind, MessageDeletedInbound, RichInbound, RichMessage, SenderKind,
    SurfaceActionInbound, TaskEventInbound,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

#[derive(Debug, thiserror::Error)]
pub enum InboundError {
    #[error("bridge hello is required")]
    HelloRequired,
    #[error("account is paused")]
    Paused,
    #[error("protocol version {0} is not supported")]
    Version(String),
    #[error("unknown bridge method {0}")]
    UnknownMethod(String),
    #[error(transparent)]
    BadParams(#[from] serde_json::Error),
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    TurnId(String),
    #[error("memory capability unsupported")]
    Unsupported,
    #[error("not authorized")]
    NotAuthorized,
    /// A param that fails its integrity check, with the reason.
    #[error("{0}")]
    InvalidParam(String),
    /// The connection's first `bridge.hello` was refused with `-32003` and
    /// the answer is written: the connection closes, so a new one can
    /// handshake.
    #[error("bridge hello refused: {0}")]
    HelloRefused(String),
}

/// Handle one frame from the agent-host.
///
/// # Errors
///
/// Returns [`InboundError`] when the frame is not valid JSON-RPC or the
/// method is rejected. A response has already been written for requests.
pub async fn on_frame(inner: &std::sync::Arc<Inner>, bytes: &[u8]) -> Result<(), InboundError> {
    let envelope = match inner.rpc.parse(bytes) {
        Ok(envelope) => envelope,
        Err(error) => {
            let code = protocol::parse_error_code(&error);
            inner.rpc.emit_null_error(code, &error.to_string()).await;
            return Err(InboundError::Failed(error.to_string()));
        }
    };
    match envelope {
        Envelope::Response { id, body } => {
            inner.rpc.complete(&id, body);
            super::awareness::sync_bridge_state(inner, super::awareness::BridgeStateHint::TurnOrOutboxChanged);
            Ok(())
        }
        Envelope::Notification { method, params } => {
            if needs_background_control(&method, &params) {
                let inner = std::sync::Arc::clone(inner);
                tokio::spawn(async move {
                    if let Err(error) = dispatch(&inner, &method, &params).await {
                        tracing::warn!(
                            account = %inner_account_hash(&inner),
                            %error,
                            "ramflux control failed"
                        );
                    }
                });
                return Ok(());
            }
            let _ = dispatch(inner, &method, &params).await?;
            if resumes_waiting(&method, &params) {
                super::waiting::resume_waiting(inner).await;
            }
            Ok(())
        }
        Envelope::Request { id, method, params } => {
            if needs_background_control(&method, &params) {
                let inner = std::sync::Arc::clone(inner);
                tokio::spawn(async move {
                    match dispatch(&inner, &method, &params).await {
                        Ok(result) => {
                            let _ = inner.rpc.respond(&id, &result).await;
                        }
                        Err(error) => {
                            let _ = inner.rpc.respond_error(&id, &error_body(&error)).await;
                        }
                    }
                });
                return Ok(());
            }
            if method == protocol::METHOD_INBOUND_DELETED {
                if let Err(error) = schedule_delete(inner, id.clone(), &params) {
                    let _ = inner.rpc.respond_error(&id, &error_body(&error)).await;
                    return Err(error);
                }
                return Ok(());
            }
            if method == protocol::METHOD_INBOUND_MESSAGE || method == protocol::METHOD_INBOUND_SURFACE {
                let checked = if method == protocol::METHOD_INBOUND_MESSAGE {
                    parse::<InboundMessageParams>(&params).and_then(|message| {
                        validate_inbound_message_ids(&message)?;
                        inner
                            .rpc
                            .turn_ids
                            .check_message(
                                &message.conversation_id,
                                &message.message_id,
                                message.turn_id.as_deref(),
                                |run| inner.rpc.has_pending(run),
                            )
                            .map(|_| ())
                            .map_err(InboundError::TurnId)
                    })
                } else {
                    parse::<SurfaceActionParams>(&params).and_then(|action| {
                        protocol::validate_conversation_id("conversation_id", &action.conversation_id)
                            .map_err(InboundError::InvalidParam)?;
                        protocol::validate_bridge_id("sender.principal_id", &action.sender.principal_id)
                            .map_err(InboundError::InvalidParam)?;
                        super::turn_ids::TurnIds::validate(action.turn_id.as_deref()).map_err(InboundError::TurnId)
                    })
                };
                if let Err(error) = checked {
                    let _ = inner.rpc.respond_error(&id, &error_body(&error)).await;
                    return Err(error);
                }
            }
            if let Some(cached) = protocol::idempotency_key(&params).and_then(|key| inner.rpc.cached(&key)) {
                inner
                    .rpc
                    .respond(&id, &cached)
                    .await
                    .map_err(|error| InboundError::Failed(error.to_string()))?;
                return Ok(());
            }
            match dispatch(inner, &method, &params).await {
                Ok(result) => {
                    if let Some(key) = protocol::idempotency_key(&params) {
                        inner.rpc.remember(key, result.clone());
                    }
                    inner
                        .rpc
                        .respond(&id, &result)
                        .await
                        .map_err(|error| InboundError::Failed(error.to_string()))?;
                    if method == protocol::METHOD_HELLO {
                        inner.flush_durable_replay().await;
                        // The answers to these statuses arrive on this reader,
                        // and a request has no deadline: wait for them off it.
                        let lost = std::sync::Arc::clone(inner);
                        tokio::spawn(async move { lost.flush_lost_status().await });
                    }
                    if resumes_waiting(&method, &params) {
                        super::waiting::resume_waiting(inner).await;
                    }
                    Ok(())
                }
                Err(error) => {
                    let body = error_body(&error);
                    let _ = inner.rpc.respond_error(&id, &body).await;
                    // A connection whose hello was refused holds no session;
                    // keeping it would hold the account's one connection.
                    if method == protocol::METHOD_HELLO
                        && body.code == HELLO_REFUSED
                        && !inner.hello_done.load(Ordering::Acquire)
                    {
                        return Err(InboundError::HelloRefused(error.to_string()));
                    }
                    Err(error)
                }
            }
        }
    }
}

/// Bridge error code of a refused hello (version, account).
const HELLO_REFUSED: i64 = -32003;

/// Stored waiting turns start again once the account is bound and running:
/// after `bridge.hello` and after `agent_online`. Both run on the reader
/// before its next frame.
fn resumes_waiting(method: &str, params: &Value) -> bool {
    method == protocol::METHOD_HELLO
        || (method == protocol::METHOD_INBOUND_CONTROL
            && params.get("kind").and_then(Value::as_str) == Some("agent_online"))
}

fn needs_background_control(method: &str, params: &Value) -> bool {
    method == protocol::METHOD_INBOUND_CONTROL
        && matches!(
            params.get("kind").and_then(Value::as_str),
            Some("agent_revoked" | "agent_removed")
        )
}

async fn dispatch(inner: &std::sync::Arc<Inner>, method: &str, params: &Value) -> Result<Value, InboundError> {
    if method != protocol::METHOD_HELLO && !inner.hello_done.load(Ordering::Acquire) {
        let readd = method == protocol::METHOD_INBOUND_CONTROL
            && params.get("kind").and_then(Value::as_str) == Some("agent_added");
        if !readd {
            return Err(InboundError::HelloRequired);
        }
    }
    match method {
        protocol::METHOD_HELLO => {
            let ack = on_hello(inner, params)?;
            // Unacknowledged reply files go into this connection's object_dir
            // before anything is replayed.
            super::object_ref::restore_pending(inner).await;
            Ok(ack)
        }
        protocol::METHOD_PING => on_ping(inner),
        protocol::METHOD_INBOUND_MESSAGE => on_message(inner, params).await,
        protocol::METHOD_INBOUND_SURFACE => on_surface(inner, params).await,
        protocol::METHOD_INBOUND_TASK => on_task(inner, params).await,
        protocol::METHOD_INBOUND_CONTROL => on_control(inner, params).await,
        protocol::METHOD_INBOUND_DELETED => Err(InboundError::Failed(
            "message delete is scheduled off the reader".to_string(),
        )),
        protocol::METHOD_APPROVAL_DECISION => on_decision(inner, params),
        protocol::METHOD_TURN_CANCEL => on_cancel(inner, params),
        other => Err(InboundError::UnknownMethod(other.to_string())),
    }
}

fn on_hello(inner: &Inner, params: &Value) -> Result<Value, InboundError> {
    let hello: BridgeHello = parse(params)?;
    if hello.protocol_version != protocol::PROTOCOL_VERSION {
        return Err(InboundError::Version(hello.protocol_version));
    }
    if hello.agent_account_id.is_empty() {
        return Err(InboundError::Failed("agent_account_id is empty".to_string()));
    }
    let object_dir = hello
        .object_dir
        .as_deref()
        .map(super::object_ref::validate_dir)
        .transpose()
        .map_err(InboundError::InvalidParam)?;
    if inner
        .account_id
        .lock()
        .as_ref()
        .is_some_and(|account| account != &hello.agent_account_id)
    {
        return Err(InboundError::NotAuthorized);
    }
    if super::accounts::is_account_removed(&inner.store, &hello.agent_account_id) {
        // Remember the identified account so the authenticated socket peer can
        // deliver agent_added before a successful hello after a restart.
        inner.set_account(&hello.agent_account_id);
        return Err(InboundError::NotAuthorized);
    }
    if let Err(error) = inner.crypto.unlock(&hello.agent_account_id) {
        if super::accounts::is_account_removed(&inner.store, &hello.agent_account_id) {
            return Err(InboundError::NotAuthorized);
        }
        return Err(InboundError::Failed(error.to_string()));
    }
    let authorization = hello.authorization.unwrap_or(HelloAuthorization::Full);
    inner.auth.set_hello(authorization);
    inner.auth.set_provider_waiting(
        hello
            .capabilities
            .iter()
            .any(|capability| capability == protocol::CAPABILITY_PROVIDER_WAITING),
    );
    inner.auth.set_attachment_refused(
        hello
            .capabilities
            .iter()
            .any(|capability| capability == protocol::CAPABILITY_ATTACHMENT_REFUSED),
    );
    inner.auth.set_unsolicited_turn(
        hello
            .capabilities
            .iter()
            .any(|capability| capability == protocol::CAPABILITY_UNSOLICITED_TURN),
    );
    inner.auth.set_group_roster(
        hello
            .capabilities
            .iter()
            .any(|capability| capability == protocol::CAP_BRIDGE_GROUP_ROSTER_V1),
    );
    inner.auth.set_reply_mentions(
        hello
            .capabilities
            .iter()
            .any(|capability| capability == protocol::CAP_BRIDGE_REPLY_MENTIONS_V1),
    );
    inner.clear_group_rosters();
    inner.set_account(&hello.agent_account_id);
    let persona = inner.bound_persona.clone();
    let prompt_bytes = persona.system_prompt.as_ref().map(String::len).unwrap_or(0);
    let model = persona.model.clone();
    let provider = persona.provider.clone();
    tracing::info!(
        account = %account_hash(&hello.agent_account_id),
        account_len = hello.agent_account_id.len(),
        authorization = authorization.as_str(),
        effective = inner.auth.effective().as_str(),
        prompt_bytes,
        model = %crate::security::redaction::redact_provider_text(model.as_deref().unwrap_or("")),
        provider = %crate::security::redaction::redact_provider_text(provider.as_deref().unwrap_or("")),
        "ramflux bridge hello"
    );
    *inner.persona.lock() = Some(persona);
    *inner.object_dir.lock() = object_dir;
    inner.hello_done.store(true, Ordering::Release);
    inner.paused.store(false, Ordering::Release);
    super::awareness::sync_bridge_state(inner, super::awareness::BridgeStateHint::HelloOk);
    let ack = BridgeHelloAck {
        ok: true,
        prx_version: env!("CARGO_PKG_VERSION").to_string(),
        effective_autonomy: inner.auth.effective().as_str().to_string(),
        capabilities: protocol::BRIDGE_CAPABILITIES
            .iter()
            .map(|capability| (*capability).to_owned())
            .collect(),
    };
    serde_json::to_value(ack).map_err(InboundError::BadParams)
}

fn on_ping(inner: &Inner) -> Result<Value, InboundError> {
    inner.note_ping(unix_ms());
    super::awareness::sync_bridge_state(inner, super::awareness::BridgeStateHint::Ping);
    Ok(json!({"ok": true}))
}

/// What admission made of one host message.
pub(super) enum Admitted {
    /// The message was erased; it is never run again.
    Deleted,
    /// The message was already accepted: nothing was reserved or started.
    Duplicate,
    /// Unmentioned group post: recorded into shared group history only; starts no turn.
    Context(Box<RichMessage>),
    Admission(Box<super::turn_queue::Admission>),
}

impl Admitted {
    /// The admission of a message, `None` when it was erased. A duplicate or
    /// context-only post reads as queued: it starts no turn.
    pub(super) fn into_admission(self) -> Option<super::turn_queue::Admission> {
        match self {
            Self::Deleted => None,
            Self::Duplicate | Self::Context(_) => Some(super::turn_queue::Admission::Queued),
            Self::Admission(admission) => Some(*admission),
        }
    }
}

/// Admit a resumed waiting row without re-storing it.
pub(super) fn admit_resumed(
    inner: &Inner,
    params: &Value,
    reserved: Option<std::sync::Arc<super::turn_ids::Reservation>>,
) -> Result<Admitted, InboundError> {
    admit(inner, params, reserved, false, false)
}

/// Admit one host message. `resent` is durable evidence that the message was
/// accepted before ([`resent_message`]); it is answered as a duplicate after
/// the erase fence and before any reservation.
pub(super) fn prepare_message(inner: &Inner, params: &Value, resent: bool) -> Result<Admitted, InboundError> {
    admit(inner, params, None, true, resent)
}

/// Durable input key of one host message: the key of its inbound receipt.
pub(super) fn input_key(account_id: &str, conversation_id: &str, message_id: &str) -> String {
    format!(
        "channel:ramflux:{}:{}:{message_id}",
        super::crypto::id_hash(account_id),
        super::crypto::id_hash(conversation_id)
    )
}

/// Whether durable evidence shows this message was accepted before, under
/// any idempotency key or turn id: its sealed waiting row, or the inbound
/// receipt its turn recorded. Both are point reads by key. A failed read is
/// not evidence: it is logged without content and the message is admitted.
pub(super) async fn resent_message(inner: &Inner, params: &Value) -> bool {
    let Ok(message) = parse::<InboundMessageParams>(params) else {
        return false;
    };
    let Some(account) = inner.account_id.lock().clone() else {
        return false;
    };
    match inner
        .store
        .load_waiting(&inner.crypto, &account, &message.conversation_id, &message.message_id)
    {
        Ok(Some(_)) => return true,
        Ok(None) => {}
        Err(error) => tracing::warn!(
            account = %account_hash(&account),
            conversation_id = %message.conversation_id,
            message_id = %message.message_id,
            turn_id = %message.turn_id.as_deref().unwrap_or(""),
            %error,
            "ramflux waiting row lookup failed; message admitted"
        ),
    }
    let Some(memory) = inner.attached_memory.lock().clone() else {
        return false;
    };
    let key = input_key(&account, &message.conversation_id, &message.message_id);
    let workspace = inner.workspace_id.as_str();
    memory
        .find_message_event_by_idempotency_key(workspace, &key)
        .await
        .map_or_else(
            |_| {
                // The error text may name the key; keep it out of the log.
                tracing::warn!(
                    account = %account_hash(&account),
                    conversation_id = %message.conversation_id,
                    message_id = %message.message_id,
                    turn_id = %message.turn_id.as_deref().unwrap_or(""),
                    "ramflux input receipt lookup failed; message admitted"
                );
                false
            },
            |event| event.is_some_and(|event| event.idempotency_key.as_deref() == Some(key.as_str())),
        )
}

pub(super) fn prepare_reserved_message(
    inner: &Inner,
    params: &Value,
    reserved: Option<std::sync::Arc<super::turn_ids::Reservation>>,
) -> Result<Option<super::turn_queue::Admission>, InboundError> {
    admit_message(inner, params, reserved, true)
}

/// Build the channel message of admitted params.
pub(super) fn rich_message(
    message: InboundMessageParams,
    reservation: std::sync::Arc<super::turn_ids::Reservation>,
) -> RichMessage {
    RichMessage {
        reservation: Some(reservation),
        conversation_id: message.conversation_id,
        message_id: message.message_id,
        sender: message.sender,
        chat: message.chat,
        text: message.text,
        attachments: message.attachments,
        reply_target: message.reply_target,
        timestamp_ms: message.timestamp_ms,
    }
}

fn rich_message_context_only(message: InboundMessageParams) -> RichMessage {
    RichMessage {
        reservation: None,
        conversation_id: message.conversation_id,
        message_id: message.message_id,
        sender: message.sender,
        chat: message.chat,
        text: message.text,
        attachments: message.attachments,
        reply_target: message.reply_target,
        timestamp_ms: message.timestamp_ms,
    }
}

/// Admit one message. A message is never refused for depth: with `store` its
/// params are stored sealed before it starts or is queued, and the row goes
/// when its turn binds. A resumed row is admitted with `store` false.
pub(super) fn admit_message(
    inner: &Inner,
    params: &Value,
    reserved: Option<std::sync::Arc<super::turn_ids::Reservation>>,
    store: bool,
) -> Result<Option<super::turn_queue::Admission>, InboundError> {
    admit(inner, params, reserved, store, false).map(Admitted::into_admission)
}

fn admit(
    inner: &Inner,
    params: &Value,
    reserved: Option<std::sync::Arc<super::turn_ids::Reservation>>,
    store: bool,
    resent: bool,
) -> Result<Admitted, InboundError> {
    let _admission_guard = inner.admission.lock();
    let params = inert_user_text(params);
    let params = params.as_ref();
    let message: InboundMessageParams = parse(params)?;
    validate_inbound_message_ids(&message)?;
    ensure_running(inner, &message.conversation_id)?;
    let duplicate = reserved.is_none()
        && inner
            .rpc
            .turn_ids
            .check_message(
                &message.conversation_id,
                &message.message_id,
                message.turn_id.as_deref(),
                |run| inner.rpc.has_pending(run),
            )
            .map_err(InboundError::TurnId)?;
    super::turn_ids::TurnIds::validate(message.turn_id.as_deref()).map_err(InboundError::TurnId)?;
    let account_id = inner.account_id.lock().clone();
    let account = account_id.as_deref().map_or_else(|| "-".to_owned(), account_hash);
    tracing::info!(
        account = %account,
        conversation_id = %message.conversation_id,
        message_id = %message.message_id,
        turn_id = %message.turn_id.as_deref().unwrap_or(""),
        bytes = message.text.len(),
        attachments = message.attachments.len(),
        "ramflux inbound message"
    );
    let source = inner.source_message_id(&message.conversation_id, &message.message_id);
    if let Some(account_id) = account_id.clone() {
        if super::accounts::is_removed(&inner.store, &account_id, &message.conversation_id) {
            tracing::info!(
                account = %account,
                conversation_id = %message.conversation_id,
                message_id = %message.message_id,
                turn_id = %message.turn_id.as_deref().unwrap_or(""),
                "ramflux message was not started because the agent was removed"
            );
            return Err(InboundError::NotAuthorized);
        }
        let backend = inner.store.backend().map_err(|_| InboundError::Unsupported)?;
        let origin = crate::memory::erasure::ErasureOrigin::new(&account_id, &message.conversation_id, &source);
        if inner
            .deleting
            .lock()
            .contains(&(account_id, message.conversation_id.clone(), source.clone()))
            || backend
                .is_deleted(&origin)
                .map_err(|error| InboundError::Failed(error.to_string()))?
        {
            return Ok(Admitted::Deleted);
        }
        // The indexed inbound event is the durable content copy of a started
        // turn. Waiting input is a sealed row indexed under the same origin.
    }
    // Self-echo guard: ignore frames echoed back from our own account before
    // duplicate or conversation caching so they never start a turn or duplicate context.
    if message.sender.is_self {
        inner.remember_self_principal(&message.sender.principal_id);
        tracing::debug!(
            account = %account,
            conversation_id = %message.conversation_id,
            message_id = %message.message_id,
            "ramflux self-echo ignored"
        );
        return Ok(Admitted::Duplicate);
    }
    // The durable erase fence owns deleted-message replay responses, even
    // when this process still remembers the original admission.
    if duplicate || resent || inner.is_context_post(&message.conversation_id, &message.message_id) {
        return Ok(Admitted::Duplicate);
    }
    inner
        .conversations
        .lock()
        .insert(message.conversation_id.clone(), message.chat.clone());
    if message.chat.kind == ChatRoomKind::Group && message.sender.kind == SenderKind::Human {
        inner.bot_hops.lock().remove(&message.conversation_id);
    }
    if reserved.is_none() && message.chat.kind == ChatRoomKind::Group && !message.chat.mentioned {
        let rich = rich_message_context_only(message);
        if store {
            super::waiting::store(inner, account_id.as_deref(), &rich, &source, params)?;
        }
        return Ok(Admitted::Context(Box::new(rich)));
    }
    if reserved.is_none()
        && message.chat.kind == ChatRoomKind::Group
        && message.chat.mentioned
        && message.sender.kind == SenderKind::HeadlessAi
    {
        let hops = {
            let mut bot_hops = inner.bot_hops.lock();
            let count = bot_hops.entry(message.conversation_id.clone()).or_insert(0);
            *count = count.saturating_add(1);
            *count
        };
        if hops > inner.config.max_bot_hops {
            tracing::info!(
                conversation_id = %message.conversation_id,
                hops,
                max_bot_hops = inner.config.max_bot_hops,
                "ramflux group bot hop limit reached; recording as context only"
            );
            let rich = rich_message_context_only(message);
            if store {
                super::waiting::store(inner, account_id.as_deref(), &rich, &source, params)?;
            }
            return Ok(Admitted::Context(Box::new(rich)));
        }
    }
    let reservation = match reserved {
        Some(reserved) => reserved,
        None => inner
            .rpc
            .turn_ids
            .reserve(
                &message.conversation_id,
                &message.message_id,
                message.turn_id.as_deref(),
                |run| inner.rpc.has_pending(run),
            )
            .map_err(InboundError::TurnId)?,
    };
    let conversation = message.conversation_id.clone();
    let message_id = message.message_id.clone();
    let host_id = message.turn_id.clone();
    let sender_principal = message.sender.principal_id.clone();
    let text_bytes = message.text.len();
    let rich = rich_message(message, reservation);
    if let Some(target) = rich.reply_target.clone() {
        inner.remember_reply_target(&rich.conversation_id, &target);
    }
    let objects: Vec<String> = rich.attachments.iter().map(|item| item.object_id.clone()).collect();
    inner.track_message(
        &rich.message_id,
        super::TrackedMessage {
            conversation_id: rich.conversation_id.clone(),
            objects,
            sender: rich.sender.clone(),
        },
    );
    let admission = inner.queue.admit(rich, |waiting| {
        if store {
            super::waiting::store(inner, account_id.as_deref(), waiting, &source, params)
        } else {
            Ok(())
        }
    });
    let admission = match admission {
        Ok(admission) => admission,
        Err(error) => {
            inner.take_tracked(&conversation, &message_id);
            return Err(error);
        }
    };
    if let super::turn_queue::Admission::Interrupt(_, displaced) = &admission {
        for id in displaced {
            inner.forget_waiting(&conversation, id);
        }
    }
    inner
        .rpc
        .turn_ids
        .remember(&conversation, &message_id, host_id.as_deref());
    let pending = inner.queue.pending_messages(&conversation);
    inner.rpc.turn_ids.release_displaced(&conversation, &pending);
    if let super::turn_queue::Admission::Start(message) | super::turn_queue::Admission::Interrupt(message, _) =
        &admission
    {
        inner.note_slot_message(&message.conversation_id, &message.message_id);
    }
    let is_queued = matches!(admission, super::turn_queue::Admission::Queued);
    super::awareness::on_inbound_admitted(
        inner,
        &conversation,
        &message_id,
        &sender_principal,
        text_bytes,
        is_queued,
    );
    Ok(Admitted::Admission(Box::new(admission)))
}

/// Fields of `inbound.message` the user writes and the model reads.
const USER_TEXT_FIELDS: &[&str] = &["/text", "/sender/display_name", "/chat/title"];

/// Make every media marker in the user's text inert, before the message is
/// stored or reaches a turn: text over the bridge is data, so a typed
/// `[IMAGE:/path]` or `[IMAGE:https://...]` never makes prx read a file or
/// fetch a URL. The attachment markers the bridge appends later are its own
/// and stay live.
fn inert_user_text(params: &Value) -> std::borrow::Cow<'_, Value> {
    let mut rewritten: Option<Value> = None;
    for field in USER_TEXT_FIELDS {
        let Some(text) = params.pointer(field).and_then(Value::as_str) else {
            continue;
        };
        if let std::borrow::Cow::Owned(inert) = crate::multimodal::make_media_markers_inert(text) {
            let target = rewritten.get_or_insert_with(|| params.clone());
            if let Some(slot) = target.pointer_mut(field) {
                *slot = Value::String(inert);
            }
        }
    }
    rewritten.map_or(std::borrow::Cow::Borrowed(params), std::borrow::Cow::Owned)
}

pub(super) async fn on_message(inner: &std::sync::Arc<Inner>, params: &Value) -> Result<Value, InboundError> {
    let resent = resent_message(inner, params).await;
    let admission = match prepare_message(inner, params, resent)? {
        Admitted::Deleted => return Ok(json!({"ok":true,"deleted":true})),
        Admitted::Duplicate => return Ok(json!({"ok":true,"duplicate":true})),
        Admitted::Context(message) => {
            inner.emit_context_post(*message).await?;
            return Ok(json!({"ok":true,"context":true}));
        }
        Admitted::Admission(admission) => *admission,
    };
    match admission {
        super::turn_queue::Admission::Interrupt(message, _) => {
            inner.cancel_tokens(&message.conversation_id);
            inner.emit_message(message).await?;
        }
        super::turn_queue::Admission::Start(message) => {
            inner.emit_message(message).await?;
        }
        super::turn_queue::Admission::Queued => {}
    }
    Ok(json!({"ok": true}))
}

async fn on_surface(inner: &Inner, params: &Value) -> Result<Value, InboundError> {
    let action: SurfaceActionParams = parse(params)?;
    protocol::validate_conversation_id("conversation_id", &action.conversation_id)
        .map_err(InboundError::InvalidParam)?;
    protocol::validate_bridge_id("sender.principal_id", &action.sender.principal_id)
        .map_err(InboundError::InvalidParam)?;
    ensure_running(inner, &action.conversation_id)?;
    super::turn_ids::TurnIds::validate(action.turn_id.as_deref()).map_err(InboundError::TurnId)?;
    if action.values.get("approval_id").is_some() {
        // Grants are authenticated through approval.decision, never card values.
        return Err(InboundError::NotAuthorized);
    }
    tracing::info!(
        account = %inner_account_hash(inner),
        conversation_id = %action.conversation_id,
        message_id = %action.message_id,
        turn_id = %action.turn_id.as_deref().unwrap_or(""),
        surface_id = %action.surface_id,
        action_id = %action.action_id,
        "ramflux surface action"
    );
    let derived_message_id = format!("{}:{}:{}", action.message_id, action.action_id, uuid::Uuid::new_v4());
    let reservation = {
        let _admission = inner.admission.lock();
        ensure_running(inner, &action.conversation_id)?;
        let reservation = inner
            .rpc
            .turn_ids
            .reserve(
                &action.conversation_id,
                &derived_message_id,
                action.turn_id.as_deref(),
                |run| inner.rpc.has_pending(run),
            )
            .map_err(InboundError::TurnId)?;
        // Deletion must find a reserved action even while the listener is
        // blocked before it can derive or admit that action's message.
        inner.derived_messages.lock().insert(
            super::MessageKey::new(&action.conversation_id, &derived_message_id),
            action.message_id.clone(),
        );
        reservation
    };
    inner
        .emit_inbound(RichInbound::SurfaceAction(SurfaceActionInbound {
            derived_message_id,
            reservation: Some(reservation),
            conversation_id: action.conversation_id,
            sender: action.sender,
            surface_id: action.surface_id,
            version: action.version,
            surface_hash: action.surface_hash,
            action_id: action.action_id,
            values: action.values,
            args_hash: action.args_hash,
            message_id: action.message_id,
        }))
        .await?;
    Ok(json!({"ok": true}))
}

async fn on_task(inner: &Inner, params: &Value) -> Result<Value, InboundError> {
    let event: TaskEventParams = parse(params)?;
    protocol::validate_conversation_id("conversation_id", &event.conversation_id)
        .map_err(InboundError::InvalidParam)?;
    protocol::validate_bridge_id("sender.principal_id", &event.sender.principal_id)
        .map_err(InboundError::InvalidParam)?;
    ensure_running(inner, &event.conversation_id)?;
    inner
        .emit_inbound(RichInbound::TaskEvent(TaskEventInbound {
            conversation_id: event.conversation_id,
            sender: event.sender,
            task_id: event.task_id,
            version: event.version,
            kind: event.kind,
            body: event.body,
        }))
        .await?;
    Ok(json!({"ok": true}))
}

async fn on_control(inner: &Inner, params: &Value) -> Result<Value, InboundError> {
    let control: ControlParams = parse(params)?;
    protocol::validate_conversation_id_chars("conversation_id", &control.conversation_id)
        .map_err(InboundError::InvalidParam)?;
    if let Some(actor) = control.actor.as_ref() {
        protocol::validate_bridge_id("actor.principal_id", &actor.principal_id).map_err(InboundError::InvalidParam)?;
    }
    tracing::info!(
        account = %inner_account_hash(inner),
        conversation_id = %control.conversation_id,
        kind = ?control.kind,
        "ramflux control event"
    );
    // An account instance is bound from its start, so `agent_added` works
    // before a hello; an unbound instance needs the hello first.
    let account_id = inner.account_id.lock().clone().ok_or(InboundError::HelloRequired)?;
    inner.set_account(&account_id);
    match control.kind {
        ControlKind::AgentRemoved => {
            let ended_sessions = collect_erased_sessions(inner, &control.conversation_id, true);
            super::accounts::mark_account_removed(&inner.store, &account_id)
                .map_err(|error| InboundError::Failed(error.to_string()))?;
            inner.paused.store(true, Ordering::Release);
            super::hooks::erase_conversation_scope(inner, &control.conversation_id, true)
                .await
                .map_err(InboundError::Failed)?;
            inner.cancel_conversation(&control.conversation_id);
            super::erase::erase_account(&inner.store, &inner.crypto, &account_id)
                .map_err(|error| InboundError::Failed(error.to_string()))?;
            super::accounts::mark_account_removed(&inner.store, &account_id)
                .map_err(|error| InboundError::Failed(error.to_string()))?;
            emit_erased_session_ended(inner, &control.conversation_id, &ended_sessions, "agent_removed", true).await;
        }
        ControlKind::AgentRevoked => {
            let ended_sessions = collect_erased_sessions(inner, &control.conversation_id, false);
            super::accounts::mark_removed(
                &inner.store,
                &account_id,
                &control.conversation_id,
                control.timestamp_ms,
            )
            .map_err(|error| InboundError::Failed(error.to_string()))?;
            super::hooks::erase_conversation_scope(inner, &control.conversation_id, false)
                .await
                .map_err(InboundError::Failed)?;
            emit_erased_session_ended(inner, &control.conversation_id, &ended_sessions, "agent_revoked", false).await;
        }
        ControlKind::AgentOffline => {
            inner.crypto.lock(&account_id);
            inner.paused.store(true, Ordering::Release);
            inner.cancel_all();
        }
        ControlKind::AgentOnline => {
            inner
                .crypto
                .unlock(&account_id)
                .map_err(|error| InboundError::Failed(error.to_string()))?;
            inner.paused.store(false, Ordering::Release);
        }
        ControlKind::AgentAdded => {
            super::accounts::clear_account_removed(&inner.store, &account_id)
                .map_err(|error| InboundError::Failed(error.to_string()))?;
            super::accounts::clear_removed(&inner.store, &account_id, &control.conversation_id)
                .map_err(|error| InboundError::Failed(error.to_string()))?;
        }
        ControlKind::MemberJoined | ControlKind::MemberLeft => {
            inner.invalidate_group_roster(&control.conversation_id);
        }
        ControlKind::ConversationRenamed => {}
    }
    super::awareness::sync_bridge_state(inner, super::awareness::BridgeStateHint::ControlChanged);
    inner
        .emit_inbound(RichInbound::Control(ControlInbound {
            conversation_id: control.conversation_id,
            kind: control.kind,
            actor: control.actor,
            timestamp_ms: control.timestamp_ms,
        }))
        .await?;
    Ok(json!({"ok": true}))
}

/// Snapshot the session keys affected by an upcoming conversation/account erase
/// so `HookEvent::SessionEnded` can name them after storage is cleared.
fn collect_erased_sessions(inner: &Inner, conversation_id: &str, whole_account: bool) -> Vec<String> {
    let across = whole_account
        || inner
            .persona
            .lock()
            .as_ref()
            .is_some_and(|persona| persona.cross_conversation_retrieval);
    let mut sessions = std::collections::BTreeSet::new();
    {
        let history_sessions = inner.history_sessions.lock();
        if across {
            for keys in history_sessions.values() {
                sessions.extend(keys.iter().cloned());
            }
        } else if let Some(keys) = history_sessions.get(conversation_id) {
            sessions.extend(keys.iter().cloned());
        }
    }
    let fallback_session_for = |conv: &str| {
        let is_group = inner
            .conversations
            .lock()
            .get(conv)
            .is_some_and(|chat| chat.kind == ChatRoomKind::Group);
        if is_group {
            let epoch = inner.group_epochs.lock().get(conv).copied().unwrap_or(0);
            super::super::turn_source::group_session_key(&inner.name, conv, epoch)
        } else {
            format!(
                "{}:{}",
                inner.name,
                super::super::turn_source::encode_bridge_component(conv)
            )
        }
    };
    if sessions.is_empty() && across {
        let known_conversations: Vec<String> = inner
            .conversations
            .lock()
            .keys()
            .cloned()
            .chain(inner.turns.lock().keys().cloned())
            .collect();
        for conv in known_conversations {
            if !conv.is_empty() {
                sessions.insert(fallback_session_for(&conv));
            }
        }
    }
    if sessions.is_empty() && !conversation_id.is_empty() {
        sessions.insert(fallback_session_for(conversation_id));
    }
    if sessions.is_empty() && whole_account {
        sessions.insert(inner.name.clone());
    }
    sessions.into_iter().collect()
}

async fn emit_erased_session_ended(
    inner: &Inner,
    conversation_id: &str,
    ended_sessions: &[String],
    reason: &'static str,
    whole_account: bool,
) {
    super::super::turn::forget_channel_sessions(&inner.workspace_id, ended_sessions);
    let Some(hooks) = super::super::turn::workspace_hooks(&inner.workspace_id) else {
        return;
    };
    for session_key in ended_sessions {
        let identity = crate::hooks::HookIdentity::for_session_key(session_key.clone(), "channel");
        hooks
            .emit_for(
                &identity,
                crate::hooks::HookEvent::SessionEnded,
                json!({
                    "reason": reason,
                    "surface": inner.name,
                    "conversation_id": conversation_id,
                    "whole_account": whole_account,
                }),
            )
            .await;
    }
}

/// Queue the erase and return to the read loop. The JSON-RPC result is sent
/// by a separate task after the eraser finishes, so this task can still read
/// an ingress ack.
fn schedule_delete(
    inner: &std::sync::Arc<Inner>,
    id: super::protocol::RpcId,
    params: &Value,
) -> Result<(), InboundError> {
    if !inner.hello_done.load(Ordering::Acquire) {
        return Err(InboundError::HelloRequired);
    }
    let deleted: MessageDeletedParams = parse(params)?;
    protocol::validate_conversation_id("conversation_id", &deleted.conversation_id)
        .map_err(InboundError::InvalidParam)?;
    protocol::validate_bridge_id("deleted_by.principal_id", &deleted.deleted_by.principal_id)
        .map_err(InboundError::InvalidParam)?;
    ensure_running(inner, &deleted.conversation_id)?;
    inner.store.backend().map_err(|_| InboundError::Unsupported)?;
    tracing::info!(
        account = %inner_account_hash(inner),
        conversation_id = %deleted.conversation_id,
        message_id = %deleted.message_id,
        "ramflux message deleted"
    );
    // Refusal must have no admission side effects. The job channel has no
    // depth limit; only a stopped eraser refuses, checked before cancelling
    // input or installing the deletion barrier.
    let sender = inner
        .erase_tx
        .lock()
        .clone()
        .filter(|sender| !sender.is_closed())
        .ok_or_else(|| InboundError::Failed("eraser is not running".to_owned()))?;
    let account = inner.account_id.lock().clone().unwrap_or_default();
    let released = {
        let _admission = inner.admission.lock();
        inner.deleting.lock().insert((
            account.clone(),
            deleted.conversation_id.clone(),
            deleted.message_id.clone(),
        ));
        inner
            .queue
            .suspend_delete(&deleted.conversation_id, &deleted.message_id);
        inner.cancel_message(&deleted.conversation_id, &deleted.message_id)
    };
    inner.pump_cancelled(released);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let job = super::eraser::EraseJob {
        account: account.clone(),
        conversation: deleted.conversation_id.clone(),
        message_ids: vec![deleted.message_id.clone()],
        done: done_tx,
    };
    if sender.send(job).is_err() {
        // The eraser stopped after the check above: undo the barrier.
        inner.resume_delete(&account, &deleted.conversation_id, &deleted.message_id);
        return Err(InboundError::Failed("eraser is not running".to_owned()));
    }
    let recovery = std::sync::Arc::clone(inner);
    let recovery_account = inner.account_id.lock().clone().unwrap_or_default();
    let recovery_conversation = deleted.conversation_id.clone();
    let recovery_message = deleted.message_id.clone();
    let rpc = std::sync::Arc::clone(&inner.rpc);
    let inbound = inner.inbound_tx.lock().clone();
    let notice = MessageDeletedInbound {
        conversation_id: deleted.conversation_id,
        message_id: deleted.message_id,
        deleted_by: deleted.deleted_by,
        timestamp_ms: deleted.timestamp_ms,
    };
    tokio::spawn(async move {
        let outcome = done_rx.await.unwrap_or_else(|_| {
            recovery.resume_delete(&recovery_account, &recovery_conversation, &recovery_message);
            Err("eraser stopped".to_owned())
        });
        match outcome {
            Ok(()) => {
                let _ = rpc.respond(&id, &json!({"erased": true})).await;
                if let Some(tx) = inbound {
                    let _ = tx.send(RichInbound::MessageDeleted(notice)).await;
                }
            }
            Err(error) => {
                let body = super::protocol::RpcErrorBody::new(-32603, error);
                let _ = rpc.respond_error(&id, &body).await;
            }
        }
    });
    Ok(())
}

fn on_decision(inner: &Inner, params: &Value) -> Result<Value, InboundError> {
    let decision: ApprovalDecisionParams = parse(params)?;
    protocol::validate_conversation_id("conversation_id", &decision.conversation_id)
        .map_err(InboundError::InvalidParam)?;
    protocol::validate_bridge_id("decided_by.principal_id", &decision.decided_by.principal_id)
        .map_err(InboundError::InvalidParam)?;
    tracing::info!(
        account = %inner_account_hash(inner),
        conversation_id = %decision.conversation_id,
        approval_id = %decision.approval_id,
        decision = ?decision.decision,
        "ramflux approval decision"
    );
    let matched = inner.approvals.decide(
        &decision.approval_id,
        decision.decision,
        &decision.conversation_id,
        &decision.decided_by,
    );
    Ok(json!({"ok": matched}))
}

fn on_cancel(inner: &Inner, params: &Value) -> Result<Value, InboundError> {
    let cancel: TurnCancelParams = parse(params)?;
    protocol::validate_conversation_id("conversation_id", &cancel.conversation_id)
        .map_err(InboundError::InvalidParam)?;
    tracing::info!(
        account = %inner_account_hash(inner),
        conversation_id = %cancel.conversation_id,
        turn_id = %cancel.turn_id.as_deref().unwrap_or(""),
        "ramflux turn cancel"
    );
    let Some(turn_id) = cancel.turn_id else {
        // Without a turn id the running turns go; waiting messages stay.
        return Ok(json!({"ok": inner.cancel_running(&cancel.conversation_id)}));
    };
    super::turn_ids::TurnIds::validate(Some(&turn_id)).map_err(InboundError::TurnId)?;
    let cancelled = inner
        .rpc
        .turn_ids
        .resolve(&cancel.conversation_id, &turn_id)
        .is_some_and(|run| inner.cancel_turn(&cancel.conversation_id, &run));
    Ok(json!({"ok": cancelled}))
}

/// Paused accounts refuse everything. A revocation erase fences only the
/// conversation it erases, unless it erases across the account.
fn ensure_running(inner: &Inner, conversation_id: &str) -> Result<(), InboundError> {
    if inner.paused.load(Ordering::Acquire)
        || inner.revoking_all.load(Ordering::Acquire) != 0
        || inner.revoking.lock().contains_key(conversation_id)
    {
        Err(InboundError::Paused)
    } else {
        Ok(())
    }
}

fn validate_inbound_message_ids(message: &InboundMessageParams) -> Result<(), InboundError> {
    protocol::validate_conversation_id("conversation_id", &message.conversation_id)
        .map_err(InboundError::InvalidParam)?;
    protocol::validate_conversation_id_chars("chat.conversation_id", &message.chat.conversation_id)
        .map_err(InboundError::InvalidParam)?;
    protocol::validate_bridge_id("sender.principal_id", &message.sender.principal_id)
        .map_err(InboundError::InvalidParam)?;
    Ok(())
}

fn parse<T: DeserializeOwned>(params: &Value) -> Result<T, InboundError> {
    serde_json::from_value(params.clone()).map_err(InboundError::BadParams)
}

/// 12-hex SHA-256 prefix of a bridge account id for payload-free log correlation.
fn account_hash(account_id: &str) -> String {
    let mut hash = super::crypto::id_hash(account_id);
    hash.truncate(12);
    hash
}

fn inner_account_hash(inner: &Inner) -> String {
    inner
        .account_id
        .lock()
        .as_deref()
        .map_or_else(|| "-".to_owned(), account_hash)
}

fn error_body(error: &InboundError) -> RpcErrorBody {
    let (code, message) = match error {
        InboundError::HelloRequired => (-32002, error.to_string()),
        InboundError::Paused => (-32001, error.to_string()),
        InboundError::Version(_) | InboundError::NotAuthorized | InboundError::HelloRefused(_) => {
            (HELLO_REFUSED, error.to_string())
        }
        InboundError::Unsupported => (-32601, error.to_string()),
        InboundError::UnknownMethod(_) => (-32601, error.to_string()),
        InboundError::TurnId(message) | InboundError::InvalidParam(message) => (-32602, message.clone()),
        InboundError::BadParams(_) => (-32602, "invalid bridge params".to_string()),
        InboundError::Failed(message) => (-32603, message.clone()),
    };
    RpcErrorBody::new(code, message)
}
