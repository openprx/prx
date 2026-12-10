use super::layout::ACTIVE_SESSION_VIEW_DESIRED_ROWS;
use super::render_chrome::{format_worker_tokens_compact, truncate_chars_with_ellipsis};
use super::{
    ConversationLine, DIFF_SESSION_SEQ, PROVIDER_WORKER_SWITCHER_KIND, PROVIDER_WORKER_SWITCHER_SEQ_BASE,
    StreamingDraft, TRANSCRIPT_SESSION_SEQ, ToolStatus,
};
use crate::chat::action::{ProviderWorkerRowState, ProviderWorkerStatus, ProviderWorkerStatusRow};

/// Identifies which kind of foldable card was toggled by the unified `Tab`
/// keybinding. Reasoning remains a legacy variant for transcript data, while
/// the primary TUI only exposes tool cards as foldable rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldableKind {
    /// A `ConversationLine::Reasoning` card was flipped.
    Reasoning,
    /// A `ConversationLine::ToolResult` card was flipped.
    ToolResult,
}

/// Synthetic transcript row shown in the Ctrl+G child TUI switcher.
#[must_use]
pub fn transcript_switcher_entry() -> crate::chat::sessions::SwitcherEntry {
    let now = chrono::Utc::now();
    crate::chat::sessions::SwitcherEntry {
        seq: TRANSCRIPT_SESSION_SEQ,
        kind: crate::chat::sessions::model::ManagedKind::Transcript.as_str(),
        origin: "user",
        status: "ready",
        title: crate::i18n::tr("chat.view.transcript_title"),
        created_at: now,
        updated_at: now,
        token_usage_records: Vec::new(),
        idle_warning: false,
    }
}

pub(super) fn provider_worker_switcher_entries(
    workers: ProviderWorkerStatus,
    focus: crate::chat::sessions::FocusTarget,
) -> Vec<crate::chat::sessions::SwitcherEntry> {
    let focused_worker = focus.worker_sequence();
    workers
        .rows
        .iter()
        .filter(|row| row.is_active() || focused_worker == Some(row.sequence))
        .map(provider_worker_switcher_entry)
        .collect()
}

pub(super) fn provider_worker_switcher_entry(row: &ProviderWorkerStatusRow) -> crate::chat::sessions::SwitcherEntry {
    let now = chrono::Utc::now();
    let created_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(row.started_at_ms).unwrap_or(now);
    let status = match row.state {
        ProviderWorkerRowState::Running => "running",
        ProviderWorkerRowState::Cancelling => "cancelling",
        ProviderWorkerRowState::AwaitingCommit => "awaiting-commit",
        ProviderWorkerRowState::Committed => "completed",
        ProviderWorkerRowState::Cancelled => "cancelled",
        ProviderWorkerRowState::Failed => "failed",
    };
    // A readable label only: the turn and what it is doing. Internal worker
    // and task numbers stay in `/workers`.
    let mut title = crate::i18n::tr("chat.view.main_chat_turn");
    if let Some(tokens) = row.finalized_total_tokens.filter(|tokens| *tokens > 0) {
        let compact = format_worker_tokens_compact(tokens);
        title.push_str(" · ");
        title.push_str(&crate::i18n::tr_args("chat.view.tok_suffix", &[("count", &compact)]));
    }
    if row.is_active()
        && let Some(summary) = row.recent_tool_call.as_deref().filter(|summary| !summary.is_empty())
    {
        title.push_str(" · ");
        title.push_str(summary);
    }
    crate::chat::sessions::SwitcherEntry {
        seq: PROVIDER_WORKER_SWITCHER_SEQ_BASE.saturating_add(row.sequence),
        kind: PROVIDER_WORKER_SWITCHER_KIND,
        origin: "user",
        status,
        title,
        created_at,
        updated_at: now,
        token_usage_records: Vec::new(),
        idle_warning: false,
    }
}

pub(super) fn is_provider_worker_switcher_entry(entry: &crate::chat::sessions::SwitcherEntry) -> bool {
    entry.kind == PROVIDER_WORKER_SWITCHER_KIND
}

pub(super) const fn provider_worker_sequence_from_switcher_seq(seq: u64) -> Option<u64> {
    if seq >= PROVIDER_WORKER_SWITCHER_SEQ_BASE {
        Some(seq.saturating_sub(PROVIDER_WORKER_SWITCHER_SEQ_BASE))
    } else {
        None
    }
}

