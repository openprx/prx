//! The current turn's progress under a lossy trim.
//!
//! The trim of the hard budget preflight removes the oldest non-system messages
//! first. Within a turn the oldest of them is the turn's own request, then the
//! turn's tool rounds, so on a view whose fixed part (system prompt, handoff,
//! request) leaves little room the trim took the tool round the model had just
//! asked for, every round: the request was put back, the results were not, and
//! the model asked for the same results again without end.
//!
//! The newest tool round of the current turn is therefore kept, call and
//! results together, in preference to everything older; when even that round
//! does not fit, its tool results are shortened (head and tail with an
//! explicit marker), never removed. A view without a tool round of the current
//! turn trims exactly as before.
//!
//! Every lossy trim of a provider view goes through here: the projection trim
//! of the hard budget preflight, the overflow retry and the terminal chat's
//! rollover trim.

use super::normalize::is_tool_call_envelope;
use crate::agent::context_budget::{
    PRE_TURN_FLUSH_THRESHOLD, plan_context_budget, trim_history_to_context_budget,
    trim_history_to_context_budget_preserving_compaction_replacement_with_floor,
};
use crate::agent::context_preflight::{
    CapturedTurnRequest, RestoredRequestPosition, capture_current_turn_request, restore_current_turn_request,
};
use crate::agent::history::{ProtectedHandoff, drop_orphan_tool_results_at, history_non_system_start};
use crate::agent::turn_contracts::TOOL_RESULTS_PREFIX;
use crate::providers::ChatMessage;

/// A shortened tool result keeps at least this many bytes of its text; a
/// result of no more than twice this size is left whole, since its marker
/// would cost about what the cut saves.
const MIN_KEPT_RESULT_BYTES: usize = 256;

/// What a trim kept of the current turn's work.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct KeptProgress {
    /// The current turn's tool rounds left in the view.
    pub(crate) current_turn_tool_rounds_kept: usize,
    /// Tool results of the newest round whose text was shortened.
    pub(crate) tool_results_shortened: usize,
}

/// The prompt-guided form of a round's results: one `user` message.
fn is_prompt_results_block(message: &ChatMessage) -> bool {
    message.role == "user" && message.content.starts_with(TOOL_RESULTS_PREFIX)
}

/// Where the newest tool round of `view` starts, when it starts at or after
/// `floor`: the assistant message that carries the native tool calls, or the
/// assistant turn in front of a prompt-guided `[Tool results]` block.
pub(crate) fn newest_round_start(view: &[ChatMessage], floor: usize) -> Option<usize> {
    let native = view.iter().rposition(is_tool_call_envelope);
    let prompt = view
        .iter()
        .rposition(is_prompt_results_block)
        .and_then(|block| block.checked_sub(1))
        .filter(|start| view.get(*start).is_some_and(|message| message.role == "assistant"));
    native.into_iter().chain(prompt).max().filter(|start| *start >= floor)
}

fn over_hard_limit(view: &[ChatMessage], config: &crate::config::AgentCompactionConfig) -> bool {
    plan_context_budget(view, config, PRE_TURN_FLUSH_THRESHOLD).over_hard_limit
}

/// The token-aware trim of the preflight with the messages from `keep_from`
/// to the end (the newest tool round of the current turn) left standing.
/// Everything in front of them is removed as the unprotected trims remove it:
/// with a summary or handoff replacement of `replacement_len` messages, what
/// follows the replacement goes first and the replacement after it; the newest
/// context handoff goes last ([`ProtectedHandoff`]); a removed round takes its
/// results with it. Stops when the view fits or nothing in front of the kept
/// round is left. Returns whether a message was removed.
pub(crate) fn trim_keeping_newest_round(
    view: &mut Vec<ChatMessage>,
    config: &crate::config::AgentCompactionConfig,
    replacement_len: Option<usize>,
    keep_from: usize,
) -> bool {
    let before_len = view.len();
    let kept_tail = view.len().saturating_sub(keep_from);
    let start = history_non_system_start(view);
    let mut handoff = ProtectedHandoff::of(view);
    if let Some(replacement_len) = replacement_len {
        let preserve_until = start.saturating_add(replacement_len);
        while over_hard_limit(view, config) {
            let keep_from = view.len().saturating_sub(kept_tail);
            if preserve_until >= keep_from {
                break;
            }
            let index = handoff.removal_index(preserve_until, keep_from);
            handoff.remove_at_before_kept_tail(view, index, kept_tail);
        }
    }
    while over_hard_limit(view, config) {
        let keep_from = view.len().saturating_sub(kept_tail);
        if start >= keep_from {
            break;
        }
        let index = handoff.removal_index(start, keep_from);
        handoff.remove_at_before_kept_tail(view, index, kept_tail);
    }
    drop_orphan_tool_results_at(view, start);
    view.len() != before_len
}

