//! Ramflux channel: a same-user Unix socket bridge.
//!
//! prx does not hold ramflux keys, does not sign, and does not know nodes or
//! gateways. The agent-host owns everything beyond the socket.

mod a2ui_surface;
mod accounts;
mod approval;
mod authorization;
pub(crate) mod awareness;
mod context;
pub mod crypto;
mod erase;
mod erase_index;
mod eraser;
mod hooks;
mod inbound;
mod inbox;
mod instances;
mod object_ref;
mod outbound;
mod outbox;
mod protocol;
mod registry;
mod roster;
mod rpc;
mod socket;
mod storage;
pub(crate) mod surface_schema;
mod tool_events;
pub(crate) mod turn_ids;
mod turn_queue;
pub(crate) mod unsolicited;
mod waiting;

pub(in crate::channels) use context::record_context_post;
pub(crate) use instances::{BridgeAgentPlan, agent_plan, bound_agent, is_bridge_channel, serving_agent};
pub use instances::{bridge_wanted, erase_account_data};
pub(crate) use registry::{any_live, reconcile, stop_all, turn_tracker};
pub(crate) use unsolicited::{send_in_session, start_on as start_unsolicited_turn};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod turnid_test_support;
#[cfg(test)]
pub(crate) use turnid_test_support::turnid_code_fixture;

use super::rich::{RichChannel, RichInbound, RichReply, TurnError, TurnState, TurnStatus};
use super::traits::{Channel, SendMessage};
use crate::config::RamfluxConfig;
use approval::ApprovalGate;
use async_trait::async_trait;
use authorization::Authority;
use parking_lot::Mutex;
use rpc::RpcHub;
use socket::unix_ms;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio_util::sync::CancellationToken;

struct TurnSlot {
    conversation_id: String,
    turn_id: String,
    token: CancellationToken,
    /// The turn's final `reply.text` or its terminal `turn.status` was handed
    /// to the RPC hub. A disconnect then neither cancels the turn nor reports
    /// it `bridge_lost`: it finishes, and replay delivers what it produced.
    final_output: bool,
    /// The turn reported `started`; it ends with a terminal status of its own.
    started: bool,
    /// The turn's terminal `turn.status` was stored, written, or replaced by
    /// its `bridge_lost` status.
    terminal: bool,
}

struct LostTurn {
    conversation_id: String,
    turn_id: String,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct MessageKey {
    conversation: String,
    message: String,
}
impl MessageKey {
    fn new(conversation: &str, message: &str) -> Self {
        Self {
            conversation: conversation.to_owned(),
            message: message.to_owned(),
        }
    }
}

#[derive(Clone)]
struct TurnMessage {
    key: MessageKey,
    source: String,
}

// A forwarding future owns the pre-bind slot. Binding removes slot_messages;
// aborted/dropped forwarding releases only a still-unclaimed slot.
struct ForwardSlot {
    inner: Arc<Inner>,
    conversation: String,
    message: String,
    armed: bool,
    reservation: Option<Arc<turn_ids::Reservation>>,
}
impl ForwardSlot {
    const fn disarm(&mut self) {
        self.armed = false;
    }
}
impl Drop for ForwardSlot {
    fn drop(&mut self) {
        let released = {
            let _admission = self.inner.admission.lock();
            self.armed
                && self.reservation.as_ref().is_none_or(|owner| owner.may_release_slot())
                && self.inner.claim_slot_message(&self.conversation, &self.message)
        };
        // Pumping can spawn another owned future. Its immediate destruction
        // during runtime shutdown must not re-enter the admission mutex.
        if released {
            self.inner.pump_next(&self.conversation, &self.message);
        }
    }
}

pub(crate) struct TrackedMessage {
    pub conversation_id: String,
    pub objects: Vec<String>,
    pub sender: super::rich::Sender,
}

pub(crate) struct Inner {
    self_weak: std::sync::Weak<Self>,
    config: RamfluxConfig,
    admission: Mutex<()>,
    /// Conversations whose revocation erase is running, with their count.
    revoking: Mutex<HashMap<String, usize>>,
    /// Account-wide erases (removal, cross-conversation retrieval) running.
    revoking_all: AtomicU64,
    socket_path: PathBuf,
    /// Registry and routing name: `ramflux:<id_hash(account)>` for an
    /// account instance, `ramflux` for an instance bound at its first hello.
    name: String,
    auth: Arc<Authority>,
    rpc: Arc<RpcHub>,
    approvals: Arc<ApprovalGate>,
    shutdown: CancellationToken,
    hello_done: AtomicBool,
    paused: AtomicBool,
    writer_ready: AtomicBool,
    connection_open: AtomicBool,
    started: AtomicBool,
    start_lock: AsyncMutex<()>,
    last_ping_ms: AtomicU64,
    account_id: Mutex<Option<String>>,
    inbound_tx: Mutex<Option<mpsc::Sender<RichInbound>>>,
    /// A listener installed a new `inbound_tx`.
    inbound_changed: tokio::sync::Notify,
    /// The accept loop started by [`RamfluxChannel::start`].
    accept_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// [`RamfluxChannel::stop`] runs: no new turn binds.
    stopping: AtomicBool,
    /// Turns that an agent update stopped, with whether each reported
    /// `started`, until their terminal status is stored or sent.
    stopped_turns: Mutex<HashMap<String, bool>>,
    turns: Mutex<HashMap<String, Vec<TurnSlot>>>,
    turns_changed: tokio::sync::Notify,
    tracked: Mutex<HashMap<MessageKey, TrackedMessage>>,
    derived_messages: Mutex<HashMap<MessageKey, String>>,
    deleting: Mutex<std::collections::HashSet<(String, String, String)>>,
    conversations: Mutex<HashMap<String, super::rich::Chat>>,
    reply_targets: Mutex<HashMap<String, String>>,
    attached_memory: Mutex<Option<Arc<dyn crate::memory::Memory>>>,
    histories: Mutex<Option<super::ConversationHistoryMap>>,
    history_sessions: Mutex<HashMap<String, std::collections::HashSet<String>>>,
    attachments: Mutex<HashMap<MessageKey, Vec<super::rich::AttachmentRef>>>,
    task_versions: Mutex<HashMap<String, u64>>,
    /// Tool calls of each live turn that reported `started` and no final
    /// event, by internal turn id (see [`tool_events`]).
    open_tools: Mutex<HashMap<String, tool_events::OpenTools>>,
    slot_messages: Mutex<std::collections::HashSet<MessageKey>>,
    slot_turns: Mutex<HashMap<String, TurnMessage>>,
    /// Admitted unmentioned group posts awaiting context-only recording.
    context_posts: Mutex<std::collections::HashSet<MessageKey>>,
    /// Per-group durable history epoch cache (advanced by `/new`).
    group_epochs: Mutex<HashMap<String, u64>>,
    /// Per-group consecutive `HeadlessAi` mentioned turn counter (reset on any `Human` group post).
    bot_hops: Mutex<HashMap<String, u32>>,
    /// Short-lived bounded cache of `group.peers` results per `(host_id, conversation_id)`.
    roster_cache: Mutex<roster::GroupRosterCache>,
    /// Per-turn cumulative mention tracker enforcing the 8-mention cap across chunks.
    turn_mentions: Mutex<roster::TurnMentionBudgets>,
    /// Observed own `principal_id` from a self-echo frame, if seen.
    self_principal_id: Mutex<Option<String>>,
    expected_peer: Mutex<Option<u32>>,
    scopes: Mutex<HashMap<(String, String), Arc<dyn crate::memory::Memory>>>,
    message_memories: Mutex<HashMap<MessageKey, Arc<dyn crate::memory::Memory>>>,
    erase_tx: Mutex<Option<mpsc::UnboundedSender<eraser::EraseJob>>>,
    eraser: Mutex<Option<tokio::task::JoinHandle<()>>>,
    eraser_started: AtomicBool,
    /// Host task intents in the order their versions were assigned (see
    /// [`outbound::run_task_updates`]).
    task_update_tx: Mutex<Option<mpsc::UnboundedSender<outbound::TaskUpdateJob>>>,
    task_updater: Mutex<Option<tokio::task::JoinHandle<()>>>,
    task_updater_started: AtomicBool,
    lost_status: Mutex<Vec<LostTurn>>,
    /// Turns reported (or to be reported) `bridge_lost`. Their own terminal
    /// status is not sent, so a turn never gets two terminal statuses.
    lost_turns: Mutex<std::collections::HashSet<String>>,
    /// Source message of each turn, kept until its terminal status is stored,
    /// so every outbox row of the turn is indexed for erase under it.
    turn_sources: Mutex<HashMap<String, String>>,
    /// Unsolicited turns of this process (prx turn id to conversation id),
    /// so their outbox rows carry the marker the hello replay checks.
    unsolicited_turns: Mutex<HashMap<String, String>>,
    crypto: Arc<crypto::AccountCrypto>,
    store: storage::ChannelStore,
    queue: turn_queue::TurnQueue,
    workspace_id: String,
    persona: Mutex<Option<accounts::Persona>>,
    /// The persona of the agent this instance is bound to (none when unbound);
    /// it becomes the live persona at every hello.
    bound_persona: accounts::Persona,
    /// The `object_dir` of the latest hello (`bridge_object_ref_v1`), checked
    /// at hello; `None` when that hello named none.
    object_dir: Mutex<Option<PathBuf>>,
    #[cfg(test)]
    forward_pause: Mutex<Option<(tokio::sync::oneshot::Sender<()>, Arc<tokio::sync::Barrier>)>>,
    #[cfg(test)]
    forward_abort: Mutex<Option<tokio::task::AbortHandle>>,
    #[cfg(test)]
    forward_release: Mutex<Option<Arc<tokio::sync::Barrier>>>,
}

impl Inner {
    fn try_claim_connection(&self) -> bool {
        self.connection_open
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn release_connection(&self) {
        self.connection_open.store(false, Ordering::Release);
        self.writer_ready.store(false, Ordering::Release);
    }

    fn note_ping(&self, now_ms: u64) {
        self.last_ping_ms.store(now_ms, Ordering::Release);
        self.writer_ready.store(true, Ordering::Release);
    }

    fn set_account(&self, account_id: &str) {
        *self.account_id.lock() = Some(account_id.to_string());
    }

    fn healthy(&self) -> bool {
        if !self.writer_ready.load(Ordering::Acquire) {
            return false;
        }
        let last = self.last_ping_ms.load(Ordering::Acquire);
        if last == 0 {
            return false;
        }
        socket::ping_is_fresh(last, unix_ms())
    }

    /// Hand `event` to the listener. A closed listener is waited out: the
    /// next channels component installs its own (an instance kept across a
    /// config generation), unless this instance shuts down first.
    async fn emit_inbound(&self, mut event: RichInbound) -> Result<(), inbound::InboundError> {
        loop {
            let changed = self.inbound_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let Some(tx) = self.inbound_tx.lock().clone() else {
                return Err(inbound::InboundError::Failed("rich listener unavailable".to_owned()));
            };
            if tx.is_closed() {
                tokio::select! {
                    () = &mut changed => continue,
                    () = self.shutdown.cancelled() => {
                        return Err(inbound::InboundError::Failed("rich listener closed".to_string()));
                    }
                }
            }
            match tx.send(event).await {
                Ok(()) => return Ok(()),
                Err(mpsc::error::SendError(returned)) => event = returned,
            }
        }
    }

    fn emit_message(
        self: &Arc<Self>,
        message: super::rich::RichMessage,
    ) -> impl std::future::Future<Output = Result<(), inbound::InboundError>> + Send + 'static {
        // Construct ownership before returning the future, including for a
        // future that is dropped without ever being polled.
        let mut guard = ForwardSlot {
            inner: Arc::clone(self),
            conversation: message.conversation_id.clone(),
            message: message.message_id.clone(),
            armed: true,
            reservation: message.reservation.clone(),
        };
        async move {
            guard.inner.emit_inbound(RichInbound::Message(message)).await?;
            guard.disarm();
            Ok(())
        }
    }

