//! Collapsible Turn Process blocks for the fullscreen TUI transcript.
//!
//! Groups contiguous execution steps (`Reasoning`, `ToolResult`, `Retry`) of a
//! turn into a single collapsed-by-default block above the assistant response
//! (mirroring the Web Console's `TurnProcess.tsx`), with click-to-expand hit
//! metadata on the block header and nested reasoning/tool rows.

use super::activity::{ToolCategory, TurnActivity, classify_tool, extract_tool_target, turn_activity};
use super::layout::BottomChromeView;
use super::render_chrome::{
    current_animation_tick, format_turn_duration, spinner_frame_for_tick, truncate_chars_with_ellipsis, turn_elapsed_ms,
};
use super::status_style;
use super::tool_card::{
    build_tool_args_preview, estimate_reasoning_tokens, reasoning_card_glyphs, tool_result_rendered_diff_body_lines,
};
use super::tool_rows::{body_lines, file_change_counts, format_tool_duration};
use super::{ARGS_PREVIEW_ELLIPSIS, ARGS_PREVIEW_ELLIPSIS_ASCII, ARGS_PREVIEW_MAX_CHARS, ConversationLine, ToolStatus};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// Maximum output rows shown inside an individually expanded tool card.
const EXPANDED_TOOL_MAX_LINES: usize = 40;

/// Maximum characters shown for a live reasoning preview inside an expanded live process block.
const EXPANDED_LIVE_REASONING_PREVIEW_MAX_CHARS: usize = 96;

/// Target identified by a mouse click on a rendered transcript row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldableHit {
    /// Clicked the header row of a Turn Process block anchored at `anchor_idx`.
    ProcessBlock { anchor_idx: usize },
    /// Clicked a nested `ConversationLine::ToolResult` row at `conversation_lines[line_idx]`.
    ToolCard { line_idx: usize },
    /// Clicked a nested `ConversationLine::Reasoning` row at `conversation_lines[line_idx]`.
    ReasoningCard { line_idx: usize },
}

/// One rendered transcript line paired with its optional interactive click target.
pub(super) struct TaggedTranscriptLine<'a> {
    pub(super) line: Line<'a>,
    pub(super) hit: Option<FoldableHit>,
}

impl<'a> TaggedTranscriptLine<'a> {
    pub(super) const fn plain(line: Line<'a>) -> Self {
        Self { line, hit: None }
    }

    pub(super) const fn interactive(line: Line<'a>, hit: FoldableHit) -> Self {
        Self { line, hit: Some(hit) }
    }
}

/// One step inside a [`ProcessBlock`], retaining its authoritative index in `conversation_lines`.
pub(super) struct ProcessStep<'a> {
    pub(super) line_idx: usize,
    pub(super) line: &'a ConversationLine,
}

/// A contiguous run of turn execution steps (`Reasoning`, `ToolResult`, `Retry`).
pub(super) struct ProcessBlock<'a> {
    /// Index of the first step in `conversation_lines`, or `conversation_lines.len()`
    /// for a live turn that has not appended any step lines yet.
    pub(super) anchor_idx: usize,
    pub(super) steps: Vec<ProcessStep<'a>>,
    pub(super) is_live: bool,
}

/// Returns whether `line` is a process step that belongs inside a Turn Process block.
#[must_use]
pub(crate) const fn is_process_step(line: &ConversationLine) -> bool {
    matches!(
        line,
        ConversationLine::Reasoning { .. } | ConversationLine::ToolResult { .. } | ConversationLine::Retry { .. }
    )
}

