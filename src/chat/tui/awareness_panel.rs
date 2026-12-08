//! 1-row `INSTANCE` overview ribbon and read-only `FocusTarget::Awareness` drawer (`PRX-REQ-AWARE-01`).
//!
//! Enforces strict visual and data separation (`AWARE-06`, `AWARE-07`):
//! - Prefixed `INSTANCE` in dedicated chrome styling so operational events are never mistaken for
//!   messages in the current chat conversation.
//! - Degrades `daemon:live` -> `daemon:stale` (`> 30s` quiet) or `daemon:disconnected` immediately,
//!   and evaluates per-channel `ChannelStateSnapshot::with_evaluated_freshness(now_ms)`.
//! - Consumes `0` terminal rows when awareness is disabled (`AW-T09`).

use super::layout::BottomChromeView;
use super::render_chrome::truncate_chars_with_ellipsis;
use super::status_style;
use crate::chat::awareness_client::{AwarenessSection, AwarenessViewState, DaemonConnectionStatus};
use crate::chat::sessions::{ActiveSessionView, FocusTarget};
use crate::observability::awareness::{
    AckStatus, AwarenessEnvelope, ChannelConnectionState, ChannelStateSnapshot, CircuitBreakerState, DeliveryAckKind,
    FlowDirection, FlowTerminalOutcome, MemoryIndexOperation, MemoryIndexOutcome, MessageFlowStage,
    RedactedOperationalState, ResyncReason, ScheduleEngine, ScheduleRunStatus, WorkerLifecycleStatus,
    sanitize_awareness_text,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

/// Active-session-view kind tag identifying the read-only instance awareness drawer.
pub const AWARENESS_VIEW_KIND: &str = "awareness";
/// Synthetic display sequence ID for the read-only instance awareness drawer.
pub const AWARENESS_SESSION_SEQ: u64 = 0;
/// Minimum terminal height required before the 1-row `INSTANCE` ribbon is shown.
pub const AWARENESS_MIN_RIBBON_FRAME_HEIGHT: u16 = 12;
/// Minimum content-area height required before reserving 1 row for the `INSTANCE` ribbon.
pub const AWARENESS_MIN_RIBBON_CONTENT_HEIGHT: u16 = 4;

const MAX_RECENT_HISTORY_SHOWN: usize = 16;

/// Whether the 1-row `INSTANCE` ribbon should occupy row 0 of `content_area`.
#[must_use]
pub fn awareness_ribbon_visible<V: BottomChromeView + ?Sized>(
    state: &V,
    total_height: u16,
    content_height: u16,
) -> bool {
    if total_height < AWARENESS_MIN_RIBBON_FRAME_HEIGHT || content_height < AWARENESS_MIN_RIBBON_CONTENT_HEIGHT {
        return false;
    }
    if matches!(state.focus(), FocusTarget::Awareness { .. } | FocusTarget::Transcript) {
        return false;
    }
    if state
        .active_session_view()
        .is_some_and(|view| view.kind == "agent" || view.kind == AWARENESS_VIEW_KIND)
    {
        return false;
    }
    state.awareness_view().is_some_and(|view| view.should_show_ribbon())
}

/// Carve out the optional 1-row `INSTANCE` ribbon from `content_area`, keeping transcript,
/// split panels, and mouse hit-testing row-exact across all render paths.
#[must_use]
pub fn split_content_with_awareness_ribbon<V: BottomChromeView + ?Sized>(
    content_area: Rect,
    total_height: u16,
    state: &V,
) -> (Option<Rect>, Rect) {
    if awareness_ribbon_visible(state, total_height, content_area.height) {
        let ribbon = Rect {
            height: 1,
            ..content_area
        };
        let rest = Rect {
            y: content_area.y.saturating_add(1),
            height: content_area.height.saturating_sub(1),
            ..content_area
        };
        (Some(ribbon), rest)
    } else {
        (None, content_area)
    }
}

/// Render the 1-row `INSTANCE` overview ribbon at the top of the viewport.
pub fn render_awareness_ribbon(frame: &mut Frame, area: Rect, view: &AwarenessViewState, now_ms: i64, ascii: bool) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let line = build_awareness_ribbon_line(view, now_ms, area.width, ascii);
    let bg = Style::default().bg(status_style::ink_bg());
    frame.render_widget(Paragraph::new(line).style(bg), area);
}

