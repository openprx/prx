//! StartTurn streaming driver, the reasoning-progress batcher and the tool-loop event sink.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use parking_lot::Mutex as ParkingMutex;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    ContextRolloverOutcome, apply_redux_context_rollover, chat_history_turn_count,
    redux_injection_overbudget_diagnostic_text, send_context_degraded_notice, send_redux_compaction_feedback,
    send_redux_context_window_update, send_redux_injection_overbudget_diagnostic,
    trim_redux_driver_context_budget_after_rollover, with_compaction_scope,
};
use crate::chat::action::Action;
use crate::hooks::HookManager;
use crate::memory::MemoryFabric;
use crate::observability::Observer;
use crate::providers::Provider;
use crate::tools::{ToolExecutionContext, ToolExecutionService};

/// Minimum wall-clock gap between two live thinking-progress actions.
///
/// Reasoning deltas arrive far more finely grained than visible text deltas
/// (k3-class models emit hundreds of fragments over a 4-40s thinking burst), so
/// they are batched here instead of producing one action per fragment. This
/// keeps the reducer/redraw rate at or below the existing text-delta rate.
pub(super) const REASONING_PROGRESS_MIN_INTERVAL_MS: i64 = 120;

/// Batches reasoning deltas so the TUI progress counter updates at most once
/// per [`REASONING_PROGRESS_MIN_INTERVAL_MS`].
///
/// Pure logic (the clock is an argument) so the throttle is unit-testable
/// without sleeping.
#[derive(Debug, Default)]
pub(super) struct ReasoningProgressBatcher {
    pending: String,
    last_emit_ms: Option<i64>,
}

impl ReasoningProgressBatcher {
    /// Fold one delta in; returns the batch to publish when the throttle window
    /// has elapsed, otherwise `None` (the delta stays buffered for the next
    /// window).
    pub(super) fn push(&mut self, delta: &str, now_ms: i64) -> Option<String> {
        if delta.is_empty() {
            return None;
        }
        self.pending.push_str(delta);
        let due = self
            .last_emit_ms
            .is_none_or(|last| now_ms.saturating_sub(last) >= REASONING_PROGRESS_MIN_INTERVAL_MS);
        if !due {
            return None;
        }
        self.last_emit_ms = Some(now_ms);
        Some(std::mem::take(&mut self.pending))
    }

    /// Emit whatever is still buffered when the stream ends.
    ///
    /// Without this the last window's worth of reasoning — everything after the
    /// final 120 ms boundary — was simply dropped, so the live counter stopped
    /// short of the body the terminal action goes on to publish.
    /// [`StreamChunkCoalescer`] has always had this; the reasoning batcher did
    /// not.
    pub(super) fn flush(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        Some(std::mem::take(&mut self.pending))
    }

    /// Drop any un-flushed reasoning deltas from an interrupted provider round
    /// before its retry starts so partial reasoning is not duplicated.
    pub(super) fn clear(&mut self) {
        self.pending.clear();
        self.last_emit_ms = None;
    }
}

struct ReduxToolLoopEventSink {
    /// The reducer's history in its canonical form: every reducer patch is
    /// guarded by it.
    reducer_history: ParkingMutex<crate::agent::turn_history::CanonicalHistory>,
    provider_turn_task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
    draft_id: String,
    action_tx: mpsc::Sender<Action>,
    version: Arc<AtomicU64>,
    /// Authoritative full reasoning body for this turn — the single source of
    /// truth replayed in the terminal action. The reducer only ever receives
    /// deltas for its live counter, never a second full copy.
    reasoning: Arc<ParkingMutex<String>>,
    /// Byte length of `reasoning` committed by earlier completed rounds in this
    /// turn. When a streaming round retries after a transient network drop,
    /// `reasoning` is truncated back to this offset so prior rounds survive
    /// while the interrupted round's partial reasoning is discarded cleanly.
    round_reasoning_base: ParkingMutex<usize>,
    /// Shared with the driver so the tail of the last throttle window is still
    /// published when the loop returns.
    reasoning_progress: Arc<ParkingMutex<ReasoningProgressBatcher>>,
}

