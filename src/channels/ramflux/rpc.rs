//! Bidirectional JSON-RPC correlation.
//!
//! Outgoing request ids are `prx-N` so they do not collide with agent-host ids.
//! Replayable frames (every `reply.*` except `reply.typing`, and a terminal
//! `turn.status`) stay in the replay buffer until the host acks them, also
//! when they were produced while no host was connected.
//! Inbound `idempotency_key` values are remembered for ten minutes.
//!
//! An outgoing request has no deadline. Its wait ends on the answer, on a
//! disconnect ([`RpcHub::clear_writer`]), on a fence of its turn, or when the
//! turn named by its `turn_id` is cancelled. Progress frames (`reply.typing`,
//! a non-terminal `turn.status`, `tool.event`) are written in order and not
//! waited for: no waiter is kept for them, and a late answer is ignored.

use super::outbox::{Frame, FrameLog, LoadedFrame, RESERVE_BLOCK, Recorded, RowKey};
use super::protocol::{
    self, Envelope, ProtocolError, RpcErrorBody, RpcId, encode_bridge_call, is_reply_method, parse_envelope,
};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub(super) const DEDUPE_LIMIT: usize = 256;
pub(super) const DEDUPE_TTL: Duration = Duration::from_secs(600);

#[derive(Debug, thiserror::Error)]
pub enum RpcFailure {
    #[error("bridge connection lost")]
    ConnectionLost,
    /// The frame was written; its turn was cancelled before the answer.
    #[error("bridge request ended by turn cancellation")]
    Cancelled,
    #[error("bridge peer returned {code}: {message}")]
    Remote { code: i64, message: String },
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
}

struct Pending {
    /// Kept across a disconnect and sent again after the next hello.
    replayable: bool,
    /// The number of the `prx-N` id: the frame's place in replay order.
    seq: u64,
    turn_id: String,
    body: Vec<u8>,
    waiter: Option<oneshot::Sender<Result<Value, RpcFailure>>>,
    /// The stored outbox row of a replayable frame.
    durable: Option<RowKey>,
    /// A replayable frame produced while the account key was locked; it is
    /// sealed and stored once the key is available.
    seal_later: Option<SealLater>,
}

struct SealLater {
    conversation_id: String,
    final_reply: bool,
    terminal: bool,
}

/// Silence after which a turn waiting on its provider repeats `thinking`;
/// well under the host's 240 s per-turn diagnostic.
pub(super) const TURN_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(60);

/// When a bound turn last sent a frame, and a content frame.
#[derive(Debug, Clone, Copy)]
pub(super) struct FrameMarks {
    pub(super) last_frame: tokio::time::Instant,
    pub(super) last_content: Option<tokio::time::Instant>,
}

struct DedupeEntry {
    key: String,
    at: Instant,
    result: Value,
}

