//! Per-conversation admission with identity-owned slots.
//!
//! Admitted input has no depth limit. Its content lives sealed in the channel
//! store (see `super::waiting`); the queue keeps only ids and reservations.

use super::super::rich::RichMessage;
use super::turn_ids::Reservation;
use crate::config::RamfluxOnNewMessage;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    Start(RichMessage),
    /// The message takes the slot; the ids are the messages it displaced
    /// (waiting, or holding the slot). Their stored rows are removed.
    Interrupt(RichMessage, Vec<String>),
    Queued,
}

/// A message that waits for its conversation's slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub message_id: String,
    pub reservation: Option<Arc<Reservation>>,
}

#[derive(Default)]
struct State {
    running: HashMap<String, HashSet<String>>,
    queued: HashMap<String, VecDeque<Waiting>>,
    deleting: HashMap<String, HashSet<String>>,
}

/// A slot belongs to a message, including while it waits to bind a turn.
/// Interrupt transfers ownership atomically; the old guard cannot release it.
pub struct TurnQueue {
    policy: RamfluxOnNewMessage,
    max_in_flight: usize,
    state: Mutex<State>,
}

impl TurnQueue {
    pub(super) fn pending_messages(&self, conversation_id: &str) -> HashSet<String> {
        let state = self.state.lock();
        state
            .running
            .get(conversation_id)
            .into_iter()
            .flatten()
            .cloned()
            .chain(
                state
                    .queued
                    .get(conversation_id)
                    .into_iter()
                    .flatten()
                    .map(|waiting| waiting.message_id.clone()),
            )
            .collect()
    }
    #[must_use]
    pub fn new(policy: RamfluxOnNewMessage, max_in_flight: usize) -> Self {
        Self {
            policy,
            max_in_flight: max_in_flight.max(1),
            state: Mutex::new(State::default()),
        }
    }

    /// Admit `message`. Every new message is handed to `persist` under the
    /// queue lock before it takes a slot or is queued, so no pump can pop an
    /// id whose content is not stored yet and an accepted message that has
    /// not bound survives bridge loss. A `persist` error admits nothing.
    ///
    /// # Errors
    ///
    /// Returns the error of `persist`.
    pub fn admit<E>(
        &self,
        message: RichMessage,
        persist: impl FnOnce(&RichMessage) -> Result<(), E>,
    ) -> Result<Admission, E> {
        let id = message.conversation_id.clone();
        let mut state = self.state.lock();
        if state
            .running
            .get(&id)
            .is_some_and(|ids| ids.contains(&message.message_id))
            || state
                .queued
                .get(&id)
                .is_some_and(|queued| queued.iter().any(|existing| existing.message_id == message.message_id))
        {
            return Ok(Admission::Queued);
        }
        persist(&message)?;
        let active = state.running.get(&id).map_or(0, HashSet::len);
        if active < self.max_in_flight && !state.deleting.contains_key(&id) {
            state.running.entry(id).or_default().insert(message.message_id.clone());
            return Ok(Admission::Start(message));
        }
        let policy = if state.deleting.contains_key(&id) {
            RamfluxOnNewMessage::Queue
        } else {
            self.policy
        };
        match policy {
            RamfluxOnNewMessage::Interrupt => {
                let mut displaced: Vec<String> = state
                    .queued
                    .remove(&id)
                    .into_iter()
                    .flatten()
                    .map(|waiting| waiting.message_id)
                    .collect();
                // A displaced slot holder that has not bound yet never runs.
                let previous = state.running.insert(id, HashSet::from([message.message_id.clone()]));
                displaced.extend(previous.into_iter().flatten());
                Ok(Admission::Interrupt(message, displaced))
            }
            RamfluxOnNewMessage::Queue => {
                state.queued.entry(id).or_default().push_back(Waiting {
                    message_id: message.message_id,
                    reservation: message.reservation,
                });
                Ok(Admission::Queued)
            }
        }
    }