#[async_trait]
impl crate::agent::turn_contracts::ToolLoopEventSink for ReduxToolLoopEventSink {
    async fn emit(&self, event: crate::agent::turn_contracts::ToolLoopEvent) -> anyhow::Result<()> {
        let action = match event {
            crate::agent::turn_contracts::ToolLoopEvent::TextDelta(delta) => {
                *self.round_reasoning_base.lock() = self.reasoning.lock().len();
                Action::StreamChunkReceived {
                    draft_id: self.draft_id.clone(),
                    delta,
                    version: self.version.fetch_add(1, Ordering::Relaxed).saturating_add(1),
                }
            }
            crate::agent::turn_contracts::ToolLoopEvent::ReasoningDelta(delta) => {
                self.reasoning.lock().push_str(&delta);
                let now_ms = chrono::Utc::now().timestamp_millis();
                let Some(batch) = self.reasoning_progress.lock().push(&delta, now_ms) else {
                    return Ok(());
                };
                Action::StreamReasoningReceived {
                    draft_id: self.draft_id.clone(),
                    delta: batch,
                    version: self.version.fetch_add(1, Ordering::Relaxed).saturating_add(1),
                }
            }
            crate::agent::turn_contracts::ToolLoopEvent::RetryAttempt {
                attempt,
                class,
                wait_ms,
                wait,
            } => {
                let base = *self.round_reasoning_base.lock();
                self.reasoning.lock().truncate(base);
                self.reasoning_progress.lock().clear();
                Action::StreamRetryAttempt {
                    attempt,
                    class,
                    wait_ms,
                    retry_at: wait
                        .map(|wait| wait.retry_at)
                        .or_else(|| wait_ms.and_then(crate::chat::action::ProviderWaitCountdown::end_of_wait_from_now)),
                }
            }
            crate::agent::turn_contracts::ToolLoopEvent::ContextCompactionPatch {
                patch,
                source_history,
                compacted_history,
                config,
                turns_before,
                tokens_before,
                turns_after,
                tokens_after,
                used_context_tokens,
                lossy_dropped,
            } => {
                let mut replayed = *source_history;
                if let Err(error) = replayed.apply_patch(&patch) {
                    // No mutation and no reducer patch: the reducer keeps its
                    // acknowledged history and the worker's own view proceeds.
                    let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
                    let source_len: usize = crate::agent::turn_history::CanonicalHistory::len(&replayed);
                    tracing::warn!(
                        error_len,
                        error_sha256,
                        guard_history_len = patch.guard.history_len,
                        source_len,
                        "worker compaction patch does not match its source; reducer patch not sent"
                    );
                    return Ok(());
                }
                if replayed != *compacted_history {
                    let replayed_len: usize = crate::agent::turn_history::CanonicalHistory::len(&replayed);
                    let compacted_len: usize = crate::agent::turn_history::CanonicalHistory::len(&compacted_history);
                    tracing::warn!(
                        replayed_len,
                        compacted_len,
                        "worker compaction patch does not replay to its compacted history; reducer patch not sent"
                    );
                    return Ok(());
                }
                let patch = {
                    let mut source = self.reducer_history.lock();
                    let target = compacted_history.reducer_form();
                    let guard = source
                        .guard()
                        .ok_or_else(|| anyhow::anyhow!("invalid reducer compaction source"))?;
                    let patch = crate::agent::turn_contracts::CompactionPatch {
                        replacement: target.messages().to_vec(),
                        append_after: Vec::new(),
                        guard,
                    };
                    *source = target;
                    patch
                };
                self.action_tx
                    .send(Action::HistoryCompactionPatchApplied {
                        reason: crate::chat::action::CompactReason::ContextOverflow,
                        patch,
                        compaction_config: config.clone(),
                    })
                    .await
                    .map_err(|_| anyhow::anyhow!("chat action channel closed"))?;
                self.action_tx
                    .send(Action::ContextWindowUpdated {
                        used_context_tokens: Some(used_context_tokens),
                        max_context_tokens: Some(config.max_context_tokens),
                    })
                    .await
                    .map_err(|_| anyhow::anyhow!("chat action channel closed"))?;
                // A lossy fold dropped turns without a handoff: the user is
                // told so, once, instead of reading it as a compaction.
                if let Some(dropped_messages) = lossy_dropped {
                    self.action_tx
                        .send(Action::HistoryCompactionDegraded {
                            reason: crate::chat::action::CompactReason::ContextOverflow,
                            dropped_messages,
                        })
                        .await
                        .map_err(|_| anyhow::anyhow!("chat action channel closed"))?;
                    return Ok(());
                }
                self.action_tx
                    .send(Action::SystemMessageAdded {
                        text: crate::chat::format_compact_feedback(
                            turns_before,
                            turns_after,
                            tokens_before,
                            tokens_after,
                            config.max_context_tokens,
                        ),
                    })
                    .await
                    .map_err(|_| anyhow::anyhow!("chat action channel closed"))?;
                return Ok(());
            }
            crate::agent::turn_contracts::ToolLoopEvent::ToolStarted {
                tool_call_id,
                name,
                args,
            } => {
                *self.round_reasoning_base.lock() = self.reasoning.lock().len();
                Action::ToolStarted {
                    task_id: self.provider_turn_task_id,
                    sequence: None,
                    tool_call_id: Some(tool_call_id),
                    name,
                    args,
                }
            }
            crate::agent::turn_contracts::ToolLoopEvent::ToolFinished {
                tool_call_id,
                name,
                success,
                duration_ms,
                result,
                outcome,
                ..
            } => {
                // The outcome reaches the reducer before the card update: one
                // sender awaits each send, so the order holds.
                self.action_tx
                    .send(Action::ToolOutcomeRecorded {
                        task_id: self.provider_turn_task_id,
                        tool_call_id: tool_call_id.clone(),
                        name: name.clone(),
                        outcome,
                    })
                    .await
                    .map_err(|_| anyhow::anyhow!("chat action channel closed"))?;
                Action::ToolFinished {
                    task_id: self.provider_turn_task_id,
                    sequence: None,
                    tool_call_id: Some(tool_call_id),
                    name,
                    success,
                    duration_ms,
                    result: Some(result),
                }
            }
        };
        self.action_tx
            .send(action)
            .await
            .map_err(|_| anyhow::anyhow!("chat action channel closed"))
    }
}