/// Correlates in-flight requests and remembers idempotent inbound results.
pub struct RpcHub {
    pub(super) turn_ids: std::sync::Arc<super::turn_ids::TurnIds>,
    next_id: AtomicU64,
    writer: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    pending: Mutex<HashMap<String, Pending>>,
    replay: Mutex<VecDeque<String>>,
    /// Cancellation of each live turn, by prx turn id. Kept apart from the
    /// channel's turn slots so a drained slot still ends its waits.
    turn_tokens: Mutex<HashMap<String, CancellationToken>>,
    /// Durable store of the replay set, once the channel is built.
    frame_log: Mutex<Option<Weak<dyn FrameLog>>>,
    /// Highest id covered by the stored ceiling; at or above it a new block is reserved.
    reserved_to: AtomicU64,
    /// Some pending frame waits for the account key to be stored.
    seal_pending: AtomicBool,
    /// A connection is open whose hello replay has not been flushed yet.
    /// A replayable frame produced meanwhile is queued, not written, so it
    /// cannot overtake an earlier unanswered frame on the wire. Changed only
    /// under the `pending` lock.
    replay_due: AtomicBool,
    erased_turns: Mutex<std::collections::HashSet<String>>,
    dedupe: Mutex<VecDeque<DedupeEntry>>,
    /// Frame marks of each bound turn, by prx turn id, for the keepalive of
    /// a turn waiting on a silent provider. Kept from bind to unbind.
    turn_frames: Mutex<HashMap<String, FrameMarks>>,
    #[cfg(test)]
    keepalive_interval: Mutex<Option<Duration>>,
    #[cfg(test)]
    writer_hold: Mutex<Option<crate::memory::sqlite::WriterHold>>,
    #[cfg(test)]
    writer_release: std::sync::Arc<crate::memory::sqlite::WriterRelease>,
    #[cfg(test)]
    writer_entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl RpcHub {
    #[cfg(test)]
    pub(super) fn volatile_empty(&self) -> bool {
        self.pending.lock().is_empty()
            && self.replay.lock().is_empty()
            && self.erased_turns.lock().is_empty()
            && self.turn_ids.is_empty()
    }
    #[must_use]
    pub fn new() -> Self {
        Self {
            turn_ids: std::sync::Arc::new(super::turn_ids::TurnIds::default()),
            next_id: AtomicU64::new(1),
            writer: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            replay: Mutex::new(VecDeque::new()),
            turn_tokens: Mutex::new(HashMap::new()),
            frame_log: Mutex::new(None),
            reserved_to: AtomicU64::new(0),
            seal_pending: AtomicBool::new(false),
            replay_due: AtomicBool::new(false),
            erased_turns: Mutex::new(std::collections::HashSet::new()),
            dedupe: Mutex::new(VecDeque::new()),
            turn_frames: Mutex::new(HashMap::new()),
            #[cfg(test)]
            keepalive_interval: Mutex::new(None),
            #[cfg(test)]
            writer_hold: Mutex::new(None),
            #[cfg(test)]
            writer_release: std::sync::Arc::new(crate::memory::sqlite::WriterRelease::new()),
            #[cfg(test)]
            writer_entered: Mutex::new(None),
        }
    }

    /// The next outbound request holds `memory`'s sqlite writer until its ack.
    #[cfg(test)]
    pub fn arm_writer_hold(&self, hold: crate::memory::sqlite::WriterHold) -> tokio::sync::oneshot::Receiver<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.writer_release.reset();
        *self.writer_entered.lock() = Some(tx);
        *self.writer_hold.lock() = Some(hold);
        rx
    }

