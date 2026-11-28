//! Turn outcome and usage signalling between the dispatcher and `chat::run`.

use std::sync::Arc;

use parking_lot::Mutex as ParkingMutex;
use tokio_util::sync::CancellationToken;

use crate::chat::action::Action;
use crate::llm::route_decision::{ProviderUsageAccumulator, TokenUsage};

// ─── TurnCompletionSignal (Step 5a-4) ─────────────────────────────────────────

/// Semantic result of a turn's termination, written by the dispatcher in
/// [`TurnCompletionSignal::record_and_notify`] and read by chat::run after await to decide UI/hook behaviour.
#[derive(Debug, Clone)]
pub enum TurnOutcomeKind {
    /// The LLM stream completed successfully; `final_text` is the final accumulated visible text, `reasoning`
    /// carries the final reasoning card payload that must be replayed when an
    /// ordered commit gate releases the reducer terminal action.
    Completed { final_text: String, reasoning: String },
    /// The LLM stream failed; `err` is the error description carried by [`Action::StreamFailed`],
    /// `retryable` tells whether the failure was reported as transient.
    Failed { err: String, retryable: bool },
    /// The user cancelled, or shutdown preempted the turn.
    Cancelled,
}

/// Explicit turn-termination signal plus result slot, used by `chat::run` to await turn completion and
/// read the semantic result when the Redux driver path is switched on.
///
/// When the dispatcher task detects a terminal action after `state.reduce(action)`
/// (`StreamCompleted` / `StreamFailed` / `StreamCancelled`) it:
///   1. writes the matching [`TurnOutcomeKind`] into the `outcome` slot
///   2. calls `notify_waiters` to wake every waiter
///
/// Decoupled from `RuntimeDualWriteGuard` — the guard is a dual-write suppression switch, not a turn
/// lifecycle signal; modelling the turn lifecycle as its own `Notify + Mutex<Option<Outcome>>` keeps the
/// semantics clear, testable and free of busy waiting.
///
/// Design choice: `tokio::sync::Notify` rather than `oneshot::channel`:
/// - chat::run reuses one signal across many turns; a oneshot can only fire once
/// - `notify_waiters` is latch-less: the `notified()` future must be acquired before notifying, or it is missed
/// - protocol: before each StartLLMTurn dispatch, chat::run first acquires the `notified()` future
///   and calls `consume_outcome()` to clear the old slot, then dispatches, and finally awaits the future.
#[derive(Clone)]
pub struct TurnCompletionSignal {
    turn_cancellation: CancellationToken,
    commit_failure: Arc<ParkingMutex<Option<String>>>,
    /// The task whose ordered history commit was acknowledged last; the
    /// one-shot reads its single turn's success from it.
    last_acknowledged_commit: Arc<ParkingMutex<Option<crate::chat::turn_scheduler::TurnTaskId>>>,
    inner: Arc<tokio::sync::Notify>,
    outcome: Arc<ParkingMutex<Option<TurnOutcomeKind>>>,
    usage: Arc<ParkingMutex<ProviderUsageAccumulator>>,
    keyed: Arc<ParkingMutex<KeyedTurnCompletionState>>,
}

#[derive(Default)]
struct KeyedTurnCompletionState {
    task_by_draft: std::collections::HashMap<String, crate::chat::turn_scheduler::TurnTaskId>,
    slots: std::collections::HashMap<crate::chat::turn_scheduler::TurnTaskId, KeyedTurnCompletionSlot>,
}

struct KeyedTurnCompletionSlot {
    draft_id: String,
    notify: Arc<tokio::sync::Notify>,
    outcome: Option<TurnOutcomeKind>,
    usage: ProviderUsageAccumulator,
}

impl TurnCompletionSignal {
    /// Construct a new signal instance.
    #[must_use]
    pub fn new() -> Self {
        Self::with_turn_cancellation(CancellationToken::new())
    }

    pub(in crate::chat) fn with_turn_cancellation(turn_cancellation: CancellationToken) -> Self {
        Self {
            turn_cancellation,
            commit_failure: Arc::new(ParkingMutex::new(None)),
            last_acknowledged_commit: Arc::new(ParkingMutex::new(None)),
            inner: Arc::new(tokio::sync::Notify::new()),
            outcome: Arc::new(parking_lot::Mutex::new(None)),
            usage: Arc::new(ParkingMutex::new(ProviderUsageAccumulator::new())),
            keyed: Arc::new(ParkingMutex::new(KeyedTurnCompletionState::default())),
        }
    }

