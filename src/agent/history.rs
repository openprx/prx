use crate::agent::tool_call_parser::unparseable_native_arguments;
use crate::agent::turn_contracts::is_loop_written_user_note;
use crate::providers::{ChatMessage, ToolCall};

/// Canonicalize request-local system instructions for providers whose chat
/// templates require one system message at the beginning of the transcript.
///
/// History remains untouched: callers run this on the prepared request copy.
/// That matters for corrective retries, which may add request-local system
/// context after ordinary conversation turns.
pub(super) fn coalesce_system_messages_at_front(messages: &mut Vec<ChatMessage>) {
    let system_count = messages.iter().filter(|message| message.role == "system").count();
    if system_count == 0 || system_count == 1 && messages.first().is_some_and(|message| message.role == "system") {
        return;
    }

    let mut system_parts = Vec::with_capacity(system_count);
    let mut conversation = Vec::with_capacity(messages.len().saturating_sub(system_count));
    for message in std::mem::take(messages) {
        if message.role == "system" {
            if !message.content.trim().is_empty() {
                system_parts.push(message.content);
            }
        } else {
            conversation.push(message);
        }
    }
    if !system_parts.is_empty() {
        messages.push(ChatMessage::system(system_parts.join("\n\n")));
    }
    messages.extend(conversation);
}

/// Legacy count-based trimming helpers retained only for their focused tests.
#[cfg(test)]
pub(super) const DEFAULT_MAX_HISTORY_MESSAGES: usize = 300;

/// Trim conversation history to prevent unbounded growth.
/// Preserves the system prompt (first message if role=system) and the most recent messages.
/// Drop `role="tool"` messages stranded at `from` after a trim removed the
/// assistant message that requested them.
///
/// Every lossy trim removes from a single position, so only that position can
/// strand a tool result; native providers reject a tool message that has no
/// matching `tool_calls` ahead of it, which would turn a survivable trim into
/// a failed turn.
pub(crate) fn drop_orphan_tool_results_at(history: &mut Vec<ChatMessage>, from: usize) {
    while history.len() > from && history.get(from).is_some_and(|message| message.role == "tool") {
        history.remove(from);
    }
}

pub(crate) fn history_non_system_start(history: &[ChatMessage]) -> usize {
    usize::from(history.first().is_some_and(|message| message.role == "system"))
}

/// The newest validated context handoff of a provider view. Every front-first
/// trim skips it while another removable message older than the view's newest
/// message remains, so it is removed last, before only that newest message:
/// the handoff is the model's only pointer to the turns it folded. Taken once
/// per trim call, before the trim starts; a view without a handoff trims
/// exactly as without the protection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ProtectedHandoff(Option<usize>);

impl ProtectedHandoff {
    pub(crate) fn of(history: &[ChatMessage]) -> Self {
        Self(crate::agent::compaction::newest_validated_context_handoff_index(
            history,
        ))
    }

    /// The message a front-first trim removes when `oldest` is the oldest
    /// message it may remove and `newest` the newest: the next one when
    /// `oldest` is the protected handoff and another message lies before
    /// `newest`, else `oldest` (with only the handoff and the newest message
    /// left, the handoff goes first, as without the protection).
    pub(crate) fn removal_index(self, oldest: usize, newest: usize) -> usize {
        let next = oldest.saturating_add(1);
        if self.0 == Some(oldest) && next < newest {
            next
        } else {
            oldest
        }
    }

    /// Remove `history[index]` and the tool results that removal strands,
    /// keeping track of where the protected handoff now is. Nothing happens
    /// when `index` is outside the history.
    pub(crate) fn remove_at(&mut self, history: &mut Vec<ChatMessage>, index: usize) {
        self.remove_at_before_kept_tail(history, index, 0);
    }

