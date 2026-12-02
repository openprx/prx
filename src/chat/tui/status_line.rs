//! The single status line under the input box.
//!
//! `mode:<m> auth:<level> · ctx:<n>% · <k> background tasks · Ctrl+G to manage
//! · [queue] · <provider/model> · <tokens> tok · $<cost>`
//!
//! The line never wraps. When it does not fit, segments are dropped in a fixed
//! order (cost, then tokens, then model); mode/auth, ctx, the background
//! segment and the queue stay, and are truncated with an ellipsis only as a
//! last resort.

use super::layout::BottomChromeView;
use super::render_chrome::{render_main_queue_status, render_permission_status, truncate_chars_with_ellipsis};
use super::status_style;
use crate::chat::session::MainSessionTokenUsageSummary;
use crate::chat::sessions::model::ManagedKind;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

/// The key that opens the session switcher; the line's manage hint names it.
/// Down on an empty input already scrolls the transcript, so it is not bound.
pub(super) const MANAGE_KEY: &str = "Ctrl+G";

/// Context use from this percentage on is shown in the attention colour.
const CTX_ATTENTION_PCT: u64 = 85;

/// Base colour of the line.
const BASE: Color = Color::Gray;

/// Which segments may go when the line is too narrow, in drop order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drop {
    /// Never dropped: mode/auth, ctx, background tasks, queue.
    Never,
    /// Dropped third.
    Model,
    /// Dropped second.
    Tokens,
    /// Dropped first.
    Cost,
}

struct Segment {
    text: String,
    color: Color,
    drop: Drop,
}

impl Segment {
    fn new(text: impl Into<String>, color: Color, drop: Drop) -> Self {
        Self {
            text: text.into(),
            color,
            drop,
        }
    }
}

/// Live background work of this chat: the sessions the Ctrl+G list (and
/// `/sessions`) shows as running (agent, shell and PTY sessions, including
/// those a background agent started), plus MCP tasks still being watched.
/// Scheduled jobs are not counted. One number at every width.
pub(super) fn background_task_count<V: BottomChromeView + ?Sized>(state: &V) -> usize {
    let sessions = state
        .sessions_entries()
        .iter()
        .filter(|entry| {
            [ManagedKind::Agent, ManagedKind::Shell, ManagedKind::Pty]
                .iter()
                .any(|kind| entry.kind == kind.as_str())
                && entry.status == "running"
        })
        .count();
    sessions.saturating_add(state.mcp_background_tasks())
}

/// `ctx:<n>%`: the current context estimate over the session's effective
/// window, rounded up and capped at 100; `ctx:-` before the first estimate.
fn ctx_segment(used: Option<usize>, window: Option<usize>) -> Segment {
    let pct = window
        .and_then(|window| u64::try_from(window).ok())
        .map(|window| window.max(1))
        .zip(used.and_then(|used| u64::try_from(used).ok()))
        .map(|(window, used)| {
            used.saturating_mul(100)
                .saturating_add(window.saturating_sub(1))
                .saturating_div(window)
                .min(100)
        });
    match pct {
        Some(pct) => Segment::new(
            format!("ctx:{pct}%"),
            if pct >= CTX_ATTENTION_PCT {
                status_style::ATTENTION
            } else {
                BASE
            },
            Drop::Never,
        ),
        None => Segment::new("ctx:-", BASE, Drop::Never),
    }
}

/// Token and cost segments of a usage summary.
fn usage_segments(summary: Option<MainSessionTokenUsageSummary>) -> [Segment; 2] {
    let Some(summary) = summary.filter(|summary| summary.has_usage()) else {
        return [
            Segment::new("0 tok", BASE, Drop::Tokens),
            Segment::new("$0.0000", BASE, Drop::Cost),
        ];
    };
    let prefix = if summary.has_estimates() { "~" } else { "" };
    let tokens = format!(
        "{prefix}{} tok",
        crate::chat::session::format_token_count_compact(summary.total_tokens)
    );
    let cost = if summary.cost_is_unknown() && summary.subscription_requests == 0 {
        "cost unknown".to_owned()
    } else {
        crate::chat::session::format_session_cost(summary)
    };
    [
        Segment::new(tokens, BASE, Drop::Tokens),
        Segment::new(cost, BASE, Drop::Cost),
    ]
}

