//! The single status line under the input box.
//!
//! `mode:<m> · <level> access · ctx:<n>% · <k> background tasks · Ctrl+G to
//! manage · [queue] · <provider/model> · <tokens> tok used · $<cost>`
//!
//! The line never wraps. When it does not fit, segments are dropped in a fixed
//! order (cost, then tokens, then model); mode/auth, ctx, the background
//! segment and the queue stay, and are truncated with an ellipsis only as a
//! last resort.

use super::layout::BottomChromeView;
use super::render_chrome::{render_main_queue_status, truncate_chars_with_ellipsis};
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
    /// Dropped first: the expanded tool output marker.
    Marker,
    /// Dropped third.
    Model,
    /// Dropped second.
    Tokens,
    /// Dropped first.
    Cost,
}

struct Segment {
    text: String,
    /// The text used once the line does not fit (the mode without its key).
    short: Option<String>,
    color: Color,
    drop: Drop,
    /// Width the segment is measured at when deciding what fits, so a
    /// segment whose text changes length (ctx) does not change the layout.
    reserved_width: usize,
}

impl Segment {
    fn new(text: impl Into<String>, color: Color, drop: Drop) -> Self {
        Self {
            text: text.into(),
            short: None,
            color,
            drop,
            reserved_width: 0,
        }
    }

    fn measured_width(&self) -> usize {
        UnicodeWidthStr::width(self.text.as_str()).max(self.reserved_width)
    }
}

/// The widest ctx segment; ctx is always measured at this width.
const CTX_WIDEST: &str = "ctx:100%";

/// The model is never elided below this many columns before the drop order
/// applies.
const MODEL_MIN_COLUMNS: usize = 12;

/// The autonomy level as a phrase (`auth:full` read as "authentication").
const fn access_label(level: crate::security::AutonomyLevel) -> &'static str {
    match level {
        crate::security::AutonomyLevel::ReadOnly => "read-only access",
        crate::security::AutonomyLevel::Supervised => "supervised access",
        crate::security::AutonomyLevel::Full => "full access",
    }
}

