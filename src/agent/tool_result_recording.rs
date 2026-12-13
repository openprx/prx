use crate::agent::context_budget::{PRE_TURN_FLUSH_THRESHOLD, plan_context_budget};
use crate::agent::diagnostics::TOOL_PARSE_LOG_PREVIEW_CHARS;
use crate::agent::document_ingest::tool_output_document_id;
use crate::agent::tool_call_parser::ParsedToolCall;
use crate::providers::{ChatMessage, ToolCall};
use crate::util::truncate_with_ellipsis;
use std::fmt::Write;

/// Facts returned by the execution service, kept separate from model text.
#[derive(Debug, Clone)]
pub(crate) struct ObservedToolResult {
    pub content: String,
    pub status: crate::tools::ToolExecutionStatus,
    pub executed: bool,
    /// The skill instruction this call loaded, when it succeeded as a read
    /// (see `context::transcript::skill_rows`). `None` for every other call.
    pub skill_load: Option<crate::context::transcript::SkillLoad>,
    /// The id the scheduler keyed this call's ledger row with (the native call
    /// id, else the one it generated). Empty when the call never reached the
    /// execution service.
    pub operation_id: String,
}

impl ObservedToolResult {
    pub(super) const fn not_executed(content: String, status: crate::tools::ToolExecutionStatus) -> Self {
        Self {
            content,
            status,
            executed: false,
            skill_load: None,
            operation_id: String::new(),
        }
    }

    pub(super) fn succeeded(&self) -> bool {
        self.status == crate::tools::ToolExecutionStatus::Succeeded
    }
}

/// Maximum inline characters allowed for a single tool result before it is
/// represented as a document-ingest reference in model history.
/// 🟡 Behavior-limits Phase 1: raised 8K -> 48K (6x) so medium tool outputs stay
/// directly visible to the agent instead of needing a second search.
pub(crate) const MAX_TOOL_RESULT_INLINE_CHARS: usize = 48_000;

/// Browser and other MCP results commonly contain accessibility trees or
/// structured payloads much larger than the decision-relevant part. Keep those
/// calls responsive while retaining the full output in the document layer
/// referenced by the compacted history entry.
const MAX_MCP_TOOL_RESULT_INLINE_CHARS: usize = 16_000;

/// Smallest inline preview a tool result keeps when the window it has to fit
/// in is already spent. Sized off `TOOL_PARSE_LOG_PREVIEW_CHARS` so the two
/// "smallest useful look at a tool payload" figures stay one number.
const MIN_TOOL_RESULT_INLINE_CHARS: usize = TOOL_PARSE_LOG_PREVIEW_CHARS;

pub(crate) fn tool_result_inline_budget_for_history(
    tool_name: &str,
    history: &[ChatMessage],
    config: Option<&crate::config::AgentCompactionConfig>,
) -> usize {
    let absolute_cap = tool_result_absolute_cap(tool_name);
    let Some(config) = config else {
        return absolute_cap;
    };
    let budget = plan_context_budget(history, config, PRE_TURN_FLUSH_THRESHOLD);
    let remaining_tokens = budget.available_input_tokens.saturating_sub(budget.used_tokens);
    // Token-derived character guard. The final safety condition is enforced by
    // remeasuring history after insertion, so this conversion is deliberately
    // conservative and bounded by the absolute resident-memory guard.
    //
    // Floored, because a history that is already over its window leaves zero
    // remaining tokens: without the floor every tool result of that round
    // collapses into a bare reference with an empty preview, which is the one
    // state a model cannot act on. The floor is the same preview this file
    // already calls the smallest useful look at a tool payload.
    let token_derived_chars = remaining_tokens.saturating_mul(3).saturating_div(4);
    token_derived_chars.max(MIN_TOOL_RESULT_INLINE_CHARS).min(absolute_cap)
}

