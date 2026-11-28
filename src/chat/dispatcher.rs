//! Chat reducer dispatch and admitted turn execution.
//!
//! - [`ChatDispatcher`] sends Actions through a bounded channel.
//! - [`EffectExecutor`] executes effects with [`EffectDeps`]; its shadow
//!   constructor remains available for isolated reducer tests.
//! - [`StreamChunkCoalescer`] retains the latest stream revision under
//!   backpressure instead of dropping intermediate state.
//!
//! Production terminal chat uses the Pure reducer mode. The admitted turn
//! binding supplies execution authority; an Action or a configured provider
//! alone cannot authorize another model turn. The ingress layer owns source,
//! route and terminal records, while the dispatcher owns stream-state ordering.
//! [`RuntimeDualWriteGuard`] coordinates persistence ownership within that flow;
//! it does not select a second legacy executor. Long-running effects retain
//! their cancellation and completion ownership while returning Actions to the
//! reducer. Shutdown signals enter through the same Action channel.

use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::Ordering;

#[cfg(test)]
use parking_lot::Mutex as ParkingMutex;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio_util::sync::CancellationToken;

use crate::chat::action::Action;
use crate::chat::state::{ChatState, Effect};
use crate::llm::route_decision::TokenUsage;
#[cfg(test)]
use crate::memory::{Memory, MemoryEventRecording};
#[cfg(test)]
use crate::providers::Provider;
use crate::tools::ApprovalDenialCause;

mod approval;
mod effects;
mod rollover;
mod slots;
mod stream;
mod turn_signal;

pub use approval::{ApprovalRouter, ToolApprovalAnswer};
use approval::{ChatRefusalNotice, ChatToolExecutionPreparation, ChatTuiApprovalStrategy};
pub use effects::{EffectDeps, EffectExecutor, PersistenceDeps};
use rollover::{
    ContextRolloverOutcome, apply_redux_context_rollover, chat_history_turn_count, chat_tool_execution_service,
    redux_injection_overbudget_diagnostic_text, send_context_degraded_notice, send_redux_compaction_feedback,
    send_redux_context_window_update, send_redux_injection_overbudget_diagnostic,
    trim_redux_driver_context_budget_after_rollover, with_compaction_scope,
};
pub(crate) use rollover::{chat_tool_execution_context, resolve_supervised_approval_override};
use slots::next_provider_turn_execution_lease_id;
pub use slots::{DualWriteGuardScope, ModelSlot, ProviderSlot, ProviderTurnLifecycleEvent, RuntimeDualWriteGuard};
use stream::drive_start_turn_stream;
#[cfg(test)]
use stream::{REASONING_PROGRESS_MIN_INTERVAL_MS, ReasoningProgressBatcher};
pub use turn_signal::{
    TurnCompletionSignal, TurnOutcomeKind, extract_stream_usage, extract_turn_draft_id, extract_turn_outcome,
};
use turn_signal::{notify_turn_signal_outcome, record_turn_signal_usage};

/// Upper bound on the Action channel capacity (Codex P0-3).
///
/// 2048 was chosen to cover the burst of a typical chat session (user input + streaming chunks +
/// tool events) while still triggering backpressure → coalescing before OOM.
pub const ACTION_CHANNEL_CAPACITY: usize = 2048;

#[cfg(test)]
mod approval_router_regression_tests;

// ─── ChatDispatcher ────────────────────────────────────────────────────────────

/// `Action` sender wrapper. Exposes only the `try_send` / `send` policies; unbounded clones are forbidden.
///
/// - `try_send`: non-blocking — for streaming chunks / control Actions (when full the caller should use the coalescer)
/// - `send_blocking`: blocking synchronous path — for critical exit Actions (Ctrl+C / SIGTERM handler)
/// - `send`: async blocking — for critical Actions when the caller is in an async context (e.g. the main loop)
#[derive(Clone)]
pub struct ChatDispatcher {
    action_tx: mpsc::Sender<Action>,
    /// The acknowledged session (single authority), published by the executor.
    publisher: crate::chat::acked_session::SessionPublisher,
}