    /// [`Self::remove_at`] that leaves the last `kept_tail` messages of the
    /// view standing: the leading-round cut stops before them. The caller
    /// passes an `index` in front of that tail; with a `kept_tail` of zero it
    /// is [`Self::remove_at`].
    pub(crate) fn remove_at_before_kept_tail(
        &mut self,
        history: &mut Vec<ChatMessage>,
        index: usize,
        kept_tail: usize,
    ) {
        let before = history.len();
        if index >= before {
            return;
        }
        history.remove(index);
        drop_orphan_tool_results_at(history, index);
        // A round is cut as one unit: when the removed message was the user
        // message in front of one, the round does not stay as the head.
        crate::context::reduce::normalize::drop_leading_round_before_kept_tail(history, index, kept_tail);
        let removed = before.saturating_sub(history.len());
        self.0 = match self.0 {
            Some(protected) if protected == index => None,
            // The stranded results sat between the removed message and the
            // handoff, which is never a tool result.
            Some(protected) if protected > index => Some(protected.saturating_sub(removed)),
            unchanged => unchanged,
        };
    }

    /// The protected handoff's position when it lies in `start..end`.
    fn within(self, start: usize, end: usize) -> Option<usize> {
        self.0.filter(|protected| (start..end).contains(protected))
    }
}

fn trim_history(history: &mut Vec<ChatMessage>, max_history: usize) {
    // Nothing to trim if within limit
    let has_system = history.first().map_or(false, |m| m.role == "system");
    let non_system_count = if has_system { history.len() - 1 } else { history.len() };

    if non_system_count <= max_history {
        return;
    }

    let start: usize = if has_system { 1 } else { 0 };
    let to_remove = non_system_count - max_history;
    let end = start + to_remove;
    // The cut would take the protected handoff: the first message after the
    // cut goes in its place, unless that message is the newest one.
    if let Some(protected) = ProtectedHandoff::of(history)
        .within(start, end)
        .filter(|_| end.saturating_add(1) < history.len())
    {
        history.drain(protected.saturating_add(1)..=end);
        drop_orphan_tool_results_at(history, protected.saturating_add(1));
        history.drain(start..protected);
        return;
    }
    history.drain(start..end);
    drop_orphan_tool_results_at(history, start);
    crate::context::reduce::normalize::drop_leading_round_at(history, start);
}

/// Aggressive trim fallback: keep only the most recent non-system messages.
pub(super) fn apply_aggressive_trim(history: &mut Vec<ChatMessage>, keep_recent: usize) {
    trim_history(history, keep_recent.max(1));
}

/// Position of the latest real user turn, skipping internal bookkeeping
/// messages: the `[Tool results]` block a prompt-guided tool round feeds back,
/// the post-compaction refresh aside, and a recalled-page note stored by an
/// earlier build (OS paging is removed) — matched exactly
/// ([`is_loop_written_user_note`]); a user turn cannot open with one,
/// because inbound text is neutralised on entry.
///
/// One predicate for "the user actually asked this", used both to build a
/// recall query and to identify the request the context budget must not delete.
pub(crate) fn latest_user_query_index(history: &[ChatMessage]) -> Option<usize> {
    history
        .iter()
        .rposition(|m| m.role == "user" && !m.content.is_empty() && !is_loop_written_user_note(&m.content))
}

/// Build assistant history entry in JSON format for native tool-call APIs.
/// `convert_messages` in the OpenRouter provider parses this JSON to reconstruct
/// the proper `NativeMessage` with structured `tool_calls`.
pub(crate) fn build_native_assistant_history(
    text: &str,
    tool_calls: &[ToolCall],
    reasoning_content: Option<&str>,
) -> String {
    let calls_json: Vec<serde_json::Value> = tool_calls
        .iter()
        .map(|tc| {
            // A call refused for arguments that are not a complete JSON
            // object is replayed as `{}`: its tool result explains the
            // refusal, and a strict server may reject the raw arguments in
            // the follow-up request.
            let arguments = if unparseable_native_arguments(tc).is_some() {
                "{}"
            } else {
                tc.arguments.as_str()
            };
            serde_json::json!({
                "id": tc.id,
                "name": tc.name,
                "arguments": arguments,
            })
        })
        .collect();

    let content = if text.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::Value::String(text.trim().to_string())
    };

    let mut obj = serde_json::json!({
        "content": content,
        "tool_calls": calls_json,
    });
    if let Some(rc) = reasoning_content {
        if let Some(map) = obj.as_object_mut() {
            map.insert(
                "reasoning_content".to_string(),
                serde_json::Value::String(rc.to_string()),
            );
        }
    }
    obj.to_string()
}

#[path = "turn_tests/history.rs"]
mod tests;