/// One tool result of the kept round that can be shortened.
struct Shortenable {
    index: usize,
    /// The result text as the round recorded it.
    original: String,
    /// The native result object the text sits in; `None` for a prompt-guided
    /// block, whose whole content is the text.
    native: Option<serde_json::Value>,
    kept: usize,
    shortened: bool,
}

impl Shortenable {
    fn of(index: usize, message: &ChatMessage) -> Option<Self> {
        let shortenable = |text: &str| text.len() > MIN_KEPT_RESULT_BYTES.saturating_mul(2);
        if message.role == "tool" {
            let native: serde_json::Value = serde_json::from_str(&message.content).ok()?;
            let original = native
                .get("content")?
                .as_str()
                .filter(|text| shortenable(text))?
                .to_owned();
            let kept = original.len();
            return Some(Self {
                index,
                original,
                native: Some(native),
                kept,
                shortened: false,
            });
        }
        (is_prompt_results_block(message) && shortenable(&message.content)).then(|| Self {
            index,
            original: message.content.clone(),
            native: None,
            kept: message.content.len(),
            shortened: false,
        })
    }

    fn render(&self) -> String {
        let text = head_and_tail(&self.original, self.kept);
        match &self.native {
            Some(native) => {
                let mut native = native.clone();
                if let Some(content) = native.get_mut("content") {
                    *content = serde_json::Value::String(text);
                }
                native.to_string()
            }
            None => text,
        }
    }
}

/// `text` cut to about `kept` bytes: its head and its tail, with a marker that
/// names the bytes left out between them. Cuts fall on character boundaries.
fn head_and_tail(text: &str, kept: usize) -> String {
    if text.len() <= kept {
        return text.to_owned();
    }
    let head_bytes = kept / 2;
    let tail_bytes = kept.saturating_sub(head_bytes);
    let head_end = (0..=head_bytes)
        .rev()
        .find(|index| text.is_char_boundary(*index))
        .unwrap_or(0);
    let tail_start = (text.len().saturating_sub(tail_bytes)..=text.len())
        .find(|index| text.is_char_boundary(*index))
        .unwrap_or(text.len());
    let head = text.get(..head_end).unwrap_or_default();
    let tail = text.get(tail_start..).unwrap_or_default();
    let removed = text.len().saturating_sub(head.len()).saturating_sub(tail.len());
    format!("{head}\n[truncated {removed} bytes]\n{tail}")
}

/// Shorten the tool results of the newest round of `view` until the view fits
/// or every result is down to its minimum: each step halves the longest
/// result still above [`MIN_KEPT_RESULT_BYTES`], cut from its full text. The
/// call and its results stay paired; no message is removed. Returns the
/// number of results shortened.
pub(crate) fn shorten_newest_round(view: &mut [ChatMessage], config: &crate::config::AgentCompactionConfig) -> usize {
    let Some(round_start) = newest_round_start(view, 0) else {
        return 0;
    };
    let mut results: Vec<Shortenable> = view
        .iter()
        .enumerate()
        .skip(round_start)
        .filter_map(|(index, message)| Shortenable::of(index, message))
        .collect();
    while over_hard_limit(view, config) {
        let Some(result) = results
            .iter_mut()
            .filter(|result| result.kept > MIN_KEPT_RESULT_BYTES)
            .max_by_key(|result| result.kept)
        else {
            break;
        };
        result.kept = (result.kept / 2).max(MIN_KEPT_RESULT_BYTES);
        result.shortened = true;
        if let Some(message) = view.get_mut(result.index) {
            message.content = result.render();
        }
    }
    results.iter().filter(|result| result.shortened).count()
}

/// The current turn's tool rounds in `view`: the rounds after its request.
pub(crate) fn current_turn_rounds(view: &[ChatMessage]) -> usize {
    let Some(request) = capture_current_turn_request(view) else {
        return 0;
    };
    view.iter()
        .skip(request.index_in(view.len()).saturating_add(1))
        .filter(|message| is_tool_call_envelope(message) || is_prompt_results_block(message))
        .count()
}

/// Where the newest tool round of the current turn starts in `view`, when the
/// view holds one after the turn's `request` (captured from this `view`).
pub(crate) fn current_turn_round_start(view: &[ChatMessage], request: Option<&CapturedTurnRequest>) -> Option<usize> {
    request.and_then(|request| newest_round_start(view, request.index_in(view.len()).saturating_add(1)))
}