/// Result of the `try_send` policy (lets the caller decide whether coalescing / a fallback is needed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchResult {
    /// Action was enqueued
    Sent,
    /// Channel is full (the caller should coalesce or drop)
    Backpressured,
    /// Channel is closed (the dispatcher task has exited)
    ChannelClosed,
}

impl DispatchResult {
    /// The result's name for the log.
    #[must_use]
    pub const fn kind(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Backpressured => "backpressured",
            Self::ChannelClosed => "channel_closed",
        }
    }
}

impl ChatDispatcher {
    /// Construct the dispatcher plus its receiver. The receiver is consumed by the dispatcher task
    /// ([`spawn_dispatcher_task_with_signal`]).
    pub fn new() -> (Self, mpsc::Receiver<Action>) {
        Self::new_seeded(crate::chat::acked_session::AckedSession::unseeded())
    }

    /// Construct the dispatcher with its acknowledged session seeded from the
    /// reducer state built at startup.
    pub fn new_seeded(seed: crate::chat::acked_session::AckedSession) -> (Self, mpsc::Receiver<Action>) {
        let (action_tx, action_rx) = mpsc::channel::<Action>(ACTION_CHANNEL_CAPACITY);
        let publisher = crate::chat::acked_session::SessionPublisher::new(seed);
        (Self { action_tx, publisher }, action_rx)
    }

    /// The publishing side, handed to the effect executor.
    #[must_use]
    pub fn session_publisher(&self) -> crate::chat::acked_session::SessionPublisher {
        self.publisher.clone()
    }

    /// A reader of the acknowledged session for the current load.
    #[must_use]
    pub fn session_reader(&self) -> crate::chat::acked_session::SessionReader {
        self.publisher.reader()
    }

    /// Dispatch `action` and wait until the dispatcher has reduced it and run
    /// every effect it produced. Bounded by
    /// [`crate::chat::acked_session::ACK_TIMEOUT`]. A closed channel, a timeout
    /// or a failed save latches `commits` as an unconfirmed history commit.
    pub async fn dispatch_awaited(
        &self,
        action: Action,
        commits: &TurnCompletionSignal,
    ) -> Result<crate::chat::acked_session::Ack, crate::chat::acked_session::AckError> {
        use crate::chat::acked_session::{ACK_TIMEOUT, AckError, AckTicket};
        let action_kind = action.kind();
        let (ticket, reply) = AckTicket::new();
        let awaited = Action::Awaited {
            action: Box::new(action),
            ticket,
        };
        let result = tokio::time::timeout(ACK_TIMEOUT, async {
            self.action_tx
                .send(awaited)
                .await
                .map_err(|_| AckError::ChannelClosed)?;
            reply.await.map_err(|_| AckError::ChannelClosed)?
        })
        .await
        .unwrap_or(Err(AckError::Timeout));
        if let Err(error) = &result {
            tracing::error!(
                action_kind,
                error_kind = error.kind(),
                "awaited session acknowledgement failed"
            );
            commits.fail_history_commit(error.to_string());
        }
        result
    }

    /// Send `action` in order, waiting for channel capacity for at most
    /// [`crate::chat::acked_session::ACK_TIMEOUT`]. For actions a later commit
    /// depends on (the turn's final usage): a closed channel or a timeout
    /// latches `commits` as an unconfirmed history commit and is returned, so
    /// the caller never commits without them.
    pub async fn dispatch_bounded(
        &self,
        action: Action,
        commits: &TurnCompletionSignal,
    ) -> Result<(), crate::chat::acked_session::AckError> {
        use crate::chat::acked_session::{ACK_TIMEOUT, AckError};
        let action_kind = action.kind();
        let result = match tokio::time::timeout(ACK_TIMEOUT, self.action_tx.send(action)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(AckError::ChannelClosed),
            Err(_) => Err(AckError::Timeout),
        };
        if let Err(error) = &result {
            tracing::error!(
                action_kind,
                error_kind = error.kind(),
                "ordered session action was not accepted"
            );
            commits.fail_history_commit(error.to_string());
        }
        result
    }

