//! The summary or handoff steps of the agent loop: the reducers that move old
//! turns out of the window when the request is over its limit.

use super::engine::{PreTurn, Round, Services, history_before_change, report_durable_compaction};
use super::preflight::{PreflightCompaction, preflight_config, preflight_durable_compaction};
use super::{Outcome, Reason, Reducer, Removed, Tier};
use crate::agent::compaction::{CompactionApply, apply_configurable_compaction_over_view};
use crate::agent::context_budget::{PRE_TURN_FLUSH_THRESHOLD, plan_context_budget};
use anyhow::Result;
use async_trait::async_trait;

/// The compaction before the loop opens: when the turn's request already sits
/// above the warning threshold, run the configured compaction once, unless the
/// caller's own pre-turn rollover is current.
pub(crate) struct PreTurnCompact;

#[async_trait]
impl<'a> Reducer<PreTurn<'a>> for PreTurnCompact {
    fn name(&self) -> &'static str {
        "pre_turn_compact"
    }

    fn tier(&self) -> Tier {
        Tier::Handoff
    }

    fn applies(&self, state: &PreTurn<'a>) -> bool {
        !state.turn_history.caller_rollover_current(state.history)
            && plan_context_budget(state.history, state.config, PRE_TURN_FLUSH_THRESHOLD).over_warning
    }

    async fn apply(&self, state: &mut PreTurn<'a>) -> Result<Outcome> {
        let budget = plan_context_budget(state.history, state.config, PRE_TURN_FLUSH_THRESHOLD);
        tracing::info!(
            token_estimate = budget.used_tokens,
            threshold = budget.warning_threshold_tokens,
            "Pre-turn memory flush: context near limit, running pre-emptive compaction"
        );
        let messages_before = state.history.len();
        let services = state.services;
        // Gated on the provider view, built from the canonical history.
        let canonical = state.turn_history.canonical_mut(state.history);
        let before = history_before_change(services.runtime_adapter, canonical);
        // Measured on the provider view the gate saw (the enriched
        // request included), built from and applied to the canonical history.
        match apply_configurable_compaction_over_view(
            canonical,
            state.history,
            services.provider,
            services.model,
            state.config,
            services.audit,
            "pre_turn",
        )
        .await
        {
            Ok(CompactionApply::Applied(_)) => {
                report_durable_compaction(
                    services.runtime_adapter,
                    before,
                    state.turn_history.finish_durable_compaction(state.history),
                    state.config,
                )
                .await?;
                (services.rederive)(state.turn_history, state.history, services.hooks, services.channel_name).await;
            }
            Ok(CompactionApply::NotNeeded(_) | CompactionApply::Suppressed) => {}
            Err(error) => {
                let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
                tracing::warn!(error_len, error_sha256, "Pre-turn compaction failed");
            }
        }
        Ok(Outcome {
            reason: Reason::OverWarning,
            removed: Removed {
                items: messages_before.saturating_sub(state.history.len()),
                ..Removed::default()
            },
        })
    }
}

/// The hard budget preflight's durable phase before a provider call: when the
/// provider view is over the hard limit, the summary or handoff is built from
/// and applied to the canonical history. The step enters on every round, since
/// the warning-threshold log line belongs to it.
pub(crate) struct RoundCompact;

#[async_trait]
impl<'a> Reducer<Round<'a>> for RoundCompact {
    fn name(&self) -> &'static str {
        "round_compact"
    }

    fn tier(&self) -> Tier {
        Tier::Handoff
    }

    fn applies(&self, _state: &Round<'a>) -> bool {
        true
    }

    async fn apply(&self, state: &mut Round<'a>) -> Result<Outcome> {
        let messages_before = state.history.len();
        let services = state.services;
        // The summary or handoff is built from the canonical history, so a
        // trim that ran earlier in this turn cannot cost it any turn.
        let reserved_config = preflight_config(state.config, state.tool_surface);
        let compaction = preflight_durable_compaction(
            state.history,
            state.turn_history,
            services.provider,
            services.model,
            &reserved_config,
            state.tool_surface,
            services.audit,
            "pre_provider_call",
        )
        .await?;
        let adopted = compaction.source.is_some();
        state.compaction =
            adopt_preflight_compaction(state.history, state.turn_history, state.config, services, compaction).await?;
        let items = messages_before.saturating_sub(state.history.len());
        if !adopted && items == 0 {
            return Ok(Outcome::not_needed());
        }
        Ok(Outcome {
            reason: Reason::OverHardLimit,
            removed: Removed {
                items,
                ..Removed::default()
            },
        })
    }
}

/// Adopt what the durable phase of the preflight
/// ([`preflight_durable_compaction`]) did: a summary or handoff it applied is
/// reported to the session authority like every durable in-turn compaction,
/// and the provider view is re-derived from the compacted canonical history.
/// Shared by [`RoundCompact`] and the mid-turn trim, so both run one durable
/// path. A trim after it is the request's projection.
pub(crate) async fn adopt_preflight_compaction(
    history: &mut Vec<crate::providers::ChatMessage>,
    turn_history: &mut crate::agent::turn_history::TurnHistory,
    config: &crate::config::AgentCompactionConfig,
    services: Services<'_>,
    mut compaction: PreflightCompaction,
) -> Result<PreflightCompaction> {
    if let Some(before) = compaction.source.take() {
        report_durable_compaction(
            services.runtime_adapter,
            Some(before),
            turn_history.finish_durable_compaction(history),
            config,
        )
        .await?;
        (services.rederive)(turn_history, history, services.hooks, services.channel_name).await;
    }
    Ok(compaction)
}
