//! The trim steps of the agent loop: the last resort that drops messages from
//! this request's view. The canonical history keeps every turn, unless the
//! trim degraded a `switch` and became a lossy fold of it.

use super::compact::adopt_preflight_compaction;
use super::engine::{AfterTools, Round, report_lossy_fold};
use super::preflight::{
    PreflightCompaction, preflight_config, preflight_durable_compaction, preflight_trim_projection,
};
use super::{Outcome, Reason, Reducer, Removed, Tier};
use crate::agent::context_budget::{PRE_TURN_FLUSH_THRESHOLD, estimate_history_tokens, plan_context_budget};
use anyhow::Result;
use async_trait::async_trait;

/// The projection phase of the hard budget preflight: a provider view still
/// over the hard limit is trimmed for this request only, preserving the
/// replacement the compaction step applied. The step enters on every round: the
/// budget it returns is what the request event reports.
pub(crate) struct RoundTrim;

#[async_trait]
impl<'a> Reducer<Round<'a>> for RoundTrim {
    fn name(&self) -> &'static str {
        "round_trim"
    }

    fn tier(&self) -> Tier {
        Tier::Trim
    }

    fn applies(&self, _state: &Round<'a>) -> bool {
        true
    }

    async fn apply(&self, state: &mut Round<'a>) -> Result<Outcome> {
        let messages_before = state.history.len();
        let reserved_config = preflight_config(state.config, state.tool_surface);
        let projection = preflight_trim_projection(
            state.history,
            state.turn_history,
            &reserved_config,
            &state.compaction,
            state.services.audit,
            "pre_provider_call",
        )
        .await;
        state.budget = Some(projection.budget);
        if let Some((before, fold)) = projection.lossy_fold {
            report_lossy_fold(
                state.services.runtime_adapter,
                before,
                state.turn_history.canonical_mut(state.history),
                state.config,
                fold.dropped_messages,
            )
            .await?;
        }
        let items = messages_before.saturating_sub(state.history.len());
        let shortened = projection.kept.map(|kept| kept.tool_results_shortened);
        if items == 0 && shortened.unwrap_or(0) == 0 {
            return Ok(Outcome::not_needed());
        }
        Ok(Outcome {
            reason: Reason::OverHardLimit,
            removed: Removed {
                items,
                current_turn_tool_rounds_kept: projection.kept.map(|kept| kept.current_turn_tool_rounds_kept),
                tool_results_shortened: shortened,
                ..Removed::default()
            },
        })
    }
}

/// The reduction after a round's tool results, against the same reserved
/// window and with the same estimate the round preflight uses
/// ([`plan_context_budget`] over the reserved config, under the planning the
/// caller sets): handoff first, lossy trim after it. A view over the hard
/// limit first gets the durable summary or handoff through the preflight's own
/// durable phase ([`preflight_durable_compaction`], adopted as [`RoundCompact`]
/// adopts it), built from the canonical history; only what is still over the
/// limit afterwards, or when no durable compaction is possible, is trimmed by
/// the preflight's projection phase, which keeps the replacement and records a
/// `switch` that degraded to the trim. A failed summary never fails the turn:
/// the step falls through to the trim.
///
/// Under the same request floor the preflight has. The trim removes the
/// oldest non-system message until the history fits, and the turn's own
/// request is the oldest thing in it: on a saturated window it goes first,
/// *before* the next iteration's preflight can capture it, after which that
/// preflight has nothing to put back and the turn runs on without the question
/// it was asked. The projection puts it back.
///
/// [`RoundCompact`]: super::compact::RoundCompact
pub(crate) struct MidTurnTrim;

/// The trigger the after-tools point records on a handoff, a restored request
/// and a degradation.
const AFTER_TOOLS_TRIGGER: &str = "after_tools";

#[async_trait]
impl<'a> Reducer<AfterTools<'a>> for MidTurnTrim {
    fn name(&self) -> &'static str {
        "mid_turn_trim"
    }

    fn tier(&self) -> Tier {
        Tier::Trim
    }

    fn applies(&self, state: &AfterTools<'a>) -> bool {
        let reserved_config = preflight_config(state.config, state.tool_surface);
        plan_context_budget(state.history, &reserved_config, PRE_TURN_FLUSH_THRESHOLD).over_hard_limit
    }

    async fn apply(&self, state: &mut AfterTools<'a>) -> Result<Outcome> {
        let messages_before = state.history.len();
        let tokens_before = estimate_history_tokens(state.history);
        let services = state.services;
        let reserved_config = preflight_config(state.config, state.tool_surface);
        let compaction = match preflight_durable_compaction(
            state.history,
            state.turn_history,
            services.provider,
            services.model,
            &reserved_config,
            state.tool_surface,
            services.audit,
            AFTER_TOOLS_TRIGGER,
        )
        .await
        {
            Ok(compaction) => {
                adopt_preflight_compaction(state.history, state.turn_history, state.config, services, compaction)
                    .await?
            }
            Err(error) => {
                let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
                tracing::warn!(
                    error_len,
                    error_sha256,
                    "mid-turn compaction failed; continuing the turn on a lossy trim"
                );
                PreflightCompaction::default()
            }
        };
        // A projection; a trim that degraded a switch also folds the canonical
        // history, reported like any durable in-turn compaction.
        let projection = preflight_trim_projection(
            state.history,
            state.turn_history,
            &reserved_config,
            &compaction,
            services.audit,
            AFTER_TOOLS_TRIGGER,
        )
        .await;
        if let Some((before, fold)) = projection.lossy_fold {
            report_lossy_fold(
                services.runtime_adapter,
                before,
                state.turn_history.canonical_mut(state.history),
                state.config,
                fold.dropped_messages,
            )
            .await?;
        }
        Ok(Outcome {
            reason: Reason::OverHardLimit,
            removed: Removed {
                items: messages_before.saturating_sub(state.history.len()),
                tokens: Some(tokens_before.saturating_sub(estimate_history_tokens(state.history))),
                current_turn_tool_rounds_kept: projection.kept.map(|kept| kept.current_turn_tool_rounds_kept),
                tool_results_shortened: projection.kept.map(|kept| kept.tool_results_shortened),
                ..Removed::default()
            },
        })
    }
}