pub(super) fn switcher_entry_display_id(entry: &crate::chat::sessions::SwitcherEntry) -> String {
    if is_provider_worker_switcher_entry(entry) {
        let seq = entry.seq.saturating_sub(PROVIDER_WORKER_SWITCHER_SEQ_BASE).to_string();
        crate::i18n::tr_args("chat.view.turn_seq", &[("seq", &seq)])
    } else {
        format!("#{}", entry.seq)
    }
}

pub(super) fn focus_active_entry_seq(focus: crate::chat::sessions::FocusTarget) -> Option<u64> {
    focus.session_seq().or_else(|| {
        focus
            .worker_sequence()
            .map(|sequence| PROVIDER_WORKER_SWITCHER_SEQ_BASE.saturating_add(sequence))
    })
}

pub(super) fn tool_status_name(status: ToolStatus) -> String {
    match status {
        ToolStatus::Running => crate::i18n::tr("chat.tool.status_running"),
        ToolStatus::Done => crate::i18n::tr("chat.tool.status_done"),
        ToolStatus::Error => crate::i18n::tr("chat.tool.status_error"),
        ToolStatus::Cancelled => crate::i18n::tr("chat.tool.status_cancelled"),
    }
}

pub(super) fn push_transcript_text(lines: &mut Vec<String>, label: &str, content: &str) {
    let mut parts = content.lines();
    if let Some(first) = parts.next() {
        lines.push(format!("{label}{first}"));
        for part in parts {
            lines.push(format!("  {part}"));
        }
    } else {
        lines.push(label.trim_end().to_owned());
    }
}

/// The transcript viewer (Ctrl+O): every row in the chat's grammar (`>` you,
/// `⏺` the assistant, `·` notices, tool rows as in the transcript), with the
/// full stored arguments and output of every call, nothing folded.
pub(super) fn transcript_lines_from_conversation(conversation: &[ConversationLine]) -> (Vec<String>, bool) {
    let mut lines = Vec::new();
    for item in conversation {
        match item {
            ConversationLine::User { content } => push_transcript_text(&mut lines, "> ", content),
            ConversationLine::Assistant { content } => push_transcript_text(&mut lines, "\u{23FA} ", content),
            ConversationLine::StreamingAssistant { content } => {
                let prefix = crate::i18n::tr("chat.view.streaming_prefix");
                push_transcript_text(&mut lines, &prefix, content);
            }
            ConversationLine::System { content } if super::render_conversation::is_spawn_boilerplate_text(content) => {}
            ConversationLine::System { content } | ConversationLine::Status { content, .. } => {
                push_transcript_text(&mut lines, "\u{b7} ", content);
            }
            ConversationLine::Tool { name, success } => {
                if *success {
                    lines.push(crate::i18n::tr_args("chat.view.tool_done", &[("name", name)]));
                } else {
                    lines.push(crate::i18n::tr_args("chat.view.tool_failed", &[("name", name)]));
                }
            }
            ConversationLine::ToolResult {
                tool_name,
                args_full,
                result,
                status,
                elapsed_ms,
                ..
            } => {
                // The main view's row (glyph, name, every argument as
                // key=value, its metrics), then the full stored output.
                lines.push(super::tool_rows::call_row_text(&super::tool_rows::ToolCallView {
                    name: tool_name,
                    args_preview: "",
                    args_full,
                    result: result
                        .as_deref()
                        .filter(|text| !super::render_conversation::is_spawn_boilerplate_text(text)),
                    status: *status,
                    elapsed_ms: *elapsed_ms,
                    folded: true,
                }));
                if let Some(result) = result
                    .as_deref()
                    .filter(|text| !super::render_conversation::is_spawn_boilerplate_text(text))
                {
                    // The output as the expanded row shows it: no process
                    // envelope, stderr labelled only when present.
                    for row in super::tool_rows::body_lines(result, true) {
                        lines.push(format!("  \u{2502} {row}"));
                    }
                }
            }
            ConversationLine::Retry {
                attempt,
                label,
                wait_ms,
                ..
            } => {
                lines.push(super::process_block::format_retry_step_line(
                    *attempt, label, *wait_ms, false,
                ));
            }
            ConversationLine::Reasoning {
                content,
                char_count,
                folded: _,
            } => {
                let count = char_count.to_string();
                lines.push(crate::i18n::tr_args("chat.view.thinking_chars", &[("count", &count)]));
                for row in content.lines() {
                    lines.push(format!("  {row}"));
                }
            }
        }
    }
    (lines, false)
}

