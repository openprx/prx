//! Compact tool-call rows for the main transcript.
//!
//! Display only: nothing here changes what is stored or sent to the model.
//!
//! One grammar for every call: `<glyph> <name> <args>  <duration> · <metric>`,
//! separator ` · `. Glyphs carry the state without colour: `●` done, `✗`
//! failed, `!` cancelled, a spinner while running.
//! - Metrics: the duration, then the output line count (process wrapper
//!   lines excluded), `exit N` for a non-zero exit, the size only above
//!   10 kB; file write/edit calls show `+N −M lines`. Narrow rows drop
//!   metrics from the end; the duration stays; rows never wrap.
//! - Three or more consecutive finished calls of the same tool fold into one
//!   row `● name ×N  <total> total · last: <args>`. A failed call never joins
//!   a group; a running call may end one (the row then spins).
//! - Preview rows only for a failed call (its error text) and for the last
//!   call of a turn (its output without wrapper lines), at most three, then
//!   `… +N lines`.
//! - Expanded (`Ctrl+T` for all calls, `Tab` for the latest): the same header
//!   row with the output below it in a `│` gutter, wrapper lines removed.

use super::render_chrome::{current_animation_tick, spinner_frame_for_tick, truncate_chars_with_ellipsis};
use super::status_style;
use super::tool_card::{
    build_tool_args_preview, format_bytes, push_prefixed_tool_body_line, tool_result_rendered_diff_body_lines,
};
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

/// Argument summary length in the transcript viewer (effectively whole).
const ARGS_FULL_MAX_CHARS: usize = 10_000;

/// Output rows of an expanded call before `… +N lines`.
const EXPANDED_MAX_LINES: usize = 40;

/// Results above this size show it on the row.
const SIZE_SHOWN_ABOVE_BYTES: usize = 10_000;

/// Whether `Ctrl+T` expanded tool output is on (the status line names it).
pub(super) fn tool_output_expanded_now() -> bool {
    tool_output_expanded()
}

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
            push_expanded_call(lines, call, width, ascii);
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
                        push_expanded_call(lines, call, width, ascii);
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