/// Chat adapter over the existing Agent turn owner.
///
/// Redux remains the UI/state/persistence owner. Provider iterations, provider
/// streaming, overflow recovery, tool execution, usage aggregation, history
/// mutation and cancellation are all delegated to `run_turn`.
#[allow(clippy::too_many_arguments)]
/// Publish the tail of the last throttle window before a terminal action
/// retires the draft, since the reducer drops reasoning deltas once it has.
///
/// Both terminal paths use it: a turn that fails still produced the reasoning
/// that led up to the failure, and dropping it there hid exactly the part a
/// reader needs.
async fn flush_trailing_reasoning(
    action_tx: &mpsc::Sender<Action>,
    draft_id: &str,
    reasoning_progress: &Arc<ParkingMutex<ReasoningProgressBatcher>>,
    stream_version: &Arc<AtomicU64>,
) {
    // The lock is released by the end of this statement, before the await
    // below: a batcher lock must never be held across a send.
    let trailing = reasoning_progress.lock().flush();
    if let Some(batch) = trailing {
        let _ = action_tx
            .send(Action::StreamReasoningReceived {
                draft_id: draft_id.to_string(),
                delta: batch,
                version: stream_version.fetch_add(1, Ordering::Relaxed).saturating_add(1),
            })
            .await;
    }
}