/// Tokens a cut result's reference block and its framing take, kept out of
/// the preview a round budget leaves it.
const ROUND_REFERENCE_TOKENS: usize = 120;

/// The inline cap of each result of one tool round whose results do not fit
/// together at their own caps.
///
/// `budget_tokens` is what the round may take; `demands[i]` the tokens result
/// `i` takes at its own cap `caps[i]`; `lens[i]` and `toks[i]` the characters
/// and tokens of its full text. The budget is split by water-filling: results
/// in ascending demand, each taking at most an equal share of what is left. A
/// result whose share covers its demand keeps its own cap. Any other result is
/// cut to its share less the reference block, converted at its own measured
/// characters per token with a tenth taken off, never below the smallest
/// useful preview and never above its own cap (so never above the absolute
/// cap of its tool).
pub(crate) fn round_inline_caps(
    budget_tokens: usize,
    demands: &[usize],
    lens: &[usize],
    toks: &[usize],
    caps: &[usize],
) -> Vec<usize> {
    let mut result = caps.to_vec();
    let mut order: Vec<usize> = (0..demands.len()).collect();
    order.sort_by_key(|&index| demands.get(index).copied().unwrap_or(0));
    let mut remaining = budget_tokens;
    let mut left = order.len();
    for index in order {
        let demand = demands.get(index).copied().unwrap_or(0);
        let share = demand.min(remaining.checked_div(left).unwrap_or(0));
        remaining = remaining.saturating_sub(share);
        left = left.saturating_sub(1);
        if share >= demand {
            continue;
        }
        let len = lens.get(index).copied().unwrap_or(0);
        let tok = toks.get(index).copied().unwrap_or(0).max(1);
        let preview_tokens = share.saturating_sub(ROUND_REFERENCE_TOKENS);
        let chars = u128::from(u64::try_from(preview_tokens).unwrap_or(u64::MAX))
            * u128::from(u64::try_from(len).unwrap_or(u64::MAX))
            * 9
            / (u128::from(u64::try_from(tok).unwrap_or(u64::MAX)) * 10);
        let chars = usize::try_from(chars).unwrap_or(usize::MAX);
        if let Some(slot) = result.get_mut(index) {
            *slot = chars.max(MIN_TOOL_RESULT_INLINE_CHARS).min(*slot);
        }
    }
    result
}

/// The absolute inline cap of a tool's result, before any window applies.
fn tool_result_absolute_cap(tool_name: &str) -> usize {
    if tool_name == "mcp_call" || tool_name.starts_with("mcp__") {
        MAX_MCP_TOOL_RESULT_INLINE_CHARS
    } else {
        MAX_TOOL_RESULT_INLINE_CHARS
    }
}

/// The tool that reads a stored document's chunks, named in the reference
/// block when the turn can call it.
pub(crate) const DOCUMENT_CHUNK_READER: &str = "document_get_chunk";

/// Status `persist_tool_output_document` reports for a stored document.
const PERSISTED_DOCUMENT_STATUS: &str = "persisted_document_backend";

/// Defuse the reference tags in a tool's own output text.
///
/// PRX appends one `[document_ingest_ref]` block to a stored result, and the
/// clear step reads the document id from the trailing block of the text. A tool
/// that wrote the same tags would be indistinguishable from PRX, so every tag
/// in the tool's text gets a space before its closing bracket. PRX's own block
/// is appended after this runs and stays unchanged. Text without the tags is
/// returned byte for byte.
pub(crate) fn neutralise_reference_tags(text: &str) -> String {
    text.replace("[document_ingest_ref]", "[document_ingest_ref ]")
        .replace("[/document_ingest_ref]", "[/document_ingest_ref ]")
}

const SHELL_HEAD_TAIL_MARKER: &str = "\n\n... [middle omitted; showing head + tail] ...\n\n";