/// The token-aware trim of one request's projection: with a current-turn
/// round from `keep_from`, [`trim_keeping_newest_round`]; without one, the
/// unprotected trims, preserving a summary or handoff replacement of
/// `replacement_len` messages. Returns whether a message was removed.
pub(crate) fn budget_trim_keeping_round(
    view: &mut Vec<ChatMessage>,
    config: &crate::config::AgentCompactionConfig,
    replacement_len: Option<usize>,
    keep_from: Option<usize>,
) -> bool {
    match (keep_from, replacement_len) {
        (Some(keep_from), _) => trim_keeping_newest_round(view, config, replacement_len, keep_from),
        (None, Some(replacement_len)) => {
            trim_history_to_context_budget_preserving_compaction_replacement_with_floor(view, config, replacement_len)
        }
        (None, None) => trim_history_to_context_budget(view, config),
    }
}

/// How many recent non-system messages a count-based trim keeps so that the
/// current-turn round from `keep_from` stays whole: `keep_recent`, or the
/// round and the one message in front of it when the round is longer. The
/// count-based trim moves a protected handoff into the first kept slot, so
/// that slot must not be the round's tool-call message.
pub(crate) fn recent_messages_covering_round(view_len: usize, keep_from: Option<usize>, keep_recent: usize) -> usize {
    keep_from.map_or(keep_recent, |start| {
        keep_recent.max(view_len.saturating_sub(start).saturating_add(1))
    })
}

/// What a trim that kept the current turn's progress did to the view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ProgressTrim {
    /// Whether a message was removed or a tool result shortened.
    pub(crate) applied: bool,
    /// What of the current turn's work the trim kept; `None` when the view
    /// held no tool round of the current turn to keep.
    pub(crate) kept: Option<KeptProgress>,
}

/// The end of a trim that kept the current turn's round (`kept_round`): when
/// the view is still over the hard limit of `config`, the kept round's results
/// are shortened, never removed; then what is left of the turn's work is
/// counted. `None` without a kept round. Without a `config` (a retry that has
/// no budget to plan against) nothing is shortened.
pub(crate) fn finish_kept_round(
    view: &mut [ChatMessage],
    config: Option<&crate::config::AgentCompactionConfig>,
    kept_round: bool,
) -> Option<KeptProgress> {
    kept_round.then(|| KeptProgress {
        tool_results_shortened: config.map_or(0, |config| shorten_newest_round(view, config)),
        current_turn_tool_rounds_kept: current_turn_rounds(view),
    })
}

/// The lossy projection trim of one request with the current turn's newest
/// tool round kept: [`budget_trim_keeping_round`], the turn's `request`
/// (captured from this `view`) put back at `restore_position`, then
/// [`finish_kept_round`]. A view under the hard limit is left as it is, apart
/// from the request restore.
pub(crate) fn trim_projection_keeping_progress(
    view: &mut Vec<ChatMessage>,
    config: &crate::config::AgentCompactionConfig,
    replacement_len: Option<usize>,
    request: Option<CapturedTurnRequest>,
    trigger: &'static str,
    restore_position: RestoredRequestPosition,
) -> ProgressTrim {
    let keep_from = current_turn_round_start(view, request.as_ref());
    let removed = budget_trim_keeping_round(view, config, replacement_len, keep_from);
    restore_current_turn_request(view, request, trigger, restore_position);
    let kept = finish_kept_round(view, Some(config), keep_from.is_some());
    ProgressTrim {
        applied: removed || kept.is_some_and(|kept| kept.tool_results_shortened > 0),
        kept,
    }
}

/// Log the view a lossy trim adopted, as counts and positions only (no
/// message text): whether the turn's latest work survived is decided from
/// here. `used_tokens` and `hard_limit` are `None` where the caller has no
/// budget to plan against.
pub(crate) fn log_adopted_view(
    trigger: &'static str,
    view: &[ChatMessage],
    used_tokens: Option<usize>,
    hard_limit: Option<usize>,
    trim: ProgressTrim,
) {
    let kept_from = newest_round_start(view, 0).filter(|_| trim.kept.is_some());
    tracing::debug!(
        trigger,
        trimmed = trim.applied,
        view_messages = view.len(),
        used_tokens,
        hard_limit,
        kept_round_start = kept_from,
        kept_round_messages = kept_from.map(|start| view.len().saturating_sub(start)),
        current_turn_tool_rounds_kept = trim.kept.map(|kept| kept.current_turn_tool_rounds_kept),
        tool_results_shortened = trim.kept.map(|kept| kept.tool_results_shortened),
        "context budget trim adopted the provider view"
    );
}
