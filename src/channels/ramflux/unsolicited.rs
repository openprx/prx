//! Unsolicited agent turns (`bridge_unsolicited_turn_v1`).
//!
//! An unsolicited turn is an agent message with no inbound message before
//! it: a scheduled result, or the completion notice of a child whose turn has
//! ended. On the wire it is an ordinary agent turn with a fresh prx turn id
//! and no source message: `turn.status` `started`, one final `reply.text`,
//! then the terminal `turn.status`. Its replayable frames go through the
//! outbox as any reply does, indexed for erase under the conversation.
//!
//! prx starts one only when the latest hello of this process listed the
//! token, only in a conversation of this account that prx holds indexed data
//! for (it has seen inbound traffic there), and never while that
//! conversation or the account is being erased. Every other case sends
//! nothing and reports why, so the caller keeps its own local record.
//! Its queued frames are replayed only after a hello that lists the token;
//! a hello without it drops them (see `Inner::settle_unsolicited_replay`).
//!
//! A started turn whose reply was handed to the bridge is also recorded in
//! the session of the turn that triggered it (the job's creating message,
//! the spawning turn), as that session's assistant message: the same log row
//! a bridge reply writes (`turn:<turn id>:assistant`), through the
//! conversation's sealed scope, owned for erase by the conversation. A turn
//! without a known session records nothing.

use super::crypto::id_hash;
use super::{Inner, RamfluxChannel};
use crate::channels::rich::{
    RichReply, SurfaceAction, SurfaceBlock, SurfaceOp, SurfaceReply, TextReply, TurnError, TurnState, TurnStatus,
};
use crate::channels::traits::{Channel, SendMessage};
use crate::memory::MessageEventScope;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio_util::sync::CancellationToken;

/// What became of a request to start an unsolicited turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unsolicited {
    /// The turn was started; its frames are written, or queued for replay
    /// when no host is connected.
    Started,
    /// The latest hello did not list `bridge_unsolicited_turn_v1`, or no
    /// hello was seen by this process.
    NotDeclared,
    /// prx holds no data of this conversation on this account, or it is
    /// being erased: the agent is not known to be a member.
    UnknownConversation,
    /// No live bridge instance of that name, no account yet, the account is
    /// paused or removed, or the instance is stopping.
    Unavailable,
}

impl Unsolicited {
    #[must_use]
    pub(crate) const fn is_started(self) -> bool {
        matches!(self, Self::Started)
    }

    /// Why nothing went on the bridge, for logs and tool errors. Carries no
    /// id or content.
    #[must_use]
    pub(crate) const fn reason(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::NotDeclared => "the bridge host did not declare bridge_unsolicited_turn_v1",
            Self::UnknownConversation => "the agent is not known to be a member of this bridge conversation",
            Self::Unavailable => "the bridge instance or its account is not available",
        }
    }
}

/// Declarative surface payload for an unsolicited interactive card turn.
#[derive(Debug, Clone)]
pub(crate) struct UnsolicitedSurfaceSpec {
    pub surface_id: String,
    pub blocks: Vec<SurfaceBlock>,
    pub actions: Vec<SurfaceAction>,
    pub fallback_text: String,
}

