//! Compact tool-call rows for the main transcript.
//!
//! Display only: nothing here changes what is stored or sent to the model.
//!
//! - One row per finished call: status dot, tool name, argument summary, and
//!   trailing `16ms · 27 lines · 1.1kB` (the byte size goes first when the row
//!   is too narrow, then the line count; the duration stays). File write/edit
//!   calls show `+N −M lines` instead of a line count.
//! - Three or more consecutive finished calls of the same tool fold into one
//!   row `● name ×N · last: <summary> · <total duration>`. A failed call never
//!   joins a group; a running call may end one (the row then spins).
//! - Preview rows only for a failed call (its error text) and for the last
//!   call of a turn (its output without process wrapper lines), at most three,
//!   then `… +N lines`.
//! - `Ctrl+T` shows every call with its bounded input/output body instead
//!   (the per-card body that `Tab` opens), for the whole transcript.

use super::render_chrome::{current_animation_tick, spinner_frame_for_tick, truncate_chars_with_ellipsis};
use super::status_style;
use super::tool_card::{build_tool_args_preview, render_tool_result, tool_result_line_count};
use super::{ARGS_PREVIEW_ELLIPSIS, ARGS_PREVIEW_ELLIPSIS_ASCII, ARGS_PREVIEW_MAX_CHARS, ToolStatus};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::sync::atomic::{AtomicBool, Ordering};
use unicode_width::UnicodeWidthStr;

/// Smallest run of consecutive same-tool calls that folds into one row.
const GROUP_MIN_CALLS: usize = 3;

/// Preview rows under a failed call or the last call of a turn.
const PREVIEW_MAX_LINES: usize = 3;

/// Indent of preview rows.
const PREVIEW_INDENT: &str = "    ";

/// `Ctrl+T`: show every tool call with its input/output body. A display
/// preference of this process's one chat screen, read by every transcript
/// layout pass (drawing, scrolling, mouse mapping, copy) so they agree.
static TOOL_OUTPUT_EXPANDED: AtomicBool = AtomicBool::new(false);

/// Flip the expanded tool output view; returns the new state.
pub(super) fn toggle_tool_output_expanded() -> bool {
    !TOOL_OUTPUT_EXPANDED.fetch_xor(true, Ordering::AcqRel)
}

fn tool_output_expanded() -> bool {
    TOOL_OUTPUT_EXPANDED.load(Ordering::Acquire)
}

/// One tool call card, borrowed from the conversation.
#[derive(Clone, Copy)]
pub(super) struct ToolCallView<'a> {
    pub(super) name: &'a str,
    pub(super) args_preview: &'a str,
    pub(super) args_full: &'a str,
    pub(super) result: Option<&'a str>,
    pub(super) status: ToolStatus,
    pub(super) elapsed_ms: Option<u64>,
    /// `false` once `Tab` opened this card: it shows its body as before.
    pub(super) folded: bool,
}

impl ToolCallView<'_> {
    const fn groupable(&self) -> bool {
        self.folded && matches!(self.status, ToolStatus::Done)
    }
}

enum Item {
    Single(usize),
    Group { start: usize, end: usize },
}

/// Render a run of consecutive tool calls. `last_of_turn`: the run's last
/// call is the last call of its turn and the turn has moved on or ended.
pub(super) fn push_tool_run<'a>(
    lines: &mut Vec<Line<'a>>,
    calls: &[ToolCallView<'a>],
    last_of_turn: bool,
    width: u16,
    ascii: bool,
) {
    if tool_output_expanded() {
        for call in calls {
            push_card_body(lines, call, ascii);
        }
        return;
    }
    let items = group_calls(calls);
    let last_item = items.len().saturating_sub(1);
    for (idx, item) in items.iter().enumerate() {
        let last = last_of_turn && idx == last_item;
        match *item {
            Item::Single(at) => {
                if let Some(call) = calls.get(at) {
                    if call.folded {
                        push_single_call(lines, call, last, width, ascii);
                    } else {
                        push_card_body(lines, call, ascii);
                    }
                }
            }
            Item::Group { start, end } => {
                if let Some(group) = calls.get(start..end) {
                    push_group_row(lines, group, width, ascii);
                    if last
                        && let Some(call) = group.last()
                        && matches!(call.status, ToolStatus::Done)
                    {
                        push_output_preview(lines, call, width, ascii);
                    }
                }
            }
        }
    }
}

/// The card with its input/output body (the pre-compact layout).
fn push_card_body<'a>(lines: &mut Vec<Line<'a>>, call: &ToolCallView<'a>, ascii: bool) {
    render_tool_result(
        lines,
        call.name,
        call.args_preview,
        call.args_full,
        call.result,
        call.status,
        call.elapsed_ms,
        false,
        ascii,
    );
}