/// Build an inline preview of `masked` within `max_inline_chars` bytes.
///
/// For `shell` outputs, compiler diagnostics, stack traces, and test failure
/// summaries normally appear at the tail of long build/test logs, so a 30/70
/// head+tail split is preserved when `max_inline_chars >= 512`.
fn build_inline_preview(tool_name: &str, masked: &str, max_inline_chars: usize) -> (String, usize) {
    if tool_name == "shell"
        && max_inline_chars >= 512
        && masked.len() > max_inline_chars
        && max_inline_chars > SHELL_HEAD_TAIL_MARKER.len() + 64
    {
        let avail = max_inline_chars.saturating_sub(SHELL_HEAD_TAIL_MARKER.len());
        let head_budget = (avail.saturating_mul(3)) / 10;
        let tail_budget = avail.saturating_sub(head_budget);
        let head_end = masked
            .char_indices()
            .map(|(i, _)| i)
            .take_while(|&i| i <= head_budget)
            .last()
            .unwrap_or(0);
        let target_tail_start = masked.len().saturating_sub(tail_budget);
        let tail_start = masked
            .char_indices()
            .map(|(i, _)| i)
            .find(|&i| i >= target_tail_start)
            .unwrap_or(masked.len());
        if head_end < tail_start {
            let head = masked.get(..head_end).unwrap_or("");
            let tail = masked.get(tail_start..).unwrap_or("");
            let combined = format!("{head}{SHELL_HEAD_TAIL_MARKER}{tail}");
            let len = combined.len();
            return (combined, len);
        }
    }
    let boundary = masked
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|&i| i <= max_inline_chars)
        .last()
        .unwrap_or(0);
    let head = masked.get(..boundary).unwrap_or("");
    (head.to_owned(), boundary)
}

/// Compact a large tool result before inserting it into LLM history.
///
/// This is the Phase-0 document-ingest spike: the full document backend is not
/// required here, but model history receives a stable document/vector anchor
/// instead of a large raw blob, marked with the document backend's `status`.
/// Later phases can persist the same `document_id` and `vector_anchor` in the
/// document/vector layer without changing the history contract. With
/// `chunk_reader` set (the turn can call [`DOCUMENT_CHUNK_READER`]) the block
/// also names the chunk ids that tool reads.
pub(super) fn compact_tool_result_for_history_with_status(
    tool_name: &str,
    content: &str,
    max_inline_chars: usize,
    status: &str,
    chunk_reader: bool,
) -> String {
    // The model reads the masked form (CE-63). The whole output is masked before
    // the cut, so a secret that straddles the cut (a PEM block, a JWT) cannot
    // leak as a preview. The cut itself is decided by the raw size, as the
    // document store decides it, and the document id and digest stay those of
    // the raw output.
    let neutral = neutralise_reference_tags(content);
    if content.len() <= max_inline_chars {
        return crate::security::redaction::redact_secrets(&neutral);
    }
    let masked = crate::security::redaction::redact_secrets(&neutral);
    let (preview, boundary) = build_inline_preview(tool_name, &masked, max_inline_chars);
    // A reference is written only for a document that was stored. Without a
    // stored copy the cut is stated plainly and nothing points at a document.
    if status != PERSISTED_DOCUMENT_STATUS {
        return crate::security::redaction::redact_secrets(&format!(
            "{preview}\n\n[output truncated: {boundary} of {} bytes shown; the full output was not stored]",
            content.len()
        ));
    }
    let (document_id, sha256) = tool_output_document_id(tool_name, content);
    // The store chunks the redacted output, so the count is taken on that text.
    let stored_text = crate::security::redaction::redact_secrets(content);
    let chunk_count =
        crate::memory::chunker::chunk_markdown(&stored_text, crate::memory::chunker::DOCUMENT_CHUNK_TOKENS)
            .len()
            .max(1);
    let read_with = if chunk_reader {
        format!(
            "read_with: {DOCUMENT_CHUNK_READER} chunk_id={document_id}:chunk:<0..{}>\n",
            chunk_count.saturating_sub(1)
        )
    } else {
        String::new()
    };
    crate::security::redaction::redact_secrets(&format!(
        "{preview}\n\n[document_ingest_ref]\n\
document_id: {document_id}\n\
source: tool_output\n\
tool: {tool_name}\n\
content_sha256: {sha256}\n\
bytes: {}\n\
inline_preview_bytes: {boundary}\n\
chunks: {chunk_count}\n\
vector_anchor: vector://{document_id}\n\
status: {status}\n\
{read_with}[/document_ingest_ref]",
        content.len()
    ))
}