/// The header row with the call's output below it in a gutter (file tools:
/// their diff), wrapper lines removed, at most 40 rows.
fn push_expanded_call(lines: &mut Vec<Line<'_>>, call: &ToolCallView<'_>, width: u16, ascii: bool) {
    push_call_row(lines, call, width, ascii);
    let gutter = format!("{PREVIEW_INDENT}{}", if ascii { "| " } else { "\u{2502} " });
    let style = Style::default().fg(Color::DarkGray);
    let result = call.result.unwrap_or("");
    let rows: Vec<Line<'static>> = if is_file_change_tool(call.name)
        && let Some(diff) = tool_result_rendered_diff_body_lines(call.name, result, style)
    {
        diff
    } else {
        body_lines(result, false)
            .into_iter()
            .map(|text| Line::from(Span::styled(text.trim_end().to_owned(), style)))
            .collect()
    };
    let total = rows.len();
    for row in rows.into_iter().take(EXPANDED_MAX_LINES) {
        push_prefixed_tool_body_line(lines, gutter.clone(), row, style);
    }
    let hidden = total.saturating_sub(EXPANDED_MAX_LINES);
    if hidden > 0 {
        let ellipsis = if ascii { "..." } else { "\u{2026}" };
        let count = hidden.to_string();
        let key = if hidden == 1 {
            "chat.tool.more_lines_full_one"
        } else {
            "chat.tool.more_lines_full_other"
        };
        lines.push(Line::from(Span::styled(
            crate::i18n::tr_args(
                key,
                &[("indent", PREVIEW_INDENT), ("ellipsis", ellipsis), ("count", &count)],
            ),
            style,
        )));
    }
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

fn status_dot(status: ToolStatus, ascii: bool) -> (&'static str, Color) {
    match status {
        ToolStatus::Done => (if ascii { "o" } else { "\u{25CF}" }, status_style::success()),
        ToolStatus::Error => (if ascii { "x" } else { "\u{2717}" }, status_style::failure()),
        ToolStatus::Cancelled => ("!", status_style::attention()),
        ToolStatus::Running => ("", status_style::active()),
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

/// `<1ms`, `12ms`, `340ms` below a second, then `1.2s`, `25.0s`, `1m07s`:
/// one duration format for every call row; never `0.0s`.
pub(crate) fn format_tool_duration(ms: u64) -> String {
    if ms == 0 {
        "<1ms".to_owned()
    } else if ms < 1_000 {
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

/// The exit code of a process result, when it is not zero.
fn nonzero_exit_code(result: &str) -> Option<&str> {
    result.lines().find_map(|line| {
        line.trim()
            .strip_prefix("Process exited with code ")
            .filter(|code| *code != "0")
    })
}

/// The output of a process result envelope (`Process exited with code N`,
/// `Process started: …`, `Output complete: …`, `stdout:`, `stderr:`,
/// optional `Diagnostics: …`), split into its parts.
struct ProcessOutput<'a> {
    stdout: Vec<&'a str>,
    stderr: Vec<&'a str>,
    diagnostic: Option<&'a str>,
}

/// Drop blank lines at both ends of a section.
fn trim_blank_ends(mut lines: Vec<&str>) -> Vec<&str> {
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let first_text = lines
        .iter()
        .position(|line| !line.trim().is_empty())
        .unwrap_or(lines.len());
    lines.split_off(first_text)
}

/// The parts of `result` when it is a process result envelope.
fn process_output(result: &str) -> Option<ProcessOutput<'_>> {
    let lines: Vec<&str> = result.lines().collect();
    if !lines.first()?.starts_with("Process ") {
        return None;
    }
    let is_header = |prefix: &str, line: &str| line.starts_with(prefix) && line.ends_with(':');
    let out_at = lines.iter().position(|line| is_header("stdout", line))?;
    let err_at = lines.iter().rposition(|line| is_header("stderr", line))?;
    let stdout = lines.get(out_at.saturating_add(1)..err_at)?.to_vec();
    let rest = lines.get(err_at.saturating_add(1)..)?;
    let diagnostic = rest.iter().copied().find(|line| line.starts_with("Diagnostics: "));
    let stderr: Vec<&str> = rest
        .iter()
        .copied()
        .filter(|line| !line.starts_with("Diagnostics: "))
        .collect();
    Some(ProcessOutput {
        stdout: trim_blank_ends(stdout),
        stderr: trim_blank_ends(stderr),
        diagnostic,
    })
}

/// The output lines of a result for counts and previews: a process
/// envelope's stdout then stderr; otherwise the lines without wrapper lines
/// and the exit line (shown on the row as `exit N`).
fn output_lines(result: &str) -> Vec<&str> {
    if let Some(output) = process_output(result) {
        let mut lines = output.stdout;
        lines.extend(output.stderr);
        return lines;
    }
    result
        .lines()
        .filter(|line| !is_wrapper_line(line) && !line.trim().starts_with("Process exited with code "))
        .collect()
}

/// The body of an expanded call or a transcript-viewer entry: a process
/// envelope as its stdout, then `stderr:` and its lines only when stderr has
/// any, then a diagnostic; nothing else of the envelope (the exit code is on
/// the row). Other results: `full` keeps every line (the viewer), otherwise
/// wrapper lines are removed.
pub(super) fn body_lines(result: &str, full: bool) -> Vec<&str> {
    if let Some(output) = process_output(result) {
        let mut lines = output.stdout;
        if !output.stderr.is_empty() {
            lines.push("stderr:");
            lines.extend(output.stderr);
        }
        lines.extend(output.diagnostic);
        return lines;
    }
    if full {
        result.lines().collect()
    } else {
        output_lines(result)
    }
}

/// `+N −M lines`, a zero side omitted.
fn change_summary(added: usize, removed: usize) -> String {
    match (added, removed) {
        (0, 0) => crate::i18n::tr("chat.tool.change_none"),
        (added, 0) => {
            let count = added.to_string();
            let key = if added == 1 {
                "chat.tool.change_added_one"
            } else {
                "chat.tool.change_added_other"
            };
            crate::i18n::tr_args(key, &[("added", &count)])
        }
        (0, removed) => {
            let count = removed.to_string();
            let key = if removed == 1 {
                "chat.tool.change_removed_one"
            } else {
                "chat.tool.change_removed_other"
            };
            crate::i18n::tr_args(key, &[("removed", &count)])
        }
        (added, removed) => {
            let added_str = added.to_string();
            let removed_str = removed.to_string();
            crate::i18n::tr_args(
                "chat.tool.change_both",
                &[("added", &added_str), ("removed", &removed_str)],
            )
        }
    }
}

/// Trailing metrics of a call, most important first: duration, then the
/// state word, the output line count (or a file tool's change summary), the
/// exit code and, above 10 kB, the size.
fn call_metrics(call: &ToolCallView<'_>) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(ms) = call.elapsed_ms {
        parts.push(format_tool_duration(ms));
    }
    let result = call.result.unwrap_or("");
    match call.status {
        ToolStatus::Done => {
            if is_file_change_tool(call.name) {
                if let Some((added, removed)) = file_change_counts(result) {
                    parts.push(change_summary(added, removed));
                }
            } else {
                let count = output_lines(result).len();
                let count_str = count.to_string();
                let key = if count == 1 {
                    "chat.tool.lines_one"
                } else {
                    "chat.tool.lines_other"
                };
                parts.push(crate::i18n::tr_args(key, &[("count", &count_str)]));
            }
        }
        ToolStatus::Error => parts.push(crate::i18n::tr("chat.tool.status_failed")),
        ToolStatus::Cancelled => parts.push(crate::i18n::tr("chat.tool.status_cancelled")),
        ToolStatus::Running => {}
    }
    if let Some(code) = nonzero_exit_code(result) {
        parts.push(crate::i18n::tr_args("chat.tool.exit_code", &[("code", code)]));
    }
    if matches!(call.status, ToolStatus::Done) && result.len() > SIZE_SHOWN_ABOVE_BYTES {
        parts.push(format_bytes(result.len()));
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

/// A call's row as plain text, unbounded, for the transcript viewer: the
/// same glyph, name and metrics as the main view, every argument as
/// key=value.
pub(super) fn call_row_text(call: &ToolCallView<'_>) -> String {
    let (dot, _) = status_dot(call.status, false);
    let glyph = if matches!(call.status, ToolStatus::Running) {
        "\u{2026}"
    } else {
        dot
    };
    let summary = build_tool_args_preview(call.name, call.args_full, ARGS_FULL_MAX_CHARS, ARGS_PREVIEW_ELLIPSIS);
    let metrics = call_metrics(call);
    if metrics.is_empty() {
        format!("{glyph} {} {summary}", call.name)
    } else {
        format!("{glyph} {} {summary}  {}", call.name, metrics.join(" \u{00B7} "))
    }
}

fn push_call_row(lines: &mut Vec<Line<'_>>, call: &ToolCallView<'_>, width: u16, ascii: bool) {
    push_fitted_row(
        lines,
        dot_span(call.status, ascii),
        call.name,
        &argument_summary(call, ascii),
        call_metrics(call),
        width,
        ascii,
    );
}

fn push_single_call(lines: &mut Vec<Line<'_>>, call: &ToolCallView<'_>, last_of_turn: bool, width: u16, ascii: bool) {
    push_call_row(lines, call, width, ascii);
    match call.status {
        ToolStatus::Error | ToolStatus::Cancelled => {
            let body = output_lines(call.result.unwrap_or(""));
            push_preview_rows(lines, &body, Style::default().fg(status_style::failure()), width, ascii);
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
    let mut metrics = Vec::new();
    if total_ms > 0 {
        let duration = format_tool_duration(total_ms);
        metrics.push(crate::i18n::tr_args(
            "chat.tool.group_total",
            &[("duration", &duration)],
        ));
    }
    let summary = argument_summary(last, ascii);
    metrics.push(crate::i18n::tr_args("chat.tool.group_last", &[("summary", &summary)]));
    push_fitted_row(lines, dot_span(last.status, ascii), &head, "", metrics, width, ascii);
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
    let body = output_lines(call.result.unwrap_or(""));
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
        let count = hidden.to_string();
        let key = if hidden == 1 {
            "chat.tool.more_lines_one"
        } else {
            "chat.tool.more_lines_other"
        };
        lines.push(Line::from(Span::styled(
            crate::i18n::tr_args(
                key,
                &[("indent", PREVIEW_INDENT), ("ellipsis", ellipsis), ("count", &count)],
            ),
            Style::default().fg(Color::DarkGray),
        )));
    }
}
