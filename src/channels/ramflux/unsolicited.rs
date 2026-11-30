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

use super::crypto::id_hash;
use super::{Inner, RamfluxChannel};
use crate::channels::rich::{RichReply, TextReply, TurnError, TurnState, TurnStatus};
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

/// Start an unsolicited turn with `text` in `conversation_id` on the live
/// bridge instance named `channel` (`ramflux:<id_hash(account)>`) of the
/// workspace. Returns at once; the frames are written by a detached task.
pub(crate) fn start_on(workspace_dir: &Path, channel: &str, conversation_id: &str, text: &str) -> Unsolicited {
    match super::registry::live_channel(workspace_dir, channel) {
        Some(channel) => channel.start_unsolicited(conversation_id, text),
        None => {
            tracing::info!(
                reason = Unsolicited::Unavailable.reason(),
                "ramflux unsolicited turn not started; the delivery is recorded locally"
            );
            Unsolicited::Unavailable
        }
    }
}

impl RamfluxChannel {
    /// Start an unsolicited turn in `conversation_id` (see the module docs).
    pub(crate) fn start_unsolicited(&self, conversation_id: &str, text: &str) -> Unsolicited {
        let outcome = self.inner.admit_unsolicited(conversation_id);
        if outcome.is_started() {
            let inner = Arc::clone(&self.inner);
            let conversation_id = conversation_id.to_owned();
            let text = text.to_owned();
            let turn_id = uuid::Uuid::new_v4().to_string();
            // Spawn: the frames wait for the host's answers without a deadline,
            // so the caller (a scheduler pass, a child's announcement) is not
            // held by them. No task-local is needed on this task: the turn is
            // addressed by its own conversation and turn id.
            tokio::spawn(Box::pin(async move {
                write_turn(&inner, &conversation_id, &turn_id, &text).await;
            }));
        } else if matches!(outcome, Unsolicited::UnknownConversation) {
            tracing::warn!(
                reason = outcome.reason(),
                "ramflux unsolicited turn not sent; the delivery is recorded locally"
            );
        } else {
            tracing::info!(
                reason = outcome.reason(),
                "ramflux unsolicited turn not started; the delivery is recorded locally"
            );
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
async fn write_turn(inner: &Inner, conversation_id: &str, turn_id: &str, text: &str) {
    let token = CancellationToken::new();
    inner.bind_turn(conversation_id, turn_id, token.clone());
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
    if let Err(error) = Box::pin(super::outbound::send_reply(inner, &status(TurnState::Started, None))).await {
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
        match Box::pin(super::outbound::send_reply(inner, &reply)).await {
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
        status(TurnState::Done, None)
    };
    if let Err(error) = Box::pin(super::outbound::send_reply(inner, &terminal)).await {
        tracing::debug!(%error, "ramflux unsolicited turn status was not answered");
    }
}
