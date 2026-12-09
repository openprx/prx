//! The single status line under the input box.
//!
//! Always shown: mode, access level, `ctx`, `N background tasks · Ctrl+G to
//! manage`, `queue:N`, `tools expanded (Ctrl+T)` (and, in their own states,
//! the exit hint or the transcript viewer's hint instead of the line). The
//! remaining width is filled greedily in this priority: the mode's
//! `(Shift+Tab)` hint, then tokens, then the model (shortened step by step,
//! keeping a `:free`-style suffix, before it is skipped), then the cost. A
//! field that does not fit is skipped and the next one is still tried. The
//! line never wraps; truncation with an ellipsis is the last resort.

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
pub(super) const MANAGE_KEY: &str = "Alt+G";

/// Context use from this percentage on is shown in the attention colour.
const CTX_ATTENTION_PCT: u64 = 85;

/// Base colour of the line.
fn base_color() -> Color {
    status_style::muted_text()
}

/// Whether a segment is always shown or fills remaining width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drop {
    /// Shown while they fit, dropped whole by keep rank: mode, access, ctx,
    /// background tasks, queue, expanded.
    Never,
    /// Filled second (after the mode's key hint).
    Tokens,
    /// Filled third, shortened step by step first.
    Model,
    /// Filled last.
    Cost,
}

/// The mode's key hint, appended to the mode when there is room.
const MODE_KEY_HINT: &str = " (Shift+Tab)";

struct Segment {
    text: String,
    color: Color,
    drop: Drop,
    /// Keep rank of an always-shown segment when the line is too narrow for all
    /// of them: the highest rank is dropped first, the mode (rank 0) never.
    keep: u8,
}

impl Segment {
    fn new(text: impl Into<String>, color: Color, drop: Drop) -> Self {
        Self {
            text: text.into(),
            color,
            drop,
            keep: u8::MAX,
        }
    }

    const fn kept(mut self, rank: u8) -> Self {
        self.keep = rank;
        self
    }

    fn measured_width(&self) -> usize {
        UnicodeWidthStr::width(self.text.as_str())
    }
}

/// The model is not elided below this many columns (`nemo…:free`); with less
/// room it is skipped.
const MODEL_MIN_COLUMNS: usize = 10;

/// The autonomy level as a phrase (`auth:full` read as "authentication").
fn access_label(level: crate::security::AutonomyLevel) -> String {
    match level {
        crate::security::AutonomyLevel::ReadOnly => crate::i18n::tr("chat.status.readonly_access"),
        crate::security::AutonomyLevel::Supervised => crate::i18n::tr("chat.status.supervised_access"),
        crate::security::AutonomyLevel::Full => crate::i18n::tr("chat.status.full_access"),
    }
}

fn chat_mode_label(mode: crate::agent::turn_contracts::ChatMode) -> String {
    match mode {
        crate::agent::turn_contracts::ChatMode::Plan => crate::i18n::tr("chat.mode.plan"),
        crate::agent::turn_contracts::ChatMode::Edit => crate::i18n::tr("chat.mode.edit"),
        crate::agent::turn_contracts::ChatMode::Auto => crate::i18n::tr("chat.mode.auto"),
    }
}

/// `head…tail` of `text` in at most `max` columns, keeping a `:variant`
/// suffix (`nemotron-3-u…:free`).
fn elide_middle(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    // The `:variant` suffix says what the model costs; it is kept whenever
    // at least one head character and the ellipsis still fit.
    let suffix: String = text
        .rfind(':')
        .and_then(|at| text.get(at..))
        .filter(|suffix| suffix.chars().count().saturating_add(2) <= max)
        .unwrap_or("")
        .to_owned();
    let head_len = max.saturating_sub(1).saturating_sub(suffix.chars().count());
    let head: String = text.chars().take(head_len).collect();
    format!("{head}\u{2026}{suffix}")
}

/// Live non-agent background work: running shell and PTY sessions,
/// including those an agent started, plus MCP tasks still being watched.
/// Scheduled jobs are not counted. One number at every width.
pub(super) fn background_task_count<V: BottomChromeView + ?Sized>(state: &V) -> usize {
    let sessions = state
        .sessions_entries()
        .iter()
        .filter(|entry| {
            [ManagedKind::Shell, ManagedKind::Pty]
                .iter()
                .any(|kind| entry.kind == kind.as_str())
                && entry.status == "running"
        })
        .count();
    sessions.saturating_add(state.mcp_background_tasks())
}