/// Flatten the 1-row `INSTANCE` ribbon for unit-test assertions and plain diagnostics.
#[must_use]
pub fn format_awareness_ribbon_plain(view: &AwarenessViewState, now_ms: i64, width: u16, ascii: bool) -> String {
    let line = build_awareness_ribbon_line(view, now_ms, width, ascii);
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn build_awareness_ribbon_line(view: &AwarenessViewState, now_ms: i64, width: u16, ascii: bool) -> Line<'static> {
    let budget = usize::from(width);
    if budget == 0 {
        return Line::default();
    }
    let sep = if ascii { " | " } else { " \u{00B7} " };
    let effective_daemon = view.effective_daemon_status(now_ms);
    let evaluated_channels = evaluated_channel_list(view, now_ms);
    let any_channel_degraded = evaluated_channels.iter().any(|(_, ch)| {
        matches!(
            ch.state,
            ChannelConnectionState::Stale
                | ChannelConnectionState::Degraded
                | ChannelConnectionState::Reconnecting
                | ChannelConnectionState::Disconnected
        )
    });

    let pill_label = format!(" {} ", crate::i18n::tr("chat.aware.ribbon_label"));
    let pill_style = match effective_daemon {
        DaemonConnectionStatus::Disconnected => Style::default()
            .fg(status_style::jade_white())
            .bg(status_style::failure())
            .add_modifier(Modifier::BOLD),
        DaemonConnectionStatus::Stale | DaemonConnectionStatus::Resyncing => Style::default()
            .fg(status_style::ink_dark())
            .bg(status_style::attention())
            .add_modifier(Modifier::BOLD),
        DaemonConnectionStatus::Live if any_channel_degraded => Style::default()
            .fg(status_style::ink_dark())
            .bg(status_style::attention())
            .add_modifier(Modifier::BOLD),
        DaemonConnectionStatus::Live | DaemonConnectionStatus::OfflineLocal => Style::default()
            .fg(status_style::ink_dark())
            .bg(status_style::emerald())
            .add_modifier(Modifier::BOLD),
    };

    let daemon_text = format_daemon_badge_segment(view, effective_daemon, now_ms);
    let daemon_style = daemon_status_style(effective_daemon);

    let mut segments: Vec<(String, Style)> = Vec::with_capacity(7);
    segments.push((daemon_text, daemon_style));

    // Summarize Ramflux accounts, Web Console, and any degraded/other active channels.
    if let Some((rf_seg, rf_style)) = summarize_ramflux_ribbon_segment(&evaluated_channels) {
        segments.push((rf_seg, rf_style));
    }
    if let Some((console_seg, console_style)) = summarize_console_ribbon_segment(&evaluated_channels) {
        segments.push((console_seg, console_style));
    }
    if let Some((other_seg, other_style)) = summarize_other_channels_segment(&evaluated_channels) {
        segments.push((other_seg, other_style));
    }

    let flow_count = view.active_flows.len();
    let flow_style = if flow_count > 0 {
        Style::default()
            .fg(status_style::active())
            .bg(status_style::ink_bg())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(status_style::jade_white())
            .bg(status_style::ink_bg())
    };
    segments.push((format!("Flows:{flow_count} active"), flow_style));

    let (sched_seg, sched_style) = summarize_schedules_segment(view);
    segments.push((sched_seg, sched_style));

    if let Some((prov_seg, prov_style)) = summarize_degraded_provider_segment(view) {
        segments.push((prov_seg, prov_style));
    }

    let hint_text = crate::i18n::tr("chat.aware.ribbon_hint");
    let sep_style = Style::default().fg(status_style::context()).bg(status_style::ink_bg());
    let hint_style = Style::default()
        .fg(status_style::muted_text())
        .bg(status_style::ink_bg());

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = UnicodeWidthStr::width(pill_label.as_str());
    if used >= budget {
        let clipped = truncate_chars_with_ellipsis(&pill_label, width, ascii);
        return Line::from(Span::styled(clipped, pill_style));
    }
    spans.push(Span::styled(pill_label, pill_style));

    let hint_full_width = UnicodeWidthStr::width(sep).saturating_add(UnicodeWidthStr::width(hint_text.as_str()));
    let reserve_for_hint = if budget >= 72 { hint_full_width } else { 0 };

    for (idx, (seg, style)) in segments.into_iter().enumerate() {
        let sep_str = if idx == 0 { " " } else { sep };
        let needed = UnicodeWidthStr::width(sep_str).saturating_add(UnicodeWidthStr::width(seg.as_str()));
        let ceiling = if idx <= 1 {
            budget
        } else {
            budget.saturating_sub(reserve_for_hint)
        };
        if used.saturating_add(needed) > ceiling {
            break;
        }
        spans.push(Span::styled(sep_str.to_string(), sep_style));
        spans.push(Span::styled(seg, style));
        used = used.saturating_add(needed);
    }

    if used.saturating_add(hint_full_width) <= budget {
        spans.push(Span::styled(sep.to_string(), sep_style));
        spans.push(Span::styled(hint_text, hint_style));
        used = used.saturating_add(hint_full_width);
    }

    if used < budget {
        spans.push(Span::styled(
            " ".repeat(budget.saturating_sub(used)),
            Style::default().bg(status_style::ink_bg()),
        ));
    }
    Line::from(spans)
}

fn format_daemon_badge_segment(
    view: &AwarenessViewState,
    effective_daemon: DaemonConnectionStatus,
    now_ms: i64,
) -> String {
    match effective_daemon {
        DaemonConnectionStatus::Live => "daemon:live".to_string(),
        DaemonConnectionStatus::Stale => {
            let age_secs = view
                .last_daemon_contact_ms
                .map_or(0, |last| now_ms.saturating_sub(last).max(0) / 1_000);
            if age_secs > 0 {
                format!("daemon:stale({age_secs}s)")
            } else {
                "daemon:stale".to_string()
            }
        }
        DaemonConnectionStatus::Resyncing => "daemon:resyncing".to_string(),
        DaemonConnectionStatus::Disconnected => "daemon:disconnected".to_string(),
        DaemonConnectionStatus::OfflineLocal => "daemon:offline(local)".to_string(),
    }
}