/// Text substituted for a tool call that never got to run, or that was still
/// running when the turn was interrupted.
///
/// Every tool call the model asked for needs *some* result message, or the
/// assistant message carrying the `tool_calls` is left unanswered and the next
/// provider request is malformed. This marker fills the gap while saying
/// plainly that the call did not happen, so a model reading the transcript
/// re-issues that one call and leaves the calls that did happen alone.
pub(super) const INTERRUPTED_TOOL_RESULT: &str =
    "Error: this tool call was interrupted before it ran; it may be retried.";

/// Text the recorder holds for a call from the moment it returns until its
/// tool-result context hooks have answered (K-H3). The raw output is never kept
/// there in that window, so an interruption during the batch or the hook await
/// persists this placeholder, never the raw text a hook may be redacting.
pub(super) const CONTEXT_HOOK_HELD_RESULT: &str = "[tool output held back until context hooks finish]";

/// Per-call tool output, captured the instant each call returns.
///
/// # Why this is not just the returned `Vec<String>`
///
/// A batch of tool calls is executed concurrently, so the results cannot be
/// written straight into `history` — that is a `&mut` borrow the caller holds.
/// Historically they were collected and written to history only after the
/// *whole* batch finished, which meant an interruption partway through a batch
/// left no trace in history of the calls that had already run and already had
/// side effects. A replay then re-issued the identical batch and ran them all
/// a second time.
///
/// So each call reports here the moment it completes. Whatever this holds is
/// exactly the set of calls that ran, which is exactly the set a replay must
/// not run again, and [`ExecutedToolRecords`] guarantees it reaches history
/// whether the batch finishes or is dropped mid-flight.
#[derive(Debug)]
pub(super) struct ToolResultRecorder {
    slots: parking_lot::Mutex<Vec<Option<String>>>,
    /// Set when a tool-result context hook may still replace what the calls
    /// returned (K-H3): [`Self::record_observed`] then keeps
    /// [`CONTEXT_HOOK_HELD_RESULT`] instead of the raw output, and the round
    /// writes the effective text with [`Self::record`] once the hooks answered.
    hold_observed: bool,
}

impl ToolResultRecorder {
    /// A recorder that never holds results (tests drive the scheduler with it).
    #[cfg(test)]
    pub(super) fn new(len: usize) -> Self {
        Self::with_hold(len, false)
    }

    /// A recorder whose [`Self::record_observed`] holds raw output back when
    /// `hold_observed` is set.
    pub(super) fn with_hold(len: usize, hold_observed: bool) -> Self {
        Self {
            slots: parking_lot::Mutex::new(vec![None; len]),
            hold_observed,
        }
    }

    /// Record the output a call returned, as the scheduler sees it. While the
    /// recorder holds results this records the placeholder, so an interruption
    /// before the hooks decided never persists the raw text.
    pub(super) fn record_observed(&self, index: usize, raw: &str) {
        self.record(
            index,
            if self.hold_observed {
                CONTEXT_HOOK_HELD_RESULT
            } else {
                raw
            },
        );
    }

    /// Record `result` as the model reads it: secrets masked (CE-63), so an
    /// interrupted batch writes the same text the live and stored copies hold.
    pub(super) fn record(&self, index: usize, result: &str) {
        let masked = crate::security::redaction::redact_secrets(&neutralise_reference_tags(result));
        let mut slots = self.slots.lock();
        if let Some(slot) = slots.get_mut(index) {
            *slot = Some(masked);
        }
    }