/// Start an unsolicited interactive surface turn in `conversation_id` on a live
/// bridge instance of `workspace_dir`. When `channel_target` is set, matches
/// either the exact routing name (`ramflux:<hash>`) or the named agent key;
/// otherwise probes all live instances of `workspace_dir` until one admits the
/// conversation.
pub(crate) fn start_surface_on(
    workspace_dir: &Path,
    channel_target: Option<&str>,
    conversation_id: &str,
    spec: UnsolicitedSurfaceSpec,
) -> Unsolicited {
    if let Some(target) = channel_target.map(str::trim).filter(|value| !value.is_empty()) {
        return super::registry::live_channel_for_target(workspace_dir, target).map_or_else(
            || {
                tracing::info!(
                    method = "reply.surface",
                    conversation_id,
                    outcome = "dropped",
                    reason = Unsolicited::Unavailable.reason(),
                    "ramflux unsolicited surface frame; target channel unavailable"
                );
                Unsolicited::Unavailable
            },
            |channel| channel.start_unsolicited_surface(conversation_id, spec),
        );
    }

    let channels = super::registry::live_channels_in_workspace(workspace_dir);
    let mut last_outcome = Unsolicited::Unavailable;
    for channel in channels {
        let outcome = channel.start_unsolicited_surface(conversation_id, spec.clone());
        if outcome.is_started() {
            return outcome;
        }
        last_outcome = outcome;
    }
    last_outcome
}
/// Start an unsolicited turn with `text` in `conversation_id` on the live
/// bridge instance named `channel` (`ramflux:<id_hash(account)>`) of the
/// workspace. Returns at once; the frames are written by a detached task.
/// `session` is the message scope of the session that triggered it, where
/// the reply is recorded; `None` records nothing.
pub(crate) fn start_on(
    workspace_dir: &Path,
    channel: &str,
    conversation_id: &str,
    text: &str,
    session: Option<MessageEventScope>,
) -> Unsolicited {
    super::registry::live_channel(workspace_dir, channel).map_or_else(
        || {
            tracing::info!(
                method = "turn.status",
                conversation_id,
                outcome = "dropped",
                reason = Unsolicited::Unavailable.reason(),
                "ramflux unsolicited frame; the delivery is recorded locally"
            );
            Unsolicited::Unavailable
        },
        |channel| channel.start_unsolicited(conversation_id, text, session),
    )
}

/// Send `message` on the bridge instance `channel` as
/// [`RamfluxChannel::send_in_session`] does, recording an unsolicited reply in
/// `session`. The live instance of that name is used (an agent update may
/// have replaced the one the caller holds); without one, `channel` sends it
/// and records nothing.
///
/// # Errors
///
/// As [`Channel::send`]: the frame was not handed over, or no unsolicited
/// turn was started (the error names why).
pub(crate) async fn send_in_session(
    channel: &dyn Channel,
    message: &SendMessage,
    session: Option<&MessageEventScope>,
) -> anyhow::Result<()> {
    match super::registry::live_channel_named(channel.name()) {
        Some(live) => Box::pin(live.send_in_session(message, session.cloned())).await,
        None => Box::pin(channel.send(message)).await,
    }
}

impl RamfluxChannel {
    /// A message of a turn of this conversation that still holds its slot
    /// is that turn's reply. Any other message (a child's notice after its
    /// turn ended, a scheduled run's message) starts an unsolicited turn when
    /// the host takes one, recorded in `session`; otherwise nothing goes on
    /// the bridge and the error says why.
    pub(super) async fn send_in_session(
        &self,
        message: &SendMessage,
        session: Option<MessageEventScope>,
    ) -> anyhow::Result<()> {
        let Some(turn_id) = crate::channels::rich_turn::active_turn()
            .filter(|turn| {
                turn.conversation_id == message.recipient && self.inner.turn_bound(&turn.conversation_id, &turn.turn_id)
            })
            .map(|turn| turn.turn_id)
        else {
            let outcome = self.start_unsolicited(&message.recipient, &message.content, session);
            anyhow::ensure!(outcome.is_started(), "{}", outcome.reason());
            return Ok(());
        };
        let reply_target = self.inner.reply_target_for(&message.recipient);
        super::outbound::send_reply(
            &self.inner,
            &RichReply::Text(TextReply {
                conversation_id: message.recipient.clone(),
                turn_id,
                text: message.content.clone(),
                is_final: true,
                reply_target,
            }),
        )
        .await
    }

