//! Overflow recovery: a provider call rejected for its context size is
//! answered by compacting the canonical history and retrying the request.

use anyhow::Result;

use crate::agent::compaction::{
    COMPACTION_KEEP_RECENT_MESSAGES, CompactionBuild, build_configurable_compaction_patch_with_source_history,
    persist_context_switch_degradation,
};
use crate::agent::context_budget::{
    PRE_TURN_FLUSH_THRESHOLD, estimate_history_tokens, plan_context_budget, planning_history_tokens,
};
use crate::agent::context_preflight::{
    CapturedTurnRequest, RestoredRequestPosition, capture_current_turn_request, restore_current_turn_request,
};
use crate::agent::history::apply_aggressive_trim;
use crate::agent::turn_history::TurnHistory;
use crate::context::reduce::engine::{report_durable_compaction, report_lossy_fold};
use crate::context::reduce::keep_progress::{
    ProgressTrim, budget_trim_keeping_round, current_turn_round_start, finish_kept_round, log_adopted_view,
    recent_messages_covering_round, trim_projection_keeping_progress,
};
use crate::context::reduce::lossy_fold::adopt_lossy_fold;
use crate::providers::ChatMessage;

use super::rederive_provider_view;
use super::state::{TurnInputs, TurnState};

/// The trigger the overflow retry records on a handoff, a restored request
/// and a degradation.
const OVERFLOW_TRIGGER: &str = "overflow_retry";