/// Returns the anchor index of the most recent Turn Process block for `Tab` toggling.
///
/// When a turn is actively streaming and has no trailing persisted process steps yet,
/// returns `Some(conversation.len())` (the live-only block anchor).
#[must_use]
pub(crate) fn latest_process_block_anchor(conversation: &[ConversationLine], has_live_draft: bool) -> Option<usize> {
    let mut last_step_end: Option<usize> = None;
    let mut seen_non_step_after_end = false;
    for (idx, line) in conversation.iter().enumerate().rev() {
        if super::render_conversation::is_skipped_primary_line(line) {
            continue;
        }
        if is_process_step(line) {
            last_step_end = Some(idx);
            break;
        }
        seen_non_step_after_end = true;
    }

    if has_live_draft && (last_step_end.is_none() || seen_non_step_after_end) {
        return Some(conversation.len());
    }

    let end_idx = last_step_end?;
    let mut anchor = end_idx;
    for idx in (0..end_idx).rev() {
        let Some(line) = conversation.get(idx) else {
            break;
        };
        if super::render_conversation::is_skipped_primary_line(line) {
            continue;
        }
        if is_process_step(line) {
            anchor = idx;
        } else {
            break;
        }
    }
    Some(anchor)
}

/// Format a compact single-line provider retry step for both expanded Turn Process
/// blocks and the `Ctrl+O` full transcript view.
#[must_use]
pub(super) fn format_retry_step_line(attempt: u32, label: &str, wait_ms: u64, ascii: bool) -> String {
    let icon = if ascii { "*" } else { "\u{21BB}" };
    let head = if attempt > 0 {
        format!("{icon} Retry #{attempt}")
    } else {
        format!("{icon} Retry")
    };
    if wait_ms > 0 {
        format!("{head} ({label}, waited {})", format_tool_duration(wait_ms))
    } else {
        format!("{head} ({label})")
    }
}

/// Summary data computed for a settled Turn Process block.
struct SettledSummary {
    text: String,
    failed_count: usize,
    cancelled_count: usize,
    total_elapsed_ms: Option<u64>,
}