    /// Results captured so far, one entry per requested call.
    fn snapshot(&self) -> Vec<Option<String>> {
        self.slots.lock().clone()
    }
}

/// Guarantees that every tool call which actually ran is represented in
/// `history`, including when the turn is interrupted partway through the batch.
///
/// The guard owns the history borrow for the duration of tool execution and
/// post-processing. On the normal path [`Self::commit`] writes the fully
/// processed result messages — document-backed truncation and all — exactly as
/// before. On any other path (an error propagated with `?`, cancellation, or
/// the whole turn future being dropped by the stall detector) `Drop` writes a
/// plain-text record of the same calls instead. Either way the transcript that
/// survives says which calls ran, so a replay re-issues only the ones that did
/// not.
pub(super) struct ExecutedToolRecords<'a> {
    history: &'a mut Vec<ChatMessage>,
    recorder: &'a ToolResultRecorder,
    tool_calls: &'a [ParsedToolCall],
    native_tool_calls: &'a [ToolCall],
    armed: bool,
}

impl<'a> ExecutedToolRecords<'a> {
    pub(super) const fn new(
        history: &'a mut Vec<ChatMessage>,
        recorder: &'a ToolResultRecorder,
        tool_calls: &'a [ParsedToolCall],
        native_tool_calls: &'a [ToolCall],
    ) -> Self {
        Self {
            history,
            recorder,
            tool_calls,
            native_tool_calls,
            armed: true,
        }
    }

    /// History, still borrowed by the guard. Reads are needed while
    /// post-processing (the inline budget is measured against it).
    pub(super) const fn history(&self) -> &Vec<ChatMessage> {
        self.history
    }

    /// Write the fully processed result messages and stand down.
    pub(super) fn commit(mut self, messages: Vec<ChatMessage>) {
        self.armed = false;
        self.history.extend(messages);
    }
}

impl Drop for ExecutedToolRecords<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let slots = self.recorder.snapshot();
        if slots.iter().all(Option::is_none) {
            // Nothing ran, so there is nothing a replay could duplicate. The
            // unanswered assistant message is dropped with the rest of this
            // attempt's history rather than being papered over here.
            return;
        }
        let resolve = |index: usize| -> &str {
            slots
                .get(index)
                .and_then(Option::as_deref)
                .unwrap_or(INTERRUPTED_TOOL_RESULT)
        };
        if self.native_tool_calls.is_empty() {
            let mut tool_results = String::new();
            for (index, call) in self.tool_calls.iter().enumerate() {
                let _ = writeln!(
                    tool_results,
                    "<tool_result name=\"{}\">\n{}\n</tool_result>",
                    call.name,
                    truncate_with_ellipsis(resolve(index), MAX_TOOL_RESULT_INLINE_CHARS)
                );
            }
            self.history.push(ChatMessage::user(format!(
                "{}\n{tool_results}",
                crate::agent::turn_contracts::TOOL_RESULTS_PREFIX
            )));
        } else {
            for (index, native_call) in self.native_tool_calls.iter().enumerate() {
                let tool_msg = serde_json::json!({
                    "tool_call_id": native_call.id,
                    "content": truncate_with_ellipsis(resolve(index), MAX_TOOL_RESULT_INLINE_CHARS),
                });
                self.history.push(ChatMessage::tool(tool_msg.to_string()));
            }
        }
        tracing::warn!(
            recorded = slots.iter().filter(|slot| slot.is_some()).count(),
            requested = self.tool_calls.len(),
            "turn interrupted mid tool batch; already-executed calls recorded in history so a replay cannot repeat them"
        );
    }
}

#[path = "turn_tests/tool_result_recording.rs"]
mod tests;
