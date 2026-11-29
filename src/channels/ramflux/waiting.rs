//! Waiting turns: input admitted behind a running turn of its conversation.
//!
//! The admitted params are sealed with the account key and stored as one
//! `inbound` row under the erase index of their host message; memory keeps
//! only the message id and its reservation. A row is removed when its turn
//! binds. Rows survive bridge loss and restart and are resumed, oldest
//! first, after the next `bridge.hello` or `agent_online`. Nothing of the
//! content is logged.

use super::inbound::InboundError;
use super::protocol::InboundMessageParams;
use super::turn_queue::Waiting;
use super::{Inner, MessageKey};
use crate::channels::rich::RichMessage;
use serde_json::Value;

const PAYLOAD_VERSION: u8 = 1;

#[derive(serde::Deserialize)]
struct Stored {
    v: u8,
    source_message_id: String,
    params: Value,
}

impl Stored {
    fn decode(plaintext: &[u8]) -> anyhow::Result<(Self, InboundMessageParams)> {
        let stored: Self = serde_json::from_slice(plaintext)?;
        anyhow::ensure!(stored.v == PAYLOAD_VERSION, "unknown waiting row version");
        let params: InboundMessageParams = serde_json::from_value(stored.params.clone())?;
        Ok((stored, params))
    }
}

/// Seal and store one waiting message. Runs under the queue lock, so the
/// row exists before any pump can pop its id.
pub(super) fn store(
    inner: &Inner,
    account: Option<&str>,
    message: &RichMessage,
    source_message_id: &str,
    params: &Value,
) -> Result<(), InboundError> {
    let account = account.ok_or(InboundError::HelloRequired)?;
    let payload = serde_json::to_vec(&serde_json::json!({
        "v": PAYLOAD_VERSION,
        "source_message_id": source_message_id,
        "params": params,
    }))
    .map_err(|error| InboundError::Failed(error.to_string()))?;
    inner
        .store
        .put_waiting(
            &inner.crypto,
            account,
            &message.conversation_id,
            source_message_id,
            &message.message_id,
            &payload,
        )
        .map_err(|error| InboundError::Failed(error.to_string()))
}

impl Inner {
    /// Remove the stored row of a message that bound or was displaced.
    pub(super) fn forget_waiting(&self, conversation_id: &str, message_id: &str) {
        let Some(account) = self.account_id.lock().clone() else {
            return;
        };
        if let Err(error) = self.store.remove_waiting(&account, conversation_id, message_id) {
            tracing::warn!(%error, "ramflux waiting row was not removed");
        }
    }

    /// Rebuild the message the queue has just made the slot owner of. On
    /// failure the slot is given up and the caller moves on to the next id.
    pub(super) fn open_waiting(&self, conversation_id: &str, waiting: Waiting) -> Option<RichMessage> {
        let message_id = waiting.message_id.clone();
        match self.rebuild_waiting(conversation_id, waiting) {
            Ok(Some(message)) => return Some(message),
            Ok(None) => tracing::warn!("ramflux waiting message is gone; moving on"),
            Err(error) => {
                tracing::warn!(%error, "ramflux waiting message could not be opened; moving on");
                // A storage or key failure keeps the row for the next resume;
                // only a row that opened but does not decode is dropped.
                if error.downcast_ref::<super::storage::StorageError>().is_none() {
                    self.forget_waiting(conversation_id, &message_id);
                }
            }
        }
        self.claim_slot_message(conversation_id, &message_id);
        None
    }

    fn rebuild_waiting(&self, conversation_id: &str, waiting: Waiting) -> anyhow::Result<Option<RichMessage>> {
        let account = self
            .account_id
            .lock()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("bridge account missing"))?;
        let Some(plaintext) = self
            .store
            .load_waiting(&self.crypto, &account, conversation_id, &waiting.message_id)?
        else {
            return Ok(None);
        };
        let (stored, params) = Stored::decode(&plaintext)?;
        anyhow::ensure!(
            params.conversation_id == conversation_id && params.message_id == waiting.message_id,
            "waiting row identity changed"
        );
        self.note_derived(&params, &stored.source_message_id);
        let reservation = match waiting.reservation {
            Some(reservation) => reservation,
            None => self
                .rpc
                .turn_ids
                .reserve(
                    &params.conversation_id,
                    &params.message_id,
                    params.turn_id.as_deref(),
                    |run| self.rpc.has_pending(run),
                )
                .map_err(anyhow::Error::msg)?,
        };
        Ok(Some(super::inbound::rich_message(params, reservation)))
    }

    /// A derived surface-action turn is erased with its host message.
    fn note_derived(&self, params: &InboundMessageParams, source_message_id: &str) {
        if source_message_id != params.message_id {
            self.derived_messages.lock().insert(
                MessageKey::new(&params.conversation_id, &params.message_id),
                source_message_id.to_owned(),
            );
        }
    }
}
