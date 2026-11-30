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
//!
//! A turn is open from its `turn.status started` until its terminal status is
//! stored: one sealed `open_turn` row under the same erase origin as its
//! frames, tagged with the id of the process that wrote it. After a hello the
//! rows of earlier processes become a stored terminal status: `done` when the
//! turn's final `reply.text` was stored, `failed` with `prx_restarted`
//! otherwise. Rows of this process are never read as left over.

use super::Inner;
use super::crypto::{CryptoError, id_hash};
use super::protocol::{self, TurnStatusParams};
use crate::channels::rich::{TurnError, TurnState};
use crate::memory::erasure::ErasureOrigin;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Blob kind of one stored frame.
const OUTBOX_KIND: &str = "outbox";
/// Blob kind of the reserved id ceiling of an account.
const SEQ_KIND: &str = "outbox_seq";
const SEQ_KEY: &str = "ceiling";
/// Ids reserved by one ceiling write.
pub(super) const RESERVE_BLOCK: u64 = 1024;
const PAYLOAD_VERSION: u8 = 1;
/// Blob kind of one open turn.
const OPEN_KIND: &str = "open_turn";
const RESTARTED_CODE: &str = "prx_restarted";
const RESTARTED_MESSAGE: &str = "PRX restarted before this turn finished";

/// Id of this process, held in memory only: an `open_turn` row with another
/// id was left by an earlier process.
static PROCESS_ID: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| uuid::Uuid::new_v4().to_string());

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
    /// Store the open-turn row of `internal_turn`, whose `started` frame is `body`.
    fn open_turn(&self, internal_turn: &str, conversation_id: &str, body: &[u8]);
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
    /// The frame belongs to an unsolicited turn: it is replayed only after a
    /// hello that lists `bridge_unsolicited_turn_v1`.
    #[serde(default)]
    unsolicited: bool,
    body: String,
}

/// Sealed content of one open turn.
#[derive(Serialize, Deserialize)]
struct OpenTurn {
    v: u8,
    process: String,
    turn: String,
    /// Source message id of the turn; empty when it has none.
    source: String,
    conversation_id: String,
    wire_turn: String,
    /// The turn's final `reply.text` was stored.
    final_reply: bool,
    /// The turn is unsolicited (see [`StoredFrame`]).
    #[serde(default)]
    unsolicited: bool,
}

fn row_key(seq: u64) -> String {
    id_hash(&format!("outbox:{seq}"))
}

fn open_key(internal_turn: &str) -> String {
    id_hash(&format!("open_turn:{internal_turn}"))
}