fn status_segments<V: BottomChromeView + ?Sized>(state: &V) -> Vec<Segment> {
    let mut segments = vec![Segment::new(
        render_permission_status(state.chat_mode(), state.autonomy_level()),
        BASE,
        Drop::Never,
    )];
    let child_view = state.active_session_view().filter(|view| view.kind == "agent");
    if child_view.is_none() {
        segments.push(ctx_segment(state.context_used_tokens(), state.context_window_tokens()));
    }
    let background = background_task_count(state);
    if background > 0 {
        let noun = if background == 1 { "task" } else { "tasks" };
        segments.push(Segment::new(
            format!("{background} background {noun}"),
            status_style::ACTIVE,
            Drop::Never,
        ));
        segments.push(Segment::new(format!("{MANAGE_KEY} to manage"), BASE, Drop::Never));
    }
    if let Some(queue) = render_main_queue_status(state.main_queue_status()) {
        segments.push(Segment::new(queue, status_style::ATTENTION, Drop::Never));
    }
    if let Some(view) = child_view {
        segments.push(Segment::new(
            format!("child #{} {}", view.seq, view.title),
            BASE,
            Drop::Model,
        ));
        let usage = state
            .sessions_entries()
            .iter()
            .find(|entry| entry.seq == view.seq)
            .and_then(crate::chat::sessions::SwitcherEntry::token_usage_summary);
        segments.extend(usage_segments(usage));
    } else {
        segments.push(Segment::new(
            format!(
                "{}/{}",
                crate::providers::redact_endpoint_userinfo(state.provider()),
                state.model()
            ),
            BASE,
            Drop::Model,
        ));
        segments.extend(usage_segments(Some(state.token_usage_summary())));
    }
    segments
}

const fn separator(ascii: bool) -> &'static str {
    if ascii { " | " } else { " \u{00B7} " }
}

fn joined_width(segments: &[Segment], sep: &str) -> usize {
    let text: usize = segments
        .iter()
        .map(|segment| UnicodeWidthStr::width(segment.text.as_str()))
        .sum();
    let seps = segments
        .len()
        .saturating_sub(1)
        .saturating_mul(UnicodeWidthStr::width(sep));
    // One leading space pads the line off the left edge.
    text.saturating_add(seps).saturating_add(1)
}

/// The segments that fit `width`, after dropping cost, tokens and model in
/// that order as needed.
fn fitted_segments<V: BottomChromeView + ?Sized>(state: &V, width: u16) -> Vec<Segment> {
    let sep = separator(state.ascii_fallback());
    let mut segments = status_segments(state);
    for drop in [Drop::Cost, Drop::Tokens, Drop::Model] {
        if joined_width(&segments, sep) <= usize::from(width) {
            break;
        }
        segments.retain(|segment| segment.drop != drop);
    }
    segments
}

/// Plain text of the status line at `width` (never wider than `width`).
pub(super) fn render_status_bar_text<V: BottomChromeView + ?Sized>(state: &V, width: u16) -> String {
    let sep = separator(state.ascii_fallback());
    let segments = fitted_segments(state, width);
    let text = format!(
        " {}",
        segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect::<Vec<_>>()
            .join(sep)
    );
    truncate_chars_with_ellipsis(&text, width, state.ascii_fallback())
}

/// The status line with per-segment colours.
pub(super) fn render_status_bar_line<V: BottomChromeView + ?Sized>(state: &V, width: u16) -> Line<'static> {
    let sep = separator(state.ascii_fallback());
    let segments = fitted_segments(state, width);
    if joined_width(&segments, sep) > usize::from(width) {
        // Last resort: the kept segments alone are too wide; one truncated span.
        return Line::from(Span::styled(
            render_status_bar_text(state, width),
            Style::default().fg(BASE),
        ));
    }
    let mut spans = vec![Span::styled(" ", Style::default().fg(BASE))];
    for (idx, segment) in segments.into_iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled(sep, Style::default().fg(Color::DarkGray)));
        }
        spans.push(Span::styled(segment.text, Style::default().fg(segment.color)));
    }
    Line::from(spans)
}

pub(super) fn render_status_line<V: BottomChromeView + ?Sized>(frame: &mut Frame, area: Rect, state: &V) {
    frame.render_widget(Paragraph::new(render_status_bar_line(state, area.width)), area);
}