    /// Non-blocking send. Returns `Backpressured` when full; the caller decides to coalesce or drop.
    pub fn try_dispatch(&self, action: Action) -> DispatchResult {
        match self.action_tx.try_send(action) {
            Ok(()) => DispatchResult::Sent,
            Err(TrySendError::Full(_)) => DispatchResult::Backpressured,
            Err(TrySendError::Closed(_)) => DispatchResult::ChannelClosed,
        }
    }

    /// S2.5 P1-A: `try_dispatch` + tracing::warn on failure + Prometheus counter.
    ///
    /// Main-path callers should prefer this helper over a bare `try_dispatch`, so Actions are not
    /// silently lost when the channel is full / closed. `site_tag` tags the failure log with the call
    /// site (e.g. "chat.banner" / "chat.shutdown_sigint" / "chat.user_input"), so gaps can be located
    /// later by grep. Returns the original `DispatchResult` for further handling by the caller.
    pub fn dispatch_or_log(&self, action: Action, site: &'static str) -> DispatchResult {
        let action_kind = action.kind();
        let result = self.try_dispatch(action);
        match result {
            DispatchResult::Sent => {}
            DispatchResult::Backpressured => {
                tracing::warn!(
                    site = site,
                    action_kind = action_kind,
                    "chat dispatch failed: channel backpressured, action dropped"
                );
                crate::observability::chat_metrics::inc_dispatch_drop("backpressured");
            }
            DispatchResult::ChannelClosed => {
                tracing::warn!(
                    site = site,
                    action_kind = action_kind,
                    "chat dispatch failed: channel closed, action dropped"
                );
                crate::observability::chat_metrics::inc_dispatch_drop("closed");
            }
        }
        result
    }

    /// Synchronous blocking send (only call outside an async context, e.g. the sync part of an OS signal handler).
    ///
    /// **Note**: blocking_send is not allowed inside the tokio runtime, it would panic.
    /// The Ctrl+C / SIGTERM handler runs inside a spawned task (async context), so it should prefer
    /// [`Self::try_dispatch`] or [`Self::dispatch`].
    pub fn blocking_dispatch(&self, action: Action) -> DispatchResult {
        match self.action_tx.blocking_send(action) {
            Ok(()) => DispatchResult::Sent,
            Err(_) => DispatchResult::ChannelClosed,
        }
    }

    /// Async blocking send (recommended: safe backpressure on async paths).
    pub async fn dispatch(&self, action: Action) -> DispatchResult {
        match self.action_tx.send(action).await {
            Ok(()) => DispatchResult::Sent,
            Err(_) => DispatchResult::ChannelClosed,
        }
    }

    /// Return a clone of the underlying sender, for subtasks that need to hold an `mpsc::Sender` directly.
    ///
    /// Warning: holding the sender directly bypasses the policy checks in [`Self::try_dispatch`].
    /// Only use it where fine-grained `TrySendError` handling is required, such as the coalescer.
    pub fn sender(&self) -> mpsc::Sender<Action> {
        self.action_tx.clone()
    }
}

/// Per-action bookkeeping the dispatcher loop needs after the reducer and the
/// effects ran.
struct ReducedAction {
    outcome: Option<TurnOutcomeKind>,
    /// R4: only an accepted terminal notifies its outcome.
    terminal_accepted: bool,
    usage: Option<TokenUsage>,
    draft_id: Option<String>,
    approval_response: Option<ApprovalRelay>,
    /// A failed save of this action's effects. Every one, awaited or not,
    /// reaches the single history-commit latch.
    persistence_failure: Option<String>,
    #[cfg(feature = "terminal-tui")]
    ui_dirty: bool,
}