fn wire_turn_of(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("params")
                .and_then(|params| params.get("turn_id"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default()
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
        self.turn_sources.lock().get(turn_id).map_or_else(
            || ErasureOrigin::new(account_id, conversation_id, "").conversation_owner(),
            |source| ErasureOrigin::new(account_id, conversation_id, source),
        )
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
    /// `bridge_lost` statuses after this returns. Turns an earlier process
    /// left open get their terminal status between the two.
    ///
    /// The frames of an unsolicited turn go out only when the hello just
    /// processed listed `bridge_unsolicited_turn_v1`. Otherwise every frame
    /// of such a turn, stored or in memory, is dropped for good with one
    /// warning per turn, and nothing is sent for it.
    pub(super) async fn flush_durable_replay(&self) {
        let account = self.account_id.lock().clone();
        let declared = self.auth.unsolicited_turn();
        let mut dropped = DroppedTurns::default();
        let mut orphans = Vec::new();
        let mut left_open = Vec::new();
        if let Some(account) = account.as_deref() {
            match self.load_outbox(account) {
                Ok((loaded, floor)) => {
                    let (loaded, refused): (Vec<_>, Vec<_>) = loaded
                        .into_iter()
                        .partition(|(_, stored)| declared || !stored.unsolicited);
                    for (frame, stored) in refused {
                        dropped.note(&stored.turn, &stored.conversation_id, &[frame.seq]);
                        self.forget(&frame.key);
                    }
                    let (frames, stored): (Vec<_>, Vec<_>) = loaded.into_iter().unzip();
                    let adopted = self.rpc.adopt(frames, floor);
                    orphans = finals_without_terminal(&stored, &adopted);
                    let terminal_turns: HashSet<&str> = stored
                        .iter()
                        .filter(|frame| frame.terminal)
                        .map(|frame| frame.turn.as_str())
                        .collect();
                    match self.left_open_turns(account, &terminal_turns, declared, &mut dropped) {
                        Ok(rows) => left_open = rows,
                        Err(error) => tracing::warn!(%error, "ramflux open turns were not read"),
                    }
                }
                Err(error) => tracing::warn!(%error, "ramflux stored replay was not read"),
            }
        }
        self.settle_unsolicited_replay(account.as_deref(), declared, dropped);
        self.rpc.retry_unsealed();
        self.rpc.flush_replay().await;
        // Before the orphans' `done`, so its record files them under their source.
        for row in &left_open {
            if !row.source.is_empty() {
                self.note_turn_source(&row.turn, &row.source);
            }
        }
        for orphan in &orphans {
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
        if let Some(account) = account.as_deref() {
            self.end_left_open_turns(account, left_open, &orphans).await;
        }
    }

    fn put_open_turn(&self, account_id: &str, origin: &ErasureOrigin, row: &OpenTurn) {
        let key = open_key(&row.turn);
        let stored = serde_json::to_vec(row)
            .map_err(anyhow::Error::from)
            .and_then(|payload| Ok(self.crypto.seal(account_id, &origin.conversation, &key, &payload)?))
            .and_then(|blob| self.store.backend()?.put_blob(origin, OPEN_KIND, &key, &blob));
        if let Err(error) = stored {
            tracing::warn!(%error, "ramflux open turn row was not stored");
        }
    }

    /// The final `reply.text` of an open turn is stored: a restart now ends
    /// the turn with `done`. A turn without an open row gets none.
    fn mark_open_final(&self, account_id: &str, origin: &ErasureOrigin, frame: &Frame<'_>, wire_turn: &str) {
        let key = open_key(frame.internal_turn);
        let exists = self
            .store
            .backend()
            .and_then(|backend| backend.get_blob(&origin.account, &origin.conversation, OPEN_KIND, &key));
        if !matches!(exists, Ok(Some(_))) {
            return;
        }
        let row = OpenTurn {
            v: PAYLOAD_VERSION,
            process: PROCESS_ID.clone(),
            turn: frame.internal_turn.to_owned(),
            source: self
                .turn_sources
                .lock()
                .get(frame.internal_turn)
                .cloned()
                .unwrap_or_default(),
            conversation_id: frame.conversation_id.to_owned(),
            wire_turn: wire_turn.to_owned(),
            final_reply: true,
            unsolicited: self.is_unsolicited(frame.internal_turn),
        };
        self.put_open_turn(account_id, origin, &row);
    }

    /// Open-turn rows left by earlier processes, oldest first. Rows of an
    /// erased origin and rows that do not open are removed; a row whose turn
    /// has a stored terminal frame (`terminal_turns`) is removed without a
    /// status, and so is the row of an unsolicited turn when the hello did
    /// not list the token (`declared`), which is added to `dropped`.
    fn left_open_turns(
        &self,
        account_id: &str,
        terminal_turns: &HashSet<&str>,
        declared: bool,
        dropped: &mut DroppedTurns,
    ) -> anyhow::Result<Vec<OpenTurn>> {
        let backend = self.store.backend()?;
        let account = id_hash(account_id);
        let mut left = Vec::new();
        for (conversation, key, blob) in backend.list_blobs_of_kind(&account, OPEN_KIND)? {
            let row = match self.crypto.open(account_id, &conversation, &key, &blob) {
                Ok(plaintext) => serde_json::from_slice::<OpenTurn>(&plaintext).ok(),
                Err(CryptoError::AadMismatch | CryptoError::Truncated) => None,
                Err(error) => return Err(error.into()),
            };
            let Some(row) = row.filter(|row| row.v == PAYLOAD_VERSION) else {
                tracing::warn!("ramflux open turn row is not readable; removed");
                backend.remove_blob(&account, &conversation, OPEN_KIND, &key)?;
                continue;
            };
            if row.process == *PROCESS_ID {
                continue;
            }
            let origin = if row.source.is_empty() {
                ErasureOrigin::new(account_id, &row.conversation_id, "").conversation_owner()
            } else {
                ErasureOrigin::new(account_id, &row.conversation_id, &row.source)
            };
            // Erase wins: nothing is reported for an erased source.
            if backend.is_deleted(&origin)? || terminal_turns.contains(row.turn.as_str()) {
                backend.remove_blob(&account, &conversation, OPEN_KIND, &key)?;
                continue;
            }
            if row.unsolicited && !declared {
                backend.remove_blob(&account, &conversation, OPEN_KIND, &key)?;
                dropped.note(&row.turn, &row.conversation_id, &[]);
                continue;
            }
            left.push(row);
        }
        Ok(left)
    }

    /// Report each turn an earlier process left open. The status is stored
    /// like any terminal status, which also removes the row; the row is then
    /// removed in any case, so a later hello or restart never reports the
    /// turn again.
    async fn end_left_open_turns(&self, account_id: &str, rows: Vec<OpenTurn>, orphans: &[Orphan]) {
        for row in rows {
            // An orphan got its `done` from the outbox above.
            if !orphans.iter().any(|orphan| orphan.turn == row.turn) {
                self.post_left_open_status(&row).await;
            }
            let removed = self.store.backend().and_then(|backend| {
                backend.remove_blob(
                    &id_hash(account_id),
                    &id_hash(&row.conversation_id),
                    OPEN_KIND,
                    &open_key(&row.turn),
                )
            });
            if let Err(error) = removed {
                tracing::warn!(%error, "ramflux open turn row was not removed");
            }
        }
    }

    /// `done` when the turn's final reply was stored, `prx_restarted` otherwise.
    async fn post_left_open_status(&self, row: &OpenTurn) {
        let error = TurnError {
            code: RESTARTED_CODE.to_owned(),
            message: RESTARTED_MESSAGE.to_owned(),
        };
        let params = TurnStatusParams {
            conversation_id: &row.conversation_id,
            turn_id: &row.wire_turn,
            state: if row.final_reply {
                TurnState::Done
            } else {
                TurnState::Failed
            },
            error: (!row.final_reply).then_some(&error),
            approval_id: None,
        };
        let Ok(params) = serde_json::to_value(&params) else {
            return;
        };
        if let Err(error) = self.rpc.post_as(protocol::METHOD_TURN_STATUS, &params, &row.turn).await {
            tracing::debug!(%error, "ramflux restarted turn status was not sent");
        }
    }
}

impl Inner {
    /// Whether `internal_turn` is an unsolicited turn of this process.
    fn is_unsolicited(&self, internal_turn: &str) -> bool {
        self.unsolicited_turns.lock().contains_key(internal_turn)
    }

    /// The hello's answer for the unsolicited turns of this process. When the
    /// hello listed the token, their frames replay as any reply does and only
    /// turns with nothing left are forgotten. When it did not, every such
    /// turn with an unanswered frame (or still running) joins `dropped`.
    /// Each dropped turn is then fenced (its frames and rows go and nothing
    /// more of it is written), its open-turn row is removed, and one warning
    /// names it. The reply already written to the session history stays.
    fn settle_unsolicited_replay(&self, account_id: Option<&str>, declared: bool, mut dropped: DroppedTurns) {
        let turns: Vec<(String, String)> = self
            .unsolicited_turns
            .lock()
            .iter()
            .map(|(turn, conversation)| (turn.clone(), conversation.clone()))
            .collect();
        for (turn, conversation_id) in turns {
            let seqs = self.rpc.replayable_seqs(&turn);
            let running = self.turn_bound(&conversation_id, &turn);
            if seqs.is_empty() && !running {
                self.unsolicited_turns.lock().remove(&turn);
            } else if !declared {
                dropped.note(&turn, &conversation_id, &seqs);
                self.unsolicited_turns.lock().remove(&turn);
            }
        }
        if dropped.turns.is_empty() {
            return;
        }
        let fenced: Vec<String> = dropped.turns.iter().map(|turn| turn.turn.clone()).collect();
        self.rpc.fence_turns(&fenced);
        let account = account_id.map(id_hash).unwrap_or_default();
        for turn in &dropped.turns {
            let conversation = id_hash(&turn.conversation_id);
            if account_id.is_some() {
                let removed = self
                    .store
                    .backend()
                    .and_then(|backend| backend.remove_blob(&account, &conversation, OPEN_KIND, &open_key(&turn.turn)));
                if let Err(error) = removed {
                    tracing::warn!(%error, "ramflux open turn row was not removed");
                }
            }
            tracing::warn!(
                account = %account,
                conversation = %conversation,
                turn = %turn.turn,
                frames = turn.seqs.len(),
                "ramflux unsolicited turn dropped from replay: the hello did not list \
                 bridge_unsolicited_turn_v1; its history entry is kept"
            );
        }
    }
}

/// One unsolicited turn dropped at a hello and its unanswered frames.
struct DroppedTurn {
    turn: String,
    conversation_id: String,
    seqs: HashSet<u64>,
}

/// The unsolicited turns dropped at one hello, in the order first seen.
#[derive(Default)]
struct DroppedTurns {
    turns: Vec<DroppedTurn>,
}

impl DroppedTurns {
    fn note(&mut self, turn: &str, conversation_id: &str, seqs: &[u64]) {
        if let Some(entry) = self.turns.iter_mut().find(|entry| entry.turn == turn) {
            entry.seqs.extend(seqs.iter().copied());
            return;
        }
        self.turns.push(DroppedTurn {
            turn: turn.to_owned(),
            conversation_id: conversation_id.to_owned(),
            seqs: seqs.iter().copied().collect(),
        });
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
        let wire_turn = wire_turn_of(frame.body);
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
            unsolicited: self.is_unsolicited(frame.internal_turn),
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
        if frame.final_reply {
            self.mark_open_final(&account, &origin, frame, &stored.wire_turn);
        }
        if frame.terminal {
            // The terminal status is stored: the turn is no longer open. A
            // crash before this removal leaves a row whose turn has a stored
            // terminal frame; the next hello removes it without a status.
            if let Err(error) = backend.remove_blob(
                &origin.account,
                &origin.conversation,
                OPEN_KIND,
                &open_key(frame.internal_turn),
            ) {
                tracing::warn!(%error, "ramflux open turn row was not removed");
            }
            self.turn_sources.lock().remove(frame.internal_turn);
            // Stored is enough for a stop by an agent update: the next
            // instance of the account replays the row.
            self.terminal_left(frame.conversation_id, frame.internal_turn);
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

    fn open_turn(&self, internal_turn: &str, conversation_id: &str, body: &[u8]) {
        let Some(account) = self.account_id.lock().clone() else {
            return;
        };
        let origin = self.frame_origin(&account, conversation_id, internal_turn);
        let row = OpenTurn {
            v: PAYLOAD_VERSION,
            process: PROCESS_ID.clone(),
            turn: internal_turn.to_owned(),
            source: self.turn_sources.lock().get(internal_turn).cloned().unwrap_or_default(),
            conversation_id: conversation_id.to_owned(),
            wire_turn: wire_turn_of(body),
            final_reply: false,
            unsolicited: self.is_unsolicited(internal_turn),
        };
        self.put_open_turn(&account, &origin, &row);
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