pub(super) async fn drive_start_turn_stream(
    turn_binding: Option<Arc<crate::chat::binding::ChatTurnBinding>>,
    provider_turn_task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
    provider: Arc<dyn Provider>,
    mut history: Vec<crate::providers::traits::ChatMessage>,
    mut compaction_guard_history: crate::agent::turn_history::CanonicalHistory,
    model: String,
    temperature: f64,
    compaction_config: Option<crate::config::AgentCompactionConfig>,
    cancel: CancellationToken,
    draft_id: String,
    action_tx: mpsc::Sender<Action>,
    tools_registry: Option<Arc<Vec<Box<dyn crate::tools::Tool>>>>,
    tool_execution_service: Option<Arc<ToolExecutionService>>,
    tool_execution_context: ToolExecutionContext,
    request_event_fabric: MemoryFabric,
    compaction_audit: Option<crate::agent::document_ingest::DocumentIngestRuntime>,
    tool_surface_reserve: crate::agent::context_budget::ToolSurfaceReserve,
    chat_mode: crate::agent::turn_contracts::ChatMode,
    observer: Arc<dyn Observer>,
    hooks: Arc<HookManager>,
) {
    let Some(binding) = turn_binding.as_ref() else {
        let _ = action_tx
            .send(Action::StreamFailed {
                draft_id,
                err: "chat runtime turn requires an admitted decision".to_owned(),
                retryable: false,
            })
            .await;
        return;
    };
    if let Err(error) = binding.verify_execution_mode(chat_mode) {
        let _ = action_tx
            .send(Action::StreamFailed {
                draft_id,
                err: error.to_string(),
                retryable: false,
            })
            .await;
        return;
    }
    let Some(routing) = binding.decision_routing() else {
        let _ = action_tx
            .send(Action::StreamFailed {
                draft_id,
                err: "chat runtime turn requires an admitted decision".to_owned(),
                retryable: false,
            })
            .await;
        return;
    };

    // Preserve a separate reducer source only if preflight changes the worker
    // snapshot; ordinary turns derive the sink's source from the guard source.
    let mut reducer_source_history: Option<crate::agent::turn_history::CanonicalHistory> = None;
    // Whether the preflight below compacted or trimmed the worker view, so the
    // view the turn starts on is already a fitting projection of the
    // canonical history (`compaction_guard_history`).
    let mut caller_rollover = false;
    // Redux-specific preflight projection stays in the adapter because it must
    // publish the exact compaction patch and injection diagnostic into reducer
    // state before the shared owner starts the visible provider turn. The
    // provider/tool iteration itself remains exclusively in agent::turn_engine.
    // One budget with the turn preflight: the last measured tool surface is
    // reserved here too, while the turn itself still receives the configured
    // budget and reserves its freshly measured surface.
    tool_surface_reserve.seed_unmeasured(routing.context.tool_surface_tokens());
    let reserved_compaction_config = compaction_config
        .as_ref()
        .map(|config| tool_surface_reserve.reserved_config(config));
    if let Some(config) = reserved_compaction_config.as_ref() {
        let budget = crate::agent::context_budget::plan_context_budget(
            &history,
            config,
            crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
        );
        if budget.over_hard_limit {
            if let Err(error) = crate::agent::context_preflight::ensure_current_request_capacity(
                compaction_guard_history.messages(),
                config,
            ) {
                let _ = action_tx
                    .send(Action::StreamFailed {
                        draft_id,
                        err: error.to_string(),
                        retryable: false,
                    })
                    .await;
                return;
            }
            let original_reducer_source = compaction_guard_history.clone();
            let turns_before = chat_history_turn_count(&history);
            let tokens_before = crate::chat::estimate_chat_history_tokens(&history);
            let injection_diagnostic =
                redux_injection_overbudget_diagnostic_text(&history, compaction_guard_history.messages(), config);
            let compaction_off = matches!(config.mode, crate::config::AgentCompactionMode::Off);
            let messages_before_rollover = history.len();
            let view_before_rollover = history.clone();
            let outcome = if compaction_off {
                ContextRolloverOutcome::default()
            } else {
                match apply_redux_context_rollover(
                    provider.as_ref(),
                    &mut history,
                    &mut compaction_guard_history,
                    &model,
                    config,
                    compaction_audit.as_ref(),
                    &action_tx,
                    crate::chat::action::CompactReason::ContextOverflow,
                    "redux_preflight",
                )
                .await
                {
                    Ok(outcome) => outcome,
                    Err(()) => return,
                }
            };
            let replacement_len = outcome.replacement_len;
            // A summary published the guard view at this point. A trim-only
            // fallback did not change the reducer, so its original view remains
            // authoritative even if the worker is trimmed further below.
            reducer_source_history = Some(if replacement_len.is_some() {
                compaction_guard_history.clone()
            } else {
                original_reducer_source
            });
            let after_compact = crate::agent::context_budget::plan_context_budget(
                &history,
                config,
                crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
            );
            if compaction_off || after_compact.over_hard_limit {
                // A projection of this request: the guard source stays the
                // canonical history the turn builds its durable compactions from.
                let mut projection_guard = compaction_guard_history.messages().to_vec();
                trim_redux_driver_context_budget_after_rollover(
                    &mut history,
                    &mut projection_guard,
                    config,
                    replacement_len,
                );
            }
            caller_rollover = replacement_len.is_some()
                || !crate::agent::turn_history::same_messages(&history, &view_before_rollover);
            // A switch that could not write an exact handoff: the trim above
            // becomes the session's new start (a lossy fold of the guard
            // source), adopted by the reducer like a switch, so later turns and
            // processes do not overflow and trim again. The reducer patch is
            // guarded by the reducer's own history (the original source).
            let folded_dropped = if replacement_len.is_none()
                && let Some(reason) = outcome.degraded_reason
                && crate::context::reduce::lossy_fold::folds_on(reason)
                && let Some(original) = reducer_source_history.as_ref()
                && let Some((folded, fold)) = crate::context::reduce::lossy_fold::fold_lossy(
                    &compaction_guard_history,
                    crate::agent::context_budget::planning_history_tokens(&view_before_rollover),
                    crate::agent::context_budget::planning_history_tokens(&history),
                )
                && let Some(reducer_patch) = super::rollover::compaction_patch_for_reducer(original, &folded)
                && crate::context::reduce::lossy_fold::record_lossy_fold(
                    compaction_audit.as_ref(),
                    "redux_preflight",
                    reason,
                    &fold,
                )
                .await
            {
                if action_tx
                    .send(Action::HistoryCompactionPatchApplied {
                        reason: crate::chat::action::CompactReason::ContextOverflow,
                        patch: reducer_patch,
                        compaction_config: config.clone(),
                    })
                    .await
                    .is_err()
                {
                    tracing::debug!("StartTurn: action_tx closed on lossy-fold patch");
                    return;
                }
                compaction_guard_history = folded;
                reducer_source_history = Some(compaction_guard_history.clone());
                Some(fold.dropped_messages)
            } else {
                None
            };
            // The rollover produced no patch, so every message the trim above
            // removed is gone without a summary or an event to recover it from;
            // after a fold, the count is what left the session.
            if outcome.degraded
                && send_context_degraded_notice(
                    &action_tx,
                    crate::chat::action::CompactReason::ContextOverflow,
                    folded_dropped.unwrap_or_else(|| messages_before_rollover.saturating_sub(history.len())),
                )
                .await
                .is_err()
            {
                return;
            }
            let mut injection_feedback = None;
            if send_redux_injection_overbudget_diagnostic(
                &action_tx,
                injection_diagnostic,
                "redux_preflight_injection_overbudget_diagnostic",
                &mut injection_feedback,
            )
            .await
            .is_err()
            {
                return;
            }
            if send_redux_context_window_update(
                &action_tx,
                &history,
                config,
                &tool_surface_reserve,
                "redux_preflight_context_window_updated",
            )
            .await
            .is_err()
            {
                return;
            }
            let mut compaction_feedback = None;
            if send_redux_compaction_feedback(
                &action_tx,
                turns_before,
                tokens_before,
                &history,
                config,
                "redux_preflight_compaction_feedback",
                &mut compaction_feedback,
            )
            .await
            .is_err()
            {
                return;
            }
        }
    }

    // The sink's source is the history the reducer holds: the reducer form of
    // the guard source (the pending raw request stays outside it until the
    // ordered commit; a summary's refresh aside and every loop note are never
    // part of it), built exactly as the reducer rebuilds its own history.
    let reducer_history = reducer_source_history
        .as_ref()
        .unwrap_or(&compaction_guard_history)
        .reducer_form();
    let reasoning = Arc::new(ParkingMutex::new(String::new()));
    let reasoning_progress = Arc::new(ParkingMutex::new(ReasoningProgressBatcher::default()));
    let stream_version = Arc::new(AtomicU64::new(0));
    let events: Arc<dyn crate::agent::turn_contracts::ToolLoopEventSink> = Arc::new(ReduxToolLoopEventSink {
        reducer_history: ParkingMutex::new(reducer_history),
        provider_turn_task_id,
        draft_id: draft_id.clone(),
        action_tx: action_tx.clone(),
        version: Arc::clone(&stream_version),
        reasoning: Arc::clone(&reasoning),
        round_reasoning_base: ParkingMutex::new(0),
        reasoning_progress: Arc::clone(&reasoning_progress),
    });
    let runtime_adapter = crate::agent::turn_contracts::ToolLoopRuntimeAdapter {
        live_frames: None,
        guarded_delivery: true,
        provider_trace: binding.retained_provider_trace(),
        events: Some(events),
        stream_provider: true,
        tool_execution_service,
        tool_execution_context,
        allowed_tool_names: None,
    };
    let tools = tools_registry.unwrap_or_else(|| Arc::new(Vec::new()));

    let multimodal = crate::config::MultimodalConfig::default();
    let work = Box::pin(crate::agent::turn_engine::run_turn(
        &mut history,
        crate::agent::turn_request::TurnRequest {
            advice: binding.decision_advice(),
            channel_name: "terminal",
            scope: None,
            mode: chat_mode,
            silent: true,
            expose_stay_silent: false,
            multimodal: &multimodal,
            schedule: crate::agent::turn_request::TurnSchedule {
                read_only_tool_concurrency_window: 1,
                priority_scheduling_enabled: false,
                low_priority_tool_names: Vec::new(),
            },
            compaction: compaction_config.as_ref(),
            decision: routing,
        },
        crate::agent::turn_request::TurnServices {
            provider: provider.as_ref(),
            provider_name: binding.provider_name(),
            model: &model,
            temperature,
            tools_registry: tools,
            observer: observer.as_ref(),
            hooks: hooks.as_ref(),
            approval: None,
            approval_resolver: None,
            runtime_adapter: Some(runtime_adapter),
            // The adapter's ToolExecutionService already carries the resolved ledger.
            // The scope lets an approval collection record its request event; the
            // legacy chat loop (chat/run.rs) sets the same scope.
            memory: with_compaction_scope(crate::agent::turn_request::ToolLoopMemory::none(), compaction_audit)
                .with_canonical_history(compaction_guard_history, caller_rollover)
                .with_tool_surface_reserve(tool_surface_reserve)
                .with_event_fabric(request_event_fabric)
                .with_request_event_scope(
                    binding
                        .envelope()
                        .message_scope()
                        .with_recipient(format!("{}/{model}", binding.provider_name())),
                ),
        },
        crate::agent::turn_request::TurnDelivery {
            cancellation: Some(cancel.clone()),
            on_delta: None,
            on_tool_call: None,
        },
    ));
    // Child cleanup must settle before reducer terminal actions can publish
    // completion or permit the ordered history commit.
    let result = if let Some(owner) = crate::runtime::turn_cleanup::current_tracker() {
        match crate::runtime::turn_cleanup::CleanupScope::new(Some(&owner), CancellationToken::new()) {
            Ok(cleanup) => cleanup.run(work).await,
            Err(error) => Err(error.context(crate::runtime::turn_cleanup::CleanupIncomplete)),
        }
    } else {
        work.await
    };

    let (outcome, trace) = match result {
        Ok(result) => result,
        Err(error) if crate::agent::turn_contracts::is_tool_loop_event_sink_closed(&error) => {
            return;
        }
        Err(error)
            if error
                .downcast_ref::<crate::runtime::turn_cleanup::CleanupIncomplete>()
                .is_some() =>
        {
            flush_trailing_reasoning(&action_tx, &draft_id, &reasoning_progress, &stream_version).await;
            let _ = action_tx
                .send(Action::StreamFailed {
                    draft_id,
                    err: "Child terminal cleanup is unconfirmed".to_owned(),
                    retryable: false,
                })
                .await;
            return;
        }
        Err(error) if crate::agent::turn_contracts::is_tool_loop_cancelled(&error) || cancel.is_cancelled() => {
            let _ = action_tx.send(Action::StreamCancelled { draft_id }).await;
            return;
        }
        Err(error) => {
            binding.note_failure(crate::chat::binding::TurnFailureNote::from_error(&error));
            let (message, retryable) = error
                .downcast_ref::<crate::agent::turn_contracts::ContextCapacityError>()
                .map_or_else(
                    || {
                        (
                            error.to_string(),
                            crate::agent::provider_round::tool_loop_error_is_retryable(&error),
                        )
                    },
                    |capacity| (capacity.to_string(), false),
                );
            // A failed turn keeps whatever reasoning it produced before it
            // broke, and that tail is often the only account of why it broke.
            // `StreamFailed` retires the draft, so the flush has to come first
            // here for the same reason it does on the success path.
            flush_trailing_reasoning(&action_tx, &draft_id, &reasoning_progress, &stream_version).await;
            let _ = action_tx
                .send(Action::StreamFailed {
                    draft_id,
                    err: message,
                    retryable,
                })
                .await;
            return;
        }
    };

    if let Err(error) = binding.capture_trace(&trace) {
        flush_trailing_reasoning(&action_tx, &draft_id, &reasoning_progress, &stream_version).await;
        let _ = action_tx
            .send(Action::StreamFailed {
                draft_id,
                err: error.to_string(),
                retryable: false,
            })
            .await;
        return;
    }
    let final_text = outcome.into_text();
    // Publish the tail of the last throttle window before the terminal action
    // retires the draft: after it the reducer drops reasoning deltas as stale.
    flush_trailing_reasoning(&action_tx, &draft_id, &reasoning_progress, &stream_version).await;
    if trace.tokens_used.is_reported()
        && action_tx
            .send(Action::StreamUsageMetered {
                draft_id: draft_id.clone(),
                usage: trace.tokens_used,
            })
            .await
            .is_err()
    {
        return;
    }
    let empty_response = crate::agent::response_guard::is_empty_assistant_response(&final_text, false);
    if empty_response {
        if action_tx
            .send(Action::SystemMessageAdded {
                text: crate::agent::response_guard::EMPTY_ASSISTANT_RESPONSE_MESSAGE.to_string(),
            })
            .await
            .is_err()
        {
            return;
        }
    } else if provider_turn_task_id.is_none()
        && action_tx
            .send(Action::RecordAssistantTurn {
                task_id: provider_turn_task_id,
                content: final_text.clone(),
                event_id: None,
            })
            .await
            .is_err()
    {
        return;
    }
    let reasoning = if empty_response {
        String::new()
    } else {
        reasoning.lock().clone()
    };
    let terminal = if provider_turn_task_id.is_some() {
        Action::ProviderTurnReadyForCommit {
            draft_id,
            final_text,
            reasoning,
        }
    } else {
        Action::StreamCompleted {
            draft_id,
            final_text,
            reasoning,
        }
    };
    let _ = action_tx.send(terminal).await;
}