/// Reduce one action, run its effects in order, and answer an awaited
/// action's ticket with the outcome.
async fn reduce_and_execute(
    state: &mut ChatState,
    executor: &EffectExecutor,
    action: Action,
    stats: &mut DispatcherStats,
) -> ReducedAction {
    use crate::chat::acked_session::{Ack, AckError};
    stats.actions_seen = stats.actions_seen.saturating_add(1);
    let (action, ticket) = match action {
        Action::Awaited { action, ticket } => (*action, Some(ticket)),
        other => (other, None),
    };
    let outcome = extract_turn_outcome(&action);
    let usage = extract_stream_usage(&action);
    let draft_id = extract_turn_draft_id(&action).map(str::to_string);
    let approval_response = extract_approval_response(&action);
    let requires_persistence = matches!(
        &action,
        Action::StreamCompleted { .. } | Action::TurnCommitRequested { .. }
    );
    let crate::chat::state::TrackedReduction {
        effects,
        ui_dirty,
        terminal_accepted,
    } = state.reduce_tracked(action);
    #[cfg(not(feature = "terminal-tui"))]
    let _ = ui_dirty;
    let save_requested = effects.iter().any(|effect| matches!(effect, Effect::SaveSession(_)));
    let rejection = effects.iter().find_map(|effect| match effect {
        Effect::ActionRejected { reason } => Some(reason.clone()),
        _ => None,
    });
    stats.effects_seen = stats.effects_seen.saturating_add(effects.len() as u64);
    for effect in effects {
        executor.execute(effect).await;
    }
    let (persistence_error, publication) = executor.take_action_results();
    if let Some(ticket) = ticket {
        let reply = match (rejection, persistence_error.as_ref(), publication) {
            (Some(reason), _, _) => Ok(Ack::Rejected(reason)),
            (None, Some(error), _) => Err(AckError::PersistenceFailed(error.clone())),
            (None, None, Some(acked)) => Ok(Ack::Published(acked)),
            (None, None, None) => Ok(Ack::Unchanged(executor.acknowledged())),
        };
        ticket.answer(reply);
    }
    let persistence_failure = persistence_error.clone();
    let outcome = executor.outcome_after_effects(outcome, requires_persistence, save_requested, persistence_error);
    ReducedAction {
        outcome,
        terminal_accepted,
        usage,
        draft_id,
        approval_response,
        persistence_failure,
        #[cfg(feature = "terminal-tui")]
        ui_dirty,
    }
}

/// Resolve a forwarded approval and record the turn signal of one reduced action.
fn finish_reduced_action(
    reduced: ReducedAction,
    approval_router: Option<&Arc<ApprovalRouter>>,
    turn_signal: Option<&TurnCompletionSignal>,
) {
    if let (Some(relay), Some(router)) = (reduced.approval_response, approval_router) {
        relay.resolve(router);
    }
    if let Some(failure) = reduced.persistence_failure {
        // The reducer has moved past the last acknowledged revision; no
        // reader may go on from the older snapshot. The latch keeps the first
        // failure, so the chat stops with exactly one terminal failure.
        tracing::error!(
            failure_len = failure.len(),
            "session save failed; chat stops after an unconfirmed history commit"
        );
        match turn_signal {
            Some(sig) => sig.fail_history_commit(format!("session persistence failed: {failure}")),
            None => tracing::error!("session save failed with no turn signal to latch"),
        }
    }
    if let Some(sig) = turn_signal {
        let draft_id = reduced.draft_id.as_deref();
        if let Some(usage) = reduced.usage {
            record_turn_signal_usage(sig, draft_id, usage);
        }
        if let Some(outcome) = reduced.outcome {
            if reduced.terminal_accepted {
                notify_turn_signal_outcome(sig, draft_id, outcome);
            } else {
                tracing::debug!(
                    has_draft = draft_id.is_some(),
                    "turn terminal refused by the reducer; outcome not notified"
                );
            }
        }
    }
}

// ─── Dispatcher task ───────────────────────────────────────────────────────────