    #[cfg(test)]
    async fn hold_writer_for_ack(&self) {
        let Some(hold) = self.writer_hold.lock().take() else {
            return;
        };
        let release = std::sync::Arc::clone(&self.writer_release);
        let entered = self.writer_entered.lock().take();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(entered) = entered {
                hold(&release, entered);
            }
        })
        .await;
    }

    /// Requests of `turn_id` end when `token` is cancelled.
    pub fn bind_turn_token(&self, turn_id: &str, token: CancellationToken) {
        self.turn_tokens.lock().insert(turn_id.to_owned(), token);
        self.turn_frames
            .lock()
            .entry(turn_id.to_owned())
            .or_insert_with(|| FrameMarks {
                last_frame: tokio::time::Instant::now(),
                last_content: None,
            });
    }

    pub fn unbind_turn_token(&self, turn_id: &str) {
        self.turn_tokens.lock().remove(turn_id);
        self.turn_frames.lock().remove(turn_id);
    }

    /// Store replayable frames through `log` from now on.
    pub(super) fn set_frame_log(&self, log: Weak<dyn FrameLog>) {
        *self.frame_log.lock() = Some(log);
    }

    fn log(&self) -> Option<Arc<dyn FrameLog>> {
        self.frame_log.lock().as_ref().and_then(Weak::upgrade)
    }

    /// Store a new id ceiling before `number` is used past the reserved block.
    fn reserve_ids(&self, number: u64) {
        if number < self.reserved_to.load(Ordering::Acquire) {
            return;
        }
        let ceiling = number.saturating_add(RESERVE_BLOCK);
        if self.log().is_some_and(|log| log.reserve(ceiling)) {
            self.reserved_to.fetch_max(ceiling, Ordering::AcqRel);
        }
    }

    /// Take over stored frames this process does not hold, and move the id
    /// counter past every id an earlier process used. Returns the sequence
    /// numbers taken over.
    pub(super) fn adopt(&self, frames: Vec<LoadedFrame>, floor: u64) -> Vec<u64> {
        self.next_id.fetch_max(floor, Ordering::AcqRel);
        let mut adopted = Vec::new();
        let erased = self.erased_turns.lock();
        let mut pending = self.pending.lock();
        let mut replay = self.replay.lock();
        for frame in frames {
            let id = format!("prx-{}", frame.seq);
            if pending.contains_key(&id) || erased.contains(&frame.internal_turn) {
                continue;
            }
            pending.insert(
                id.clone(),
                Pending {
                    replayable: true,
                    seq: frame.seq,
                    turn_id: frame.internal_turn,
                    body: frame.body,
                    waiter: None,
                    durable: Some(frame.key),
                    seal_later: None,
                },
            );
            push_replay(&mut replay, id);
            adopted.push(frame.seq);
        }
        adopted
    }

    /// Store the frames that waited for the account key.
    pub(super) fn retry_unsealed(&self) {
        if !self.seal_pending.swap(false, Ordering::AcqRel) {
            return;
        }
        let waiting: Vec<(String, u64, String, Vec<u8>, SealLater)> = {
            let mut pending = self.pending.lock();
            pending
                .iter_mut()
                .filter_map(|(key, entry)| {
                    let later = entry.seal_later.take()?;
                    Some((key.clone(), entry.seq, entry.turn_id.clone(), entry.body.clone(), later))
                })
                .collect()
        };
        for (key, seq, turn, body, later) in waiting {
            let conversation_id = later.conversation_id.clone();
            let frame = Frame {
                seq,
                internal_turn: &turn,
                conversation_id: &conversation_id,
                body: &body,
                final_reply: later.final_reply,
                terminal: later.terminal,
            };
            self.persist(&key, &frame, || later);
        }
    }

    /// Commit one replayable frame to the outbox. A storage fault keeps the
    /// frame in memory only, with one payload-free warning.
    fn persist(&self, key: &str, frame: &Frame<'_>, later: impl FnOnce() -> SealLater) {
        let Some(log) = self.log() else {
            return;
        };
        match log.record(frame) {
            Recorded::Stored(row) => {
                let mut pending = self.pending.lock();
                if let Some(entry) = pending.get_mut(key) {
                    entry.durable = Some(row);
                } else {
                    // Fenced or answered meanwhile: the row has no frame left.
                    drop(pending);
                    log.forget(&row);
                }
            }
            Recorded::Locked => {
                if let Some(entry) = self.pending.lock().get_mut(key) {
                    entry.seal_later = Some(later());
                    self.seal_pending.store(true, Ordering::Release);
                }
            }
            Recorded::Failed => {
                tracing::warn!("ramflux replay frame was not stored; it is kept in memory only");
            }
        }
    }

    /// Install the writer of a new connection. Replayable frames queue until
    /// [`Self::flush_replay`] has written the replay set after its hello.
    pub fn set_writer(&self, writer: mpsc::Sender<Vec<u8>>) {
        {
            let _pending = self.pending.lock();
            self.replay_due.store(true, Ordering::Release);
        }
        *self.writer.lock() = Some(writer);
    }

    /// Drop the writer. Non-reply waiters fail. Unacked `reply.*` stay queued.
    pub fn clear_writer(&self) {
        *self.writer.lock() = None;
        let mut pending = self.pending.lock();
        // Without a connection a frame fails its write and its waiter is
        // released, as before; the next connection queues again until its replay.
        self.replay_due.store(false, Ordering::Release);
        let mut replay = self.replay.lock();
        pending.retain(|id, entry| {
            if entry.replayable {
                if let Some(waiter) = entry.waiter.take() {
                    let _ = waiter.send(Err(RpcFailure::ConnectionLost));
                }
                if !replay.iter().any(|queued| queued == id) {
                    push_replay(&mut replay, id.clone());
                }
                true
            } else {
                if let Some(waiter) = entry.waiter.take() {
                    let _ = waiter.send(Err(RpcFailure::ConnectionLost));
                }
                false
            }
        });
    }

    /// Send a request and wait for its response, without a deadline. The
    /// wait ends on the answer, on disconnect or a fence of its turn, when the
    /// turn named by `params.turn_id` is cancelled, or when the caller drops it.
    ///
    /// # Errors
    ///
    /// Returns [`RpcFailure`] on disconnect, a remote error, or
    /// [`RpcFailure::Cancelled`] when the turn was cancelled after the frame
    /// was written. Unacked `reply.*` remain replayable in every case.
    pub async fn request(&self, method: &str, params: &Value) -> Result<Value, RpcFailure> {
        struct Detach<'a> {
            hub: &'a RpcHub,
            key: String,
        }
        impl Drop for Detach<'_> {
            fn drop(&mut self) {
                // A completed request is already gone; this only drops the
                // waiter of an abandoned one.
                self.hub.detach_waiter(&self.key);
            }
        }
        if is_progress(method, params) {
            // Enqueued on the writer before this returns, so wire order holds;
            // only the wait for the answer is left out.
            let (key, mut answer) = self.send_request(method, params).await?;
            self.detach_waiter(&key);
            if let Ok(Err(RpcFailure::Remote { code, .. })) = answer.try_recv() {
                tracing::debug!(code, "ramflux progress frame answered with an error");
            }
            return Ok(Value::Null);
        }
        let cancelled = params
            .get("turn_id")
            .and_then(Value::as_str)
            .and_then(|turn| self.turn_tokens.lock().get(turn).cloned());
        let (key, rx) = self.send_request(method, params).await?;
        let _detach = Detach { hub: self, key };
        let Some(cancelled) = cancelled else {
            return rx.await.unwrap_or(Err(RpcFailure::ConnectionLost));
        };
        tokio::select! {
            biased;
            received = rx => received.unwrap_or(Err(RpcFailure::ConnectionLost)),
            () = cancelled.cancelled() => Err(RpcFailure::Cancelled),
        }
    }

    /// Send a frame whose params already carry the wire turn id, for the
    /// prx turn `internal_turn`, without waiting for its answer.
    ///
    /// # Errors
    ///
    /// Returns [`RpcFailure`] when the frame cannot be encoded or written; a
    /// replayable frame then stays queued.
    pub(super) async fn post_as(&self, method: &str, params: &Value, internal_turn: &str) -> Result<(), RpcFailure> {
        let (key, _answer) = self.send_request_as(method, params, Some(internal_turn)).await?;
        self.detach_waiter(&key);
        Ok(())
    }

    /// Write a request frame now, after every frame written before it, and
    /// do not wait for its answer: an error answer is logged only when it has
    /// already arrived. A replayable frame keeps its replay entry until its
    /// answer or a fence, so a reconnect still delivers it.
    pub(super) async fn request_unanswered(&self, method: &str, params: &Value) -> Result<(), RpcFailure> {
        let (key, mut answer) = self.send_request(method, params).await?;
        self.detach_waiter(&key);
        if let Ok(Err(RpcFailure::Remote { code, .. })) = answer.try_recv() {
            tracing::debug!(code, method, "ramflux request answered with an error");
        }
        Ok(())
    }

    async fn send_request(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<(String, oneshot::Receiver<Result<Value, RpcFailure>>), RpcFailure> {
        self.send_request_as(method, params, None).await
    }

    async fn send_request_as(
        &self,
        method: &str,
        params: &Value,
        internal_turn: Option<&str>,
    ) -> Result<(String, oneshot::Receiver<Result<Value, RpcFailure>>), RpcFailure> {
        let number = self.next_id.fetch_add(1, Ordering::AcqRel);
        self.reserve_ids(number);
        let rpc_id = format!("prx-{number}");
        let id = RpcId::String(rpc_id.clone());
        let turn_id = internal_turn
            .or_else(|| params.get("turn_id").and_then(Value::as_str))
            .unwrap_or("turn");
        let idempotency = format!("{turn_id}:{number}");
        let mut params = reply_params_with_key(method, params, &idempotency);
        if internal_turn.is_none() {
            self.turn_ids.translate(&mut params);
        }
        let key = rpc_id;
        let replayable = replays(method, &params);
        let body = encode_bridge_call(&id, method, &params)?;
        let (tx, rx) = oneshot::channel();
        let deferred = {
            let erased = self.erased_turns.lock();
            if erased.contains(turn_id) {
                return Err(RpcFailure::ConnectionLost);
            }
            let mut pending = self.pending.lock();
            pending.insert(
                key.clone(),
                Pending {
                    replayable,
                    seq: number,
                    turn_id: turn_id.to_owned(),
                    body: body.clone(),
                    waiter: Some(tx),
                    durable: None,
                    seal_later: None,
                },
            );
            if replayable {
                push_replay(&mut self.replay.lock(), key.clone());
            }
            replayable && self.replay_due.load(Ordering::Acquire)
        };
        if method == protocol::METHOD_TURN_STATUS && params.get("state").and_then(Value::as_str) == Some("started") {
            // The turn is open from here until its terminal status is stored.
            if let Some(log) = self.log() {
                let conversation_id = params.get("conversation_id").and_then(Value::as_str).unwrap_or("");
                log.open_turn(turn_id, conversation_id, &body);
            }
        }
        if replayable {
            // Write before send: the row is committed before the writer sees
            // the frame. No lock is held across this synchronous write.
            self.retry_unsealed();
            let conversation_id = params.get("conversation_id").and_then(Value::as_str).unwrap_or("");
            let final_reply =
                method == protocol::METHOD_REPLY_TEXT && params.get("final").and_then(Value::as_bool) == Some(true);
            let terminal = method == protocol::METHOD_TURN_STATUS;
            let frame = Frame {
                seq: number,
                internal_turn: turn_id,
                conversation_id,
                body: &body,
                final_reply,
                terminal,
            };
            self.persist(&key, &frame, || SealLater {
                conversation_id: conversation_id.to_owned(),
                final_reply,
                terminal,
            });
            super::awareness::on_rpc_replayable_queued(
                std::ptr::from_ref(self) as usize,
                &key,
                turn_id,
                method != protocol::METHOD_TURN_STATUS,
                terminal,
            );
        }
        let content = replayable && method != protocol::METHOD_TURN_STATUS;
        if deferred {
            // The hello replay of this connection writes it, in order.
            self.note_turn_frame(turn_id, content);
            return Ok((key, rx));
        }
        // Without a writer a replayable frame stays queued for the next hello.
        match self.emit_live(body).await {
            // A connection opened since `deferred` was read: its hello replay
            // writes the frame, in order.
            Ok(LiveWrite::Queued) => {
                self.note_turn_frame(turn_id, content);
                return Ok((key, rx));
            }
            Ok(LiveWrite::Sent) => self.note_turn_frame(turn_id, content),
            Err(error) => {
                self.fail_emit(&key);
                return Err(error);
            }
        }
        #[cfg(test)]
        self.hold_writer_for_ack().await;
        Ok((key, rx))
    }

    /// A frame of bound turn `internal` was sent or queued for the hello
    /// replay; `content` for a `reply.*` other than typing.
    fn note_turn_frame(&self, internal: &str, content: bool) {
        if let Some(marks) = self.turn_frames.lock().get_mut(internal) {
            let now = tokio::time::Instant::now();
            marks.last_frame = now;
            if content {
                marks.last_content = Some(now);
            }
        }
    }

    /// Frame marks of bound turn `internal`; `None` once it is unbound.
    pub(super) fn turn_frame_marks(&self, internal: &str) -> Option<FrameMarks> {
        self.turn_frames.lock().get(internal).copied()
    }

    /// The keepalive interval a test set, if any.
    #[cfg(test)]
    pub(super) fn keepalive_override(&self) -> Option<Duration> {
        *self.keepalive_interval.lock()
    }

    /// Shorten the keepalive interval of this hub's turns.
    #[cfg(test)]
    pub(super) fn set_keepalive_interval(&self, interval: Duration) {
        *self.keepalive_interval.lock() = Some(interval);
    }

    pub(super) fn has_pending(&self, internal: &str) -> bool {
        self.pending.lock().values().any(|entry| entry.turn_id == internal)
    }

    /// Total number of unacknowledged replayable outbox frames currently tracked.
    #[must_use]
    pub(super) fn replayable_pending_count(&self) -> usize {
        self.pending.lock().values().filter(|entry| entry.replayable).count()
    }

    /// Sequence numbers of the unacknowledged replayable frames of `internal`.
    pub(super) fn replayable_seqs(&self, internal: &str) -> Vec<u64> {
        self.pending
            .lock()
            .values()
            .filter(|entry| entry.replayable && entry.turn_id == internal)
            .map(|entry| entry.seq)
            .collect()
    }

    /// Send a response frame. Failures are logged by the caller.
    ///
    /// # Errors
    ///
    /// Returns [`RpcFailure`] when the frame cannot be written.
    pub async fn respond(&self, id: &RpcId, result: &Value) -> Result<(), RpcFailure> {
        let body = protocol::encode_result(id, result)?;
        self.emit(body).await
    }

    /// Send an error response.
    ///
    /// # Errors
    ///
    /// Returns [`RpcFailure`] when the frame cannot be written.
    pub async fn respond_error(&self, id: &RpcId, error: &RpcErrorBody) -> Result<(), RpcFailure> {
        let body = protocol::encode_error(id, error)?;
        self.emit(body).await
    }

    /// Complete an outgoing request when its response arrives.
    pub fn complete(&self, id: &RpcId, body: Result<Value, RpcErrorBody>) {
        #[cfg(test)]
        self.writer_release.release();
        let key = id.to_string();
        let entry = self.pending.lock().remove(&key);
        self.replay.lock().retain(|queued| queued != &key);
        let Some(entry) = entry else {
            // A progress frame (no waiter kept) or an abandoned request.
            if let Err(error) = &body {
                tracing::debug!(code = error.code, "ramflux answer to a request no longer waited for");
            }
            return;
        };
        // The host answered: the stored row goes, also for a frame replayed
        // after a restart.
        if let (Some(row), Some(log)) = (entry.durable.as_ref(), self.log()) {
            log.forget(row);
        }
        let is_ok = body.is_ok();
        let result = match body {
            Ok(value) => Ok(value),
            Err(error) => Err(RpcFailure::Remote {
                code: error.code,
                message: error.message,
            }),
        };
        if let Some(waiter) = entry.waiter {
            let _ = waiter.send(result);
        }
        super::awareness::on_rpc_completed(std::ptr::from_ref(self) as usize, &key, is_ok, |tid| {
            self.has_pending(tid)
        });
    }

    /// Remove reply bodies and prevent later emissions for erased turns.
    pub fn fence_turns(&self, runs: &[String]) {
        if runs.is_empty() {
            return;
        }
        let mut erased = self.erased_turns.lock();
        tracing::debug!(?runs, "ramflux turn replay fence");
        erased.extend(runs.iter().cloned());
        let mut pending = self.pending.lock();
        let mut rows = Vec::new();
        pending.retain(|_, entry| {
            if !erased.contains(&entry.turn_id) {
                return true;
            }
            if let Some(waiter) = entry.waiter.take() {
                let _ = waiter.send(Err(RpcFailure::ConnectionLost));
            }
            rows.extend(entry.durable.take());
            false
        });
        self.replay.lock().retain(|id| pending.contains_key(id));
        drop(pending);
        drop(erased);
        super::awareness::on_turns_fenced(std::ptr::from_ref(self) as usize, runs);
        // The erase removes these rows itself; removing them here as well
        // keeps a fence without a completed erase from replaying them. The
        // removal writes to the store, so it runs off the caller: a fence on
        // the reader must not wait for a store writer that waits for an
        // answer only the reader can read.
        if let Some(log) = self.log().filter(|_| !rows.is_empty()) {
            let forget = move || {
                for row in &rows {
                    log.forget(row);
                }
            };
            if tokio::runtime::Handle::try_current().is_ok() {
                drop(crate::runtime::blocking::spawn_blocking(forget));
            } else {
                forget();
            }
        }
    }

    /// Resend unacknowledged replayable frames after a new hello, in
    /// sequence order (stored frames of an earlier process come first).
    /// Frames produced while this runs are queued and written by a later
    /// round; once a round finds nothing new, frames are written live again.
    pub async fn flush_replay(&self) {
        let mut sent = std::collections::HashSet::new();
        loop {
            let bodies: Vec<Vec<u8>> = {
                let pending = self.pending.lock();
                let mut replay = self.replay.lock();
                replay
                    .make_contiguous()
                    .sort_by_key(|id| pending.get(id).map_or(u64::MAX, |entry| entry.seq));
                let bodies: Vec<Vec<u8>> = replay
                    .iter()
                    .filter(|id| sent.insert((*id).clone()))
                    .filter_map(|id| pending.get(id).map(|entry| entry.body.clone()))
                    .collect();
                if bodies.is_empty() {
                    self.replay_due.store(false, Ordering::Release);
                    return;
                }
                bodies
            };
            for body in bodies {
                if self.emit(body).await.is_err() {
                    // Lost again: the next connection's hello replays the rest.
                    return;
                }
            }
        }
    }

    #[must_use]
    pub fn cached(&self, key: &str) -> Option<Value> {
        let mut queue = self.dedupe.lock();
        let now = Instant::now();
        queue.retain(|entry| now.saturating_duration_since(entry.at) < DEDUPE_TTL);
        queue
            .iter()
            .find(|entry| entry.key == key)
            .map(|entry| entry.result.clone())
    }

    pub fn remember(&self, key: String, result: Value) {
        let mut queue = self.dedupe.lock();
        queue.push_back(DedupeEntry {
            key,
            at: Instant::now(),
            result,
        });
        while queue.len() > DEDUPE_LIMIT {
            queue.pop_front();
        }
    }

    /// Classify a raw frame as a peer response or a peer request.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] when the frame is not JSON-RPC 2.0.
    pub fn parse(&self, bytes: &[u8]) -> Result<Envelope, ProtocolError> {
        parse_envelope(bytes)
    }

    /// Send a parse or transport error whose request id is null.
    pub async fn emit_null_error(&self, code: i64, message: &str) {
        let body = protocol::encode_null_error(code, message);
        if !body.is_empty() {
            let _ = self.emit(body).await;
        }
    }

    async fn emit(&self, body: Vec<u8>) -> Result<(), RpcFailure> {
        self.write(body, false).await.map(|_| ())
    }

    /// Write a newly produced frame. On a connection whose hello replay has
    /// not run yet, a replayable frame is left queued for that replay and a
    /// progress frame is dropped as without a connection, so nothing of a
    /// turn precedes the hello answer or the replayed frames.
    async fn emit_live(&self, body: Vec<u8>) -> Result<LiveWrite, RpcFailure> {
        self.write(body, true).await
    }

    async fn write(&self, body: Vec<u8>, live: bool) -> Result<LiveWrite, RpcFailure> {
        let writer = self.writer.lock().clone();
        let Some(writer) = writer else {
            return Err(RpcFailure::ConnectionLost);
        };
        let permit = writer.reserve().await.map_err(|_| RpcFailure::ConnectionLost)?;
        let value: Value = serde_json::from_slice(&body).map_err(ProtocolError::Json)?;
        let erased = self.erased_turns.lock();
        let pending = self.pending.lock();
        let entry = value.get("id").and_then(Value::as_str).and_then(|id| pending.get(id));
        if let Some(method) = value.get("method").and_then(Value::as_str) {
            if entry.is_none_or(|entry| erased.contains(&entry.turn_id)) {
                return Err(RpcFailure::ConnectionLost);
            }
            // `replay_due` changes only under the pending lock, which is held.
            if live && self.replay_due.load(Ordering::Acquire) {
                if entry.is_some_and(|entry| entry.replayable) {
                    return Ok(LiveWrite::Queued);
                }
                if is_progress(method, value.get("params").unwrap_or(&Value::Null)) {
                    return Err(RpcFailure::ConnectionLost);
                }
            }
        } else if value.get("method").is_some() {
            return Err(RpcFailure::ConnectionLost);
        }
        permit.send(body);
        Ok(LiveWrite::Sent)
    }

    fn fail_emit(&self, key: &str) {
        let mut pending = self.pending.lock();
        if let Some(entry) = pending.get_mut(key).filter(|entry| entry.replayable) {
            if let Some(waiter) = entry.waiter.take() {
                let _ = waiter.send(Err(RpcFailure::ConnectionLost));
            }
            return;
        }
        let removed = pending.remove(key);
        drop(pending);
        if let Some(entry) = removed {
            if let Some(waiter) = entry.waiter {
                let _ = waiter.send(Err(RpcFailure::ConnectionLost));
            }
        }
    }

    fn detach_waiter(&self, key: &str) {
        let mut pending = self.pending.lock();
        if let Some(entry) = pending.get_mut(key).filter(|entry| entry.replayable) {
            entry.waiter = None;
            return;
        }
        pending.remove(key);
    }
}