pub(super) const PROVIDER_WORKER_IO_MAX_SOURCE_ITEMS: usize = 12;
pub(super) const PROVIDER_WORKER_IO_LINE_MAX_CHARS: u16 = 180;
pub(super) const PROVIDER_WORKER_IO_RESULT_LINES: usize = 3;

pub(super) fn provider_worker_io_clip(text: &str) -> String {
    truncate_chars_with_ellipsis(text.trim(), PROVIDER_WORKER_IO_LINE_MAX_CHARS, false)
}

pub(super) const PROVIDER_WORKER_TITLE_TOOL_MAX_CHARS: u16 = 64;

#[must_use]
pub fn latest_provider_worker_tool_summary_from_conversation(
    conversation: &[ConversationLine],
    ascii: bool,
) -> Option<String> {
    conversation
        .iter()
        .rev()
        .take(PROVIDER_WORKER_IO_MAX_SOURCE_ITEMS)
        .find_map(|item| match item {
            ConversationLine::ToolResult {
                tool_name,
                args_preview,
                args_full,
                status,
                ..
            } => {
                let args = if args_preview.trim().is_empty() {
                    args_full
                } else {
                    args_preview
                };
                let status_label = tool_status_name(*status);
                let clipped = provider_worker_io_clip(args);
                let summary = crate::i18n::tr_args(
                    "chat.view.worker_run_args",
                    &[("tool", tool_name), ("status", &status_label), ("args", &clipped)],
                );
                Some(truncate_chars_with_ellipsis(
                    &summary,
                    PROVIDER_WORKER_TITLE_TOOL_MAX_CHARS,
                    ascii,
                ))
            }
            ConversationLine::Tool { name, success } => {
                let status = if *success {
                    crate::i18n::tr("chat.tool.status_done")
                } else {
                    crate::i18n::tr("chat.tool.status_error")
                };
                let summary =
                    crate::i18n::tr_args("chat.view.worker_run_simple", &[("tool", name), ("status", &status)]);
                Some(truncate_chars_with_ellipsis(
                    &summary,
                    PROVIDER_WORKER_TITLE_TOOL_MAX_CHARS,
                    ascii,
                ))
            }
            ConversationLine::User { .. }
            | ConversationLine::Assistant { .. }
            | ConversationLine::StreamingAssistant { .. }
            | ConversationLine::System { .. }
            | ConversationLine::Status { .. }
            | ConversationLine::Retry { .. }
            | ConversationLine::Reasoning { .. } => None,
        })
}

