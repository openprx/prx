//! Write-time admission of one tool round's results: the inline cap of each
//! result, budgeted for the round as a whole.

use crate::agent::tool_call_parser::ParsedToolCall;
use crate::agent::tool_result_recording::{
    compact_tool_result_for_history_with_status, round_inline_caps, tool_result_inline_budget_for_history,
};
use crate::context::budget::anchor;
use crate::context::budget::{estimate_history_tokens_with_source, planned_tokens};
use crate::providers::{ChatMessage, ToolCall};
use crate::tokens::count::{TokenMeasurement, TokenMeasurementSource, count_tokens_with_source};

/// Tokens the history estimate adds to a message's content: its role and the
/// per-message framing (`estimate_history_tokens_with_source`).
const MESSAGE_FRAMING_TOKENS: usize = 4;

/// The inline cap of each result of one tool round.
///
/// Each result's own cap is today's per-result rule, measured on the history
/// before the round. When the round's results at those caps fit together into
/// the window, those caps stand. Otherwise the round gets the window less what
/// no reduction can remove (the system message, the live turn from its request
/// on, and the handoff note when anything older could be folded), and that
/// budget is split across the results ([`round_inline_caps`]). A result cut
/// below its own cap is stored as a document exactly as an oversized result
/// is, so its whole output stays readable. Every amount is a local token count
/// and only totals are planned, so the comparison is the one the after-tools
/// check makes.
pub(super) fn round_admission_caps(
    view: &[ChatMessage],
    tool_calls: &[ParsedToolCall],
    native_tool_calls: &[ToolCall],
    texts: &[&str],
    config: Option<&crate::config::AgentCompactionConfig>,
    planning: anchor::Planning,
    chunk_reader: bool,
) -> Vec<usize> {
    let caps: Vec<usize> = tool_calls
        .iter()
        .map(|call| tool_result_inline_budget_for_history(&call.name, view, config))
        .collect();
    let Some(config) = config else {
        return caps;
    };
    let hard = config.max_context_tokens.saturating_sub(config.reserve_tokens);
    let join = |left: TokenMeasurement, right: TokenMeasurement| TokenMeasurement {
        tokens: left.tokens.saturating_add(right.tokens),
        source: if matches!(left.source, TokenMeasurementSource::Heuristic)
            || matches!(right.source, TokenMeasurementSource::Heuristic)
        {
            TokenMeasurementSource::Heuristic
        } else {
            TokenMeasurementSource::Cl100kProxy
        },
    };
    // The message today's rule inserts for each result, as the request sends it.
    let demands: Vec<TokenMeasurement> = tool_calls
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let text = texts.get(index).copied().unwrap_or_default();
            let cap = caps.get(index).copied().unwrap_or_default();
            let content = compact_tool_result_for_history_with_status(
                &call.name,
                text,
                cap,
                "persisted_document_backend",
                chunk_reader,
            );
            let wire = native_tool_calls.get(index).map_or_else(
                || format!("<tool_result name=\"{}\">\n{content}\n</tool_result>\n", call.name),
                |native| serde_json::json!({ "tool_call_id": native.id, "content": content }).to_string(),
            );
            let measured = count_tokens_with_source(&wire);
            TokenMeasurement {
                tokens: measured.tokens.saturating_add(MESSAGE_FRAMING_TOKENS),
                source: measured.source,
            }
        })
        .collect();
    let round = demands.iter().copied().fold(TokenMeasurement::NONE, join);
    let view_tokens = estimate_history_tokens_with_source(view);
    if planned_tokens(join(view_tokens, round), planning) <= hard {
        return caps;
    }
    let start = crate::agent::history::history_non_system_start(view);
    let live = crate::agent::history::latest_user_query_index(view)
        .filter(|&index| index >= start)
        .unwrap_or(start);
    let fixed = join(
        estimate_history_tokens_with_source(view.get(..start).unwrap_or_default()),
        estimate_history_tokens_with_source(view.get(live..).unwrap_or_default()),
    );
    let note = if live > start {
        crate::context::reduce::patch::HANDOFF_NOTE_ALLOWANCE_TOKENS
    } else {
        0
    };
    let source = join(fixed, round).source;
    let fits = |extra: usize| {
        planned_tokens(
            TokenMeasurement {
                tokens: fixed.tokens.saturating_add(extra),
                source,
            },
            planning,
        )
        .saturating_add(note)
            <= hard
    };
    // The most local tokens the round may take, found by bisection. The
    // planning is monotone in the local count with one exception: with an
    // anchor ratio above 1.0 the estimate steps down where the local count
    // passes `ANCHOR_OUTGROWN_FACTOR` times the anchor's request, because the
    // ratio stops applying there. The bisection keeps `low` on a count that
    // fits, so its result stays valid, but it may not be the largest budget
    // that fits.
    let (mut low, mut high) = (0usize, hard.saturating_mul(4));
    if !fits(0) {
        high = 0;
    }
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if fits(mid) {
            low = mid;
        } else {
            high = mid.saturating_sub(1);
        }
    }
    let demand_tokens: Vec<usize> = demands.iter().map(|demand| demand.tokens).collect();
    let lens: Vec<usize> = texts.iter().map(|text| text.len()).collect();
    let toks: Vec<usize> = texts.iter().map(|text| count_tokens_with_source(text).tokens).collect();
    let admitted = round_inline_caps(low, &demand_tokens, &lens, &toks, &caps);
    let cut = admitted
        .iter()
        .zip(caps.iter())
        .filter(|(admitted, cap)| admitted < cap)
        .count();
    let fixed_tokens: usize = fixed.tokens;
    let round_budget_tokens: usize = low;
    let round_demand_tokens: usize = round.tokens;
    tracing::info!(
        results = caps.len(),
        cut,
        hard_limit_tokens = hard,
        fixed_tokens,
        round_budget_tokens,
        round_demand_tokens,
        "tool round over the window at per-result caps; results admitted under a round budget"
    );
    admitted
}