/// Step 5a-4: Spawn dispatcher task with optional [`TurnCompletionSignal`].
///
/// When a signal is present, the dispatcher calls `signal.notify()` after reducing any turn-terminal
/// action (`StreamCompleted` / `StreamFailed` / `StreamCancelled`), waking the await point in the
/// `chat::run` main loop that waits for turn completion.
///
/// The dispatcher is completely unaware of the concrete driver implementation and only fires
/// turn-boundary events by action type.
pub fn spawn_dispatcher_task_with_signal(
    initial_state: ChatState,
    action_rx: mpsc::Receiver<Action>,
    shutdown: CancellationToken,
    executor: EffectExecutor,
    turn_signal: Option<TurnCompletionSignal>,
) -> tokio::task::JoinHandle<DispatcherStats> {
    spawn_dispatcher_task_full(
        initial_state,
        action_rx,
        shutdown,
        executor,
        turn_signal,
        #[cfg(feature = "terminal-tui")]
        None,
    )
}

/// S4-A wrap-up P1: factor out the snapshot construction + push block duplicated in two places in the dispatcher.
/// send_replace simply overwrites; the monotonic increase of snapshot_rev is guaranteed by reduce ordering.
#[cfg(feature = "terminal-tui")]
fn push_snapshot_if_dirty(
    state: &mut ChatState,
    snapshot_tx: &Option<tokio::sync::watch::Sender<Arc<crate::chat::state::UiSnapshot>>>,
    snapshot_rev: &std::sync::atomic::AtomicU64,
    dirty: bool,
) {
    use std::sync::atomic::Ordering as AtomicOrdering;
    if !dirty {
        return;
    }
    let Some(tx) = snapshot_tx.as_ref() else {
        return;
    };
    let next_rev: u64 = snapshot_rev.fetch_add(1, AtomicOrdering::Relaxed).saturating_add(1);
    let new_snap = Arc::new(state.build_ui_snapshot(next_rev));
    tx.send_replace(new_snap);
    tracing::trace!(rev = next_rev, "s4_a snapshot pushed");
}