/// Build compact live IO lines for the read-only provider worker detail view.
///
/// This is intentionally derived from the same conversation/tool cards the main
/// transcript renders, so the worker view stays an observation surface and does
/// not introduce a second history writer.
#[must_use]
pub fn provider_worker_io_lines_from_conversation(
    conversation: &[ConversationLine],
    streaming: Option<&StreamingDraft>,
    max_lines: usize,
) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for item in conversation
        .iter()
        .rev()
        .take(PROVIDER_WORKER_IO_MAX_SOURCE_ITEMS)
        .rev()
    {
        match item {
            ConversationLine::ToolResult {
                tool_name,
                args_preview,
                args_full,
                result,
                status,
                elapsed_ms,
                ..
            } => {
                let args = if args_preview.trim().is_empty() {
                    args_full
                } else {
                    args_preview
                };
                let status_label = tool_status_name(*status);
                let clipped = provider_worker_io_clip(args);
                let mut head = crate::i18n::tr_args(
                    "chat.view.worker_run_args",
                    &[("tool", tool_name), ("status", &status_label), ("args", &clipped)],
                );
                if let Some(elapsed_ms) = elapsed_ms {
                    head.push_str(&format!(" ({elapsed_ms}ms)"));
                }
                lines.push(head);
                if let Some(result) = result {
                    for part in result.lines().take(PROVIDER_WORKER_IO_RESULT_LINES) {
                        let clipped_part = provider_worker_io_clip(part);
                        lines.push(crate::i18n::tr_args(
                            "chat.view.worker_output",
                            &[("text", &clipped_part)],
                        ));
                    }
                } else if matches!(status, ToolStatus::Running) {
                    lines.push(crate::i18n::tr("chat.view.worker_output_pending"));
                }
            }
            ConversationLine::Tool { name, success } => {
                let status = if *success {
                    crate::i18n::tr("chat.tool.status_done")
                } else {
                    crate::i18n::tr("chat.tool.status_error")
                };
                lines.push(crate::i18n::tr_args(
                    "chat.view.worker_run_simple",
                    &[("tool", name), ("status", &status)],
                ));
            }
            ConversationLine::StreamingAssistant { content } => {
                if !content.trim().is_empty() {
                    let clipped = provider_worker_io_clip(content);
                    lines.push(crate::i18n::tr_args(
                        "chat.view.worker_assistant_streaming",
                        &[("text", &clipped)],
                    ));
                }
            }
            ConversationLine::Assistant { content } => {
                if !content.trim().is_empty() {
                    let clipped = provider_worker_io_clip(content);
                    lines.push(crate::i18n::tr_args(
                        "chat.view.worker_assistant",
                        &[("text", &clipped)],
                    ));
                }
            }
            ConversationLine::Retry {
                attempt,
                label,
                wait_ms,
                ..
            } => {
                lines.push(super::process_block::format_retry_step_line(
                    *attempt, label, *wait_ms, true,
                ));
            }
            ConversationLine::Reasoning { char_count, .. } => {
                let count = char_count.to_string();
                lines.push(crate::i18n::tr_args("chat.view.worker_thinking", &[("count", &count)]));
            }
            ConversationLine::User { .. } | ConversationLine::System { .. } | ConversationLine::Status { .. } => {}
        }
    }
    if let Some(streaming) = streaming
        && !streaming.accumulated.trim().is_empty()
    {
        let clipped = provider_worker_io_clip(&streaming.accumulated);
        lines.push(crate::i18n::tr_args(
            "chat.view.worker_assistant_streaming",
            &[("text", &clipped)],
        ));
    }
    if lines.len() > max_lines {
        lines.drain(0..lines.len().saturating_sub(max_lines));
    }
    lines
}

#[must_use]
pub fn provider_worker_io_lines_for_streaming_draft(
    conversation: &[ConversationLine],
    streaming: Option<&StreamingDraft>,
    max_lines: usize,
) -> Vec<String> {
    streaming.map_or_else(Vec::new, |streaming| {
        provider_worker_io_lines_from_conversation(conversation, Some(streaming), max_lines)
    })
}

/// Build the read-only transcript child viewport from current conversation lines.
#[must_use]
pub fn build_transcript_view(
    session_title: &str,
    conversation: &[ConversationLine],
    scroll_offset: usize,
) -> crate::chat::sessions::ActiveSessionView {
    let (mut lines, truncated) = transcript_lines_from_conversation(conversation);
    if lines.is_empty() {
        lines.push(crate::i18n::tr("chat.transcript.empty"));
    }
    crate::chat::sessions::ActiveSessionView {
        turns: Vec::new(),
        seq: TRANSCRIPT_SESSION_SEQ,
        kind: crate::chat::sessions::model::ManagedKind::Transcript
            .as_str()
            .to_string(),
        title: if session_title.trim().is_empty() {
            crate::i18n::tr("chat.view.transcript_title")
        } else {
            session_title.to_string()
        },
        lines,
        truncated,
        scroll_offset,
    }
}

/// Build the read-only diff child viewport from bounded unified diff lines.
#[must_use]
pub fn build_diff_view(
    title: &str,
    lines: Vec<String>,
    truncated: bool,
    scroll_offset: usize,
) -> crate::chat::sessions::ActiveSessionView {
    let mut lines = lines;
    if lines.is_empty() {
        lines.push(crate::i18n::tr("chat.view.no_diff"));
    }
    crate::chat::sessions::ActiveSessionView {
        turns: Vec::new(),
        seq: DIFF_SESSION_SEQ,
        kind: crate::chat::sessions::model::ManagedKind::Diff.as_str().to_string(),
        title: if title.trim().is_empty() {
            crate::i18n::tr("chat.view.diff_title")
        } else {
            title.to_string()
        },
        lines,
        truncated,
        scroll_offset,
    }
    .clamped_for_height(usize::from(ACTIVE_SESSION_VIEW_DESIRED_ROWS))
}