    fn track_message(&self, message_id: &str, tracked: TrackedMessage) {
        self.tracked
            .lock()
            .entry(MessageKey::new(&tracked.conversation_id, message_id))
            .or_insert(tracked);
    }

    fn take_tracked(&self, conversation_id: &str, message_id: &str) -> Option<TrackedMessage> {
        self.tracked
            .lock()
            .remove(&MessageKey::new(conversation_id, message_id))
    }

    fn remember_reply_target(&self, conversation_id: &str, target: &str) {
        if !target.is_empty() {
            self.reply_targets
                .lock()
                .insert(conversation_id.to_string(), target.to_string());
        }
    }

    fn reply_target_for(&self, conversation_id: &str) -> Option<String> {
        self.reply_targets.lock().get(conversation_id).cloned()
    }

    fn bind_turn(&self, conversation_id: &str, turn_id: &str, token: CancellationToken) {
        if self.stopped_turns.lock().contains_key(turn_id) {
            // Claimed before an agent update stopped this instance.
            token.cancel();
        }
        self.rpc.turn_ids.bind_direct(conversation_id, turn_id);
        self.rpc.bind_turn_token(turn_id, token.clone());
        let mut turns = self.turns.lock();
        let slots = turns.entry(conversation_id.to_string()).or_default();
        if let Some(existing) = slots.iter_mut().find(|slot| slot.turn_id == turn_id) {
            existing.token = token;
            return;
        }
        slots.push(TurnSlot {
            conversation_id: conversation_id.to_string(),
            turn_id: turn_id.to_string(),
            token,
            final_output: false,
            started: false,
            terminal: false,
        });
    }

    /// Note that `turn_id` reported `started`.
    fn note_turn_started(&self, conversation_id: &str, turn_id: &str) {
        let mut turns = self.turns.lock();
        if let Some(slot) = turns
            .get_mut(conversation_id)
            .and_then(|slots| slots.iter_mut().find(|slot| slot.turn_id == turn_id))
        {
            slot.started = true;
        }
        if let Some(started) = self.stopped_turns.lock().get_mut(turn_id) {
            *started = true;
        }
    }

    /// Note that a final reply (or, with `terminal`, a terminal status) of
    /// `turn_id` is being handed to the RPC hub. Returns false for a terminal
    /// status of a turn already reported `bridge_lost`: that status is not
    /// sent. The turn slots' lock orders this against [`Self::on_bridge_lost`].
    fn note_final_output(&self, conversation_id: &str, turn_id: &str, terminal: bool) -> bool {
        let mut turns = self.turns.lock();
        if terminal && self.lost_turns.lock().remove(turn_id) {
            return false;
        }
        if let Some(slot) = turns
            .get_mut(conversation_id)
            .and_then(|slots| slots.iter_mut().find(|slot| slot.turn_id == turn_id))
        {
            slot.final_output = true;
        }
        true
    }

    fn unbind_turn(&self, conversation_id: &str, turn_id: &str) {
        self.rpc.turn_ids.unbind(turn_id);
        self.rpc.unbind_turn_token(turn_id);
        self.turn_mentions.lock().clear_turn(turn_id);
        let mut turns = self.turns.lock();
        if let Some(slots) = turns.get_mut(conversation_id) {
            slots.retain(|slot| slot.turn_id != turn_id);
            if slots.is_empty() {
                turns.remove(conversation_id);
            }
        }
        let message_id = self.slot_turns.lock().remove(turn_id);
        drop(turns);
        self.note_stopped_unbound(turn_id);
        self.turns_changed.notify_waiters();
        awareness::sync_bridge_state(self, awareness::BridgeStateHint::TurnOrOutboxChanged);
        if let Some(message_id) = message_id {
            self.message_memories.lock().remove(&message_id.key);
            self.pump_next(conversation_id, &message_id.key.message);
        }
    }

    fn cancel_tokens(&self, conversation_id: &str) {
        let slots = self.turns.lock();
        if let Some(slots) = slots.get(conversation_id) {
            for slot in slots {
                slot.token.cancel();
            }
        }
    }

    fn cancel_conversation(&self, conversation_id: &str) {
        self.cancel_tokens(conversation_id);
        self.queue.drain(conversation_id);
        self.rpc.turn_ids.release_unbound(Some(conversation_id));
        self.slot_messages
            .lock()
            .retain(|key| key.conversation != conversation_id);
        self.context_posts
            .lock()
            .retain(|key| key.conversation != conversation_id);
    }