/// **S4-A Commit 3**: `spawn_dispatcher_task_with_signal` + optional UiSnapshot push.
///
/// Pure mode passes `snapshot_tx: Some(watch::Sender<Arc<UiSnapshot>>)`, and the dispatcher builds a new
/// snapshot and calls send_if_modified once reduce finishes with `ui_dirty=true`;
/// Callers without a snapshot consumer pass None; this does not choose an execution mode.
///
/// snapshot_rev: AtomicU64, monotonically increasing. watch send_if_modified compares the revision to
/// skip identical frames; the revision never goes backwards, so a receiver can never see a stale frame.
#[cfg(feature = "terminal-tui")]
pub fn spawn_dispatcher_task_full(
    initial_state: ChatState,
    mut action_rx: mpsc::Receiver<Action>,
    shutdown: CancellationToken,
    executor: EffectExecutor,
    turn_signal: Option<TurnCompletionSignal>,
    snapshot_tx: Option<tokio::sync::watch::Sender<Arc<crate::chat::state::UiSnapshot>>>,
) -> tokio::task::JoinHandle<DispatcherStats> {
    use std::sync::atomic::AtomicU64;
    // S3 T3-1: take the approval_router handle out early (Arc clone); it is used later, after the reducer has
    // handled `Action::ToolApprovalReceived`, to hand the decision to the oneshot the driver is waiting on.
    let approval_router = executor.approval_router();
    tokio::spawn(async move {
        let mut state = initial_state;
        let mut stats = DispatcherStats::default();
        // S4-A Commit 3: the revision counter is only used when snapshot_tx is present.
        let snapshot_rev = AtomicU64::new(0);

        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {
                    // Drain whatever is left (best-effort) before exit so
                    // late-arriving Actions still hit the reducer for
                    // observability. Bounded by remaining queue depth, not by
                    // network/disk I/O.
                    while let Ok(action) = action_rx.try_recv() {
                        let reduced = reduce_and_execute(&mut state, &executor, action, &mut stats).await;
                        push_snapshot_if_dirty(&mut state, &snapshot_tx, &snapshot_rev, reduced.ui_dirty);
                        // turn_signal must fire during shutdown too, otherwise the last turn before shutdown
                        // preempts the chat::run await and hangs forever (causing the round 2 hang
                        // regression). The terminal action carries the outcome — main.rs:888
                        // shutdown_timeout is the backstop that guarantees the main process finally exits.
                        finish_reduced_action(reduced, approval_router.as_ref(), turn_signal.as_ref());
                    }
                    // Fallback: during shutdown chat::run may still be awaiting turn_signal.notified(),
                    // so notify once to let it detect shutdown.cancelled() and leave the select (no outcome
                    // → the waiter interprets it as cancelled).
                    if let Some(ref sig) = turn_signal {
                        sig.notify();
                    }
                    tracing::debug!(
                        actions = stats.actions_seen,
                        effects = stats.effects_seen,
                        "redux dispatcher task: shutdown drained"
                    );
                    break;
                }
                maybe_action = action_rx.recv() => {
                    match maybe_action {
                        Some(action) => {
                            let reduced = reduce_and_execute(&mut state, &executor, action, &mut stats).await;
                            push_snapshot_if_dirty(&mut state, &snapshot_tx, &snapshot_rev, reduced.ui_dirty);
                            // S3 T3-1: once the reducer has handled ToolApprovalReceived, hand the decision
                            // to the driver's pending oneshot through approval_router.
                            finish_reduced_action(reduced, approval_router.as_ref(), turn_signal.as_ref());
                        }
                        None => {
                            // Channel closed: every dispatcher sender has been dropped.
                            // Fallback notify so chat::run never awaits forever.
                            if let Some(ref sig) = turn_signal {
                                sig.notify();
                            }
                            tracing::debug!(
                                actions = stats.actions_seen,
                                effects = stats.effects_seen,
                                "redux dispatcher task: channel closed, exiting"
                            );
                            break;
                        }
                    }
                }
            }
        }

        stats
    })
}

/// Placeholder for spawn_dispatcher_task_full without the terminal-tui feature (no snapshot push).
#[cfg(not(feature = "terminal-tui"))]
pub fn spawn_dispatcher_task_full(
    initial_state: ChatState,
    mut action_rx: mpsc::Receiver<Action>,
    shutdown: CancellationToken,
    executor: EffectExecutor,
    turn_signal: Option<TurnCompletionSignal>,
) -> tokio::task::JoinHandle<DispatcherStats> {
    let approval_router = executor.approval_router();
    tokio::spawn(async move {
        let mut state = initial_state;
        let mut stats = DispatcherStats::default();

        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {
                    while let Ok(action) = action_rx.try_recv() {
                        let reduced = reduce_and_execute(&mut state, &executor, action, &mut stats).await;
                        finish_reduced_action(reduced, approval_router.as_ref(), turn_signal.as_ref());
                    }
                    if let Some(ref sig) = turn_signal {
                        sig.notify();
                    }
                    break;
                }
                maybe_action = action_rx.recv() => {
                    match maybe_action {
                        Some(action) => {
                            let reduced = reduce_and_execute(&mut state, &executor, action, &mut stats).await;
                            finish_reduced_action(reduced, approval_router.as_ref(), turn_signal.as_ref());
                        }
                        None => {
                            if let Some(ref sig) = turn_signal {
                                sig.notify();
                            }
                            break;
                        }
                    }
                }
            }
        }

        stats
    })
}

/// An approval resolution relayed to the router after the reducer step.
enum ApprovalRelay {
    /// `Action::ToolApprovalReceived`: the operator's decision.
    Decision {
        tool_id: String,
        approved: bool,
        always: bool,
    },
    /// `Action::ToolApprovalUnanswered`: no operator answer, with its cause.
    Unanswered {
        tool_id: String,
        cause: ApprovalDenialCause,
    },
}