/// `ctx:<n>%`: the current context estimate over the session's effective
/// window, rounded up and capped at 100, once measured; before that `ctx:0%` for a new, empty session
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
    pct.map_or_else(
        || {
            Segment::new(
                if has_history { "ctx:\u{2013}" } else { "ctx:0%" },
                base_color(),
                Drop::Never,
            )
        },
        |pct| {
            let color = if pct >= CTX_ATTENTION_PCT {
                status_style::attention()
            } else {
                base_color()
            };
            Segment::new(format!("ctx:{pct}%"), color, Drop::Never)
        },
    )
}

/// Token and cost segments of a usage summary.
fn usage_segments(summary: Option<MainSessionTokenUsageSummary>) -> [Segment; 2] {
    let Some(summary) = summary.filter(|summary| summary.has_usage()) else {
        return [
            Segment::new(
                crate::i18n::tr_args("chat.status.tok_used", &[("tokens", "0")]),
                base_color(),
                Drop::Tokens,
            ),
            Segment::new("$0.00", base_color(), Drop::Cost),
        ];
    };
    let prefix = if summary.has_estimates() { "~" } else { "" };
    let compact = format!(
        "{prefix}{}",
        crate::chat::session::format_token_count_compact(summary.total_tokens)
    );
    let tokens = crate::i18n::tr_args("chat.status.tok_used", &[("tokens", &compact)]);
    let cost = if summary.cost_is_unknown() && summary.subscription_requests == 0 {
        crate::i18n::tr("chat.status.cost_unknown")
    } else if !summary.cost_is_unknown() && summary.subscription_requests == 0 {
        crate::chat::session::format_cost_usd_short(summary.known_cost_usd)
    } else {
        crate::chat::session::format_session_cost(summary)
    };
    [
        Segment::new(tokens, base_color(), Drop::Tokens),
        Segment::new(cost, base_color(), Drop::Cost),
    ]
}