    /// Cancel every running (bound) turn of the conversation. Waiting
    /// messages keep their place. `false` when none is running.
    fn cancel_running(&self, conversation_id: &str) -> bool {
        let turns = self.turns.lock();
        let Some(slots) = turns.get(conversation_id).filter(|slots| !slots.is_empty()) else {
            return false;
        };
        for slot in slots {
            slot.token.cancel();
        }
        true
    }

    fn cancel_turn(&self, conversation_id: &str, turn_id: &str) -> bool {
        let turns = self.turns.lock();
        let Some(slot) = turns
            .get(conversation_id)
            .and_then(|slots| slots.iter().find(|slot| slot.turn_id == turn_id))
        else {
            return false;
        };
        slot.token.cancel();
        // The guard releases ownership after the last write has completed.
        true
    }

    /// Release `message_id`'s slot and start the next waiting message. A
    /// waiting message that cannot be opened gives up its slot to the next.
    fn pump_next(&self, conversation_id: &str, message_id: &str) {
        let mut finished = message_id.to_owned();
        while let Some(next) = self.queue.finish_owned(conversation_id, &finished) {
            let id = next.message_id.clone();
            self.note_slot_message(conversation_id, &id);
            if let Some(message) = self.open_waiting(conversation_id, next) {
                if let Some(inner) = self.self_weak.upgrade() {
                    let emitting = inner.emit_message(message);
                    tokio::spawn(async move {
                        if let Err(error) = emitting.await {
                            tracing::debug!(%error, "ramflux queued message was not delivered");
                        }
                    });
                }
                return;
            }
            finished = id;
        }
    }

    fn source_message_id(&self, conversation: &str, message: &str) -> String {
        self.derived_messages
            .lock()
            .get(&MessageKey::new(conversation, message))
            .cloned()
            .unwrap_or_else(|| message.to_owned())
    }

    fn resume_delete(&self, account: &str, conversation: &str, message: &str) {
        let ready = {
            let _admission = self.admission.lock();
            self.deleting
                .lock()
                .remove(&(account.to_owned(), conversation.to_owned(), message.to_owned()));
            let ready = self.queue.resume_delete(conversation, message);
            for next in &ready {
                self.note_slot_message(conversation, &next.message_id);
            }
            ready
        };
        let mut messages = Vec::with_capacity(ready.len());
        for next in ready {
            let id = next.message_id.clone();
            match self.open_waiting(conversation, next) {
                Some(message) => messages.push(message),
                None => self.pump_next(conversation, &id),
            }
        }
        if let Some(inner) = self.self_weak.upgrade() {
            let emitting: Vec<_> = messages.into_iter().map(|next| inner.emit_message(next)).collect();
            tokio::spawn(async move {
                for emitting in emitting {
                    if emitting.await.is_err() {
                        break;
                    }
                }
            });
        }
    }

    fn cancel_message(&self, conversation_id: &str, message_id: &str) -> Vec<MessageKey> {
        let mut family = vec![MessageKey::new(conversation_id, message_id)];
        family.extend(
            self.derived_messages
                .lock()
                .iter()
                .filter(|(key, source)| key.conversation == conversation_id && source.as_str() == message_id)
                .map(|(key, _)| key.clone()),
        );
        for key in &family {
            self.queue.remove_queued(conversation_id, &key.message);
            self.rpc.turn_ids.release_message(conversation_id, &key.message);
            self.context_posts.lock().remove(key);
        }
        let run_ids: Vec<String> = self
            .slot_turns
            .lock()
            .iter()
            .filter(|(_, id)| id.key.conversation == conversation_id && id.source == message_id)
            .map(|(run, _)| run.clone())
            .collect();
        self.rpc.fence_turns(&run_ids);
        for run in run_ids {
            self.cancel_turn(conversation_id, &run);
        }
        family
            .into_iter()
            .filter(|key| self.slot_messages.lock().remove(key))
            .collect()
    }

    fn pump_cancelled(&self, released: Vec<MessageKey>) {
        for key in released {
            self.pump_next(&key.conversation, &key.message);
        }
    }

    async fn wait_message(&self, conversation_id: &str, message_id: &str) {
        loop {
            let notified = self.turns_changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self
                .slot_turns
                .lock()
                .values()
                .any(|id| id.key.conversation == conversation_id && id.source == message_id)
            {
                return;
            }
            notified.await;
        }
    }

    fn cancel_all(&self) {
        let slots = self.drain_turns();
        for slot in slots {
            slot.token.cancel();
        }
        self.queue.drain_all();
        self.rpc.turn_ids.release_unbound(None);
        self.slot_messages.lock().clear();
        self.context_posts.lock().clear();
    }

    fn drain_turns(&self) -> Vec<TurnSlot> {
        let mut turns = self.turns.lock();
        let mut slots = Vec::new();
        for (_, batch) in turns.drain() {
            slots.extend(batch);
        }
        slots
    }

    /// A turn that already handed over its final output keeps running and
    /// stays bound, so it ends and releases its slot as usual. Every other
    /// turn is cancelled and reported `bridge_lost` after the next hello.
    fn on_bridge_lost(&self) {
        let mut lost_turn_ids = Vec::new();
        let mut kept_turn_ids = Vec::new();
        let kept = {
            let mut turns = self.turns.lock();
            let mut lost_turns = self.lost_turns.lock();
            let mut lost = self.lost_status.lock();
            for slots in turns.values_mut() {
                slots.retain(|slot| {
                    if slot.final_output {
                        kept_turn_ids.push(slot.turn_id.clone());
                        return true;
                    }
                    slot.token.cancel();
                    lost_turn_ids.push(slot.turn_id.clone());
                    lost_turns.insert(slot.turn_id.clone());
                    lost.push(LostTurn {
                        conversation_id: slot.conversation_id.clone(),
                        turn_id: slot.turn_id.clone(),
                    });
                    false
                });
            }
            turns.retain(|_, slots| !slots.is_empty());
            let slot_turns = self.slot_turns.lock();
            turns
                .values()
                .flatten()
                .filter_map(|slot| slot_turns.get(&slot.turn_id).map(|message| message.key.clone()))
                .map(|key| (key.conversation, key.message))
                .collect::<Vec<_>>()
        };
        self.hello_done.store(false, Ordering::Release);
        self.auth.clear_hello();
        self.clear_group_rosters();
        self.turn_mentions.lock().clear_turns(&lost_turn_ids);
        // A kept turn holds its conversation's slot until it releases it, so
        // no message of that conversation starts before its last frame.
        self.queue.drain_all_except(&kept);
        self.rpc.turn_ids.release_unbound(None);
        self.slot_messages.lock().clear();
        awareness::on_bridge_lost(self, &lost_turn_ids, &kept_turn_ids);
    }

    fn memory_scope(&self, account_id: &str, conversation_id: &str) -> String {
        let persona = self.persona.lock().clone();
        accounts::memory_scope(persona.as_ref(), account_id, conversation_id)
    }

    fn store_tool_event(&self, conversation_id: &str, event: &super::rich::ToolEvent) {
        let account_id = self.account_id.lock().clone();
        let Some(account_id) = account_id else {
            return;
        };
        let Some(active) = crate::channels::rich_turn::active_turn() else {
            return;
        };
        let Some(message_id) = self.slot_turns.lock().get(&active.turn_id).cloned() else {
            return;
        };
        // Providers number tool calls per response, so a call id repeats
        // across messages. The producing message is part of the key: a later
        // message never overwrites or takes over this record, and a re-put by
        // the same message replaces its own record.
        let Ok(event_id) = serde_json::to_string(&(&message_id.source, &event.tool_call_id, event.iteration)) else {
            tracing::warn!("ramflux tool event key could not be encoded");
            return;
        };
        let record = serde_json::json!({
            "tool_call_id": event.tool_call_id,
            "tool_name": event.tool_name,
            "iteration": event.iteration,
            "duration_ms": event.duration_ms,
        });
        let Ok(bytes) = serde_json::to_vec(&record) else {
            tracing::warn!("ramflux tool event record could not be encoded");
            return;
        };
        if let Err(error) = self.store.put_tool_event(
            &self.crypto,
            &account_id,
            conversation_id,
            &event_id,
            &message_id.source,
            &bytes,
        ) {
            tracing::warn!(error = %error, "ramflux tool event was not stored");
        }
    }

