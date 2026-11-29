//! Durable replay: every frame of the replay set survives a prx restart.
//!
//! A replayable frame is sealed with the account key and stored as one
//! `outbox` row before it is handed to the writer, indexed for erase under the
//! source message of its turn (or the conversation, for a frame without a
//! turn). The row goes when the host acknowledges the frame. After a hello
//! the stored rows that this process does not hold in memory are replayed
//! with their original JSON-RPC id and body, in sequence order, before any
//! new frame. Nothing of a frame's content is logged.
//!
//! The sequence is the number of the `prx-N` id. Ids are reserved in blocks
//! whose ceiling is stored, so a restarted process never hands out an id an
//! earlier process used.

use super::Inner;
use super::crypto::{CryptoError, id_hash};
use super::protocol::{self, TurnStatusParams};
use crate::channels::rich::TurnState;
use crate::memory::erasure::ErasureOrigin;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Blob kind of one stored frame.
const OUTBOX_KIND: &str = "outbox";
/// Blob kind of the reserved id ceiling of an account.
const SEQ_KIND: &str = "outbox_seq";
const SEQ_KEY: &str = "ceiling";
/// Ids reserved by one ceiling write.
pub(super) const RESERVE_BLOCK: u64 = 1024;
const PAYLOAD_VERSION: u8 = 1;

/// Where a stored frame lives: the hashed account and conversation and its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RowKey {
    account: String,
    conversation: String,
    key: String,
}

/// Outcome of storing one frame.
pub(super) enum Recorded {
    Stored(RowKey),
    /// The account key is locked; the frame is sealed when it unlocks.
    Locked,
    /// Storage is unavailable or failed; the frame stays in memory only.
    Failed,
}

/// One replayable frame as the hub hands it over for storage.
pub(super) struct Frame<'a> {
    pub seq: u64,
    pub internal_turn: &'a str,
    pub conversation_id: &'a str,
    pub body: &'a [u8],
    pub final_reply: bool,
    pub terminal: bool,
}

/// What the hub needs to store frames; implemented by the channel.
pub(super) trait FrameLog: Send + Sync {
    fn record(&self, frame: &Frame<'_>) -> Recorded;
    fn forget(&self, key: &RowKey);
    /// Store `ceiling` as the account's reserved id ceiling.
    fn reserve(&self, ceiling: u64) -> bool;
}

/// A stored frame read back after a restart or reconnect.
pub(super) struct LoadedFrame {
    pub seq: u64,
    pub key: RowKey,
    pub internal_turn: String,
    pub body: Vec<u8>,
}

/// Sealed row content.
#[derive(Serialize, Deserialize)]
struct StoredFrame {
    v: u8,
    seq: u64,
    turn: String,
    /// Hashed source message of the erase origin.
    source: String,
    conversation_id: String,
    wire_turn: String,
    final_reply: bool,
    terminal: bool,
    body: String,
}

fn row_key(seq: u64) -> String {
    id_hash(&format!("outbox:{seq}"))
}

/// Erase owner of the account-level id ceiling: the conversation owner of an
/// empty conversation, which only an account erase reaches.
fn ceiling_origin(account_id: &str) -> ErasureOrigin {
    ErasureOrigin::new(account_id, "", "").conversation_owner()
}

impl Inner {
    /// Remember the source message of a turn, for the erase index of its frames.
    pub(super) fn note_turn_source(&self, turn_id: &str, source_message_id: &str) {
        self.turn_sources
            .lock()
            .insert(turn_id.to_owned(), source_message_id.to_owned());
    }

    fn frame_origin(&self, account_id: &str, conversation_id: &str, turn_id: &str) -> ErasureOrigin {
        match self.turn_sources.lock().get(turn_id) {
            Some(source) => ErasureOrigin::new(account_id, conversation_id, source),
            None => ErasureOrigin::new(account_id, conversation_id, "").conversation_owner(),
        }
    }