    /// Start an unsolicited turn in `conversation_id` (see the module docs).
    pub(crate) fn start_unsolicited(
        &self,
        conversation_id: &str,
        text: &str,
        session: Option<MessageEventScope>,
    ) -> Unsolicited {
        let outcome = self.inner.admit_unsolicited(conversation_id);
        if outcome.is_started() {
            let inner = Arc::clone(&self.inner);
            let conversation_id = conversation_id.to_owned();
            let text = text.to_owned();
            let turn_id = uuid::Uuid::new_v4().to_string();
            tracing::info!(
                conversation_id = %conversation_id,
                turn_id = %turn_id,
                "ramflux unsolicited turn admitted; its frames follow"
            );
            // Spawn: the frames wait for the host's answers without a deadline,
            // so the caller (a scheduler pass, a child's announcement) is not
            // held by them. No task-local is needed on this task: the turn is
            // addressed by its own conversation and turn id.
            tokio::spawn(Box::pin(async move {
                write_turn(&inner, &conversation_id, &turn_id, &text, session).await;
            }));
        } else if matches!(outcome, Unsolicited::UnknownConversation) {
            tracing::warn!(
                method = "turn.status",
                conversation_id,
                outcome = "dropped",
                reason = outcome.reason(),
                "ramflux unsolicited frame; the delivery is recorded locally"
            );
        } else {
            tracing::info!(
                method = "turn.status",
                conversation_id,
                outcome = "dropped",
                reason = outcome.reason(),
                "ramflux unsolicited frame; the delivery is recorded locally"
            );
        }
        outcome
    }

    /// Start an unsolicited interactive surface turn in `conversation_id` for an
    /// operator-configured target conversation (for example `[webhook.sylvode]`).
    /// Keeps bridge capability, account, and erasure safety gates intact while
    /// permitting delivery before any prior inbound message has been observed.
    pub(crate) fn start_unsolicited_surface(&self, conversation_id: &str, spec: UnsolicitedSurfaceSpec) -> Unsolicited {
        let outcome = self.inner.admit_unsolicited_configured(conversation_id);
        if outcome.is_started() {
            let turn_id = uuid::Uuid::new_v4().to_string();
            let surface = SurfaceReply {
                conversation_id: conversation_id.to_owned(),
                turn_id: turn_id.clone(),
                op: SurfaceOp::Create,
                surface_id: spec.surface_id,
                version: 1,
                base_hash: None,
                blocks: Some(spec.blocks),
                actions: (!spec.actions.is_empty()).then_some(spec.actions),
                ops: None,
                block_id: None,
                text_delta: None,
                is_final: Some(true),
                fallback_text: Some(spec.fallback_text),
            };
            if let Err(error) = super::surface_schema::validate(
                &surface,
                &self.inner.config.surface_limits,
                &self.inner.config.allowed_block_types,
            ) {
                tracing::warn!(
                    conversation_id = %conversation_id,
                    surface_id = %surface.surface_id,
                    %error,
                    "ramflux unsolicited surface rejected by pre-validation"
                );
                return Unsolicited::Unavailable;
            }
            let inner = Arc::clone(&self.inner);
            let conversation_id = conversation_id.to_owned();
            tracing::info!(
                conversation_id = %conversation_id,
                turn_id = %turn_id,
                surface_id = %surface.surface_id,
                "ramflux unsolicited surface turn admitted; its frames follow"
            );
            tokio::spawn(Box::pin(async move {
                write_surface_turn(&inner, &conversation_id, &turn_id, surface).await;
            }));
        }
        outcome
    }
}

impl Inner {
    /// Whether `turn_id` holds a slot of `conversation_id` (bound, terminal
    /// status left or not).
    pub(super) fn turn_bound(&self, conversation_id: &str, turn_id: &str) -> bool {
        self.turns
            .lock()
            .get(conversation_id)
            .is_some_and(|slots| slots.iter().any(|slot| slot.turn_id == turn_id))
    }

    /// Gate for operator-configured unsolicited surfaces (e.g. Sylvode approval
    /// cards). Enforces bridge capability, live account state, and erasure
    /// fences, without requiring prior inbound traffic in `conversation_id`.
    fn admit_unsolicited_configured(&self, conversation_id: &str) -> Unsolicited {
        if !self.auth.unsolicited_turn() {
            return Unsolicited::NotDeclared;
        }
        if self.stopping.load(Ordering::Acquire) || self.paused.load(Ordering::Acquire) {
            return Unsolicited::Unavailable;
        }
        let Some(account) = self.account_id.lock().clone() else {
            return Unsolicited::Unavailable;
        };
        if super::accounts::is_account_removed(&self.store, &account) {
            return Unsolicited::Unavailable;
        }
        if conversation_id.is_empty()
            || self.revoking_all.load(Ordering::Acquire) != 0
            || self.revoking.lock().contains_key(conversation_id)
        {
            return Unsolicited::UnknownConversation;
        }
        Unsolicited::Started
    }