/// What [`RpcHub::emit_live`] did with a frame.
enum LiveWrite {
    /// Written to the connection.
    Sent,
    /// Left in the replay queue for this connection's hello replay.
    Queued,
}

fn reply_params_with_key(method: &str, params: &Value, key: &str) -> Value {
    if !is_reply_method(method) {
        return params.clone();
    }
    let mut owned = params.clone();
    if let Some(object) = owned.as_object_mut() {
        object
            .entry("idempotency_key")
            .or_insert_with(|| Value::String(key.to_string()));
    }
    owned
}

/// Whether a frame survives a disconnect: every `reply.*` except typing, and
/// a terminal `turn.status` (`done` or `failed`). Other statuses, typing and
/// `tool.event` describe a moment and are not sent again.
fn replays(method: &str, params: &Value) -> bool {
    if method == protocol::METHOD_TURN_STATUS {
        return matches!(params.get("state").and_then(Value::as_str), Some("done" | "failed"));
    }
    is_reply_method(method) && method != protocol::METHOD_REPLY_TYPING
}

/// Frames that report a moment of a running turn and are not waited for:
/// `reply.typing`, a non-terminal `turn.status` and `tool.event`.
fn is_progress(method: &str, params: &Value) -> bool {
    match method {
        protocol::METHOD_TURN_STATUS => !replays(method, params),
        protocol::METHOD_REPLY_TYPING | protocol::METHOD_TOOL_EVENT => true,
        _ => false,
    }
}

fn push_replay(replay: &mut VecDeque<String>, id: String) {
    if replay.iter().any(|queued| queued == &id) {
        return;
    }
    // Every unacknowledged replayable frame stays, in order, until its ack or a fence.
    replay.push_back(id);
}