    /// Read every stored frame of the account that opens, oldest first, and
    /// the next id this process may use. Rows of an erased origin, and rows
    /// that do not open under the account key, are removed.
    fn load_outbox(&self, account_id: &str) -> anyhow::Result<(Vec<(LoadedFrame, StoredFrame)>, u64)> {
        let backend = self.store.backend()?;
        let account = id_hash(account_id);
        let mut loaded = Vec::new();
        let mut floor = 1u64;
        for (conversation, key, blob) in backend.list_blobs_of_kind(&account, OUTBOX_KIND)? {
            let plaintext = match self.crypto.open(account_id, &conversation, &key, &blob) {
                Ok(plaintext) => plaintext,
                Err(CryptoError::AadMismatch | CryptoError::Truncated) => {
                    tracing::warn!("ramflux outbox row does not open; removed");
                    backend.remove_blob(&account, &conversation, OUTBOX_KIND, &key)?;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let Ok(stored) = serde_json::from_slice::<StoredFrame>(&plaintext) else {
                tracing::warn!("ramflux outbox row is not readable; removed");
                backend.remove_blob(&account, &conversation, OUTBOX_KIND, &key)?;
                continue;
            };
            let origin = ErasureOrigin {
                account: account.clone(),
                conversation: conversation.clone(),
                message: stored.source.clone(),
            };
            // Erase wins: a frame of an erased message is never sent again.
            if stored.v != PAYLOAD_VERSION || backend.is_deleted(&origin)? {
                backend.remove_blob(&account, &conversation, OUTBOX_KIND, &key)?;
                continue;
            }
            floor = floor.max(stored.seq.saturating_add(1));
            let frame = LoadedFrame {
                seq: stored.seq,
                key: RowKey {
                    account: account.clone(),
                    conversation,
                    key,
                },
                internal_turn: stored.turn.clone(),
                body: stored.body.clone().into_bytes(),
            };
            loaded.push((frame, stored));
        }
        loaded.sort_by_key(|(frame, _)| frame.seq);
        let origin = ceiling_origin(account_id);
        if let Some(bytes) = backend.get_blob(&origin.account, &origin.conversation, SEQ_KIND, SEQ_KEY)? {
            let ceiling = <[u8; 8]>::try_from(bytes.as_slice())
                .map(u64::from_be_bytes)
                .unwrap_or(0);
            floor = floor.max(ceiling);
        }
        Ok((loaded, floor))
    }

    /// The hello path: replay the stored frames this process does not hold,
    /// then everything queued in memory, all in sequence order. A turn whose
    /// final `reply.text` is stored without a terminal status (prx stopped
    /// between the two) then gets `turn.status done`. The caller spawns the
    /// `bridge_lost` statuses after this returns.
    pub(super) async fn flush_durable_replay(&self) {
        let account = self.account_id.lock().clone();
        let mut orphans = Vec::new();
        if let Some(account) = account {
            match self.load_outbox(&account) {
                Ok((loaded, floor)) => {
                    let (frames, stored): (Vec<_>, Vec<_>) = loaded.into_iter().unzip();
                    let adopted = self.rpc.adopt(frames, floor);
                    orphans = finals_without_terminal(&stored, &adopted);
                }
                Err(error) => tracing::warn!(%error, "ramflux stored replay was not read"),
            }
        }
        self.rpc.retry_unsealed();
        self.rpc.flush_replay().await;
        for orphan in orphans {
            let params = TurnStatusParams {
                conversation_id: &orphan.conversation_id,
                turn_id: &orphan.wire_turn,
                state: TurnState::Done,
                error: None,
                approval_id: None,
            };
            let Ok(params) = serde_json::to_value(&params) else {
                continue;
            };
            if let Err(error) = self
                .rpc
                .post_as(protocol::METHOD_TURN_STATUS, &params, &orphan.turn)
                .await
            {
                tracing::debug!(%error, "ramflux restored terminal status was not sent");
            }
        }
    }
}

/// A restored turn that needs its terminal status.
struct Orphan {
    turn: String,
    conversation_id: String,
    wire_turn: String,
}

/// Turns among the adopted rows with a final `reply.text` but no terminal
/// status, one entry per turn, in the order of their first row.
fn finals_without_terminal(stored: &[StoredFrame], adopted: &[u64]) -> Vec<Orphan> {
    let mut turns: HashMap<&str, (Option<&StoredFrame>, bool)> = HashMap::new();
    let mut order = Vec::new();
    for frame in stored.iter().filter(|frame| adopted.contains(&frame.seq)) {
        let entry = turns.entry(frame.turn.as_str()).or_insert_with(|| {
            order.push(frame.turn.as_str());
            (None, false)
        });
        if frame.final_reply {
            entry.0 = Some(frame);
        }
        entry.1 |= frame.terminal;
    }
    order
        .into_iter()
        .filter_map(|turn| match turns.get(turn) {
            Some((Some(frame), false)) => Some(Orphan {
                turn: frame.turn.clone(),
                conversation_id: frame.conversation_id.clone(),
                wire_turn: frame.wire_turn.clone(),
            }),
            _ => None,
        })
        .collect()
}

impl FrameLog for Inner {
    fn record(&self, frame: &Frame<'_>) -> Recorded {
        let Some(account) = self.account_id.lock().clone() else {
            return Recorded::Failed;
        };
        let Ok(backend) = self.store.backend() else {
            return Recorded::Failed;
        };
        let origin = self.frame_origin(&account, frame.conversation_id, frame.internal_turn);
        let key = row_key(frame.seq);
        let wire_turn = serde_json::from_slice::<serde_json::Value>(frame.body)
            .ok()
            .and_then(|value| value["params"]["turn_id"].as_str().map(str::to_owned))
            .unwrap_or_default();
        let Ok(body) = std::str::from_utf8(frame.body) else {
            return Recorded::Failed;
        };
        let stored = StoredFrame {
            v: PAYLOAD_VERSION,
            seq: frame.seq,
            turn: frame.internal_turn.to_owned(),
            source: origin.message.clone(),
            conversation_id: frame.conversation_id.to_owned(),
            wire_turn,
            final_reply: frame.final_reply,
            terminal: frame.terminal,
            body: body.to_owned(),
        };
        let Ok(payload) = serde_json::to_vec(&stored) else {
            return Recorded::Failed;
        };
        let blob = match self.crypto.seal(&account, &origin.conversation, &key, &payload) {
            Ok(blob) => blob,
            Err(CryptoError::Locked) => return Recorded::Locked,
            Err(_) => return Recorded::Failed,
        };
        if backend.put_blob(&origin, OUTBOX_KIND, &key, &blob).is_err() {
            return Recorded::Failed;
        }
        if frame.terminal {
            self.turn_sources.lock().remove(frame.internal_turn);
        }
        Recorded::Stored(RowKey {
            account: origin.account,
            conversation: origin.conversation,
            key,
        })
    }

    fn forget(&self, key: &RowKey) {
        self.forget_attachment_copy(key);
        let removed = self
            .store
            .backend()
            .and_then(|backend| backend.remove_blob(&key.account, &key.conversation, OUTBOX_KIND, &key.key));
        if let Err(error) = removed {
            tracing::warn!(%error, "ramflux acknowledged frame was not removed from the outbox");
        }
    }

    fn reserve(&self, ceiling: u64) -> bool {
        let Some(account) = self.account_id.lock().clone() else {
            return false;
        };
        let origin = ceiling_origin(&account);
        self.store
            .backend()
            .and_then(|backend| backend.put_blob(&origin, SEQ_KIND, SEQ_KEY, &ceiling.to_be_bytes()))
            .is_ok()
    }
}

// ── Reply attachments in the outbox (`bridge_object_ref_v1`) ─────────────────

/// One unacknowledged `reply.attachment` row of an account.
pub(super) struct PendingAttachment {
    /// Internal turn id of the frame.
    pub turn: String,
    pub conversation_id: String,
    pub attachment_id: String,
    pub size: u64,
    pub row: RowKey,
}

/// The attachment a stored `reply.attachment` frame carries, if it is one:
/// its id, its size, and whether it names a file (`object_name`).
fn attachment_of(stored: &StoredFrame) -> Option<(String, u64, bool)> {
    let body: serde_json::Value = serde_json::from_str(&stored.body).ok()?;
    if body.get("method").and_then(serde_json::Value::as_str) != Some(protocol::METHOD_REPLY_ATTACHMENT) {
        return None;
    }
    let params = body.get("params")?;
    let attachment_id = params.get("attachment_id")?.as_str()?.to_owned();
    let size = params.get("size").and_then(serde_json::Value::as_u64).unwrap_or(0);
    Some((attachment_id, size, params.get("object_name").is_some()))
}

impl Inner {
    /// Open one stored row of the account. `None` when it is gone or does
    /// not open.
    fn open_row(&self, account_id: &str, key: &RowKey) -> Option<StoredFrame> {
        let backend = self.store.backend().ok()?;
        let blob = backend
            .get_blob(&key.account, &key.conversation, OUTBOX_KIND, &key.key)
            .ok()??;
        let plaintext = self.crypto.open(account_id, &key.conversation, &key.key, &blob).ok()?;
        serde_json::from_slice(&plaintext).ok()
    }

    /// An acknowledged (or fenced) `reply.attachment` row takes its sealed
    /// copy with it: the host has the file, or the frame is never sent.
    fn forget_attachment_copy(&self, key: &RowKey) {
        let Some(account) = self.account_id.lock().clone() else {
            return;
        };
        if key.account != id_hash(&account) {
            return;
        }
        let Some(stored) = self.open_row(&account, key) else {
            return;
        };
        let Some((attachment_id, _, _)) = attachment_of(&stored) else {
            return;
        };
        let copy = super::storage::reply_output_key(&stored.turn, &attachment_id);
        let remove = move |inner: &Self| {
            if let Err(error) = inner
                .store
                .remove_reply_output(&account, &stored.conversation_id, &copy)
            {
                tracing::warn!(%error, "ramflux acknowledged attachment copy was not removed");
            }
        };
        // The copy may be large and is overwritten before removal: off the
        // socket reader when a runtime is there.
        match (tokio::runtime::Handle::try_current(), self.self_weak.upgrade()) {
            (Ok(runtime), Some(inner)) => {
                drop(runtime.spawn_blocking(move || remove(&inner)));
            }
            _ => remove(self),
        }
    }

    /// Every unacknowledged `reply.attachment` row of the account that names
    /// a file, read only.
    /// Rows that do not open are skipped (the replay path removes them).
    pub(super) fn pending_attachments(&self, account_id: &str) -> anyhow::Result<Vec<PendingAttachment>> {
        let backend = self.store.backend()?;
        let account = id_hash(account_id);
        let mut pending = Vec::new();
        for (conversation, key, blob) in backend.list_blobs_of_kind(&account, OUTBOX_KIND)? {
            let Ok(plaintext) = self.crypto.open(account_id, &conversation, &key, &blob) else {
                continue;
            };
            let Ok(stored) = serde_json::from_slice::<StoredFrame>(&plaintext) else {
                continue;
            };
            let Some((attachment_id, size, true)) = attachment_of(&stored) else {
                continue;
            };
            pending.push(PendingAttachment {
                turn: stored.turn,
                conversation_id: stored.conversation_id,
                attachment_id,
                size,
                row: RowKey {
                    account: account.clone(),
                    conversation,
                    key,
                },
            });
        }
        Ok(pending)
    }
}