/// Recover from one provider overflow: compact the canonical history, trim
/// this retry's projection, and fail the turn when no progress is possible.
/// Every trim keeps the current turn's newest tool round, call and results
/// together ([`crate::context::reduce::keep_progress`]).
pub(super) async fn recover_from_overflow(
    turn: &TurnInputs<'_>,
    state: &mut TurnState,
    turn_history: &mut TurnHistory,
    history: &mut Vec<ChatMessage>,
    error: &anyhow::Error,
) -> Result<()> {
    let TurnInputs {
        compaction_config,
        provider,
        model,
        channel_name,
        hooks,
        ref document_ingest,
        ref runtime_adapter,
        ref usage_anchors,
        ..
    } = *turn;
    if state.overflow_recovery_passes >= crate::agent::turn_contracts::MAX_OVERFLOW_RECOVERY_PASSES {
        return Err(crate::agent::turn_contracts::ContextCapacityError::RecoveryPassLimit {
            limit: crate::agent::turn_contracts::MAX_OVERFLOW_RECOVERY_PASSES,
            provider_context: crate::providers::sanitize_api_error(&format!("{error:#}")),
        }
        .into());
    }
    state.overflow_recovery_passes += 1;
    usage_anchors.invalidate();
    let messages_before_compaction = history.len();
    let tokens_before_compaction = estimate_history_tokens(history);
    tracing::warn!("Context overflow detected; running compaction and retrying LLM call");
    // The handoff or summary is built from and applied to the canonical
    // history and reported to the session authority; every trim below is
    // this retry's projection of the provider view, except a trim that
    // answered a `switch` with no exact handoff: that one is folded into the
    // canonical history and reported as a lossy fold.
    let mut durable_applied = false;
    // The last trim of this retry's projection, for the adopted-view log.
    let mut adopted: Option<ProgressTrim> = None;
    if let Some(config) = compaction_config {
        let mut before_trim = plan_context_budget(history, config, PRE_TURN_FLUSH_THRESHOLD);
        let mut degraded_reason = None;
        // Set when this retry trimmed without a handoff: the planning tokens of
        // the view before that trim, for the lossy fold.
        let mut planning_before_trim = None;
        let canonical = turn_history.canonical_mut(history);
        let canonical_request = capture_current_turn_request(canonical.messages());
        // Budgeted on the overflowed provider view, built from
        // the canonical history.
        let compaction = match build_configurable_compaction_patch_with_source_history(
            history,
            canonical,
            provider,
            model,
            config,
            document_ingest.as_ref(),
            OVERFLOW_TRIGGER,
        )
        .await
        {
            Ok(CompactionBuild::Patch(patch)) => {
                crate::agent::idle::beat(crate::agent::idle::ProgressKind::Compaction);
                let mut compacted = canonical.clone();
                match compacted.apply_patch_with_refresh_aside(&patch) {
                    Ok(()) => {
                        // The whole resulting history, request included, is what
                        // the session adopts: restoring the request only in the
                        // view would leave the saved history without it. A
                        // refresh aside moves into the projection when the
                        // compaction is finished.
                        compacted.restore_request_at_tail(canonical_request, OVERFLOW_TRIGGER);
                        Some((std::mem::replace(canonical, compacted), patch.replacement.len()))
                    }
                    Err(error) => {
                        warn_overflow_patch_refused(&error);
                        degraded_reason = Some("handoff_unavailable");
                        None
                    }
                }
            }
            Ok(CompactionBuild::NotNeeded(not_built)) => {
                degraded_reason = Some(not_built.degraded_reason());
                None
            }
            // An automatic switch this turn already spent: the trim below is the
            // remediation and is not a new degradation.
            Ok(CompactionBuild::Suppressed) => None,
            Err(error) => {
                let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
                tracing::warn!(error_len, error_sha256, "Overflow retry compaction failed");
                degraded_reason = Some("handoff_failed");
                None
            }
        };
        if let Some((before, replacement_floor)) = compaction {
            durable_applied = true;
            if let Ok(Some(plan_checkpoint)) =
                crate::tools::task_plan::render_active_plan_checkpoint(&turn.service.security().workspace_dir, 1800)
            {
                state.inject_plan_continuation_instruction = Some(format!(
                    "Context compaction completed. Resume seamlessly from your surviving active task plan:\n\n{plan_checkpoint}"
                ));
            }
            report_durable_compaction(
                &runtime_adapter,
                Some(before),
                turn_history.finish_durable_compaction(history),
                config,
            )
            .await?;
            rederive_provider_view(turn_history, history, hooks, channel_name).await;
            if runtime_adapter.stream_provider {
                let switch_mode = matches!(config.mode, crate::config::AgentCompactionMode::Switch);
                let budget = plan_context_budget(history, config, PRE_TURN_FLUSH_THRESHOLD);
                before_trim = budget;
                if switch_mode && budget.over_hard_limit {
                    degraded_reason = Some("over_hard_limit_after_handoff");
                }
                if !switch_mode || budget.over_hard_limit {
                    adopted = Some(turn_history.reshape(history, |view| {
                        let request = capture_current_turn_request(view);
                        trim_projection_keeping_progress(
                            view,
                            config,
                            Some(replacement_floor),
                            request,
                            OVERFLOW_TRIGGER,
                            RestoredRequestPosition::Tail,
                        )
                    }));
                }
            }
        } else {
            planning_before_trim = Some(planning_history_tokens(history));
            let stream_provider = runtime_adapter.stream_provider;
            let handoff_failed = degraded_reason == Some("handoff_failed");
            adopted = Some(turn_history.reshape(history, |view| {
                let request = capture_current_turn_request(view);
                if handoff_failed {
                    aggressive_trim_keeping_round(
                        view,
                        Some(config),
                        config.keep_recent_messages,
                        request,
                        RestoredRequestPosition::AboveEverythingLeftStanding,
                    )
                } else {
                    trim_overflow_without_handoff(
                        view,
                        config,
                        OverflowBaseline {
                            stream_provider,
                            messages: messages_before_compaction,
                            tokens: tokens_before_compaction,
                        },
                        request,
                        RestoredRequestPosition::AboveEverythingLeftStanding,
                    )
                }
            }));
        }
        if matches!(config.mode, crate::config::AgentCompactionMode::Switch)
            && let Some(reason) = degraded_reason
        {
            let after_trim = plan_context_budget(history, config, PRE_TURN_FLUSH_THRESHOLD);
            persist_context_switch_degradation(
                document_ingest.as_ref(),
                OVERFLOW_TRIGGER,
                reason,
                before_trim.used_tokens,
                after_trim.used_tokens,
                after_trim.available_input_tokens,
            )
            .await;
            // The trim that answered a switch with no exact handoff is kept:
            // the session starts from it, so the next request does not
            // overflow again. The view is not re-derived.
            if let Some(planning_before) = planning_before_trim {
                let planning_after = planning_history_tokens(history);
                if let Some((before, fold)) = adopt_lossy_fold(
                    turn_history.canonical_mut(history),
                    planning_before,
                    planning_after,
                    document_ingest.as_ref(),
                    OVERFLOW_TRIGGER,
                    reason,
                )
                .await
                {
                    report_lossy_fold(
                        &runtime_adapter,
                        before,
                        turn_history.canonical_mut(history),
                        config,
                        fold.dropped_messages,
                    )
                    .await?;
                }
            }
        }
    } else {
        adopted = Some(turn_history.reshape(history, |view| {
            let request = capture_current_turn_request(view);
            aggressive_trim_keeping_round(
                view,
                None,
                COMPACTION_KEEP_RECENT_MESSAGES,
                request,
                RestoredRequestPosition::AboveEverythingLeftStanding,
            )
        }));
    }
    // A view re-derived from the compacted canonical history can be
    // larger than the view that overflowed, which held this turn's
    // earlier trims: this retry then trims its projection as well.
    if durable_applied
        && let Some(config) = compaction_config
        && history.len() >= messages_before_compaction
        && estimate_history_tokens(history) >= tokens_before_compaction
    {
        let stream_provider = runtime_adapter.stream_provider;
        adopted = Some(turn_history.reshape(history, |view| {
            let request = capture_current_turn_request(view);
            trim_overflow_without_handoff(
                view,
                config,
                OverflowBaseline {
                    stream_provider,
                    messages: messages_before_compaction,
                    tokens: tokens_before_compaction,
                },
                request,
                RestoredRequestPosition::Tail,
            )
        }));
    }
    if let Some(trim) = adopted {
        let budget = compaction_config.map(|config| plan_context_budget(history, config, PRE_TURN_FLUSH_THRESHOLD));
        log_adopted_view(
            OVERFLOW_TRIGGER,
            history,
            budget.map(|budget| budget.used_tokens),
            budget.map(|budget| budget.available_input_tokens),
            trim,
        );
    }
    let made_progress =
        history.len() < messages_before_compaction || estimate_history_tokens(history) < tokens_before_compaction;
    if !made_progress {
        return Err(crate::agent::turn_contracts::ContextCapacityError::NoProgress {
            provider_context: crate::providers::sanitize_api_error(&format!("{error:#}")),
        }
        .into());
    }

    Ok(())
}