fn group_calls(calls: &[ToolCallView<'_>]) -> Vec<Item> {
    let mut items = Vec::new();
    let mut idx = 0usize;
    while let Some(first) = calls.get(idx) {
        let mut end = idx;
        if first.groupable() || (first.folded && matches!(first.status, ToolStatus::Running)) {
            while calls
                .get(end)
                .is_some_and(|call| call.name == first.name && call.groupable())
            {
                end = end.saturating_add(1);
            }
            // A running call of the same tool ends the group and spins it.
            if calls.get(end).is_some_and(|call| {
                call.name == first.name && call.folded && matches!(call.status, ToolStatus::Running)
            }) {
                end = end.saturating_add(1);
            }
        }
        if end.saturating_sub(idx) >= GROUP_MIN_CALLS {
            items.push(Item::Group { start: idx, end });
            idx = end;
        } else {
            items.push(Item::Single(idx));
            idx = idx.saturating_add(1);
        }
    }
    items
}

fn argument_summary(call: &ToolCallView<'_>, ascii: bool) -> String {
    let ellipsis = if ascii {
        ARGS_PREVIEW_ELLIPSIS_ASCII
    } else {
        ARGS_PREVIEW_ELLIPSIS
    };
    let summary = build_tool_args_preview(call.name, call.args_full, ARGS_PREVIEW_MAX_CHARS, ellipsis);
    if summary.is_empty() {
        call.args_preview.to_owned()
    } else {
        summary
    }
}

const fn status_dot(status: ToolStatus, ascii: bool) -> (&'static str, Color) {
    match status {
        ToolStatus::Done => (if ascii { "*" } else { "\u{25CF}" }, status_style::SUCCESS),
        ToolStatus::Error => (if ascii { "x" } else { "\u{25CF}" }, status_style::FAILURE),
        ToolStatus::Cancelled => (if ascii { "-" } else { "\u{25CF}" }, status_style::ATTENTION),
        ToolStatus::Running => ("", status_style::ACTIVE),
    }
}

fn dot_span(status: ToolStatus, ascii: bool) -> Span<'static> {
    let (dot, color) = status_dot(status, ascii);
    let glyph = if matches!(status, ToolStatus::Running) {
        spinner_frame_for_tick(ascii, current_animation_tick())
    } else {
        dot
    };
    Span::styled(format!("{glyph} "), Style::default().fg(color))
}

pub(super) fn format_tool_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{}.{}s", ms / 1_000, (ms % 1_000) / 100)
    } else {
        format!("{}m{:02}s", ms / 60_000, (ms % 60_000) / 1_000)
    }
}

fn is_file_change_tool(name: &str) -> bool {
    matches!(name, "file_write" | "file_edit")
}

/// `(added, removed)` lines from a file tool's result: a unified diff, or the
/// new-file preview `file_write` returns for a file that did not exist.
pub(super) fn file_change_counts(result: &str) -> Option<(usize, usize)> {
    let mut lines = result.lines().skip_while(|line| !line.starts_with("--- "));
    let header = lines.next()?;
    if header == "--- /dev/null" {
        let mut added = 0usize;
        for line in lines {
            if let Some(more) = line
                .strip_prefix("... +")
                .and_then(|rest| rest.strip_suffix(" more lines"))
                .and_then(|count| count.parse::<usize>().ok())
            {
                added = added.saturating_add(more);
            } else if line.split_once(" | ").is_some_and(|(number, _)| {
                let number = number.trim();
                !number.is_empty() && number.chars().all(|ch| ch.is_ascii_digit())
            }) {
                added = added.saturating_add(1);
            }
        }
        return Some((added, 0));
    }
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in lines {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            added = added.saturating_add(1);
        } else if line.starts_with('-') {
            removed = removed.saturating_add(1);
        }
    }
    Some((added, removed))
}

/// Trailing metrics of a finished call, most important first: duration, then
/// the line count (or the change summary of a file tool), then the size.
fn call_metrics(call: &ToolCallView<'_>) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(ms) = call.elapsed_ms {
        parts.push(format_tool_duration(ms));
    }
    match call.status {
        ToolStatus::Done => {
            let result = call.result.unwrap_or("");
            if is_file_change_tool(call.name) {
                if let Some((added, removed)) = file_change_counts(result) {
                    parts.push(format!("+{added} \u{2212}{removed} lines"));
                }
            } else {
                let count = tool_result_line_count(result);
                parts.push(format!("{count} {}", if count == 1 { "line" } else { "lines" }));
                parts.push(super::tool_card::format_bytes(result.len()));
            }
        }
        ToolStatus::Error => parts.push("failed".to_owned()),
        ToolStatus::Cancelled => parts.push("cancelled".to_owned()),
        ToolStatus::Running => {}
    }
    parts
}