fn daemon_status_style(status: DaemonConnectionStatus) -> Style {
    let fg = match status {
        DaemonConnectionStatus::Live => status_style::success(),
        DaemonConnectionStatus::Stale | DaemonConnectionStatus::Resyncing | DaemonConnectionStatus::OfflineLocal => {
            status_style::attention()
        }
        DaemonConnectionStatus::Disconnected => status_style::failure(),
    };
    Style::default()
        .fg(fg)
        .bg(status_style::ink_bg())
        .add_modifier(Modifier::BOLD)
}

fn channel_state_style(state: ChannelConnectionState) -> Style {
    let fg = match state {
        ChannelConnectionState::Connected => status_style::success(),
        ChannelConnectionState::Connecting | ChannelConnectionState::Reconnecting | ChannelConnectionState::Stale => {
            status_style::attention()
        }
        ChannelConnectionState::Degraded | ChannelConnectionState::Disconnected => status_style::failure(),
        ChannelConnectionState::Disabled | ChannelConnectionState::Unconfigured | ChannelConnectionState::Unknown => {
            status_style::muted_text()
        }
    };
    Style::default().fg(fg).bg(status_style::ink_bg())
}

const fn channel_state_word(state: ChannelConnectionState) -> &'static str {
    match state {
        ChannelConnectionState::Connected => "connected",
        ChannelConnectionState::Connecting => "connecting",
        ChannelConnectionState::Reconnecting => "reconnecting",
        ChannelConnectionState::Degraded => "degraded",
        ChannelConnectionState::Disconnected => "disconnected",
        ChannelConnectionState::Disabled => "disabled",
        ChannelConnectionState::Unconfigured => "unconfigured",
        ChannelConnectionState::Unknown => "unknown",
        ChannelConnectionState::Stale => "stale",
    }
}

fn evaluated_channel_list(view: &AwarenessViewState, now_ms: i64) -> Vec<(String, ChannelStateSnapshot)> {
    view.channels
        .iter()
        .filter_map(|env| match &env.redacted_state {
            RedactedOperationalState::Channel(ch) => {
                Some((env.entity_id.to_string(), ch.clone().with_evaluated_freshness(now_ms)))
            }
            _ => None,
        })
        .collect()
}

fn summarize_ramflux_ribbon_segment(channels: &[(String, ChannelStateSnapshot)]) -> Option<(String, Style)> {
    let rf: Vec<&ChannelStateSnapshot> = channels
        .iter()
        .filter_map(|(_, ch)| (ch.channel.as_ref() == "ramflux").then_some(ch))
        .collect();
    if rf.is_empty() {
        return None;
    }
    let connected = rf
        .iter()
        .filter(|c| c.state == ChannelConnectionState::Connected)
        .count();
    let stale = rf.iter().filter(|c| c.state == ChannelConnectionState::Stale).count();
    let reconnecting = rf
        .iter()
        .filter(|c| {
            matches!(
                c.state,
                ChannelConnectionState::Reconnecting | ChannelConnectionState::Connecting
            )
        })
        .count();
    let degraded = rf
        .iter()
        .filter(|c| {
            matches!(
                c.state,
                ChannelConnectionState::Degraded | ChannelConnectionState::Disconnected
            )
        })
        .count();

    if degraded > 0 {
        let word = if rf.iter().any(|c| c.state == ChannelConnectionState::Degraded) {
            "degraded"
        } else {
            "disconnected"
        };
        Some((
            format!("RF:{word}({degraded}/{})", rf.len()),
            channel_state_style(ChannelConnectionState::Degraded),
        ))
    } else if stale > 0 {
        Some((
            format!("RF:stale({stale})"),
            channel_state_style(ChannelConnectionState::Stale),
        ))
    } else if reconnecting > 0 {
        Some((
            format!("RF:reconnecting({reconnecting})"),
            channel_state_style(ChannelConnectionState::Reconnecting),
        ))
    } else if connected > 0 {
        Some((
            format!("RF:connected({connected})"),
            channel_state_style(ChannelConnectionState::Connected),
        ))
    } else {
        let first_state = rf.first().map_or(ChannelConnectionState::Unknown, |c| c.state);
        Some((
            format!("RF:{}", channel_state_word(first_state)),
            channel_state_style(first_state),
        ))
    }
}

fn summarize_console_ribbon_segment(channels: &[(String, ChannelStateSnapshot)]) -> Option<(String, Style)> {
    let console = channels
        .iter()
        .find_map(|(_, ch)| (ch.channel.as_ref() == "web_console").then_some(ch))?;
    let label = if console.state == ChannelConnectionState::Connected {
        "Console:ready".to_string()
    } else {
        format!("Console:{}", channel_state_word(console.state))
    };
    Some((label, channel_state_style(console.state)))
}

fn summarize_other_channels_segment(channels: &[(String, ChannelStateSnapshot)]) -> Option<(String, Style)> {
    let others: Vec<&ChannelStateSnapshot> = channels
        .iter()
        .filter_map(|(_, ch)| (!matches!(ch.channel.as_ref(), "ramflux" | "web_console" | "terminal")).then_some(ch))
        .collect();
    if others.is_empty() {
        return None;
    }
    if let Some(bad) = others.iter().find(|c| {
        matches!(
            c.state,
            ChannelConnectionState::Degraded
                | ChannelConnectionState::Disconnected
                | ChannelConnectionState::Stale
                | ChannelConnectionState::Reconnecting
        )
    }) {
        let name = clean_short_token(bad.channel.as_ref(), 16);
        return Some((
            format!("{name}:{}", channel_state_word(bad.state)),
            channel_state_style(bad.state),
        ));
    }
    let connected = others
        .iter()
        .filter(|c| c.state == ChannelConnectionState::Connected)
        .count();
    if connected > 0 {
        Some((
            format!("Channels:{connected} live"),
            channel_state_style(ChannelConnectionState::Connected),
        ))
    } else {
        None
    }
}