/// `head…tail` of `text` in at most `max` columns, keeping a `:variant`
/// suffix (`nemotron-3-u…:free`).
fn elide_middle(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let suffix: String = text
        .rfind(':')
        .and_then(|at| text.get(at..))
        .filter(|suffix| suffix.chars().count() <= max / 3)
        .unwrap_or("")
        .to_owned();
    let head_len = max.saturating_sub(1).saturating_sub(suffix.chars().count());
    let head: String = text.chars().take(head_len).collect();
    format!("{head}\u{2026}{suffix}")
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
/// `ctx:<n>%` once measured; before that `ctx:0%` for a new, empty session
/// and `ctx:\u{2013}` ("not measured yet") for a session that already holds
/// turns, such as one just resumed: its estimate needs the admitted turn's
/// effective window and tool reserve, which exist only once a turn starts.
fn ctx_segment(used: Option<usize>, window: Option<usize>, has_history: bool) -> Segment {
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
    let mut segment = pct.map_or_else(
        || Segment::new(if has_history { "ctx:\u{2013}" } else { "ctx:0%" }, BASE, Drop::Never),
        |pct| {
            let color = if pct >= CTX_ATTENTION_PCT {
                status_style::ATTENTION
            } else {
                BASE
            };
            Segment::new(format!("ctx:{pct}%"), color, Drop::Never)
        },
    );
    segment.reserved_width = UnicodeWidthStr::width(CTX_WIDEST);
    segment
}

/// Token and cost segments of a usage summary.
fn usage_segments(summary: Option<MainSessionTokenUsageSummary>) -> [Segment; 2] {
    let Some(summary) = summary.filter(|summary| summary.has_usage()) else {
        return [
            Segment::new("0 tok used", BASE, Drop::Tokens),
            Segment::new("$0.00", BASE, Drop::Cost),
        ];
    };
    let prefix = if summary.has_estimates() { "~" } else { "" };
    let tokens = format!(
        "{prefix}{} tok used",
        crate::chat::session::format_token_count_compact(summary.total_tokens)
    );
    let cost = if summary.cost_is_unknown() && summary.subscription_requests == 0 {
        "cost unknown".to_owned()
    } else if !summary.cost_is_unknown() && summary.subscription_requests == 0 {
        crate::chat::session::format_cost_usd_short(summary.known_cost_usd)
    } else {
        crate::chat::session::format_session_cost(summary)
    };
    [
        Segment::new(tokens, BASE, Drop::Tokens),
        Segment::new(cost, BASE, Drop::Cost),
    ]
}

fn status_segments<V: BottomChromeView + ?Sized>(state: &V) -> Vec<Segment> {
    let mut segments = vec![
        Segment {
            short: Some(state.chat_mode().label().to_owned()),
            ..Segment::new(format!("{} (Shift+Tab)", state.chat_mode().label()), BASE, Drop::Never)
        },
        Segment::new(access_label(state.autonomy_level()), BASE, Drop::Never),
    ];
    let child_view = state.active_session_view().filter(|view| view.kind == "agent");
    if child_view.is_none() {
        let has_history = state
            .conversation_lines()
            .iter()
            .any(|line| matches!(line, super::ConversationLine::User { .. }));
        segments.push(ctx_segment(
            state.context_used_tokens(),
            state.context_window_tokens(),
            has_history,
        ));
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
    if super::tool_rows::tool_output_expanded_now() {
        segments.push(Segment::new(
            "tools expanded (Ctrl+T)",
            status_style::ATTENTION,
            Drop::Marker,
        ));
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
    let text: usize = segments.iter().map(Segment::measured_width).sum();
    let seps = segments
        .len()
        .saturating_sub(1)
        .saturating_mul(UnicodeWidthStr::width(sep));
    // One leading space pads the line off the left edge.
    text.saturating_add(seps).saturating_add(1)
}

/// The segments that fit `width`: the model is shortened first (its last
/// path segment, then elided in the middle), and only then are cost, tokens
/// and model dropped in that order.
fn fitted_segments<V: BottomChromeView + ?Sized>(state: &V, width: u16) -> Vec<Segment> {
    let sep = separator(state.ascii_fallback());
    let width = usize::from(width);
    let mut segments = status_segments(state);
    if joined_width(&segments, sep) <= width {
        return segments;
    }
    for segment in &mut segments {
        if let Some(short) = segment.short.take() {
            segment.text = short;
        }
    }
    if joined_width(&segments, sep) <= width {
        return segments;
    }
    if let Some(model) = segments.iter_mut().find(|segment| segment.drop == Drop::Model) {
        let short = model.text.rsplit('/').next().unwrap_or(&model.text).to_owned();
        model.text = short;
    }
    let without_model = joined_width(&segments, sep).saturating_sub(
        segments
            .iter()
            .find(|segment| segment.drop == Drop::Model)
            .map_or(0, Segment::measured_width),
    );
    if let Some(model) = segments.iter_mut().find(|segment| segment.drop == Drop::Model) {
        let room = width.saturating_sub(without_model);
        model.text = elide_middle(&model.text, room.max(MODEL_MIN_COLUMNS));
    }
    for drop in [Drop::Marker, Drop::Cost, Drop::Tokens, Drop::Model] {
        if joined_width(&segments, sep) <= width {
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

/// While the transcript viewer (Ctrl+O) is open the line says how to move in
/// it and leave it.
const fn transcript_viewer_hint(ascii: bool) -> &'static str {
    if ascii {
        " Transcript | Up/Down PgUp/PgDn Home/End scroll | Esc to close"
    } else {
        " Transcript \u{00B7} \u{2191}/\u{2193} PgUp/PgDn Home/End scroll \u{00B7} Esc to close"
    }
}

pub(super) fn render_status_line<V: BottomChromeView + ?Sized>(frame: &mut Frame, area: Rect, state: &V) {
    if super::exit_confirm::armed() {
        frame.render_widget(
            Paragraph::new(" Press Ctrl+C again to exit").style(Style::default().fg(status_style::ATTENTION)),
            area,
        );
        return;
    }
    if matches!(state.focus(), crate::chat::sessions::FocusTarget::Transcript) {
        let hint = truncate_chars_with_ellipsis(
            transcript_viewer_hint(state.ascii_fallback()),
            area.width,
            state.ascii_fallback(),
        );
        frame.render_widget(
            Paragraph::new(hint).style(Style::default().fg(status_style::ATTENTION)),
            area,
        );
        return;
    }
    frame.render_widget(Paragraph::new(render_status_bar_line(state, area.width)), area);
}