    #[cfg(test)]
    pub fn is_running(&self, conversation_id: &str) -> bool {
        self.state
            .lock()
            .running
            .get(conversation_id)
            .is_some_and(|ids| !ids.is_empty())
    }

    /// Whether the message holds a slot or waits for one.
    pub fn contains(&self, conversation_id: &str, message_id: &str) -> bool {
        let state = self.state.lock();
        state
            .running
            .get(conversation_id)
            .is_some_and(|ids| ids.contains(message_id))
            || state
                .queued
                .get(conversation_id)
                .is_some_and(|queued| queued.iter().any(|waiting| waiting.message_id == message_id))
    }

    /// Total number of messages currently queued behind in-flight conversation slots.
    #[must_use]
    pub fn queued_count(&self) -> usize {
        self.state.lock().queued.values().map(VecDeque::len).sum()
    }

    /// Only the owner may release a slot, at most once.
    #[must_use]
    pub fn finish_owned(&self, conversation_id: &str, message_id: &str) -> Option<Waiting> {
        let mut state = self.state.lock();
        let active = state.running.get_mut(conversation_id)?;
        if !active.remove(message_id) {
            return None;
        }
        if active.is_empty() {
            state.running.remove(conversation_id);
        }
        if state.deleting.contains_key(conversation_id) {
            return None;
        }
        let next = state.queued.get_mut(conversation_id).and_then(VecDeque::pop_front)?;
        state
            .running
            .entry(conversation_id.to_owned())
            .or_default()
            .insert(next.message_id.clone());
        Some(next)
    }

    /// Hold queued work until all erasures for this conversation have committed.
    pub fn suspend_delete(&self, conversation_id: &str, message_id: &str) {
        self.state
            .lock()
            .deleting
            .entry(conversation_id.to_owned())
            .or_default()
            .insert(message_id.to_owned());
    }

    pub fn resume_delete(&self, conversation_id: &str, message_id: &str) -> Vec<Waiting> {
        let mut state = self.state.lock();
        if let Some(ids) = state.deleting.get_mut(conversation_id) {
            ids.remove(message_id);
            if !ids.is_empty() {
                return Vec::new();
            }
            state.deleting.remove(conversation_id);
        }
        let active = state.running.get(conversation_id).map_or(0, HashSet::len);
        let mut ready = Vec::new();
        for _ in active..self.max_in_flight {
            let Some(next) = state.queued.get_mut(conversation_id).and_then(VecDeque::pop_front) else {
                break;
            };
            state
                .running
                .entry(conversation_id.to_owned())
                .or_default()
                .insert(next.message_id.clone());
            ready.push(next);
        }
        ready
    }

    /// Remove pending input without disturbing the live slot.
    pub fn remove_queued(&self, conversation_id: &str, message_id: &str) {
        if let Some(queued) = self.state.lock().queued.get_mut(conversation_id) {
            queued.retain(|waiting| waiting.message_id != message_id);
        }
    }

    pub fn owns(&self, conversation_id: &str, message_id: &str) -> bool {
        self.state
            .lock()
            .running
            .get(conversation_id)
            .is_some_and(|ids| ids.contains(message_id))
    }

    pub fn drain(&self, conversation_id: &str) {
        let mut state = self.state.lock();
        state.queued.remove(conversation_id);
        state.running.remove(conversation_id);
    }

    /// Drop every in-memory slot and id except the slots of `kept`
    /// `(conversation, message)` owners, which release them as usual.
    /// Stored waiting rows are kept and resume after the next hello.
    pub fn drain_all_except(&self, kept: &[(String, String)]) {
        let mut state = self.state.lock();
        state.queued.clear();
        state.running.retain(|conversation, ids| {
            ids.retain(|id| {
                kept.iter()
                    .any(|(kept_conversation, kept_id)| kept_conversation == conversation && kept_id == id)
            });
            !ids.is_empty()
        });
    }

    /// Drop every in-memory slot and id. Stored waiting rows are kept and
    /// resume after the next hello.
    pub fn drain_all(&self) {
        let mut state = self.state.lock();
        state.running.clear();
        state.queued.clear();
    }
}