/// Logs a refused overflow compaction patch with lengths and range only.
fn warn_overflow_patch_refused(error: &crate::agent::turn_contracts::CompactionPatchError) {
    match error {
        crate::agent::turn_contracts::CompactionPatchError::RangeOutOfBounds { start, end, len } => {
            let (range_start_index, range_end_index, history_len): (usize, usize, usize) = (*start, *end, *len);
            tracing::warn!(
                range_start_index,
                range_end_index,
                history_len,
                "overflow compaction patch range out of bounds; trimming without a handoff"
            );
        }
        crate::agent::turn_contracts::CompactionPatchError::GuardMismatch {
            expected_len,
            actual_len,
        } => {
            let (guard_history_len, history_len): (usize, usize) = (*expected_len, *actual_len);
            tracing::warn!(
                guard_history_len,
                history_len,
                "overflow compaction patch guard mismatch; trimming without a handoff"
            );
        }
    }
}

/// The view an overflow retry measures its progress against, and whether the
/// provider streams (only then is the token-aware trim tried first).
#[derive(Clone, Copy)]
struct OverflowBaseline {
    stream_provider: bool,
    messages: usize,
    tokens: usize,
}

/// The count-based fallback trim of the overflow retry: the most recent
/// `keep_recent` non-system messages stay, widened to the current turn's
/// newest tool round when that round is longer; the turn's `request` goes back
/// at `restore_position`; the kept round's results are shortened when a
/// `config` is there to plan against and the view is still over its hard
/// limit.
fn aggressive_trim_keeping_round(
    view: &mut Vec<ChatMessage>,
    config: Option<&crate::config::AgentCompactionConfig>,
    keep_recent: usize,
    request: Option<CapturedTurnRequest>,
    restore_position: RestoredRequestPosition,
) -> ProgressTrim {
    let before = view.len();
    let keep_from = current_turn_round_start(view, request.as_ref());
    apply_aggressive_trim(view, recent_messages_covering_round(view.len(), keep_from, keep_recent));
    let removed = view.len() != before;
    restore_current_turn_request(view, request, OVERFLOW_TRIGGER, restore_position);
    let kept = finish_kept_round(view, config, keep_from.is_some());
    ProgressTrim {
        applied: removed || kept.is_some_and(|kept| kept.tool_results_shortened > 0),
        kept,
    }
}

/// The overflow retry's trim when no handoff can be applied: budget trim for
/// streaming providers, aggressive trim when that made no progress. Both keep
/// the current turn's newest tool round; the turn's `request` goes back at
/// `restore_position`.
fn trim_overflow_without_handoff(
    history: &mut Vec<ChatMessage>,
    config: &crate::config::AgentCompactionConfig,
    baseline: OverflowBaseline,
    request: Option<CapturedTurnRequest>,
    restore_position: RestoredRequestPosition,
) -> ProgressTrim {
    let before = history.len();
    let keep_from = current_turn_round_start(history, request.as_ref());
    // The kept round is the view's tail: counted from the end, it stays put
    // while the trims remove messages in front of it.
    let kept_tail = keep_from.map(|start| history.len().saturating_sub(start));
    if baseline.stream_provider {
        budget_trim_keeping_round(history, config, None, keep_from);
    }
    if !baseline.stream_provider
        || history.len() == baseline.messages && estimate_history_tokens(history) >= baseline.tokens
    {
        let keep_from = kept_tail.map(|tail| history.len().saturating_sub(tail));
        apply_aggressive_trim(
            history,
            recent_messages_covering_round(history.len(), keep_from, config.keep_recent_messages),
        );
    }
    let removed = history.len() != before;
    restore_current_turn_request(history, request, OVERFLOW_TRIGGER, restore_position);
    let kept = finish_kept_round(history, Some(config), keep_from.is_some());
    ProgressTrim {
        applied: removed || kept.is_some_and(|kept| kept.tool_results_shortened > 0),
        kept,
    }
}