fn status_segments_for_height<V: BottomChromeView + ?Sized>(state: &V, total_height: u16) -> Vec<Segment> {
    let mut segments = vec![
        Segment::new(chat_mode_label(state.chat_mode()), base_color(), Drop::Never).kept(0),
        Segment::new(access_label(state.autonomy_level()), base_color(), Drop::Never).kept(4),
    ];
    let background = background_task_count(state);
    let active_agents = super::task_panel::passive_task_entries(state.sessions_entries()).len();
    let passive_panel_hidden = total_height < super::task_panel::MIN_BLOCK_TERMINAL_ROWS;
    if passive_panel_hidden && active_agents > 0 {
        let total_active = background.saturating_add(active_agents);
        let count_str = total_active.to_string();
        segments.push(
            Segment::new(
                crate::i18n::tr_args("chat.status.active_tasks_compact", &[("count", &count_str)]),
                status_style::active(),
                Drop::Never,
            )
            .kept(1),
        );
    } else if background > 0 {
        let count_str = background.to_string();
        let bg_key = if background == 1 {
            "chat.status.bg_task_one"
        } else {
            "chat.status.bg_task_other"
        };
        segments.push(
            Segment::new(
                crate::i18n::tr_args(bg_key, &[("count", &count_str)]),
                status_style::active(),
                Drop::Never,
            )
            .kept(1),
        );
        segments.push(
            Segment::new(
                crate::i18n::tr_args("chat.status.manage_hint", &[("key", MANAGE_KEY)]),
                base_color(),
                Drop::Never,
            )
            .kept(2),
        );
    }
    let child_view = state.active_session_view().filter(|view| view.kind == "agent");
    if background == 0 && active_agents == 0 && child_view.is_none() {
        let history_count = super::task_panel::history_task_entries(state.sessions_entries()).len();
        if history_count > 0 {
            let count_str = history_count.to_string();
            segments.push(
                Segment::new(
                    crate::i18n::tr_args("chat.status.task_history_hint", &[("count", &count_str)]),
                    base_color(),
                    Drop::Never,
                )
                .kept(3),
            );
        }
    }
    if child_view.is_none() {
        // `ctx:–` only for restored turns not yet measured (a resume before its
        // first turn). A typed command (`/bg`, `/help`) is echoed as a user
        // row but is no main turn, so user rows do not count; an assistant
        // reply exists only after a measured turn or in a restored session.
        let has_history = state
            .conversation_lines()
            .iter()
            .any(|line| matches!(line, super::ConversationLine::Assistant { .. }));
        segments.push(ctx_segment(state.context_used_tokens(), state.context_window_tokens(), has_history).kept(5));
    }
    if let Some(queue) = render_main_queue_status(state.main_queue_status()) {
        segments.push(Segment::new(queue, status_style::attention(), Drop::Never).kept(3));
    }
    if state.all_process_expanded() {
        segments.push(
            Segment::new(
                crate::i18n::tr("chat.status.tools_expanded"),
                status_style::attention(),
                Drop::Never,
            )
            .kept(6),
        );
    }
    if child_view.is_none()
        && let Some(level) = state.model_level().map(str::trim).filter(|level| !level.is_empty())
    {
        let color = if level.contains("high") {
            status_style::active()
        } else {
            base_color()
        };
        segments.push(Segment::new(format!("effort:{level}"), color, Drop::Never).kept(7));
    }
    if state.native_mouse_selection() {
        segments.push(Segment::new("mouse:native (Alt+M)", status_style::attention(), Drop::Never).kept(8));
    }
    if let Some(view) = child_view {
        // The child's `provider / model · level` title, written like the main
        // chat's `provider/model`; its number and level are in the `Viewing` row.
        let model = view
            .title
            .split(" \u{00B7} ")
            .next()
            .unwrap_or(view.title.as_str())
            .replace(" / ", "/");
        if !model.trim().is_empty() {
            segments.push(Segment::new(model, base_color(), Drop::Model));
        }
        let usage = state
            .sessions_entries()
            .iter()
            .find(|entry| entry.seq == view.seq)
            .and_then(crate::chat::sessions::SwitcherEntry::token_usage_summary);
        segments.extend(usage_segments(usage));
    } else {
        let shown_provider = crate::providers::redact_endpoint_userinfo(state.display_provider());
        let model_label = state.route_target_model().map_or_else(
            || format!("{shown_provider}/{}", state.model()),
            |target_model| format!("{shown_provider}/{} ({target_model})", state.model()),
        );
        segments.push(Segment::new(model_label, base_color(), Drop::Model));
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

/// The segments shown at `width`: the always-shown segments that fit (see the
/// keep ranks), then, while
/// room remains, the mode's key hint, tokens, the model (full, then its last
/// path segment, then elided in the middle) and the cost, each skipped when
/// it does not fit.
fn fitted_segments<V: BottomChromeView + ?Sized>(state: &V, width: u16, total_height: u16) -> Vec<Segment> {
    let sep = separator(state.ascii_fallback());
    let sep_width = UnicodeWidthStr::width(sep);
    let width = usize::from(width);
    let mut optional: Vec<Segment> = Vec::new();
    let mut shown: Vec<Segment> = Vec::new();
    for segment in status_segments_for_height(state, total_height) {
        if segment.drop == Drop::Never {
            shown.push(segment);
        } else {
            optional.push(segment);
        }
    }
    // Too narrow for every always-shown segment: whole segments are dropped,
    // lowest keep rank first (expanded, ctx, access, queue, manage, then the
    // background count); the mode stays. Nothing is cut mid-word.
    while joined_width(&shown, sep) > width
        && let Some(at) = shown
            .iter()
            .enumerate()
            .skip(1)
            .max_by_key(|(_, segment)| segment.keep)
            .map(|(at, _)| at)
    {
        shown.remove(at);
    }
    let mut used = joined_width(&shown, sep);
    let hint_width = UnicodeWidthStr::width(MODE_KEY_HINT);
    if used.saturating_add(hint_width) <= width
        && let Some(mode) = shown.first_mut()
    {
        mode.text.push_str(MODE_KEY_HINT);
        used = used.saturating_add(hint_width);
    }
    for drop in [Drop::Tokens, Drop::Model, Drop::Cost] {
        let Some(mut segment) = optional
            .iter()
            .position(|segment| segment.drop == drop)
            .map(|at| optional.remove(at))
        else {
            continue;
        };
        let room = width.saturating_sub(used).saturating_sub(sep_width);
        if drop == Drop::Model && segment.measured_width() > room {
            if let Some(target_model) = state.route_target_model() {
                let without_target = format!(
                    "{}/{}",
                    crate::providers::redact_endpoint_userinfo(state.display_provider()),
                    state.model()
                );
                let compact_route = format!("{} ({target_model})", state.model());
                if UnicodeWidthStr::width(without_target.as_str()) <= room {
                    segment.text = without_target;
                } else if UnicodeWidthStr::width(compact_route.as_str()) <= room {
                    segment.text = compact_route;
                }
            }
            if segment.measured_width() > room {
                // A provider/model path loses its prefix first.
                let base_text = if state.route_target_model().is_some() {
                    state.model()
                } else {
                    segment.text.as_str()
                };
                let short = base_text.rsplit('/').next().unwrap_or(base_text).to_owned();
                segment.text = if UnicodeWidthStr::width(short.as_str()) <= room || room < MODEL_MIN_COLUMNS {
                    short
                } else {
                    elide_middle(&short, room)
                };
            }
        }
        if segment.measured_width() <= room {
            used = used.saturating_add(sep_width).saturating_add(segment.measured_width());
            shown.push(segment);
        }
    }
    shown
}

/// Plain text of the status line at `width` (never wider than `width`).
#[cfg(test)]
pub(super) fn render_status_bar_text<V: BottomChromeView + ?Sized>(state: &V, width: u16) -> String {
    render_status_bar_text_for_height(state, width, 24)
}

/// Plain text of the status line at `(width, total_height)`.
pub(super) fn render_status_bar_text_for_height<V: BottomChromeView + ?Sized>(
    state: &V,
    width: u16,
    total_height: u16,
) -> String {
    let sep = separator(state.ascii_fallback());
    let segments = fitted_segments(state, width, total_height);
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
pub(super) fn render_status_bar_line_for_height<V: BottomChromeView + ?Sized>(
    state: &V,
    width: u16,
    total_height: u16,
) -> Line<'static> {
    let sep = separator(state.ascii_fallback());
    let segments = fitted_segments(state, width, total_height);
    if joined_width(&segments, sep) > usize::from(width) {
        // Last resort: the kept segments alone are too wide; one truncated span.
        return Line::from(Span::styled(
            render_status_bar_text_for_height(state, width, total_height),
            Style::default().fg(base_color()),
        ));
    }
    let mut spans = vec![Span::styled(" ", Style::default().fg(base_color()))];
    for (idx, segment) in segments.into_iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled(sep, Style::default().fg(status_style::context())));
        }
        spans.push(Span::styled(segment.text, Style::default().fg(segment.color)));
    }
    Line::from(spans)
}