    /// The gate, the account state and the membership of one unsolicited turn.
    fn admit_unsolicited(&self, conversation_id: &str) -> Unsolicited {
        if !self.auth.unsolicited_turn() {
            return Unsolicited::NotDeclared;
        }
        if self.stopping.load(Ordering::Acquire) || self.paused.load(Ordering::Acquire) {
            return Unsolicited::Unavailable;
        }
        let Some(account) = self.account_id.lock().clone() else {
            return Unsolicited::Unavailable;
        };
        if super::accounts::is_account_removed(&self.store, &account) {
            return Unsolicited::Unavailable;
        }
        if conversation_id.is_empty()
            || self.revoking_all.load(Ordering::Acquire) != 0
            || self.revoking.lock().contains_key(conversation_id)
        {
            return Unsolicited::UnknownConversation;
        }
        // Inbound traffic of a conversation leaves erase-indexed rows (its
        // message events, waiting input, chat profile); an erased
        // conversation has none left.
        let known = self
            .store
            .backend()
            .and_then(|backend| backend.origins(&id_hash(&account), Some(&id_hash(conversation_id))));
        match known {
            Ok(origins) if !origins.is_empty() => Unsolicited::Started,
            Ok(_) => Unsolicited::UnknownConversation,
            Err(error) => {
                tracing::warn!(%error, "ramflux conversation membership was not read");
                Unsolicited::Unavailable
            }
        }
    }
}

/// Unbinds the turn's slot however the turn task ends.
struct Bound<'a> {
    inner: &'a Inner,
    conversation_id: &'a str,
    turn_id: &'a str,
}

impl Drop for Bound<'_> {
    fn drop(&mut self) {
        self.inner.unbind_turn(self.conversation_id, self.turn_id);
    }
}

/// `started`, the final `reply.text`, then the terminal status. A turn
/// cancelled (`turn.cancel`, an agent update, a lost bridge) before its reply
/// ends `failed` with `cancelled` and sends no reply. A host error answer to
/// the reply is logged and not retried; the turn still ends `done`, since a
/// final reply means the turn is done.
async fn write_turn(
    inner: &Inner,
    conversation_id: &str,
    turn_id: &str,
    text: &str,
    session: Option<MessageEventScope>,
) {
    // Before any frame: the outbox rows of the turn carry the unsolicited
    // marker, which the hello replay checks against the new hello.
    inner
        .unsolicited_turns
        .lock()
        .insert(turn_id.to_owned(), conversation_id.to_owned());
    let token = CancellationToken::new();
    inner.bind_turn(conversation_id, turn_id, token.clone());
    super::awareness::on_unsolicited_turn_started(inner, conversation_id, turn_id, text.len());
    let _bound = Bound {
        inner,
        conversation_id,
        turn_id,
    };
    let status = |state: TurnState, error: Option<TurnError>| {
        RichReply::Status(TurnStatus {
            conversation_id: conversation_id.to_owned(),
            turn_id: turn_id.to_owned(),
            state,
            error,
            approval_id: None,
        })
    };
    // A progress frame: not awaited; without a connection it is dropped.
    let started = Box::pin(super::outbound::send_reply(inner, &status(TurnState::Started, None))).await;
    log_frame("turn.status", conversation_id, turn_id, &started, false);
    if let Err(error) = started {
        tracing::debug!(%error, "ramflux unsolicited turn start was not written");
    }
    let terminal = if token.is_cancelled() {
        status(
            TurnState::Failed,
            Some(TurnError {
                code: "cancelled".to_owned(),
                message: "cancelled".to_owned(),
            }),
        )
    } else {
        let reply = RichReply::Text(TextReply {
            conversation_id: conversation_id.to_owned(),
            turn_id: turn_id.to_owned(),
            text: text.to_owned(),
            is_final: true,
            reply_target: None,
        });
        let sent = Box::pin(super::outbound::send_reply(inner, &reply)).await;
        log_frame("reply.text", conversation_id, turn_id, &sent, true);
        match sent {
            Ok(()) => {}
            Err(error) => match error.downcast_ref::<super::rpc::RpcFailure>() {
                // Queued for replay after the next hello.
                Some(super::rpc::RpcFailure::ConnectionLost) => {
                    tracing::debug!("ramflux unsolicited reply queued for replay");
                }
                _ => tracing::warn!(
                    %error,
                    "ramflux host refused an unsolicited turn; it is recorded locally and not retried"
                ),
            },
        }
        match session {
            Some(session) => Box::pin(record_reply(inner, conversation_id, turn_id, text, session)).await,
            None => tracing::debug!("ramflux unsolicited turn has no known session; its reply is not recorded"),
        }
        status(TurnState::Done, None)
    };
    let ended = Box::pin(super::outbound::send_reply(inner, &terminal)).await;
    log_frame("turn.status", conversation_id, turn_id, &ended, true);
    if let Err(error) = ended {
        tracing::debug!(%error, "ramflux unsolicited turn status was not answered");
    }
    // Every frame answered: nothing of the turn is left to replay. Otherwise
    // the next hello decides (see `Inner::settle_unsolicited_replay`).
    if !inner.rpc.has_pending(turn_id) {
        inner.unsolicited_turns.lock().remove(turn_id);
    }
}