fn str_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// One row `<dot> <head> <detail>  <metrics>` fitted to `width`: metrics are
/// dropped from the end (all but the first), then the detail is truncated,
/// then the head; the row never wraps.
fn push_fitted_row(
    lines: &mut Vec<Line<'_>>,
    dot: Span<'static>,
    head: &str,
    detail: &str,
    mut metrics: Vec<String>,
    width: u16,
    ascii: bool,
) {
    const SEP: &str = " \u{00B7} ";
    const GAP: &str = "  ";
    let width = usize::from(width);
    let dot_width = str_width(&dot.content);
    let metrics_width = |metrics: &[String]| {
        if metrics.is_empty() {
            0
        } else {
            metrics.iter().map(|metric| str_width(metric)).sum::<usize>()
                + str_width(SEP) * metrics.len().saturating_sub(1)
                + str_width(GAP)
        }
    };
    let needed = |metrics: &[String]| {
        dot_width
            .saturating_add(str_width(head))
            .saturating_add(if detail.is_empty() { 0 } else { 1 + str_width(detail) })
            .saturating_add(metrics_width(metrics))
    };
    while metrics.len() > 1 && needed(&metrics) > width {
        metrics.pop();
    }
    let metrics_text = if metrics.is_empty() {
        String::new()
    } else {
        format!("{GAP}{}", metrics.join(SEP))
    };
    let room = width.saturating_sub(dot_width).saturating_sub(str_width(&metrics_text));
    let head_text = truncate_chars_with_ellipsis(head, u16::try_from(room).unwrap_or(u16::MAX), ascii);
    let detail_room = room.saturating_sub(str_width(&head_text)).saturating_sub(1);
    let detail_text = if detail.is_empty() || detail_room == 0 {
        String::new()
    } else {
        format!(
            " {}",
            truncate_chars_with_ellipsis(detail, u16::try_from(detail_room).unwrap_or(u16::MAX), ascii)
        )
    };
    lines.push(Line::from(vec![
        dot,
        Span::raw(head_text),
        Span::styled(detail_text, Style::default().fg(Color::Gray)),
        Span::styled(metrics_text, Style::default().fg(Color::DarkGray)),
    ]));
}

fn push_single_call(lines: &mut Vec<Line<'_>>, call: &ToolCallView<'_>, last_of_turn: bool, width: u16, ascii: bool) {
    push_fitted_row(
        lines,
        dot_span(call.status, ascii),
        call.name,
        &argument_summary(call, ascii),
        call_metrics(call),
        width,
        ascii,
    );
    match call.status {
        ToolStatus::Error | ToolStatus::Cancelled => {
            let text = call.result.unwrap_or("");
            let body: Vec<&str> = text.lines().filter(|line| !is_wrapper_line(line)).collect();
            push_preview_rows(lines, &body, Style::default().fg(status_style::FAILURE), width, ascii);
        }
        ToolStatus::Done if last_of_turn => push_output_preview(lines, call, width, ascii),
        ToolStatus::Done | ToolStatus::Running => {}
    }
}

fn push_group_row(lines: &mut Vec<Line<'_>>, group: &[ToolCallView<'_>], width: u16, ascii: bool) {
    let Some(last) = group.last() else {
        return;
    };
    let total_ms: u64 = group.iter().filter_map(|call| call.elapsed_ms).sum();
    let head = format!("{} \u{00D7}{}", last.name, group.len());
    let detail = format!("\u{00B7} last: {}", argument_summary(last, ascii));
    let metrics = if total_ms > 0 {
        vec![format_tool_duration(total_ms)]
    } else {
        Vec::new()
    };
    push_fitted_row(
        lines,
        dot_span(last.status, ascii),
        &head,
        &detail,
        metrics,
        width,
        ascii,
    );
}

/// Whether an output line is process bookkeeping rather than output.
fn is_wrapper_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed,
            "{" | "}"
                | "["
                | "]"
                | "Output:"
                | "stdout:"
                | "stderr:"
                | "Process started: true"
                | "Output complete: true"
        )
    {
        return true;
    }
    trimmed == "Process exited with code 0"
}

/// The last call's output preview: real output lines only. File tools show
/// their change summary on the row instead.
fn push_output_preview(lines: &mut Vec<Line<'_>>, call: &ToolCallView<'_>, width: u16, ascii: bool) {
    if is_file_change_tool(call.name) {
        return;
    }
    let body: Vec<&str> = call
        .result
        .unwrap_or("")
        .lines()
        .filter(|line| !is_wrapper_line(line))
        .collect();
    push_preview_rows(lines, &body, Style::default().fg(Color::DarkGray), width, ascii);
}

fn push_preview_rows(lines: &mut Vec<Line<'_>>, body: &[&str], style: Style, width: u16, ascii: bool) {
    if body.is_empty() {
        return;
    }
    let pipe = if ascii { "| " } else { "\u{2502} " };
    let prefix = format!("{PREVIEW_INDENT}{pipe}");
    let room = u16::try_from(usize::from(width).saturating_sub(str_width(&prefix))).unwrap_or(u16::MAX);
    for text in body.iter().take(PREVIEW_MAX_LINES) {
        lines.push(Line::from(vec![
            Span::styled(prefix.clone(), Style::default().fg(Color::DarkGray)),
            Span::styled(truncate_chars_with_ellipsis(text.trim_end(), room, ascii), style),
        ]));
    }
    let hidden = body.len().saturating_sub(PREVIEW_MAX_LINES);
    if hidden > 0 {
        let ellipsis = if ascii { "..." } else { "\u{2026}" };
        lines.push(Line::from(Span::styled(
            format!(
                "{PREVIEW_INDENT}{ellipsis} +{hidden} {}",
                if hidden == 1 { "line" } else { "lines" }
            ),
            Style::default().fg(Color::DarkGray),
        )));
    }
}