    fn store_media(&self, conversation_id: &str, object_id: &str, bytes: &[u8]) {
        let account_id = self.account_id.lock().clone();
        let Some(account_id) = account_id else {
            return;
        };
        let Some(active) = crate::channels::rich_turn::active_turn() else {
            return;
        };
        let Some(message_id) = self.slot_turns.lock().get(&active.turn_id).cloned() else {
            return;
        };
        // File mode: record the erase index entry before the file exists, so a
        // crash leaves an entry without a file, never a file without an entry.
        erase_index::note(
            &self.store,
            &self.crypto,
            &account_id,
            conversation_id,
            &message_id.source,
            None,
            Some(object_id),
            None,
        );
        if let Err(error) = self.store.put_media(
            &self.crypto,
            &account_id,
            conversation_id,
            object_id,
            &message_id.source,
            bytes,
        ) {
            tracing::warn!(error = %error, "ramflux attachment was not cached");
        }
    }

    fn note_slot_message(&self, conversation_id: &str, message_id: &str) {
        self.slot_messages
            .lock()
            .insert(MessageKey::new(conversation_id, message_id));
    }

    fn claim_slot_message(&self, conversation_id: &str, message_id: &str) -> bool {
        self.slot_messages
            .lock()
            .remove(&MessageKey::new(conversation_id, message_id))
    }

    fn note_slot_turn(&self, conversation_id: &str, message_id: &str, turn_id: &str) {
        let source = self.source_message_id(conversation_id, message_id);
        self.note_turn_source(turn_id, &source);
        self.slot_turns.lock().insert(
            turn_id.to_owned(),
            TurnMessage {
                key: MessageKey::new(conversation_id, message_id),
                source,
            },
        );
    }

    fn scoped_memory(
        &self,
        inner: Arc<dyn crate::memory::Memory>,
        account_id: &str,
        conversation_id: &str,
    ) -> Arc<dyn crate::memory::Memory> {
        let scope = self.memory_scope(account_id, conversation_id);
        self.scopes
            .lock()
            .entry((account_id.to_string(), conversation_id.to_string()))
            .or_insert_with(|| {
                crate::memory::encrypted_scope::create_ramflux_scoped_memory(
                    inner,
                    Arc::clone(&self.crypto),
                    account_id.to_string(),
                    scope,
                )
            })
            .clone()
    }

    /// Project host task intent. The update is queued for the channel's one
    /// task-update sender, so an unanswered ack never holds up inbound
    /// forwarding and the host receives each task's versions in order.
    fn project_task_event(&self, event: &super::rich::TaskEventInbound) {
        let (state, cancel) = match event.kind.as_str() {
            "start" | "accept" => ("running", false),
            "decline" => ("rejected", true),
            "cancel" => ("cancelled", true),
            "resolve" => ("done", false),
            _ => return,
        };
        let Some(turn_id) = self
            .turns
            .lock()
            .get(&event.conversation_id)
            .and_then(|slots| slots.last().map(|slot| slot.turn_id.clone()))
        else {
            return;
        };
        let version = {
            let mut versions = self.task_versions.lock();
            let next = versions.entry(event.task_id.clone()).or_insert(0);
            *next = next.saturating_add(1);
            *next
        };
        if cancel {
            self.cancel_turn(&event.conversation_id, &turn_id);
        }
        let update = super::rich::TaskUpdateReply {
            conversation_id: event.conversation_id.clone(),
            turn_id,
            task_id: event.task_id.clone(),
            version,
            state: state.to_owned(),
            steps: Vec::new(),
            result_ref: None,
            result_summary: None,
        };
        // Queued, never awaited here: an unanswered ack never holds up
        // inbound forwarding. The one drain task writes in version order and
        // waits for no answer.
        let queue = self.task_update_tx.lock().clone();
        let unsent = match queue {
            Some(queue) => queue
                .send(outbound::TaskUpdateJob::Update(update))
                .err()
                .map(|returned| returned.0),
            None => Some(outbound::TaskUpdateJob::Update(update)),
        };
        if let Some(outbound::TaskUpdateJob::Update(update)) = unsent {
            // No drain task (not started, or stopped): one direct send.
            let rpc = Arc::clone(&self.rpc);
            tokio::spawn(async move {
                if let Err(error) = outbound::send_task_update(&rpc, &update).await {
                    tracing::warn!(%error, "ramflux task intent was not projected");
                }
            });
        }
        // Host intent does not manufacture parent turn lifecycle transitions.
    }

    /// Wait until every task update queued before this call has been written
    /// (not answered), so a terminal `turn.status` follows the last task
    /// update of its turn on the wire.
    pub(super) async fn flush_task_updates(&self) {
        let Some(queue) = self.task_update_tx.lock().clone() else {
            return;
        };
        let (done, flushed) = tokio::sync::oneshot::channel();
        if queue.send(outbound::TaskUpdateJob::Flush(done)).is_ok() {
            let _ = flushed.await;
        }
    }

    async fn flush_lost_status(&self) {
        let lost = std::mem::take(&mut *self.lost_status.lock());
        for item in lost {
            let status = TurnStatus {
                conversation_id: item.conversation_id,
                turn_id: item.turn_id,
                state: TurnState::Failed,
                error: Some(TurnError {
                    code: "bridge_lost".to_string(),
                    message: "bridge connection lost".to_string(),
                }),
                approval_id: None,
            };
            // A direct send: this is the turn's one terminal status.
            if let Err(error) = outbound::send_status(&self.rpc, &status).await {
                tracing::warn!(error = %error, "ramflux could not report bridge_lost");
            }
        }
    }
}

/// Why a bridge instance stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopReason {
    /// Its agent record or the bridge settings changed, or its account left
    /// the agent set: every turn it stops ends `failed`, `agent_updated`.
    AgentUpdated,
    /// prx exits: turns keep their codes; turns still open are reported
    /// `prx_restarted` after the next start.
    Shutdown,
}

impl Inner {
    /// Whether an agent update stopped `turn_id` and waits for its terminal status.
    fn is_stopped_turn(&self, turn_id: &str) -> bool {
        self.stopped_turns.lock().contains_key(turn_id)
    }

    /// The terminal status of `turn_id` was stored, written, or replaced by
    /// its `bridge_lost` status. A stop no longer waits for it, and a stop
    /// that begins later does not either.
    fn terminal_left(&self, conversation_id: &str, turn_id: &str) {
        let mut turns = self.turns.lock();
        if let Some(slot) = turns
            .get_mut(conversation_id)
            .and_then(|slots| slots.iter_mut().find(|slot| slot.turn_id == turn_id))
        {
            slot.terminal = true;
        }
        let removed = self.stopped_turns.lock().remove(turn_id).is_some();
        drop(turns);
        if removed {
            self.turns_changed.notify_waiters();
        }
    }

    /// Whether `turn_id` is bound and its terminal status has not left.
    fn turn_running(&self, conversation_id: &str, turn_id: &str) -> bool {
        self.turns
            .lock()
            .get(conversation_id)
            .and_then(|slots| slots.iter().find(|slot| slot.turn_id == turn_id))
            .is_some_and(|slot| !slot.terminal)
    }

    /// Whether `turn_id` is bound and its terminal status has left: no frame
    /// of it is sent any more.
    fn turn_closed(&self, conversation_id: &str, turn_id: &str) -> bool {
        self.turns
            .lock()
            .get(conversation_id)
            .and_then(|slots| slots.iter().find(|slot| slot.turn_id == turn_id))
            .is_some_and(|slot| slot.terminal)
    }

    /// A stopped turn that unbinds without having reported `started` never
    /// sends a terminal status: the stop does not wait for one.
    fn note_stopped_unbound(&self, turn_id: &str) {
        let mut stopped = self.stopped_turns.lock();
        if stopped.get(turn_id) == Some(&false) {
            stopped.remove(turn_id);
        }
    }