fn summarize_schedules_segment(view: &AwarenessViewState) -> (String, Style) {
    let mut running = 0usize;
    let mut failed = 0usize;
    for env in &view.schedules {
        if let RedactedOperationalState::Schedule(s) = &env.redacted_state {
            match s.status {
                ScheduleRunStatus::Running | ScheduleRunStatus::Claimed => running = running.saturating_add(1),
                ScheduleRunStatus::Failed => failed = failed.saturating_add(1),
                _ => {}
            }
            if s.error_code.is_some() {
                failed = failed.saturating_add(1);
            }
        }
    }
    if failed > 0 {
        (
            "Cron/Xin:degraded".to_string(),
            Style::default().fg(status_style::failure()).bg(status_style::ink_bg()),
        )
    } else if running > 0 {
        (
            format!("Cron/Xin:running({running})"),
            Style::default().fg(status_style::active()).bg(status_style::ink_bg()),
        )
    } else {
        (
            "Cron/Xin:ok".to_string(),
            Style::default()
                .fg(status_style::jade_white())
                .bg(status_style::ink_bg()),
        )
    }
}

fn summarize_degraded_provider_segment(view: &AwarenessViewState) -> Option<(String, Style)> {
    for env in &view.providers {
        if let RedactedOperationalState::Provider(p) = &env.redacted_state
            && (!p.available || p.rate_limited || p.circuit_state != CircuitBreakerState::Closed)
        {
            let prov = clean_short_token(&p.provider, 18);
            let reason = if p.circuit_state == CircuitBreakerState::Open {
                "circuit-open"
            } else if p.rate_limited {
                "rate-limited"
            } else {
                "degraded"
            };
            return Some((
                format!("Provider:{prov}:{reason}"),
                Style::default()
                    .fg(status_style::attention())
                    .bg(status_style::ink_bg())
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }
    None
}

/// Build the 1-row header string for the read-only `INSTANCE OVERVIEW` drawer (`render_chrome.rs`).
#[must_use]
pub fn awareness_header_text(
    section: AwarenessSection,
    view: Option<&AwarenessViewState>,
    now_ms: i64,
    width: u16,
    ascii: bool,
) -> String {
    if width == 0 {
        return String::new();
    }
    let sep = if ascii { " | " } else { " \u{00B7} " };
    let title = crate::i18n::tr("chat.aware.drawer_title");
    let status_badge = view.map_or_else(
        || "daemon:disabled".to_string(),
        |v| format_daemon_badge_segment(v, v.effective_daemon_status(now_ms), now_ms),
    );
    let tabs = format_section_tabs(section);
    let close_hint = crate::i18n::tr("chat.aware.drawer_esc_hint");

    let full = format!(" {title}{sep}{status_badge}{sep}{tabs}{sep}{close_hint}");
    let medium_tabs = format!(" INSTANCE OVERVIEW{sep}{status_badge}{sep}{tabs}{sep}{close_hint}");
    let medium = format!(" {title}{sep}{status_badge}{sep}{close_hint}");
    let compact = format!(" INSTANCE [{}/5]{sep}{status_badge}{sep}Esc", section.number());

    let max = usize::from(width);
    let chosen = [full, medium_tabs, medium, compact]
        .into_iter()
        .find(|candidate| UnicodeWidthStr::width(candidate.as_str()) <= max)
        .unwrap_or_else(|| truncate_chars_with_ellipsis(" INSTANCE OVERVIEW", width, ascii));
    let pad = max.saturating_sub(UnicodeWidthStr::width(chosen.as_str()));
    format!("{chosen}{}", " ".repeat(pad))
}

fn format_section_tabs(active: AwarenessSection) -> String {
    let labels = [
        (AwarenessSection::All, crate::i18n::tr("chat.aware.tab.all")),
        (AwarenessSection::Channels, crate::i18n::tr("chat.aware.tab.channels")),
        (AwarenessSection::Flows, crate::i18n::tr("chat.aware.tab.flows")),
        (
            AwarenessSection::WorkersSchedules,
            crate::i18n::tr("chat.aware.tab.workers"),
        ),
        (
            AwarenessSection::ProvidersSystem,
            crate::i18n::tr("chat.aware.tab.providers"),
        ),
    ];
    let mut parts = Vec::with_capacity(labels.len());
    for (sec, label) in labels {
        let num = sec.number();
        if sec == active {
            parts.push(format!("*[{num}:{label}]"));
        } else {
            parts.push(format!("[{num}:{label}]"));
        }
    }
    parts.join(" ")
}

/// Foreground color for each line inside the read-only `INSTANCE OVERVIEW` drawer.
#[must_use]
pub fn awareness_body_line_color(line: &str) -> Color {
    let trimmed = line.trim_start();
    if trimmed.starts_with("──") || trimmed.starts_with("--") {
        status_style::emerald()
    } else if trimmed.contains("disconnected")
        || trimmed.contains("degraded")
        || trimmed.contains("circuit=open")
        || trimmed.contains("failed")
    {
        status_style::failure()
    } else if trimmed.contains("stale")
        || trimmed.contains("resyncing")
        || trimmed.contains("reconnecting")
        || trimmed.contains("rate_limited=true")
        || trimmed.contains("offline")
    {
        status_style::attention()
    } else if trimmed.starts_with("Scope:") || trimmed.starts_with("Nav:") || trimmed.starts_with("(none") {
        status_style::muted_text()
    } else {
        status_style::jade_white()
    }
}

/// Build an [`ActiveSessionView`] representing the read-only `INSTANCE OVERVIEW` drawer,
/// preserving top-relative scroll across live daemon updates while open.
#[must_use]
pub fn build_awareness_active_view_preserving_scroll(
    view: Option<&AwarenessViewState>,
    section: AwarenessSection,
    now_ms: i64,
    previous_view: Option<&ActiveSessionView>,
) -> ActiveSessionView {
    let lines = render_awareness_drawer_lines(view, section, now_ms);
    let scroll_offset = previous_view.map_or(usize::MAX, |prev| {
        if prev.scroll_offset == 0 {
            0
        } else if prev.scroll_offset == usize::MAX {
            usize::MAX
        } else {
            let old_len = prev.lines.len();
            let new_len = lines.len();
            if new_len >= old_len {
                prev.scroll_offset.saturating_add(new_len - old_len)
            } else {
                prev.scroll_offset.saturating_sub(old_len - new_len)
            }
        }
    });
    ActiveSessionView {
        turns: Vec::new(),
        seq: AWARENESS_SESSION_SEQ.saturating_add(u64::from(section.number())),
        kind: AWARENESS_VIEW_KIND.to_string(),
        title: section_title(section),
        lines,
        truncated: false,
        scroll_offset,
    }
}

/// Build an [`ActiveSessionView`] pinned to the top of `section`.
#[must_use]
pub fn build_awareness_active_view(
    view: Option<&AwarenessViewState>,
    section: AwarenessSection,
    now_ms: i64,
) -> ActiveSessionView {
    build_awareness_active_view_preserving_scroll(view, section, now_ms, None)
}

fn section_title(section: AwarenessSection) -> String {
    match section {
        AwarenessSection::All => crate::i18n::tr("chat.aware.tab.all"),
        AwarenessSection::Channels => crate::i18n::tr("chat.aware.tab.channels"),
        AwarenessSection::Flows => crate::i18n::tr("chat.aware.tab.flows"),
        AwarenessSection::WorkersSchedules => crate::i18n::tr("chat.aware.tab.workers"),
        AwarenessSection::ProvidersSystem => crate::i18n::tr("chat.aware.tab.providers"),
    }
}

fn render_awareness_drawer_lines(
    view: Option<&AwarenessViewState>,
    section: AwarenessSection,
    now_ms: i64,
) -> Vec<String> {
    let mut lines = Vec::with_capacity(48);
    lines.push(format!("Scope: {}", crate::i18n::tr("chat.aware.separation_note")));
    lines.push(format!("Nav: {}", crate::i18n::tr("chat.aware.nav_hint")));

    let Some(view) = view.filter(|v| v.enabled) else {
        lines.push(String::new());
        lines.push(crate::i18n::tr("chat.aware.disabled_body"));
        return lines;
    };

    let effective_daemon = view.effective_daemon_status(now_ms);
    let url = view.daemon_url.as_deref().unwrap_or("local_process");
    let source = if view.local_fallback_active {
        "local_process"
    } else {
        "daemon_ws"
    };
    let cursor = view.cursor.as_deref().unwrap_or("-");
    let resync = view.last_resync_reason.map_or("-", resync_reason_word);
    let contact = view.last_daemon_contact_ms.map_or_else(
        || "never".to_string(),
        |last| format!("{}s ago", now_ms.saturating_sub(last).max(0) / 1_000),
    );
    lines.push(format!(
        "Instance: daemon={} | source={source} | endpoint={url} | last_contact={contact} | cursor={cursor} | resync={resync}",
        effective_daemon.badge_token()
    ));
    let ph = view.pipeline_health;
    lines.push(format!(
        "Pipeline: ring={}/{} | subscribers={} | published={} | coalesced={} | dropped_frames={} | client_lagged={}",
        ph.ring_len,
        ph.ring_capacity,
        ph.active_subscribers,
        ph.published_total,
        ph.coalesced_updates,
        ph.dropped_subscriber_frames,
        view.lagged_frames_total
    ));

    if matches!(section, AwarenessSection::All | AwarenessSection::Channels) {
        lines.push(String::new());
        lines.push(format!(
            "── {} ({}) ──",
            crate::i18n::tr("chat.aware.section.channels"),
            view.channels.len()
        ));
        let evaluated = evaluated_channel_list(view, now_ms);
        if evaluated.is_empty() {
            lines.push(format!("  ({})", crate::i18n::tr("chat.aware.none")));
        } else {
            for (entity_id, ch) in &evaluated {
                lines.push(format_channel_drawer_row(entity_id, ch, now_ms));
            }
        }
    }

    if matches!(section, AwarenessSection::All | AwarenessSection::Flows) {
        lines.push(String::new());
        lines.push(format!(
            "── {} ({}) ──",
            crate::i18n::tr("chat.aware.section.flows"),
            view.active_flows.len()
        ));
        if view.active_flows.is_empty() {
            lines.push(format!("  ({})", crate::i18n::tr("chat.aware.none")));
        } else {
            for env in &view.active_flows {
                if let Some(row) = format_flow_drawer_row(env) {
                    lines.push(row);
                }
            }
        }
    }

    if matches!(section, AwarenessSection::All | AwarenessSection::WorkersSchedules) {
        lines.push(String::new());
        lines.push(format!(
            "── {} ({} workers, {} schedules) ──",
            crate::i18n::tr("chat.aware.section.workers_schedules"),
            view.active_workers.len(),
            view.schedules.len()
        ));
        if view.active_workers.is_empty() && view.schedules.is_empty() {
            lines.push(format!("  ({})", crate::i18n::tr("chat.aware.none")));
        } else {
            for env in &view.active_workers {
                if let Some(row) = format_worker_drawer_row(env) {
                    lines.push(row);
                }
            }
            for env in &view.schedules {
                if let Some(row) = format_schedule_drawer_row(env) {
                    lines.push(row);
                }
            }
        }
    }

    if matches!(section, AwarenessSection::All | AwarenessSection::ProvidersSystem) {
        lines.push(String::new());
        lines.push(format!(
            "── {} ──",
            crate::i18n::tr("chat.aware.section.providers_system")
        ));
        if let Some(sys_env) = view.system.as_ref()
            && let RedactedOperationalState::System(sys) = &sys_env.redacted_state
        {
            let restart_note = if sys.restart_required.is_empty() {
                String::new()
            } else {
                format!(" | restart_required=[{}]", sys.restart_required.join(","))
            };
            lines.push(format!(
                "  system: v{} | pid={} | gen={} ({}) | reload={} | ready={} | uptime={}s{}",
                clean_short_token(sys.prx_version.as_ref(), 24),
                sys.pid,
                sys.active_config_generation,
                clean_short_token(&sys.config_revision_sha256_prefix, 16),
                clean_short_token(&sys.reload_status, 24),
                sys.health_ready,
                sys.uptime_seconds,
                restart_note
            ));
        }
        if view.providers.is_empty() {
            lines.push(format!("  providers: ({})", crate::i18n::tr("chat.aware.none")));
        } else {
            for env in &view.providers {
                if let Some(row) = format_provider_drawer_row(env) {
                    lines.push(row);
                }
            }
        }
    }

    // Explicitly separated historical terminal transitions (`AWARE-03`, `AWARE-06`).
    let matching_history: Vec<&AwarenessEnvelope> = view
        .recent_history
        .iter()
        .rev()
        .filter(|env| history_matches_section(env, section))
        .take(MAX_RECENT_HISTORY_SHOWN)
        .collect();
    lines.push(String::new());
    lines.push(format!(
        "── {} ({}) ──",
        crate::i18n::tr("chat.aware.section.recent_history"),
        matching_history.len()
    ));
    if matching_history.is_empty() {
        lines.push(format!("  ({})", crate::i18n::tr("chat.aware.none")));
    } else {
        for env in matching_history {
            lines.push(format_history_drawer_row(env, now_ms));
        }
    }

    lines
}

const fn history_matches_section(env: &AwarenessEnvelope, section: AwarenessSection) -> bool {
    match section {
        AwarenessSection::All => true,
        AwarenessSection::Channels => matches!(env.redacted_state, RedactedOperationalState::Channel(_)),
        AwarenessSection::Flows => matches!(env.redacted_state, RedactedOperationalState::MessageFlow(_)),
        AwarenessSection::WorkersSchedules => matches!(
            env.redacted_state,
            RedactedOperationalState::Worker(_) | RedactedOperationalState::Schedule(_)
        ),
        AwarenessSection::ProvidersSystem => matches!(
            env.redacted_state,
            RedactedOperationalState::Provider(_)
                | RedactedOperationalState::MemoryIndex(_)
                | RedactedOperationalState::System(_)
        ),
    }
}

fn format_channel_drawer_row(entity_id: &str, ch: &ChannelStateSnapshot, now_ms: i64) -> String {
    let target = ch.account_label.as_deref().map_or_else(
        || clean_short_token(ch.channel.as_ref(), 28),
        |acc| {
            format!(
                "{}:{}",
                clean_short_token(ch.channel.as_ref(), 18),
                clean_short_token(acc, 24)
            )
        },
    );
    let age_secs = now_ms.saturating_sub(ch.observed_at_ms).max(0) / 1_000;
    let outbox = ch
        .outbox_pending
        .map_or_else(|| "-".to_string(), |pending| pending.to_string());
    let read_cap = if ch.recipient_read_supported {
        "supported"
    } else {
        "unsupported"
    };
    let delivery_cap = if ch.delivery_ack_supported {
        "transport_ack"
    } else {
        "none"
    };
    let agent = ch
        .bound_agent
        .as_deref()
        .map_or_else(String::new, |a| format!(" | agent={}", clean_short_token(a, 20)));
    let detail = ch
        .detail
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map_or_else(String::new, |d| format!(" | detail={}", clean_short_token(d, 48)));
    let _ = entity_id;
    format!(
        "  {target} | {} | src={} | in={} out={outbox} | ack={delivery_cap},read:{read_cap} | obs={age_secs}s | restarts={}{agent}{detail}",
        channel_state_word(ch.state),
        clean_short_token(ch.source.as_ref(), 20),
        ch.in_flight_turns,
        ch.restart_count
    )
}

fn format_flow_drawer_row(env: &AwarenessEnvelope) -> Option<String> {
    let RedactedOperationalState::MessageFlow(flow) = &env.redacted_state else {
        return None;
    };
    let dir = match flow.direction {
        FlowDirection::Inbound => "in",
        FlowDirection::Outbound => "out",
        FlowDirection::Bidirectional => "bi",
    };
    let stage = format_flow_stage(flow.stage);
    let transport_ack = ack_status_word(flow.transport_ack, true);
    let read_ack = ack_status_word(flow.recipient_read, false);
    let latency = flow.latency_ms.map_or_else(String::new, |ms| format!(" | {ms}ms"));
    let bytes = flow.payload_bytes.map_or_else(String::new, |b| format!(" | {b}B"));
    let err = flow
        .error_code
        .as_deref()
        .map_or_else(String::new, |e| format!(" | err={}", clean_short_token(e, 32)));
    Some(format!(
        "  {} | ch={} {dir} | stage={stage} | peer={} | ack={transport_ack} | read={read_ack} | retries={}{bytes}{latency}{err}",
        clean_short_token(env.entity_id.as_ref(), 24),
        clean_short_token(flow.channel.as_ref(), 16),
        clean_short_token(flow.peer_fingerprint.as_ref(), 20),
        flow.retry_count
    ))
}

fn format_worker_drawer_row(env: &AwarenessEnvelope) -> Option<String> {
    let RedactedOperationalState::Worker(w) = &env.redacted_state else {
        return None;
    };
    let agent = w
        .agent_id
        .as_deref()
        .map_or_else(|| "-".to_string(), |a| clean_short_token(a, 20));
    let detail = w
        .detail
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map_or_else(String::new, |d| format!(" | detail={}", clean_short_token(d, 40)));
    Some(format!(
        "  worker {} | kind={} | status={} | origin={} | agent={agent} | elapsed={}s{detail}",
        clean_short_token(env.entity_id.as_ref(), 28),
        clean_short_token(w.work_kind.as_ref(), 18),
        worker_status_word(w.status),
        clean_short_token(w.origin.as_ref(), 16),
        w.elapsed_ms / 1_000
    ))
}

fn format_schedule_drawer_row(env: &AwarenessEnvelope) -> Option<String> {
    let RedactedOperationalState::Schedule(s) = &env.redacted_state else {
        return None;
    };
    let engine = match s.engine {
        ScheduleEngine::Cron => "cron",
        ScheduleEngine::Xin => "xin",
        ScheduleEngine::Task => "task",
    };
    let dur = s
        .duration_ms
        .map_or_else(String::new, |ms| format!(" | duration={ms}ms"));
    let err = s
        .error_code
        .as_deref()
        .map_or_else(String::new, |e| format!(" | err={}", clean_short_token(e, 32)));
    Some(format!(
        "  schedule {engine}:{} | status={}{dur}{err}",
        clean_short_token(s.job_or_task_id.as_ref(), 28),
        schedule_status_word(s.status)
    ))
}

fn format_provider_drawer_row(env: &AwarenessEnvelope) -> Option<String> {
    let RedactedOperationalState::Provider(p) = &env.redacted_state else {
        return None;
    };
    let circuit = match p.circuit_state {
        CircuitBreakerState::Closed => "closed",
        CircuitBreakerState::Open => "open",
        CircuitBreakerState::HalfOpen => "half_open",
    };
    let latency = p.latency_ms.map_or_else(String::new, |ms| format!(" | latency={ms}ms"));
    let err = p
        .error_class
        .as_deref()
        .map_or_else(String::new, |e| format!(" | err={}", clean_short_token(e, 32)));
    Some(format!(
        "  provider {}/{} | circuit={circuit} | available={} | rate_limited={} | failures={}{latency}{err}",
        clean_short_token(&p.provider, 24),
        clean_short_token(&p.model, 28),
        p.available,
        p.rate_limited,
        p.consecutive_failures
    ))
}

fn format_history_drawer_row(env: &AwarenessEnvelope, now_ms: i64) -> String {
    let age_secs = now_ms.saturating_sub(env.observed_at_ms).max(0) / 1_000;
    let body = match &env.redacted_state {
        RedactedOperationalState::MessageFlow(f) => format!(
            "flow {} ch={} stage={} peer={} transport_ack={}",
            clean_short_token(env.entity_id.as_ref(), 24),
            clean_short_token(f.channel.as_ref(), 16),
            format_flow_stage(f.stage),
            clean_short_token(f.peer_fingerprint.as_ref(), 20),
            ack_status_word(f.transport_ack, true)
        ),
        RedactedOperationalState::Worker(w) => format!(
            "worker {} kind={} status={} elapsed={}ms",
            clean_short_token(env.entity_id.as_ref(), 24),
            clean_short_token(w.work_kind.as_ref(), 16),
            worker_status_word(w.status),
            w.elapsed_ms
        ),
        RedactedOperationalState::Schedule(s) => format!(
            "schedule {} status={}",
            clean_short_token(s.job_or_task_id.as_ref(), 24),
            schedule_status_word(s.status)
        ),
        RedactedOperationalState::Provider(p) => format!(
            "provider {}/{} ok={:?} latency={:?}ms",
            clean_short_token(&p.provider, 20),
            clean_short_token(&p.model, 24),
            p.last_outcome_ok,
            p.latency_ms
        ),
        RedactedOperationalState::MemoryIndex(m) => format!(
            "memory_index op={} items={} outcome={} ({}ms)",
            memory_op_word(m.operation),
            m.items_affected,
            memory_outcome_word(m.outcome),
            m.duration_ms
        ),
        RedactedOperationalState::Channel(c) => format!(
            "channel {} state={}",
            clean_short_token(c.channel.as_ref(), 20),
            channel_state_word(c.state)
        ),
        RedactedOperationalState::System(s) => format!(
            "system gen={} reload={}",
            s.active_config_generation,
            clean_short_token(&s.reload_status, 20)
        ),
        RedactedOperationalState::PipelineHealth(ph) => format!("pipeline ring={}/{}", ph.ring_len, ph.ring_capacity),
    };
    format!("  [{age_secs}s ago] {body}")
}

const fn resync_reason_word(reason: ResyncReason) -> &'static str {
    match reason {
        ResyncReason::Initial => "initial",
        ResyncReason::GenerationChanged => "generation_changed",
        ResyncReason::CursorExpired => "cursor_expired",
        ResyncReason::LaggedRecovery => "lagged_recovery",
    }
}

const fn format_flow_stage(stage: MessageFlowStage) -> &'static str {
    match stage {
        MessageFlowStage::InboundReceived => "inbound_received",
        MessageFlowStage::Routed => "routed",
        MessageFlowStage::Queued => "queued",
        MessageFlowStage::Processing => "processing",
        MessageFlowStage::ResponseGenerated => "response_generated",
        MessageFlowStage::OutboundSubmitted => "outbound_submitted",
        MessageFlowStage::DeliveryAck {
            kind: DeliveryAckKind::TransportAccepted,
        } => "delivery_ack(transport)",
        MessageFlowStage::DeliveryAck {
            kind: DeliveryAckKind::RecipientRead,
        } => "delivery_ack(recipient_read)",
        MessageFlowStage::Retrying => "retrying",
        MessageFlowStage::TerminalOutcome {
            outcome: FlowTerminalOutcome::Completed,
        } => "completed",
        MessageFlowStage::TerminalOutcome {
            outcome: FlowTerminalOutcome::Failed,
        } => "failed",
        MessageFlowStage::TerminalOutcome {
            outcome: FlowTerminalOutcome::Cancelled,
        } => "cancelled",
        MessageFlowStage::TerminalOutcome {
            outcome: FlowTerminalOutcome::Dropped,
        } => "dropped",
    }
}

const fn ack_status_word(status: AckStatus, is_transport: bool) -> &'static str {
    match status {
        AckStatus::Accepted => "accepted",
        AckStatus::LocalRendered => "local_rendered",
        AckStatus::NotApplicable => "n/a",
        AckStatus::Unknown => {
            if is_transport {
                "unknown"
            } else {
                "unsupported"
            }
        }
    }
}

