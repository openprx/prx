use crate::agent::context_budget::{PRE_TURN_FLUSH_THRESHOLD, plan_context_budget};
use crate::agent::history::{history_non_system_start, latest_user_query_index};
use crate::providers::ChatMessage;
use anyhow::Result;

// The preflight phases live in `crate::context::reduce::preflight`; the unit
// tests of this module reach them, and the items they use, through here.
#[cfg(test)]
use crate::agent::context_budget::ContextBudgetSnapshot;
#[cfg(test)]
use crate::agent::document_ingest::DocumentIngestRuntime;
#[cfg(test)]
use crate::agent::turn_history::TurnHistory;
#[cfg(test)]
pub(super) use crate::context::reduce::preflight::{
    preflight_config, preflight_durable_compaction, preflight_trim_projection,
};
#[cfg(test)]
use crate::providers::Provider;

#[cfg(test)]
pub(super) async fn preflight_context_budget_before_provider_call(
    history: &mut Vec<ChatMessage>,
    provider: &dyn Provider,
    model: &str,
    config: &crate::config::AgentCompactionConfig,
    tool_surface: crate::agent::turn_context::RequestToolMeasurement,
    audit: Option<&DocumentIngestRuntime>,
    trigger: &'static str,
) -> Result<ContextBudgetSnapshot> {
    let config = preflight_config(config, tool_surface);
    let mut turn_history = TurnHistory::new(history, None, false);
    let compaction = preflight_durable_compaction(
        history,
        &mut turn_history,
        provider,
        model,
        &config,
        tool_surface,
        audit,
        trigger,
    )
    .await?;
    if compaction.replacement_len.is_some() {
        turn_history.finish_durable_compaction(history);
        let projected = turn_history.project(history);
        turn_history.reshape(history, |view| *view = projected);
    }
    Ok(
        preflight_trim_projection(history, &mut turn_history, &config, &compaction, audit, trigger)
            .await
            .budget,
    )
}

/// The turn's own request, captured before a context-budget removal can take
/// it, with the number of messages that followed it at capture time.
#[derive(Debug, Clone)]
pub(crate) struct CapturedTurnRequest {
    message: ChatMessage,
    messages_after: usize,
    restore_message: Option<ChatMessage>,
}

impl CapturedTurnRequest {
    pub(crate) fn into_message(self) -> ChatMessage {
        self.message
    }

    /// The request's position in a history of `history_len` messages that is
    /// still the one it was captured from.
    pub(crate) const fn index_in(&self, history_len: usize) -> usize {
        history_len.saturating_sub(self.messages_after).saturating_sub(1)
    }
}

/// Where a restored request goes back into history.
///
/// **One rule, and it is the same rule at both call sites: the request returns
/// above everything the removal left standing — unless that removal was a
/// summary compaction which *replaced* a front range, and only then it returns
/// at the tail.** The discriminator is what the removal did, so each call site
/// passes the variant its own removal earned rather than guessing from the
/// shape of the history afterwards.
#[derive(Debug, Clone, Copy)]
pub(crate) enum RestoredRequestPosition {
    /// **Summary compaction replaced a front range: the request returns at the
    /// tail.**
    ///
    /// This is the one removal that *writes* as well as deletes. The summary it
    /// puts at the front of the replacement covers the conversation the request
    /// came after, and the refresh aside follows it, so the slot the request
    /// held now points inside or before a summary it belongs *after*. The tail
    /// is the only position that keeps that order. It cannot split a round trip
    /// either — appending after everything cannot fall between an assistant
    /// `tool_calls` envelope and the `tool` results answering it.
    ///
    /// **The shape this keeps, by design (D-011).** Here ordering wins over
    /// role alternation: the request served after a replacing compaction
    /// still opens on the summary's `assistant` turn, and prompt-guided the
    /// refresh aside, a `[Tool results]` block (from the second iteration
    /// on) and the request follow as adjacent `user` turns. That is the one
    /// exception to the shape [`Self::AboveEverythingLeftStanding`] repairs.
    /// If it is ever to be closed, the position is immediately after the
    /// refresh aside, not the tail.
    ///
    /// Used by the preflight, and only on the compaction-replaced path.
    Tail,
    /// **Every other removal deletes only: the request returns above everything
    /// left standing**, at the front of the non-system region.
    ///
    /// Used by the mid-turn trim, and by the preflight whenever no compaction
    /// replaced a range. The mid-turn trim always, and the preflight from the
    /// second iteration on, run on a history whose tail is the tool round just
    /// executed — an assistant `tool_calls` envelope plus `tool` results in
    /// native mode, an assistant turn plus a `[Tool results]` user block in
    /// prompt-guided mode — and there the tail is the wrong end (on the
    /// preflight's first iteration the tail is the request itself, and the two
    /// positions coincide):
    ///
    /// - It is not where the request belongs. A delete-only trim walks forward
    ///   from a fixed index at or ahead of the front, so every message still
    ///   standing came after the request; the front of the non-system region is
    ///   the position the request actually held relative to all of them.
    /// - Appending would break the shape. Prompt-guided, the tail is already a
    ///   `user` message, so a second one produces the adjacent `user, user` pair
    ///   no provider in this crate coalesces and strict chat templates reject
    ///   (see [`append_corrective_aside`]); native, the dialects that carry a
    ///   tool result as a user turn (`providers/anthropic.rs`,
    ///   `providers/bedrock.rs`, `providers/gemini.rs`) produce the same pair.
    ///   Appending also leaves the round's `assistant` turn as the first
    ///   non-system message, which the dialects that validate the opening role
    ///   reject outright.
    /// - It would cost the round. The request is what the next trim has to free
    ///   first if anything must go, and it is the one message that trim can put
    ///   back. Left at the tail it is the *last* candidate, so that trim eats
    ///   the assistant envelope instead and drops the tool results with it — the
    ///   turn keeps its question and loses the work it just paid for.
    ///
    /// Inserting at the front cannot split a round trip either: the trim's
    /// closing orphan sweep guarantees the first non-system message is not a
    /// `tool` result, so there is no envelope above the insertion point to
    /// separate from its answers.
    AboveEverythingLeftStanding,
}