    pub(in crate::chat) fn new_turn_cancellation(&self) -> CancellationToken {
        self.turn_cancellation.child_token()
    }

    pub(in crate::chat) fn cancel_turns_on_exit(&self) -> tokio_util::sync::DropGuard {
        self.turn_cancellation.clone().drop_guard()
    }

    /// A failed history commit invalidates subsequent session projections.
    /// This latch is process-local and cannot be cleared by a new UI action.
    pub(in crate::chat) fn fail_history_commit(&self, reason: impl Into<String>) {
        let mut failure = self.commit_failure.lock();
        if failure.is_none() {
            *failure = Some(reason.into());
        }
        drop(failure);
        self.turn_cancellation.cancel();
    }

    /// Record that `task_id`'s ordered history commit was acknowledged.
    pub(in crate::chat) fn record_history_commit(&self, task_id: crate::chat::turn_scheduler::TurnTaskId) {
        *self.last_acknowledged_commit.lock() = Some(task_id);
    }

    /// Whether `task_id`'s ordered history commit is the last one acknowledged.
    pub(in crate::chat) fn history_commit_acknowledged(
        &self,
        task_id: crate::chat::turn_scheduler::TurnTaskId,
    ) -> bool {
        *self.last_acknowledged_commit.lock() == Some(task_id)
    }

    pub(in crate::chat) fn ensure_history_commits_healthy(&self) -> anyhow::Result<()> {
        if let Some(reason) = self.commit_failure.lock().as_ref() {
            anyhow::bail!("Chat stopped after an unconfirmed history commit: {reason}");
        }
        Ok(())
    }

    pub fn record_usage(&self, usage: TokenUsage) {
        self.usage.lock().record(usage);
    }

    pub fn register_turn(&self, task_id: crate::chat::turn_scheduler::TurnTaskId, draft_id: impl Into<String>) {
        let draft_id = draft_id.into();
        let mut keyed = self.keyed.lock();
        if let Some(previous) = keyed.task_by_draft.insert(draft_id.clone(), task_id)
            && previous != task_id
            && let Some(slot) = keyed.slots.get_mut(&previous)
        {
            slot.draft_id.clear();
        }
        keyed.slots.insert(
            task_id,
            KeyedTurnCompletionSlot {
                draft_id,
                notify: Arc::new(tokio::sync::Notify::new()),
                outcome: None,
                usage: ProviderUsageAccumulator::new(),
            },
        );
    }

    pub fn unregister_turn(&self, task_id: crate::chat::turn_scheduler::TurnTaskId) {
        let mut keyed = self.keyed.lock();
        if let Some(slot) = keyed.slots.remove(&task_id)
            && !slot.draft_id.is_empty()
        {
            keyed.task_by_draft.remove(&slot.draft_id);
        }
    }

    #[must_use]
    pub fn notified_for(
        &self,
        task_id: crate::chat::turn_scheduler::TurnTaskId,
    ) -> Option<tokio::sync::futures::OwnedNotified> {
        self.keyed
            .lock()
            .slots
            .get(&task_id)
            .map(|slot| slot.notify.clone().notified_owned())
    }

    pub fn record_usage_for_draft(&self, draft_id: &str, usage: TokenUsage) -> bool {
        let mut keyed = self.keyed.lock();
        let Some(task_id) = keyed.task_by_draft.get(draft_id).copied() else {
            return false;
        };
        let Some(slot) = keyed.slots.get_mut(&task_id) else {
            return false;
        };
        slot.usage.record(usage);
        true
    }

    pub fn record_and_notify_for_draft(&self, draft_id: &str, outcome: TurnOutcomeKind) -> bool {
        let notify = {
            let mut keyed = self.keyed.lock();
            let Some(task_id) = keyed.task_by_draft.get(draft_id).copied() else {
                return false;
            };
            let Some(slot) = keyed.slots.get_mut(&task_id) else {
                return false;
            };
            slot.outcome = Some(outcome);
            slot.notify.clone()
        };
        notify.notify_waiters();
        true
    }

    #[must_use]
    pub fn consume_turn_outcome(&self, task_id: crate::chat::turn_scheduler::TurnTaskId) -> Option<TurnOutcomeKind> {
        self.keyed
            .lock()
            .slots
            .get_mut(&task_id)
            .and_then(|slot| slot.outcome.take())
    }