const fn worker_status_word(status: WorkerLifecycleStatus) -> &'static str {
    match status {
        WorkerLifecycleStatus::Running => "running",
        WorkerLifecycleStatus::NeedsInput => "needs_input",
        WorkerLifecycleStatus::Orphaned => "orphaned",
        WorkerLifecycleStatus::Completed => "completed",
        WorkerLifecycleStatus::Failed => "failed",
        WorkerLifecycleStatus::Cancelled => "cancelled",
    }
}

const fn schedule_status_word(status: ScheduleRunStatus) -> &'static str {
    match status {
        ScheduleRunStatus::Ready => "ready",
        ScheduleRunStatus::Claimed => "claimed",
        ScheduleRunStatus::Running => "running",
        ScheduleRunStatus::Completed => "completed",
        ScheduleRunStatus::Failed => "failed",
        ScheduleRunStatus::Cancelled => "cancelled",
        ScheduleRunStatus::Skipped => "skipped",
        ScheduleRunStatus::Paused => "paused",
        ScheduleRunStatus::Disabled => "disabled",
    }
}

const fn memory_op_word(op: MemoryIndexOperation) -> &'static str {
    match op {
        MemoryIndexOperation::MemoryStored => "memory_stored",
        MemoryIndexOperation::MemoryForgotten => "memory_forgotten",
        MemoryIndexOperation::DocumentIndexed => "document_indexed",
        MemoryIndexOperation::RetentionTrimmed => "retention_trimmed",
    }
}

const fn memory_outcome_word(outcome: MemoryIndexOutcome) -> &'static str {
    match outcome {
        MemoryIndexOutcome::Ok => "ok",
        MemoryIndexOutcome::Conflict => "conflict",
        MemoryIndexOutcome::Error => "error",
    }
}

fn clean_short_token(raw: &str, max_chars: usize) -> String {
    let clean = sanitize_awareness_text(raw);
    let collapsed: String = clean
        .chars()
        .map(|ch| {
            if ch.is_control() || ch == '\n' || ch == '\r' {
                ' '
            } else {
                ch
            }
        })
        .take(max_chars)
        .collect();
    collapsed.trim().to_string()
}