fn format_category_breakdown(steps: &[ProcessStep<'_>], ascii: bool) -> String {
    let mut counts: Vec<(ToolCategory, usize)> = Vec::new();
    for step in steps {
        if let ConversationLine::ToolResult { tool_name, .. } = step.line {
            let category = classify_tool(tool_name);
            if let Some((_, count)) = counts.iter_mut().find(|(cat, _)| *cat == category) {
                *count = count.saturating_add(1);
            } else {
                counts.push((category, 1));
            }
        }
    }
    let times = if ascii { "x" } else { "\u{00D7}" };
    counts
        .into_iter()
        .map(|(cat, count)| {
            if count > 1 {
                format!("{} {times}{count}", cat.summary_label())
            } else {
                cat.summary_label().to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn settled_process_summary(steps: &[ProcessStep<'_>], ascii: bool) -> SettledSummary {
    let sep = if ascii { " | " } else { " \u{00B7} " };
    let mut reasoning_chars = 0usize;
    let mut has_reasoning = false;
    let mut retries = 0usize;
    let mut tool_count = 0usize;
    let mut failed_count = 0usize;
    let mut cancelled_count = 0usize;
    let mut elapsed_sum = 0u64;
    let mut any_elapsed = false;

    for step in steps {
        match step.line {
            ConversationLine::Reasoning { char_count, .. } => {
                has_reasoning = true;
                reasoning_chars = reasoning_chars.saturating_add(*char_count);
            }
            ConversationLine::Retry { .. } => {
                retries = retries.saturating_add(1);
            }
            ConversationLine::ToolResult { status, elapsed_ms, .. } => {
                tool_count = tool_count.saturating_add(1);
                match status {
                    ToolStatus::Error => failed_count = failed_count.saturating_add(1),
                    ToolStatus::Cancelled => cancelled_count = cancelled_count.saturating_add(1),
                    ToolStatus::Running | ToolStatus::Done => {}
                }
                if let Some(ms) = elapsed_ms {
                    elapsed_sum = elapsed_sum.saturating_add(*ms);
                    any_elapsed = true;
                }
            }
            _ => {}
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if retries > 0 {
        parts.push(if retries == 1 {
            "1 retry".to_owned()
        } else {
            format!("{retries} retries")
        });
    }
    if has_reasoning && tool_count > 0 {
        let cats = format_category_breakdown(steps, ascii);
        let noun = if tool_count == 1 { "tool" } else { "tools" };
        parts.push("Thought".to_owned());
        parts.push(format!("{tool_count} {noun} ({cats})"));
    } else if has_reasoning {
        let tokens = estimate_reasoning_tokens(reasoning_chars);
        parts.push(format!("Thought (~{tokens} tok)"));
    } else if tool_count > 0 {
        let cats = format_category_breakdown(steps, ascii);
        let noun = if tool_count == 1 { "tool" } else { "tools" };
        parts.push(format!("Ran {tool_count} {noun} ({cats})"));
    }

    let text = if parts.is_empty() {
        "Process".to_owned()
    } else {
        parts.join(sep)
    };

    SettledSummary {
        text,
        failed_count,
        cancelled_count,
        total_elapsed_ms: any_elapsed.then_some(elapsed_sum),
    }
}

fn live_step_summary(steps: &[ProcessStep<'_>], ascii: bool) -> Option<String> {
    let sep = if ascii { " | " } else { " \u{00B7} " };
    let mut retries = 0usize;
    let mut tool_count = 0usize;
    let mut failed_count = 0usize;

    for step in steps {
        match step.line {
            ConversationLine::Retry { .. } => retries = retries.saturating_add(1),
            ConversationLine::ToolResult { status, .. } => {
                tool_count = tool_count.saturating_add(1);
                if matches!(status, ToolStatus::Error) {
                    failed_count = failed_count.saturating_add(1);
                }
            }
            _ => {}
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if retries > 0 {
        parts.push(if retries == 1 {
            "1 retry".to_owned()
        } else {
            format!("{retries} retries")
        });
    }
    if tool_count > 0 {
        let noun = if tool_count == 1 { "tool" } else { "tools" };
        parts.push(format!("{tool_count} {noun}"));
    }
    if failed_count > 0 {
        parts.push(format!("{failed_count} failed"));
    }
    if parts.is_empty() { None } else { Some(parts.join(sep)) }
}

/// Push a single collapsed or expanded Turn Process block into `out`.
pub(super) fn push_process_block_lines<'a, V: BottomChromeView + ?Sized>(
    out: &mut Vec<TaggedTranscriptLine<'a>>,
    block: &ProcessBlock<'a>,
    state: &'a V,
    width: u16,
) {
    let ascii = state.ascii_fallback();
    let expanded = state.is_process_block_expanded(block.anchor_idx);
    let (folded_icon, expanded_icon) = reasoning_card_glyphs(ascii);
    let chevron = if expanded { expanded_icon } else { folded_icon };
    let sep = if ascii { " | " } else { " \u{00B7} " };
    let header_hit = FoldableHit::ProcessBlock {
        anchor_idx: block.anchor_idx,
    };

    if block.is_live {
        let activity = turn_activity(state);
        let spinner = spinner_frame_for_tick(ascii, current_animation_tick());
        let mut detail_parts: Vec<String> = Vec::new();
        if let Some(step_summary) = live_step_summary(&block.steps, ascii) {
            detail_parts.push(step_summary);
        } else if matches!(activity, TurnActivity::Thinking)
            && let Some(draft) = state.streaming()
            && draft.reasoning_chars > 0
        {
            detail_parts.push(format!("~{} tok", estimate_reasoning_tokens(draft.reasoning_chars)));
        }
        if let Some(started_at_ms) = state.active_turn_started_at_ms() {
            detail_parts.push(format_turn_duration(turn_elapsed_ms(started_at_ms)));
        }
        detail_parts.push(crate::i18n::tr("chat.activity.esc_interrupt"));
        let detail = detail_parts.join(sep);

        let header = Line::from(vec![
            Span::styled(format!("{chevron} "), Style::default().fg(status_style::context())),
            Span::styled(format!("{spinner} "), Style::default().fg(status_style::active())),
            Span::styled(
                activity.label(ascii),
                Style::default().fg(status_style::active()).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{sep}{detail}"), Style::default().fg(status_style::context())),
        ]);
        out.push(TaggedTranscriptLine::interactive(header, header_hit));
    } else {
        let summary = settled_process_summary(&block.steps, ascii);
        let mut spans = vec![
            Span::styled(format!("{chevron} "), Style::default().fg(status_style::context())),
            Span::styled(summary.text, Style::default().fg(Color::DarkGray)),
        ];
        if summary.failed_count > 0 {
            spans.push(Span::styled(sep, Style::default().fg(status_style::context())));
            spans.push(Span::styled(
                format!("{} failed", summary.failed_count),
                Style::default().fg(status_style::failure()),
            ));
        }
        if summary.cancelled_count > 0 {
            spans.push(Span::styled(sep, Style::default().fg(status_style::context())));
            spans.push(Span::styled(
                format!("{} cancelled", summary.cancelled_count),
                Style::default().fg(status_style::attention()),
            ));
        }
        if let Some(total_ms) = summary.total_elapsed_ms {
            spans.push(Span::styled(
                format!("{sep}{}", format_tool_duration(total_ms)),
                Style::default().fg(status_style::context()),
            ));
        }
        out.push(TaggedTranscriptLine::interactive(Line::from(spans), header_hit));
    }

    if !expanded {
        if block.is_live {
            out.push(TaggedTranscriptLine::plain(Line::from("")));
        }
        return;
    }

    let gutter = if ascii { "  | " } else { "  \u{2502} " };
    let gutter_style = Style::default().fg(Color::DarkGray);
    let mut has_persisted_reasoning = false;

    for step in &block.steps {
        match step.line {
            ConversationLine::Reasoning {
                content,
                char_count,
                folded,
            } => {
                has_persisted_reasoning = true;
                push_nested_reasoning_step(out, step.line_idx, content, *char_count, *folded, gutter, ascii);
            }
            ConversationLine::ToolResult {
                tool_name,
                args_preview,
                args_full,
                result,
                status,
                elapsed_ms,
                folded,
                ..
            } => {
                push_nested_tool_step(
                    out,
                    NestedToolStep {
                        line_idx: step.line_idx,
                        tool_name,
                        args_preview,
                        args_full,
                        result: result
                            .as_deref()
                            .filter(|text| !super::render_conversation::is_spawn_boilerplate_text(text)),
                        status: *status,
                        elapsed_ms: *elapsed_ms,
                        folded: *folded,
                    },
                    gutter,
                    width,
                    ascii,
                );
            }
            ConversationLine::Retry {
                attempt,
                label,
                wait_ms,
                ..
            } => {
                let text = format_retry_step_line(*attempt, label, *wait_ms, ascii);
                out.push(TaggedTranscriptLine::plain(Line::from(vec![
                    Span::styled(gutter, gutter_style),
                    Span::styled(text, Style::default().fg(status_style::attention())),
                ])));
            }
            _ => {}
        }
    }

    if block.is_live
        && !has_persisted_reasoning
        && let Some(draft) = state.streaming()
        && draft.reasoning_chars > 0
    {
        let tokens = estimate_reasoning_tokens(draft.reasoning_chars);
        let mark = if ascii { "*" } else { "\u{2234}" };
        let dim_italic = Style::default().fg(Color::DarkGray).add_modifier(Modifier::ITALIC);
        out.push(TaggedTranscriptLine::plain(Line::from(vec![
            Span::styled(gutter, gutter_style),
            Span::styled(format!("{mark} Thinking (~{tokens} tok)"), dim_italic),
        ])));
        if let Some(preview) = draft.reasoning_preview() {
            let clipped = crate::util::truncate_with_ellipsis(&preview, EXPANDED_LIVE_REASONING_PREVIEW_MAX_CHARS);
            out.push(TaggedTranscriptLine::plain(Line::from(vec![
                Span::styled(gutter, gutter_style),
                Span::styled(format!("  {clipped}"), dim_italic),
            ])));
        }
    }

    if block.is_live {
        out.push(TaggedTranscriptLine::plain(Line::from("")));
    }
}

fn push_nested_reasoning_step<'a>(
    out: &mut Vec<TaggedTranscriptLine<'a>>,
    line_idx: usize,
    content: &'a str,
    char_count: usize,
    folded: bool,
    gutter: &'static str,
    ascii: bool,
) {
    let (folded_icon, expanded_icon) = reasoning_card_glyphs(ascii);
    let icon = if folded { folded_icon } else { expanded_icon };
    let tokens = estimate_reasoning_tokens(char_count);
    let gutter_style = Style::default().fg(Color::DarkGray);
    let style = Style::default().fg(Color::DarkGray).add_modifier(Modifier::ITALIC);

    out.push(TaggedTranscriptLine::interactive(
        Line::from(vec![
            Span::styled(gutter, gutter_style),
            Span::styled(format!("{icon} Thought (~{tokens} tok)"), style),
        ]),
        FoldableHit::ReasoningCard { line_idx },
    ));

    if !folded {
        for body_line in content.lines() {
            out.push(TaggedTranscriptLine::plain(Line::from(vec![
                Span::styled(gutter, gutter_style),
                Span::styled(format!("  {body_line}"), style),
            ])));
        }
    }
}

struct NestedToolStep<'a> {
    line_idx: usize,
    tool_name: &'a str,
    args_preview: &'a str,
    args_full: &'a str,
    result: Option<&'a str>,
    status: ToolStatus,
    elapsed_ms: Option<u64>,
    folded: bool,
}

fn nested_tool_status_glyph(status: ToolStatus, ascii: bool) -> (&'static str, Color) {
    match status {
        ToolStatus::Done => (if ascii { "o" } else { "\u{25CF}" }, status_style::success()),
        ToolStatus::Error => (if ascii { "x" } else { "\u{2717}" }, status_style::failure()),
        ToolStatus::Cancelled => ("!", status_style::attention()),
        ToolStatus::Running => (
            spinner_frame_for_tick(ascii, current_animation_tick()),
            status_style::active(),
        ),
    }
}

fn push_nested_tool_step<'a>(
    out: &mut Vec<TaggedTranscriptLine<'a>>,
    step: NestedToolStep<'a>,
    gutter: &'static str,
    width: u16,
    ascii: bool,
) {
    let (folded_icon, expanded_icon) = reasoning_card_glyphs(ascii);
    let icon = if step.folded { folded_icon } else { expanded_icon };
    let (glyph, glyph_color) = nested_tool_status_glyph(step.status, ascii);
    let sep = if ascii { " | " } else { " \u{00B7} " };
    let gutter_style = Style::default().fg(Color::DarkGray);

    let target = extract_tool_target(step.tool_name, step.args_full, ascii).unwrap_or_else(|| {
        let ellipsis = if ascii {
            ARGS_PREVIEW_ELLIPSIS_ASCII
        } else {
            ARGS_PREVIEW_ELLIPSIS
        };
        let summary = build_tool_args_preview(step.tool_name, step.args_full, ARGS_PREVIEW_MAX_CHARS, ellipsis);
        if summary.is_empty() {
            step.args_preview.to_owned()
        } else {
            summary
        }
    });

    let mut metrics: Vec<String> = Vec::new();
    match step.status {
        ToolStatus::Running => metrics.push("running".to_owned()),
        ToolStatus::Error => metrics.push("failed".to_owned()),
        ToolStatus::Cancelled => metrics.push("cancelled".to_owned()),
        ToolStatus::Done => {
            if matches!(step.tool_name, "file_write" | "file_edit")
                && let Some((added, removed)) = step.result.and_then(file_change_counts)
            {
                if added > 0 || removed > 0 {
                    metrics.push(format!("+{added} -{removed}"));
                }
            }
        }
    }
    if let Some(ms) = step.elapsed_ms {
        metrics.push(format_tool_duration(ms));
    }
    let metrics_text = if metrics.is_empty() {
        String::new()
    } else {
        format!("  {}", metrics.join(sep))
    };

    let prefix_text = format!("{icon} ");
    let glyph_text = format!("{glyph} ");
    let fixed_width = UnicodeWidthStr::width(gutter)
        .saturating_add(UnicodeWidthStr::width(prefix_text.as_str()))
        .saturating_add(UnicodeWidthStr::width(glyph_text.as_str()))
        .saturating_add(UnicodeWidthStr::width(step.tool_name))
        .saturating_add(UnicodeWidthStr::width(metrics_text.as_str()));
    let target_room = usize::from(width).saturating_sub(fixed_width).saturating_sub(1);
    let target_text = if target.is_empty() || target_room == 0 {
        String::new()
    } else {
        format!(
            " {}",
            truncate_chars_with_ellipsis(&target, u16::try_from(target_room).unwrap_or(u16::MAX), ascii)
        )
    };

    out.push(TaggedTranscriptLine::interactive(
        Line::from(vec![
            Span::styled(gutter, gutter_style),
            Span::styled(prefix_text, Style::default().fg(status_style::context())),
            Span::styled(glyph_text, Style::default().fg(glyph_color)),
            Span::raw(step.tool_name),
            Span::styled(target_text, Style::default().fg(Color::Gray)),
            Span::styled(metrics_text, Style::default().fg(Color::DarkGray)),
        ]),
        FoldableHit::ToolCard {
            line_idx: step.line_idx,
        },
    ));

    if step.folded {
        return;
    }

    let inner_gutter = if ascii { "  |   | " } else { "  \u{2502}   \u{2502} " };
    let body_style = Style::default().fg(Color::DarkGray);
    let args_trimmed = step.args_full.trim();
    if !args_trimmed.is_empty() && args_trimmed != "{}" {
        let ellipsis = if ascii {
            ARGS_PREVIEW_ELLIPSIS_ASCII
        } else {
            ARGS_PREVIEW_ELLIPSIS
        };
        let preview = build_tool_args_preview(step.tool_name, args_trimmed, ARGS_PREVIEW_MAX_CHARS, ellipsis);
        if !preview.is_empty() {
            out.push(TaggedTranscriptLine::plain(Line::from(vec![
                Span::styled(inner_gutter, gutter_style),
                Span::styled(format!("args: {preview}"), body_style),
            ])));
        }
    }

    let Some(result_text) = step.result else {
        return;
    };
    let rows: Vec<Line<'static>> = if matches!(step.tool_name, "file_write" | "file_edit")
        && let Some(diff) = tool_result_rendered_diff_body_lines(step.tool_name, result_text, body_style)
    {
        diff
    } else {
        body_lines(result_text, false)
            .into_iter()
            .map(|text| Line::from(Span::styled(text.trim_end().to_owned(), body_style)))
            .collect()
    };

    let total = rows.len();
    for row in rows.into_iter().take(EXPANDED_TOOL_MAX_LINES) {
        let mut spans = Vec::with_capacity(row.spans.len().saturating_add(1));
        spans.push(Span::styled(inner_gutter, gutter_style));
        spans.extend(row.spans);
        out.push(TaggedTranscriptLine::plain(Line::from(spans)));
    }
    let hidden = total.saturating_sub(EXPANDED_TOOL_MAX_LINES);
    if hidden > 0 {
        let ellipsis = if ascii { "..." } else { "\u{2026}" };
        let noun = if hidden == 1 { "line" } else { "lines" };
        out.push(TaggedTranscriptLine::plain(Line::from(vec![
            Span::styled(inner_gutter, gutter_style),
            Span::styled(format!("{ellipsis} +{hidden} {noun}"), body_style),
        ])));
    }
}