    /// Consume the task-scoped final aggregate collected for one provider turn.
    /// Session-level dedup happens when this aggregate is recorded as
    /// `ProviderUsageRecordKind::FinalAggregate`.
    pub fn consume_turn_usage(&self, task_id: crate::chat::turn_scheduler::TurnTaskId) -> TokenUsage {
        let mut keyed = self.keyed.lock();
        let Some(slot) = keyed.slots.get_mut(&task_id) else {
            return ProviderUsageAccumulator::new().finish();
        };
        let usage = slot.usage.finish();
        slot.usage = ProviderUsageAccumulator::new();
        usage
    }

    /// Called by the dispatcher task: write the outcome and wake the waiters.
    pub fn record_and_notify(&self, outcome: TurnOutcomeKind) {
        *self.outcome.lock() = Some(outcome);
        self.inner.notify_waiters();
    }

    /// Fallback notification (no outcome written, e.g. shutdown preemption).
    /// A waiter that reads `None` must treat the turn as cancelled.
    pub fn notify(&self) {
        self.inner.notify_waiters();
        let notifiers: Vec<_> = self
            .keyed
            .lock()
            .slots
            .values()
            .map(|slot| slot.notify.clone())
            .collect();
        for notify in notifiers {
            notify.notify_waiters();
        }
    }

    /// Return the `Notified` future. chat::run protocol: call before dispatch, await after dispatch.
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.inner.notified()
    }

    /// Take the current outcome (consuming). `None` means no terminal event was recorded (shutdown fallback).
    #[must_use]
    pub fn consume_outcome(&self) -> Option<TurnOutcomeKind> {
        self.outcome.lock().take()
    }

    pub fn consume_usage(&self) -> TokenUsage {
        let mut guard = self.usage.lock();
        let usage = guard.finish();
        *guard = ProviderUsageAccumulator::new();
        usage
    }
}

impl Default for TurnCompletionSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for TurnCompletionSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnCompletionSignal").finish_non_exhaustive()
    }
}

/// Map an action type to a turn outcome (used by the dispatcher task to extract it before reduce).
#[must_use]
pub fn extract_turn_outcome(action: &Action) -> Option<TurnOutcomeKind> {
    match action {
        Action::StreamCompleted {
            final_text, reasoning, ..
        }
        | Action::ProviderTurnReadyForCommit {
            final_text, reasoning, ..
        } => Some(TurnOutcomeKind::Completed {
            final_text: final_text.clone(),
            reasoning: reasoning.clone(),
        }),
        Action::StreamFailed { err, retryable, .. } => Some(TurnOutcomeKind::Failed {
            err: err.clone(),
            retryable: *retryable,
        }),
        Action::StreamCancelled { .. } => Some(TurnOutcomeKind::Cancelled),
        _ => None,
    }
}

#[must_use]
pub fn extract_stream_usage(action: &Action) -> Option<TokenUsage> {
    match action {
        Action::StreamUsageMetered { usage, .. } => Some(usage.clone()),
        _ => None,
    }
}

#[must_use]
pub fn extract_turn_draft_id(action: &Action) -> Option<&str> {
    match action {
        Action::StreamUsageMetered { draft_id, .. }
        | Action::StreamCompleted { draft_id, .. }
        | Action::ProviderTurnReadyForCommit { draft_id, .. }
        | Action::StreamFailed { draft_id, .. }
        | Action::StreamCancelled { draft_id } => Some(draft_id),
        _ => None,
    }
}

/// Metered usage (`StreamUsageMetered`) is always recorded: the provider
/// charged it whether or not the turn's terminal is later accepted. The
/// task-scoped copy lands only when the draft maps to a registered task.
pub(super) fn record_turn_signal_usage(sig: &TurnCompletionSignal, draft_id: Option<&str>, usage: TokenUsage) {
    sig.record_usage(usage.clone());
    if let Some(draft_id) = draft_id {
        let _ = sig.record_usage_for_draft(draft_id, usage);
    }
}

/// Notify a turn outcome; called only for a terminal the reducer accepted.
pub(super) fn notify_turn_signal_outcome(sig: &TurnCompletionSignal, draft_id: Option<&str>, outcome: TurnOutcomeKind) {
    sig.record_and_notify(outcome.clone());
    if let Some(draft_id) = draft_id {
        let _ = sig.record_and_notify_for_draft(draft_id, outcome);
    }
}