    /// Mark every turn that has not handed over its terminal status as
    /// stopped by an agent update: the bound ones, and the ones claimed and
    /// about to bind (the admission lock orders this against a claim).
    /// Returns every turn bound or claimed now, also one whose terminal
    /// status already left: each still commits its terminal record before
    /// it unbinds.
    fn mark_stopped_turns(&self) -> Vec<String> {
        let _admission = self.admission.lock();
        self.stopping.store(true, Ordering::Release);
        let turns = self.turns.lock();
        let slot_turns = self.slot_turns.lock();
        let mut stopped = self.stopped_turns.lock();
        for slot in turns.values().flatten().filter(|slot| !slot.terminal) {
            stopped.insert(slot.turn_id.clone(), slot.started);
        }
        let bound: std::collections::HashSet<&str> =
            turns.values().flatten().map(|slot| slot.turn_id.as_str()).collect();
        for turn_id in slot_turns.keys().filter(|turn| !bound.contains(turn.as_str())) {
            stopped.entry(turn_id.clone()).or_insert(false);
        }
        bound
            .into_iter()
            .map(str::to_owned)
            .chain(slot_turns.keys().cloned())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect()
    }

    /// Whether `turn_id` is still claimed or bound on this instance.
    fn holds_turn(&self, turn_id: &str) -> bool {
        self.turns.lock().values().flatten().any(|slot| slot.turn_id == turn_id)
            || self.slot_turns.lock().contains_key(turn_id)
    }

    /// Cancel every bound turn and drop the waiting input, as
    /// [`Self::cancel_all`] does, but keep the turn slots: a stopped turn
    /// still finds its own token (an attachment fetch in progress then ends
    /// at once and keeps no copy) and unbinds as usual.
    fn cancel_keeping_slots(&self) {
        for slot in self.turns.lock().values().flatten() {
            slot.token.cancel();
        }
        self.queue.drain_all();
        self.rpc.turn_ids.release_unbound(None);
        self.slot_messages.lock().clear();
    }

    /// Wait until every stopped turn's terminal status left this instance
    /// and every turn in `running` unbound. A turn unbinds when its future
    /// ends (`rich_turn::TurnGuard`), after it committed its terminal record,
    /// which needs the account key; a terminal status spawned after the
    /// unbind is covered by the first condition. No host answer is awaited.
    async fn wait_stopped_turns(&self, running: &[String]) {
        loop {
            let changed = self.turns_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.stopped_turns.lock().is_empty() && !running.iter().any(|turn| self.holds_turn(turn)) {
                return;
            }
            changed.await;
        }
    }

    /// Store the `bridge_lost` statuses of a disconnect that no hello reported
    /// yet. They are replayed by the instance that follows on this account.
    async fn store_lost_status(&self) {
        let lost = std::mem::take(&mut *self.lost_status.lock());
        for item in lost {
            let status = TurnStatus {
                conversation_id: item.conversation_id,
                turn_id: item.turn_id,
                state: TurnState::Failed,
                error: Some(TurnError {
                    code: "bridge_lost".to_string(),
                    message: "bridge connection lost".to_string(),
                }),
                approval_id: None,
            };
            if let Err(error) = outbound::post_status(self, &status).await {
                tracing::debug!(%error, "ramflux bridge_lost status was not stored");
            }
        }
    }
}

impl RamfluxChannel {
    /// Stop this instance for good. For an agent update, every turn it runs
    /// is cancelled and its terminal status (`agent_updated`) is stored, or
    /// written to a connected host, before the account key is dropped; the
    /// host's answer is not waited for. Then the listener and the connection
    /// close, the socket file is unlinked and the eraser finishes. No new turn
    /// binds once the stop has begun.
    pub(crate) async fn stop(&self, reason: StopReason) {
        if reason == StopReason::AgentUpdated {
            let running = self.inner.mark_stopped_turns();
            self.inner.cancel_keeping_slots();
            self.inner.wait_stopped_turns(&running).await;
            self.inner.store_lost_status().await;
        }
        self.inner.stopping.store(true, Ordering::Release);
        self.shutdown();
        self.inner.cancel_all();
        let accept = self.inner.accept_task.lock().take();
        if let Some(accept) = accept {
            if let Err(error) = accept.await {
                tracing::warn!(%error, "ramflux accept loop did not end cleanly");
            }
        }
        self.join_eraser().await;
        self.join_task_updater().await;
        awareness::sync_bridge_state(&self.inner, awareness::BridgeStateHint::Stopped);
    }

    /// Admit the stored waiting input again after a new listener replaced a
    /// closed one, once a hello bound the account.
    fn resume_after_listener_swap(&self) {
        if !self.inner.hello_done.load(Ordering::Acquire) {
            return;
        }
        let inner = Arc::clone(&self.inner);
        tokio::spawn(async move {
            waiting::resume_waiting(&inner).await;
        });
    }
}

/// What `prx channel doctor` prints for this channel before a peer connects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    pub socket_path: PathBuf,
    pub permission: String,
    pub authorization: String,
}

/// Local ramflux agent-host channel.
#[derive(Clone)]
pub struct RamfluxChannel {
    inner: Arc<Inner>,
}

impl RamfluxChannel {
    /// Build a channel. The socket is created when [`Channel::listen`] runs.
    ///
    /// # Errors
    ///
    /// Returns an error when `config` fails [`RamfluxConfig::validate`].
    pub fn new(config: RamfluxConfig, workspace_dir: impl AsRef<Path>) -> anyhow::Result<Self> {
        let workspace_dir = workspace_dir.as_ref();
        Self::with_secrets(config, workspace_dir, workspace_dir)
    }

    /// Build a channel whose data keys are wrapped by the secret store in `secrets_dir`.
    ///
    /// # Errors
    ///
    /// Returns an error when `config` fails [`RamfluxConfig::validate`] or the
    /// channel data directory cannot be created.
    pub fn with_secrets(
        config: RamfluxConfig,
        workspace_dir: impl AsRef<Path>,
        secrets_dir: impl AsRef<Path>,
    ) -> anyhow::Result<Self> {
        instances::build(config, workspace_dir.as_ref(), secrets_dir.as_ref(), None, None)
    }