/// `started`, the final `reply.surface`, then the terminal `turn.status`.
async fn write_surface_turn(inner: &Inner, conversation_id: &str, turn_id: &str, surface: SurfaceReply) {
    inner
        .unsolicited_turns
        .lock()
        .insert(turn_id.to_owned(), conversation_id.to_owned());
    let token = CancellationToken::new();
    inner.bind_turn(conversation_id, turn_id, token.clone());
    super::awareness::on_unsolicited_turn_started(
        inner,
        conversation_id,
        turn_id,
        surface.fallback_text.as_ref().map_or(0, String::len),
    );
    let _bound = Bound {
        inner,
        conversation_id,
        turn_id,
    };
    let status = |state: TurnState, error: Option<TurnError>| {
        RichReply::Status(TurnStatus {
            conversation_id: conversation_id.to_owned(),
            turn_id: turn_id.to_owned(),
            state,
            error,
            approval_id: None,
        })
    };
    let started = Box::pin(super::outbound::send_reply(inner, &status(TurnState::Started, None))).await;
    log_frame("turn.status", conversation_id, turn_id, &started, false);
    if let Err(error) = started {
        tracing::debug!(%error, "ramflux unsolicited surface turn start was not written");
    }
    let terminal = if token.is_cancelled() {
        status(
            TurnState::Failed,
            Some(TurnError {
                code: "cancelled".to_owned(),
                message: "cancelled".to_owned(),
            }),
        )
    } else if inner.is_group_conversation(conversation_id) {
        if let Some(fallback) = super::outbound::surface_fallback_text(&surface) {
            let reply = RichReply::Text(TextReply {
                conversation_id: conversation_id.to_owned(),
                turn_id: turn_id.to_owned(),
                text: fallback,
                is_final: true,
                reply_target: None,
            });
            let sent = Box::pin(super::outbound::send_reply(inner, &reply)).await;
            log_frame("reply.text", conversation_id, turn_id, &sent, true);
            match sent {
                Ok(()) => {}
                Err(error) => match error.downcast_ref::<super::rpc::RpcFailure>() {
                    Some(super::rpc::RpcFailure::ConnectionLost) => {
                        tracing::debug!("ramflux unsolicited group fallback text queued for replay");
                    }
                    _ => tracing::warn!(
                        %error,
                        "ramflux host refused an unsolicited group fallback text turn"
                    ),
                },
            }
        }
        status(TurnState::Done, None)
    } else {
        let sent = Box::pin(super::outbound::send_reply(inner, &RichReply::Surface(surface))).await;
        log_frame("reply.surface", conversation_id, turn_id, &sent, true);
        match sent {
            Ok(()) => {}
            Err(error) => match error.downcast_ref::<super::rpc::RpcFailure>() {
                Some(super::rpc::RpcFailure::ConnectionLost) => {
                    tracing::debug!("ramflux unsolicited surface queued for replay");
                }
                _ => tracing::warn!(
                    %error,
                    "ramflux host refused an unsolicited surface turn"
                ),
            },
        }
        status(TurnState::Done, None)
    };
    let ended = Box::pin(super::outbound::send_reply(inner, &terminal)).await;
    log_frame("turn.status", conversation_id, turn_id, &ended, true);
    if let Err(error) = ended {
        tracing::debug!(%error, "ramflux unsolicited surface turn status was not answered");
    }
    if !inner.rpc.has_pending(turn_id) {
        inner.unsolicited_turns.lock().remove(turn_id);
    }
}