impl RestoredRequestPosition {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Tail => "tail",
            Self::AboveEverythingLeftStanding => "above_everything_left_standing",
        }
    }
}

/// A `user` message the loop wrote itself rather than one the user sent.
///
/// The exact reserved markers, the same set [`latest_user_query_index`] skips:
/// this decides whether a `user` message *below* the candidate is bookkeeping
/// the candidate may be read through, and reading a real turn as bookkeeping is
/// the failure mode being guarded against. A real turn cannot open with one,
/// because inbound user text is neutralised on entry.
fn is_loop_written_user_note(message: &ChatMessage) -> bool {
    crate::agent::turn_contracts::is_loop_written_user_note(&message.content)
}

/// Take **this** turn's request before a trim or a compaction can remove it.
///
/// Not "the last `user` message": a prompt-guided provider has no `tool` role,
/// so the loop feeds a tool round back as a `[Tool results]` user message, and
/// compaction appends its refresh aside as another one. Those are the loop's own
/// bookkeeping, and preserving one of them instead of the question is the
/// failure this floor exists to prevent — hence
/// [`latest_user_query_index`], the one predicate for "the user actually asked
/// this".
///
/// **But that predicate has no "not found" branch.** It falls through to the
/// next-older candidate, so when the current turn's own message is one it
/// screens out — an empty inbound message, which no channel guards against, or
/// a user whose text opens with `[Tool` — it silently returns the *previous*
/// turn's question. Restoring that is worse than restoring nothing: the model is
/// handed a question it was not asked this turn and answers it.
///
/// So the candidate is accepted only when it really is the current turn's: every
/// `user` message below it must be one the loop wrote itself
/// ([`is_loop_written_user_note`]). A real `user` turn below the candidate means
/// the predicate skipped the current request, and this floor then protects
/// nothing rather than protecting the wrong thing.
pub(crate) fn capture_current_turn_request(history: &[ChatMessage]) -> Option<CapturedTurnRequest> {
    let index = latest_user_query_index(history)?;
    let a_real_user_turn_follows = history
        .iter()
        .skip(index.saturating_add(1))
        .any(|message| message.role == "user" && !is_loop_written_user_note(message));
    if a_real_user_turn_follows {
        tracing::warn!(
            "the latest identifiable request is not this turn's; leaving the context budget without a request floor"
        );
        return None;
    }
    history.get(index).map(|message| CapturedTurnRequest {
        message: message.clone(),
        restore_message: None,
        messages_after: history.len().saturating_sub(index).saturating_sub(1),
    })
}

/// Keep prepared-message identity while restoring the admitted source text if
/// a request-local enrichment is removed. The positional guard remains the
/// same; enrichment that survives is never mistaken for a second request.
pub(crate) fn capture_current_turn_request_with_source(
    history: &[ChatMessage],
    source: &[ChatMessage],
) -> Option<CapturedTurnRequest> {
    let mut captured = capture_current_turn_request(history)?;
    if let Some(original) = capture_current_turn_request(source)
        && original.messages_after == captured.messages_after
    {
        captured.restore_message = Some(original.message);
    }
    Some(captured)
}