    /// Approval gate, for in-crate tests of the three decision outcomes.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn approval_gate(&self) -> Arc<ApprovalGate> {
        Arc::clone(&self.inner.approvals)
    }

    /// Stop the listener and drop in-memory data keys.
    pub fn shutdown(&self) {
        self.inner.crypto.lock_all();
        self.inner.shutdown.cancel();
    }

    pub(crate) fn stash_attachments(
        &self,
        conversation_id: &str,
        message_id: &str,
        attachments: Vec<super::rich::AttachmentRef>,
    ) {
        if attachments.is_empty() {
            return;
        }
        self.inner
            .attachments
            .lock()
            .insert(MessageKey::new(conversation_id, message_id), attachments);
    }

    pub(crate) fn take_attachments(&self, conversation_id: &str, message_id: &str) -> Vec<super::rich::AttachmentRef> {
        self.inner
            .attachments
            .lock()
            .remove(&MessageKey::new(conversation_id, message_id))
            .unwrap_or_default()
    }

    /// Shorten the interval of the provider-wait keepalive of this channel.
    #[cfg(test)]
    pub(crate) fn set_turn_keepalive_interval(&self, interval: std::time::Duration) {
        self.inner.rpc.set_keepalive_interval(interval);
    }

    #[cfg(test)]
    pub(crate) fn set_expected_peer(&self, uid: Option<u32>) {
        *self.inner.expected_peer.lock() = uid;
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn supports_group_roster(&self) -> bool {
        self.inner.auth.supports_group_roster()
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn supports_reply_mentions(&self) -> bool {
        self.inner.auth.supports_reply_mentions()
    }

    #[cfg(test)]
    pub(crate) async fn fetch_group_peers_for_test(
        &self,
        conversation_id: &str,
        page_limit: Option<u32>,
    ) -> Result<Vec<roster::SanitizedGroupPeer>, roster::GroupPeersError> {
        self.inner.fetch_group_peers(conversation_id, page_limit).await
    }

    #[cfg(test)]
    pub(crate) fn set_roster_cache_ttls_for_test(&self, ttl: std::time::Duration, negative_ttl: std::time::Duration) {
        self.inner.roster_cache.lock().set_ttls(ttl, negative_ttl);
    }

    pub(crate) fn claim_admitted(&self, conversation_id: &str, message_id: &str, turn_id: &str) -> bool {
        let admission = self.inner.admission.lock();
        if self.inner.stopping.load(Ordering::Acquire) || !self.inner.queue.owns(conversation_id, message_id) {
            return false;
        }
        if self.inner.claim_slot_message(conversation_id, message_id) {
            if !self.inner.rpc.turn_ids.bind(conversation_id, message_id, turn_id) {
                drop(admission);
                self.inner.pump_next(conversation_id, message_id);
                return false;
            }
            self.inner.note_slot_turn(conversation_id, message_id, turn_id);
            if let Some(tracked) = self
                .inner
                .tracked
                .lock()
                .get(&MessageKey::new(conversation_id, message_id))
            {
                self.inner.approvals.bind_sender(turn_id, tracked.sender.clone());
            }
            drop(admission);
            // A bound turn is never resumed: its stored waiting row goes now.
            self.inner.forget_waiting(conversation_id, message_id);
            let _ = awareness::on_turn_claimed(&self.inner, conversation_id, message_id, turn_id);
            return true;
        }
        false
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.inner.socket_path
    }

    #[must_use]
    pub fn config(&self) -> &RamfluxConfig {
        &self.inner.config
    }

    #[must_use]
    pub fn doctor_report(&self) -> DoctorReport {
        DoctorReport {
            socket_path: self.inner.socket_path.clone(),
            permission: socket::inspect(&self.inner.socket_path).report(),
            authorization: self.inner.auth.label(),
        }
    }

    /// Bind the socket and accept connections until [`Self::shutdown`].
    ///
    /// # Errors
    ///
    /// Returns an error when the socket path fails the ownership checks or
    /// cannot be bound.
    fn ensure_eraser(&self) {
        if self.inner.eraser_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        *self.inner.erase_tx.lock() = Some(tx);
        let inner = Arc::clone(&self.inner);
        *self.inner.eraser.lock() = Some(tokio::spawn(eraser::run(inner, rx)));
    }

    async fn join_eraser(&self) {
        self.inner.erase_tx.lock().take();
        let handle = self.inner.eraser.lock().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    /// Start the one task that sends host task intents in version order.
    fn ensure_task_updater(&self) {
        if self.inner.task_updater_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        *self.inner.task_update_tx.lock() = Some(tx);
        let rpc = Arc::clone(&self.inner.rpc);
        *self.inner.task_updater.lock() = Some(tokio::spawn(outbound::run_task_updates(rpc, rx)));
    }

    /// Close the task-update queue and wait for the drain task to send what
    /// was queued and end.
    async fn join_task_updater(&self) {
        self.inner.task_update_tx.lock().take();
        let handle = self.inner.task_updater.lock().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    /// Next outbound frame holds `memory`'s writer until the host acks it.
    #[cfg(test)]
    pub fn arm_writer_hold(&self, memory: &crate::memory::sqlite::SqliteMemory) -> tokio::sync::oneshot::Receiver<()> {
        self.inner.rpc.arm_writer_hold(memory.writer_hold())
    }

    pub async fn start(&self) -> anyhow::Result<()> {
        self.ensure_eraser();
        self.ensure_task_updater();
        let _guard = self.inner.start_lock.lock().await;
        if self.inner.started.load(Ordering::Acquire) {
            return Ok(());
        }
        #[cfg(not(unix))]
        return Err(socket::SocketError::Invalid("ramflux channel requires a Unix domain socket".to_string()).into());
        #[cfg(unix)]
        {
            let listener = socket::bind(&self.inner.socket_path)?;
            let inner = Arc::clone(&self.inner);
            *self.inner.accept_task.lock() = Some(tokio::spawn(async move {
                socket::accept_loop(inner, listener).await;
            }));
            self.inner.started.store(true, Ordering::Release);
            awareness::sync_bridge_state(&self.inner, awareness::BridgeStateHint::SocketBound);
            Ok(())
        }
    }
}

#[async_trait]
impl Channel for RamfluxChannel {
    fn name(&self) -> &str {
        &self.inner.name
    }

    fn client_marks_ai(&self) -> bool {
        true
    }

    fn duplicate_input_is_silent(&self) -> bool {
        true
    }

    /// [`Self::send_in_session`] with no known session: an unsolicited turn
    /// it starts is not recorded in any session.
    async fn send(&self, message: &SendMessage) -> anyhow::Result<()> {
        Box::pin(self.send_in_session(message, None)).await
    }

    async fn listen(&self, tx: mpsc::Sender<crate::channels::traits::ChannelMessage>) -> anyhow::Result<()> {
        let (rich_tx, mut rich_rx) = mpsc::channel(64);
        let forward = async {
            let mut forwarding = tokio::task::JoinSet::new();
            loop {
                let event = tokio::select! {
                    () = self.inner.shutdown.cancelled() => break,
                    event = rich_rx.recv() => match event { Some(event) => event, None => break },
                };
                let (message, reservation) = match event {
                    RichInbound::Message(message) => {
                        self.stash_attachments(
                            &message.conversation_id,
                            &message.message_id,
                            message.attachments.clone(),
                        );
                        (self.routed(message.to_channel_message()), message.reservation)
                    }
                    RichInbound::ContextPost(message) => {
                        let channel_message = self.routed(message.to_channel_message());
                        let key = MessageKey::new(&channel_message.reply_target, &channel_message.id);
                        self.inner.context_posts.lock().insert(key.clone());
                        let sent = tokio::select! {
                            () = self.inner.shutdown.cancelled() => break,
                            result = tx.send(channel_message) => result,
                        };
                        if sent.is_err() {
                            self.inner.context_posts.lock().remove(&key);
                            anyhow::bail!("channel dispatcher closed");
                        }
                        continue;
                    }
                    RichInbound::SurfaceAction(action) => {
                        if crate::webhook::sylvode_bridge::handle_surface_action(self, &action) {
                            self.inner
                                .derived_messages
                                .lock()
                                .remove(&MessageKey::new(&action.conversation_id, &action.derived_message_id));
                            drop(action.reservation);
                            continue;
                        }
                        let chat = self.inner.conversations.lock().get(&action.conversation_id).cloned();
                        let Some(mut chat) = chat else {
                            tracing::warn!("ramflux action has no conversation metadata");
                            continue;
                        };
                        // Activating an agent card always addresses the agent.
                        chat.mentioned = true;
                        // Surface values are user input, never approval authority.
                        // Only the dedicated host decision can resolve a waiter.
                        let content = serde_json::json!({"event":"surface_action", "message_id":action.message_id, "surface_id":action.surface_id, "action_id":action.action_id, "values":action.values}).to_string();
                        let derived_id = action.derived_message_id;
                        let params = serde_json::json!({
                            "conversation_id":action.conversation_id,
                            "message_id":derived_id,
                            "sender":action.sender, "chat":chat, "text":content, "timestamp_ms":unix_ms(),
                        });
                        // Deliver an admitted action at this position in the
                        // input stream. This loop must never send to rich_tx,
                        // whose only consumer is this same loop.
                        let admitted = match inbound::prepare_reserved_message(&self.inner, &params, action.reservation)
                        {
                            Ok(Some(turn_queue::Admission::Interrupt(message, _))) => {
                                self.inner.cancel_tokens(&message.conversation_id);
                                message
                            }
                            Ok(Some(turn_queue::Admission::Start(message))) => message,
                            Ok(Some(turn_queue::Admission::Queued) | None) => continue,
                            Err(error) => {
                                tracing::warn!(%error, "ramflux action was not admitted");
                                continue;
                            }
                        };
                        (self.routed(admitted.to_channel_message()), admitted.reservation)
                    }
                    RichInbound::TaskEvent(event) => {
                        self.inner.project_task_event(&event);
                        continue;
                    }
                    RichInbound::Control(_) | RichInbound::MessageDeleted(_) => continue,
                };
                let inner = Arc::clone(&self.inner);
                let sender = tx.clone();
                #[cfg(test)]
                let (entered, pause) = match { inner.forward_pause.lock().take() } {
                    Some((entered, pause)) => (Some(entered), Some(pause)),
                    None => (None, None),
                };
                let (delivered_tx, delivered_rx) = tokio::sync::oneshot::channel();
                let slot = ForwardSlot {
                    inner,
                    conversation: message.reply_target.clone(),
                    message: message.id.clone(),
                    armed: true,
                    reservation: reservation.clone(),
                };
                let handle = forwarding.spawn(async move {
                    let _slot = slot;
                    #[cfg(test)]
                    if let Some(barrier) = pause {
                        barrier.wait().await;
                    }
                    let delivered = sender.send(message).await.is_ok();
                    let _ = delivered_tx.send(delivered);
                    if delivered {
                        if let Some(reservation) = reservation {
                            reservation.transferred.cancelled().await;
                        }
                    }
                });
                #[cfg(test)]
                {
                    *self.inner.forward_abort.lock() = Some(handle);
                    if let Some(entered) = entered {
                        let _ = entered.send(());
                    }
                }
                #[cfg(not(test))]
                drop(handle);
                // Keep the original bounded send backpressure. The task only
                // outlives this handoff while a dispatcher is about to bind it.
                let delivered = tokio::select! {
                    () = self.inner.shutdown.cancelled() => break,
                    delivered = delivered_rx => delivered,
                };
                if matches!(delivered, Ok(false)) {
                    anyhow::bail!("channel dispatcher closed");
                }
                while forwarding.try_join_next().is_some() {}
            }
            Ok(())
        };
        let listen = self.listen_rich(rich_tx);
        let outcome = tokio::try_join!(listen, forward);
        self.inner.cancel_all();
        outcome?;
        Ok(())
    }

    async fn health_check(&self) -> bool {
        self.inner.healthy()
    }

    fn outbound_attachment(&self, _text: &str) -> Option<crate::channels::traits::OutboundAttachment> {
        None
    }

    fn supports_draft_updates(&self) -> bool {
        false
    }

    fn as_rich(&self) -> Option<&dyn RichChannel> {
        Some(self)
    }
}

#[async_trait]
impl RichChannel for RamfluxChannel {
    async fn listen_rich(&self, tx: mpsc::Sender<RichInbound>) -> anyhow::Result<()> {
        self.ensure_eraser();
        self.ensure_task_updater();
        let previous = self.inner.inbound_tx.lock().replace(tx);
        self.inner.inbound_changed.notify_waiters();
        if previous.is_some_and(|previous| previous.is_closed()) {
            // A kept instance under a new channels component: input the old
            // component's listener dropped keeps its waiting row; admit it again.
            self.resume_after_listener_swap();
        }
        self.start().await?;
        self.inner.shutdown.cancelled().await;
        self.join_eraser().await;
        self.join_task_updater().await;
        Ok(())
    }

    async fn send_rich(&self, reply: &RichReply) -> anyhow::Result<()> {
        outbound::send_reply(&self.inner, reply).await
    }

    fn shows_provider_waits(&self, _conversation_id: &str) -> bool {
        self.inner.auth.provider_waiting()
    }

    async fn send_provider_wait(
        &self,
        conversation_id: &str,
        turn_id: &str,
        wait_ms: u64,
        retry_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<()> {
        outbound::send_provider_wait(&self.inner, conversation_id, turn_id, wait_ms, retry_at).await
    }

    fn turn_keepalive(&self, _conversation_id: &str, turn_id: &str) -> Option<super::rich::TurnKeepalive> {
        let marks = self.inner.rpc.turn_frame_marks(turn_id)?;
        #[cfg(not(test))]
        let interval = rpc::TURN_KEEPALIVE_INTERVAL;
        #[cfg(test)]
        let interval = self
            .inner
            .rpc
            .keepalive_override()
            .unwrap_or(rpc::TURN_KEEPALIVE_INTERVAL);
        Some(super::rich::TurnKeepalive {
            interval,
            last_frame: marks.last_frame,
            last_content: marks.last_content,
        })
    }

    fn approval_resolver(&self) -> Option<Arc<dyn crate::agent::turn_contracts::ApprovalResolver>> {
        Some(Arc::clone(&self.inner.approvals) as Arc<dyn crate::agent::turn_contracts::ApprovalResolver>)
    }

    fn bind_turn(&self, conversation_id: &str, turn_id: &str, token: CancellationToken) {
        self.inner.bind_turn(conversation_id, turn_id, token);
    }

    fn unbind_turn(&self, conversation_id: &str, turn_id: &str) {
        self.inner.unbind_turn(conversation_id, turn_id);
        self.inner.approvals.unbind_sender(turn_id);
    }

    async fn on_tool_event(&self, event: &super::rich::ToolEvent) {
        tool_events::on_tool_event(&self.inner, event).await;
    }

    fn forces_tool_approval(&self) -> bool {
        self.inner.auth.effective() == authorization::EffectiveAutonomy::Supervised
    }

    /// The operator's wall clock, when one is configured. Unset means none.
    fn turn_budget(&self) -> Option<std::time::Duration> {
        self.inner
            .config
            .turn_wall_clock_secs
            .map(|secs| std::time::Duration::from_secs(secs.max(1)))
    }

    fn augment_prompt(&self, prompt: &str, conversation_id: &str) -> String {
        let extra = self
            .inner
            .persona
            .lock()
            .as_ref()
            .and_then(|persona| persona.system_prompt.clone());
        let mut out = match extra {
            Some(extra) if !extra.is_empty() => format!("{extra}\n\n{prompt}"),
            _ => prompt.to_string(),
        };
        if let Some(addendum) = self.inner.group_prompt_addendum(conversation_id) {
            out.push_str("\n\n");
            out.push_str(&addendum);
        }
        out
    }

    fn preferred_model(&self) -> Option<String> {
        self.inner
            .persona
            .lock()
            .as_ref()
            .and_then(|persona| persona.model.clone())
    }

    fn preferred_provider(&self) -> Option<String> {
        self.inner
            .persona
            .lock()
            .as_ref()
            .and_then(|persona| persona.provider.clone())
    }

    fn memory_for_turn(
        &self,
        inner: Arc<dyn crate::memory::Memory>,
        conversation_id: &str,
    ) -> Arc<dyn crate::memory::Memory> {
        let Some(account_id) = self.inner.account_id.lock().clone() else {
            return inner;
        };
        self.inner.scoped_memory(inner, &account_id, conversation_id)
    }

    fn inbound_idempotency_key(&self, conversation_id: &str, message_id: &str) -> Option<String> {
        let account = self.inner.account_id.lock().clone()?;
        Some(inbound::input_key(&account, conversation_id, message_id))
    }

    fn memory_for_message(
        &self,
        inner: Arc<dyn crate::memory::Memory>,
        conversation_id: &str,
        message_id: &str,
    ) -> anyhow::Result<Arc<dyn crate::memory::Memory>> {
        let account = self
            .inner
            .account_id
            .lock()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("bridge hello required"))?;
        let key = MessageKey::new(conversation_id, message_id);
        let cached = self.inner.message_memories.lock().get(&key).cloned();
        if let Some(cached) = cached {
            return Ok(cached);
        }
        let memory = self
            .inner
            .scoped_memory(inner, &account, conversation_id)
            .with_erasure_origin(crate::memory::erasure::ErasureOrigin::new(
                &account,
                conversation_id,
                &self.inner.source_message_id(conversation_id, message_id),
            ))?;
        Ok(self.inner.message_memories.lock().entry(key).or_insert(memory).clone())
    }

    fn accepts_message(&self, conversation_id: &str, message_id: &str) -> bool {
        if self.inner.stopping.load(Ordering::Acquire) {
            return false;
        }
        let Some(account) = self.inner.account_id.lock().clone() else {
            return false;
        };
        let origin = crate::memory::erasure::ErasureOrigin::new(
            &account,
            conversation_id,
            &self.inner.source_message_id(conversation_id, message_id),
        );
        match self.inner.store.backend().and_then(|store| store.is_deleted(&origin)) {
            Ok(deleted) => !deleted && self.inner.queue.owns(conversation_id, message_id),
            Err(error) => {
                tracing::warn!(%error, "ramflux input admission refused");
                false
            }
        }
    }

    fn reject_slot(&self, conversation_id: &str, message_id: &str) {
        let released = {
            let _admission = self.inner.admission.lock();
            self.inner.rpc.turn_ids.release_message(conversation_id, message_id);
            self.inner.claim_slot_message(conversation_id, message_id)
        };
        if released {
            self.inner.pump_next(conversation_id, message_id);
        }
    }

    fn claim_slot(&self, conversation_id: &str, message_id: &str, turn_id: &str) {
        self.claim_admitted(conversation_id, message_id, turn_id);
    }

    fn try_claim_slot(&self, conversation_id: &str, message_id: &str, turn_id: &str) -> bool {
        self.claim_admitted(conversation_id, message_id, turn_id)
    }

    fn record_erasure(&self, conversation_id: &str, message_id: &str, memory_key: &str, history_key: &str) {
        let Some(account_id) = self.inner.account_id.lock().clone() else {
            return;
        };
        erase_index::note(
            &self.inner.store,
            &self.inner.crypto,
            &account_id,
            &conversation_id,
            &self.inner.source_message_id(conversation_id, message_id),
            Some(memory_key),
            None,
            Some(history_key),
        );
    }

    fn record_history_session(&self, conversation_id: &str, session: &str) {
        self.inner
            .history_sessions
            .lock()
            .entry(conversation_id.to_owned())
            .or_default()
            .insert(session.to_owned());
    }

    async fn hydrate_history(&self, conversation_id: &str) -> anyhow::Result<()> {
        let account = self
            .inner
            .account_id
            .lock()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("bridge hello required"))?;
        if !self.inner.history_sessions.lock().contains_key(conversation_id) {
            hooks::refresh_history(&self.inner, &account, conversation_id)
                .await
                .map_err(anyhow::Error::msg)?;
        }
        Ok(())
    }

    async fn enrich_inbound(&self, content: &str, conversation_id: &str, message_id: &str) -> String {
        hooks::enrich_inbound(self, content, conversation_id, message_id).await
    }

    async fn project_final_surface(&self, conversation_id: &str, turn_id: &str, text: &str) -> anyhow::Result<()> {
        hooks::project_final_surface(&self.inner, conversation_id, turn_id, text).await
    }

    async fn on_a2ui_surface(
        &self,
        conversation_id: &str,
        turn_id: &str,
        call_id: &str,
        surface_json: &str,
    ) -> anyhow::Result<()> {
        a2ui_surface::emit_a2ui_surface(&self.inner, conversation_id, turn_id, call_id, surface_json).await
    }

    fn take_context_post(&self, conversation_id: &str, message_id: &str) -> bool {
        self.inner.take_context_post(conversation_id, message_id)
    }

    fn finish_context_post(&self, conversation_id: &str, message_id: &str, recorded: bool) {
        self.inner.finish_context_post(conversation_id, message_id, recorded);
    }

    fn is_message_deleted(&self, conversation_id: &str, message_id: &str) -> bool {
        self.inner.is_message_deleted(conversation_id, message_id)
    }

    fn group_history_epoch(&self, conversation_id: &str) -> u64 {
        self.inner.group_history_epoch(conversation_id)
    }

    fn clear_group_history(&self, conversation_id: &str, message_id: &str) {
        let _ = self.take_attachments(conversation_id, message_id);
        self.inner.advance_group_history_epoch(conversation_id);
    }

    fn attach_stores(
        &self,
        memory: Arc<dyn crate::memory::Memory>,
        histories: Arc<parking_lot::Mutex<HashMap<String, Vec<crate::providers::ChatMessage>>>>,
    ) {
        match memory.erasure_store() {
            Ok(store) => self.inner.store.attach(store),
            Err(error) => {
                self.inner.store.detach();
                tracing::debug!(%error, "ramflux transactional retention unavailable");
            }
        }
        *self.inner.attached_memory.lock() = Some(memory);
        *self.inner.histories.lock() = Some(histories);
        // A kept instance moves to the stores of a new channels component:
        // the next turn builds its scopes over the new memory and hydrates
        // its history into the new map. Running turns keep their own views.
        self.inner.scopes.lock().clear();
        self.inner.history_sessions.lock().clear();
    }
}

impl RamfluxChannel {
    /// Fetch one attachment of the active turn. Bytes are not logged.
    ///
    /// The host answers inline `bytes_b64` or an `object_name` in the
    /// connection's `object_dir`. With `declared`, the bytes must match its
    /// `size` and non-empty `sha256` before they are used; a mismatch is a
    /// [`hooks::NotUsed`] error and nothing stays cached. An object file is
    /// streamed (hashed and sealed into the media cache, never whole in
    /// memory) and its bytes come back only up to the inline limit.
    ///
    /// # Errors
    ///
    /// Returns an error when no turn is active, the host rejects the fetch,
    /// the payload is not valid base64, or the object file is refused.
    pub async fn fetch_attachment(
        &self,
        object_id: &str,
        max_bytes: u64,
        declared: Option<&super::rich::AttachmentRef>,
    ) -> anyhow::Result<FetchedAttachment> {
        self.fetch_and_save(object_id, max_bytes, declared, None)
            .await
            .map(|(fetched, _)| fetched)
    }

    /// [`Self::fetch_attachment`]; with `save_as`, the verified attachment is
    /// also written as the plain workspace file of that name in the active
    /// turn's message inbox (see [`inbox`]), and its path relative to the
    /// workspace comes back. A mismatch or failure leaves no file.
    ///
    /// # Errors
    ///
    /// As [`Self::fetch_attachment`]; a copy that cannot be written is
    /// logged and gives no path, not an error.
    pub(super) async fn fetch_and_save(
        &self,
        object_id: &str,
        max_bytes: u64,
        declared: Option<&super::rich::AttachmentRef>,
        save_as: Option<&str>,
    ) -> anyhow::Result<(FetchedAttachment, Option<String>)> {
        let turn = crate::channels::rich_turn::active_turn()
            .ok_or_else(|| anyhow::anyhow!("ramflux attachment fetch has no active turn"))?;
        let fetched = outbound::fetch_attachment(
            &self.inner.rpc,
            &turn.conversation_id,
            &turn.turn_id,
            object_id,
            max_bytes,
        )
        .await?;
        if fetched.mime.is_empty() {
            anyhow::bail!("attachment mime is empty");
        }
        match (fetched.bytes_b64, fetched.object_name) {
            (Some(bytes_b64), None) => {
                let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, bytes_b64)
                    .map_err(|error| anyhow::anyhow!("attachment bytes are not base64: {error}"))?;
                if let Some(declared) = declared {
                    hooks::verify_fetched(declared, &bytes)?;
                }
                self.inner.store_media(&turn.conversation_id, object_id, &bytes);
                // The bytes are already in memory (an inline frame), so the
                // copy is one write of them.
                let saved = save_as
                    .zip(object_ref::media_owner(&self.inner))
                    .and_then(|(name, (account, message))| {
                        inbox::save_bytes(&self.inner, &account, &turn.conversation_id, &message, name, &bytes)
                    });
                Ok((FetchedAttachment::Bytes(bytes), saved))
            }
            (None, Some(name)) => {
                object_ref::read_fetched(&self.inner, &turn.conversation_id, object_id, &name, declared, save_as).await
            }
            _ => anyhow::bail!("attachment fetch answered neither or both of bytes_b64 and object_name"),
        }
    }

    /// Encrypting memory view for the account bound by `bridge.hello`.
    ///
    /// Returns `None` before hello. The inner backend is unchanged; only this
    /// namespace sees ciphertext.
    #[must_use]
    pub fn scoped_memory(&self, inner: Arc<dyn crate::memory::Memory>) -> Option<Arc<dyn crate::memory::Memory>> {
        let account_id = self.inner.account_id.lock().clone()?;
        let scope = self.inner.memory_scope(&account_id, &account_id);
        Some(crate::memory::encrypted_scope::create_ramflux_scoped_memory(
            inner,
            Arc::clone(&self.inner.crypto),
            account_id,
            scope,
        ))
    }
}

/// One fetched inbound attachment.
#[derive(Debug)]
pub enum FetchedAttachment {
    /// The plain bytes, verified.
    Bytes(Vec<u8>),
    /// Verified and cached, but larger than prx reads into memory.
    Stored { size: u64, sha256: String },
}