/// One info line for a frame of an unsolicited turn: `sent` (the host
/// answered), `queued` (no connection; replayed after a later hello that lists
/// the token, only for a frame that is sealed to the outbox) or `dropped`
/// (with the reason class). Carries ids only, never text.
fn log_frame(method: &str, conversation_id: &str, turn_id: &str, result: &anyhow::Result<()>, replayable: bool) {
    let (outcome, reason) = match result {
        Ok(()) => ("sent", String::new()),
        Err(error) => match error.downcast_ref::<super::rpc::RpcFailure>() {
            Some(super::rpc::RpcFailure::ConnectionLost) if replayable => ("queued", "no_connection".to_owned()),
            Some(super::rpc::RpcFailure::ConnectionLost) => ("dropped", "no_connection".to_owned()),
            _ => ("dropped", crate::agent::diagnostics::error_class(error).to_string()),
        },
    };
    tracing::info!(
        method,
        conversation_id,
        turn_id,
        outcome,
        reason = %reason,
        "ramflux unsolicited frame"
    );
}

/// Append the reply of unsolicited turn `turn_id` to the triggering session's
/// log as its assistant message, as the terminal commit of a bridge reply
/// does (same key, `turn:<turn id>:assistant`, so a repeat writes one row).
/// It is written through the conversation's sealed scope, owned for erase by
/// the conversation: a conversation erase (`agent_revoked`), an account erase
/// (`agent_removed`) and the agent purge remove it; deleting one message does
/// not, as the turn has none. A failure is logged without content.
async fn record_reply(inner: &Inner, conversation_id: &str, turn_id: &str, text: &str, session: MessageEventScope) {
    let Some(account) = inner.account_id.lock().clone() else {
        tracing::warn!("ramflux unsolicited reply not recorded: the bridge account is not available");
        return;
    };
    let Some(base) = inner.attached_memory.lock().clone() else {
        tracing::warn!("ramflux unsolicited reply not recorded: no memory is attached");
        return;
    };
    let origin = crate::memory::erasure::ErasureOrigin::new(&account, conversation_id, "").conversation_owner();
    let memory = match inner
        .scoped_memory(base, &account, conversation_id)
        .with_erasure_origin(origin)
    {
        Ok(memory) => memory,
        Err(error) => {
            tracing::warn!(error = %crate::agent::diagnostics::error_class(&error), "ramflux unsolicited reply not recorded");
            return;
        }
    };
    let fabric = crate::memory::MemoryFabric::new(memory, inner.workspace_id.clone());
    let scope = session.with_sender("prx").with_run_id(turn_id);
    if let Err(error) = fabric
        .record_assistant_message_idempotent(
            scope,
            crate::agent::terminal::redact_persisted_text(text),
            format!("turn:{turn_id}:assistant"),
        )
        .await
    {
        tracing::warn!(error = %crate::agent::diagnostics::error_class(&error), "ramflux unsolicited reply not recorded");
    }
}