/// While the transcript viewer (Ctrl+O) is open the line says how to move in
/// it and leave it.
fn transcript_viewer_hint(ascii: bool) -> String {
    let sep = if ascii { " | " } else { " \u{00B7} " };
    let arrows = if ascii { "Up/Down" } else { "\u{2191}/\u{2193}" };
    crate::i18n::tr_args("chat.status.transcript_hint", &[("sep", sep), ("arrows", arrows)])
}

pub(super) fn render_status_line<V: BottomChromeView + ?Sized>(frame: &mut Frame, area: Rect, state: &V) {
    if super::exit_confirm::armed() {
        frame.render_widget(
            Paragraph::new(crate::i18n::tr("chat.status.ctrl_c_exit"))
                .style(Style::default().fg(status_style::attention())),
            area,
        );
        return;
    }
    if matches!(state.focus(), crate::chat::sessions::FocusTarget::Transcript) {
        let raw_hint = transcript_viewer_hint(state.ascii_fallback());
        let hint = truncate_chars_with_ellipsis(&raw_hint, area.width, state.ascii_fallback());
        frame.render_widget(
            Paragraph::new(hint).style(Style::default().fg(status_style::attention())),
            area,
        );
        return;
    }
    frame.render_widget(
        Paragraph::new(render_status_bar_line_for_height(
            state,
            area.width,
            frame.area().height,
        )),
        area,
    );
}