/// Put the turn's own request back when the removal it was captured for took
/// it.
///
/// **Identity is positional, not textual.** Every removal either side of this
/// call walks forward from a fixed index at or ahead of the front, so nothing
/// behind a surviving request is ever removed: compaction replaces a range that
/// starts at the first non-system message, `trim_history_token_aware` removes
/// repeatedly at the first non-system index (right behind it while that index
/// holds the protected handoff, which is never the request), and
/// `trim_history_to_context_budget_preserving_compaction_replacement` — the one
/// removal that is *not* front-first — removes repeatedly at `start +
/// replacement_len`, deliberately behind the summary it preserves, but still
/// only ever forwards from there. A request that survived therefore still has
/// exactly the messages that followed it behind it and can only be at
/// `len - messages_after - 1`. Comparing that one slot means an older
/// byte-identical message ("yes", "continue") can neither suppress the restore
/// nor make it duplicate the request, which a content-equality search over the
/// whole history can.
///
/// **Termination.** At most one message goes back, it was in history when the
/// capture ran, and it goes back only when the removal took it — so a
/// capture/remove/restore round is never net-lengthening, and the request the
/// caller deleted for good is not in history to be captured again.
///
/// The insertion rule is [`RestoredRequestPosition`].
pub(crate) fn restore_current_turn_request(
    history: &mut Vec<ChatMessage>,
    captured: Option<CapturedTurnRequest>,
    trigger: &'static str,
    position: RestoredRequestPosition,
) -> bool {
    let Some(captured) = captured else {
        return false;
    };
    let survived = history
        .len()
        .checked_sub(captured.messages_after.saturating_add(1))
        .and_then(|index| history.get(index))
        .is_some_and(|present| present.role == captured.message.role && present.content == captured.message.content);
    if survived {
        return false;
    }
    let restored_at: &'static str = position.as_str();
    tracing::warn!(
        trigger,
        restored_at,
        "the context budget removed the current turn's request; restoring it over the budget"
    );
    let message = captured.restore_message.unwrap_or(captured.message);
    match position {
        RestoredRequestPosition::Tail => {
            // At the tail, unless a tool round heads what the compaction left
            // after its notes: the request then goes in front of that round,
            // so the round follows a user message.
            let index = after_leading_compaction_notes(history);
            if history
                .get(index)
                .is_some_and(crate::context::reduce::normalize::is_tool_call_envelope)
            {
                history.insert(index, message);
            } else {
                history.push(message);
            }
        }
        RestoredRequestPosition::AboveEverythingLeftStanding => {
            // `history_non_system_start` inspects `history[0]` only, so "the
            // front of the non-system region" is exact for the leading system
            // prompt and no more. A second system message at index 1 (a
            // notice the system prompt does not own) makes the request insert
            // above it. That is safe only because
            // `coalesce_system_messages_at_front` hoists and merges it on the
            // prepared copy before the request is serialized — without that
            // pass this insert would hand a strict template a system message
            // that is not the first transcript item.
            //
            // The notes a compaction wrote stay above the request: a tool
            // round that survived follows the request, never the note (a
            // function call after a model text turn is rejected by strict
            // providers).
            let index = after_leading_compaction_notes(history).min(history.len());
            history.insert(index, message);
        }
    }
    true
}

/// The position right after the system prompt and the notes a compaction wrote
/// at the head of the view (the handoff, summary or compaction note, and the
/// refresh aside).
fn after_leading_compaction_notes(history: &[ChatMessage]) -> usize {
    let mut index = history_non_system_start(history);
    while history.get(index).is_some_and(|message| {
        crate::context::reduce::normalize::is_compaction_note(message)
            || (message.role == "user"
                && message
                    .content
                    .starts_with(crate::agent::turn_contracts::POST_COMPACTION_REFRESH_MARKER))
    }) {
        index = index.saturating_add(1);
    }
    index
}

/// Reject a request that cannot fit even after removing every older turn.
/// This is used by the TUI before handing its prepared history to the engine.
pub(crate) fn ensure_current_request_capacity(
    history: &[ChatMessage],
    config: &crate::config::AgentCompactionConfig,
) -> Result<()> {
    let Some(request) = capture_current_turn_request(history) else {
        return Ok(());
    };
    let mut irreducible: Vec<_> = history
        .iter()
        .filter(|message| message.role == "system")
        .cloned()
        .collect();
    irreducible.push(request.message);
    let budget = plan_context_budget(&irreducible, config, PRE_TURN_FLUSH_THRESHOLD);
    if budget.over_hard_limit {
        return Err(crate::agent::turn_contracts::ContextCapacityError::RequestTooLarge {
            used_tokens: budget.used_tokens,
            available_tokens: budget.available_input_tokens,
        }
        .into());
    }
    Ok(())
}