impl ApprovalRelay {
    fn resolve(self, router: &ApprovalRouter) -> bool {
        match self {
            Self::Decision {
                tool_id,
                approved,
                always,
            } => router.resolve_decision(&tool_id, approved, always),
            Self::Unanswered { tool_id, cause } => router.resolve_unanswered(&tool_id, cause),
        }
    }
}

/// **S3 T3-1**: extract the approval resolution from `Action::ToolApprovalReceived` or
/// `Action::ToolApprovalUnanswered`.
///
/// Only used for approval_router forwarding before / after the reducer handles it; other Actions return None.
/// Borrows to avoid cloning early — the relay is extracted before the reducer consumes the action.
fn extract_approval_response(action: &Action) -> Option<ApprovalRelay> {
    match action {
        Action::ToolApprovalReceived {
            tool_id,
            approved,
            always,
        } => Some(ApprovalRelay::Decision {
            tool_id: tool_id.clone(),
            approved: *approved,
            always: *always,
        }),
        Action::ToolApprovalUnanswered { tool_id, cause } => Some(ApprovalRelay::Unanswered {
            tool_id: tool_id.clone(),
            cause: *cause,
        }),
        _ => None,
    }
}

/// Lightweight stats returned by [`spawn_dispatcher_task_with_signal`] on shutdown
/// (for integration tests and metrics).
#[derive(Debug, Default, Clone, Copy)]
pub struct DispatcherStats {
    pub actions_seen: u64,
    pub effects_seen: u64,
}

// ─── StreamChunkCoalescer ──────────────────────────────────────────────────────

/// `StreamChunkReceived` delta coalescer (Codex P0-3, for a full channel).
///
/// How it works:
/// 1. `try_send_chunk` first attempts `try_send`; on success it clears pending
/// 2. when full (Backpressured), the delta is accumulated into the `pending` buffer
/// 3. on the next `try_send_chunk`, pending (already accumulated) is sent first, then the current delta
/// 4. `flush` force-flushes pending at shutdown or stream end
///
/// Design choices:
/// - only coalesce within the same draft_id; across drafts the old pending is dropped (defensive)
/// - **version takes the newest** (Codex P2 fix): matching the reducer's strict-monotonic rule at
///   `state.rs:540` — `version <= draft.version` is always dropped. Taking the earliest would make a
///   higher version that arrived first be dropped by the reducer because `merged.version <=
///   draft.version`, losing the delta permanently. Merging takes `max(pending.version, new.version)`
///   so the merged Action can at least move the reducer forward.
pub struct StreamChunkCoalescer {
    /// pending: (draft_id, accumulated_delta, latest_version)
    pending: Option<(String, String, u64)>,
    sender: mpsc::Sender<Action>,
}

impl StreamChunkCoalescer {
    pub const fn new(sender: mpsc::Sender<Action>) -> Self {
        Self { pending: None, sender }
    }

    /// Try to send one chunk Action. When the channel is full, accumulate into pending.
    ///
    /// Returns a `DispatchResult` for the caller to observe (on Closed the caller should stop pumping chunks).
    pub fn try_send_chunk(&mut self, draft_id: String, delta: String, version: u64) -> DispatchResult {
        // 1. If pending exists, first try to send the accumulated result + the current delta as one merged Action
        if let Some((pending_draft_id, p_delta, p_version)) = self.pending.take() {
            if pending_draft_id == draft_id {
                // same draft: accumulate the delta, take max of version (matching the reducer's strict-monotonic rule)
                let merged_delta = format!("{p_delta}{delta}");
                let merged_version = p_version.max(version);
                let action = Action::StreamChunkReceived {
                    draft_id: draft_id.clone(),
                    delta: merged_delta.clone(),
                    version: merged_version,
                };
                return match self.sender.try_send(action) {
                    Ok(()) => DispatchResult::Sent,
                    Err(TrySendError::Full(_)) => {
                        // still full: accumulate into pending (version stays at max)
                        self.pending = Some((draft_id, merged_delta, merged_version));
                        DispatchResult::Backpressured
                    }
                    Err(TrySendError::Closed(_)) => DispatchResult::ChannelClosed,
                };
            }
            // different draft: the old pending is meaningless, drop it and take the fast path for the current delta
            tracing::warn!(
                old_draft_id = %crate::agent::diagnostics::text_class(&pending_draft_id),
                new_draft = %crate::agent::diagnostics::text_class(&draft_id),
                "coalescer cross-draft pending dropped (defensive)"
            );
        }

        // 2. No pending (or just cleared): try_send the current delta directly
        let action = Action::StreamChunkReceived {
            draft_id: draft_id.clone(),
            delta: delta.clone(),
            version,
        };
        match self.sender.try_send(action) {
            Ok(()) => DispatchResult::Sent,
            Err(TrySendError::Full(_)) => {
                self.pending = Some((draft_id, delta, version));
                DispatchResult::Backpressured
            }
            Err(TrySendError::Closed(_)) => DispatchResult::ChannelClosed,
        }
    }

    /// Force-flush pending at stream end or shutdown (best-effort).
    pub fn flush(&mut self) -> DispatchResult {
        let Some((draft_id, delta, version)) = self.pending.take() else {
            return DispatchResult::Sent;
        };
        let action = Action::StreamChunkReceived {
            draft_id,
            delta,
            version,
        };
        match self.sender.try_send(action) {
            Ok(()) => DispatchResult::Sent,
            Err(TrySendError::Full(_)) => DispatchResult::Backpressured,
            Err(TrySendError::Closed(_)) => DispatchResult::ChannelClosed,
        }
    }

    /// Test observability of the pending state.
    #[cfg(test)]
    pub const fn pending_for_test(&self) -> Option<&(String, String, u64)> {
        self.pending.as_ref()
    }
}

/// Workspace for the chat tool tests, unique per process run.
///
/// The tool-execution ledger lives inside the workspace and is durable on
/// purpose, so a fixed path would let one run's terminal records replay into the
/// next run and skip the tool the tests are there to observe.
#[cfg(test)]
fn chat_test_workspace() -> std::path::PathBuf {
    static WORKSPACE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    WORKSPACE
        .get_or_init(|| {
            std::env::temp_dir().join(format!(
                "prx-chat-tool-tests-{}-{}",
                std::process::id(),
                uuid::Uuid::now_v7()
            ))
        })
        .clone()
}

#[cfg(test)]
fn tool_security_policy(level: crate::security::AutonomyLevel) -> Arc<crate::security::SecurityPolicy> {
    Arc::new(crate::security::SecurityPolicy {
        autonomy: level,
        workspace_dir: chat_test_workspace(),
        ..crate::security::SecurityPolicy::default()
    })
}

#[cfg(test)]
fn full_tool_security_policy() -> Arc<crate::security::SecurityPolicy> {
    tool_security_policy(crate::security::AutonomyLevel::Full)
}

// ─── unit tests ──────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;

// ─── Step 5b integration tests (dispatcher + reducer + coalescer + EffectExecutor end to end) ─

#[cfg(test)]
mod integration_tests;

// ─── Step 5a-1 real business execution tests (EffectExecutor::new_with_deps) ──────────────────

#[cfg(test)]
mod real_mode_tests;

#[cfg(test)]
mod turn_characterization_tests;
#[cfg(test)]
pub(crate) use turn_characterization_tests::{drive_disabled_engine_chat_entry, drive_search_chat_entry};

#[cfg(test)]
mod tool_tiering_tests;

#[cfg(test)]
mod stream_native_tools_tests;

// ─── S4-A Commit 3: dispatcher snapshot push ────────────────────────────────

#[cfg(test)]
#[cfg(feature = "terminal-tui")]
mod s4_a_3;
