use super::keys::bottom_chrome_session_entries_with_workers;
use super::layout::{BOTTOM_CHROME_MIN_HEIGHT, BottomChromeView, fullscreen_bottom_chrome_height};
use super::slash_menu::{SlashMenuEntry, SlashMenuState};
use super::status_style;
use super::{ConversationLine, ToolStatus};
use crate::agent::turn_contracts::ChatMode;
use crate::chat::action::MainQueueStatus;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(super) fn render_fullscreen_overlays<V: BottomChromeView + ?Sized>(frame: &mut Frame, frame_area: Rect, state: &V) {
    if let Some(picker) = state.saved_session_picker() {
        let area = centered_overlay_rect(frame_area, 92, 85, BOTTOM_CHROME_MIN_HEIGHT);
        frame.render_widget(Clear, area);
        render_saved_session_picker(frame, area, picker, state.ascii_fallback());
        return;
    }
    if let Some(menu) = state.slash_menu() {
        let area = slash_menu_overlay_rect(frame_area, menu, fullscreen_bottom_chrome_height(state));
        frame.render_widget(Clear, area);
        render_slash_menu(frame, area, menu, state.ascii_fallback());
    }
    // The Ctrl+G task list is part of the bottom layout (`task_panel`), not an overlay.
}

pub(super) fn centered_overlay_rect(frame_area: Rect, width_pct: u16, height_pct: u16, min_height: u16) -> Rect {
    let width = frame_area
        .width
        .saturating_mul(width_pct.min(100))
        .checked_div(100)
        .unwrap_or(frame_area.width)
        .max(1);
    let height = frame_area
        .height
        .saturating_mul(height_pct.min(100))
        .checked_div(100)
        .unwrap_or(frame_area.height)
        .max(min_height.min(frame_area.height))
        .min(frame_area.height);
    let x = frame_area.x.saturating_add(frame_area.width.saturating_sub(width) / 2);
    let y = frame_area
        .y
        .saturating_add(frame_area.height.saturating_sub(height) / 2);
    Rect { x, y, width, height }
}

pub(super) fn slash_menu_overlay_rect(frame_area: Rect, menu: &SlashMenuState, bottom_chrome_height: u16) -> Rect {
    let horizontal_margin = 2u16.min(frame_area.width.saturating_div(2));
    let width = frame_area
        .width
        .saturating_sub(horizontal_margin.saturating_mul(2))
        .clamp(1, 80);
    let visible_items = u16::try_from(menu.len().clamp(1, 10)).unwrap_or(10);
    let chrome_rows: u16 = if menu.has_effort_options() { 4 } else { 2 };
    let height = visible_items
        .saturating_add(chrome_rows)
        .min(frame_area.height.saturating_sub(bottom_chrome_height).max(1));
    let x = frame_area.x.saturating_add(horizontal_margin);
    let bottom_y = frame_area.y.saturating_add(
        frame_area
            .height
            .saturating_sub(bottom_chrome_height.min(frame_area.height)),
    );
    let y = bottom_y.saturating_sub(height);
    Rect { x, y, width, height }
}

pub(super) fn truncate_chars_with_ellipsis(input: &str, max_width: u16, ascii: bool) -> String {
    let max = usize::from(max_width);
    if max == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(input) <= max {
        return input.to_string();
    }
    let ellipsis = if ascii { "..." } else { "\u{2026}" };
    let ellipsis_cols = UnicodeWidthStr::width(ellipsis);
    if max <= ellipsis_cols {
        return ellipsis.chars().take(max).collect();
    }
    let keep = max.saturating_sub(ellipsis_cols);
    let mut width = 0usize;
    let mut truncated = String::new();
    for ch in input.chars() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width.saturating_add(ch_width) > keep {
            break;
        }
        width = width.saturating_add(ch_width);
        truncated.push(ch);
    }
    truncated.push_str(ellipsis);
    truncated
}

pub(super) const fn session_active_marker(active: bool, ascii: bool) -> &'static str {
    if !active {
        " "
    } else if ascii {
        ">"
    } else {
        "\u{25B8}"
    }
}

pub(super) const SPINNER_FRAME_MS: u64 = 150;
pub(super) const ASCII_SPINNER_FRAMES: [&str; 4] = ["-", "\\", "|", "/"];
pub(super) const UNICODE_SPINNER_FRAMES: [&str; 4] = ["⠋", "⠙", "⠹", "⠸"];

pub(super) fn current_animation_tick() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis() / u128::from(SPINNER_FRAME_MS)).unwrap_or(u64::MAX)
        })
}

pub(super) fn spinner_frame_for_tick(ascii: bool, tick: u64) -> &'static str {
    let frames = if ascii {
        &ASCII_SPINNER_FRAMES
    } else {
        &UNICODE_SPINNER_FRAMES
    };
    let idx = usize::try_from(tick % u64::try_from(frames.len()).unwrap_or(1)).unwrap_or(0);
    frames.get(idx).copied().unwrap_or("-")
}

pub(super) fn session_status_glyph_for_tick(
    entry: &crate::chat::sessions::SwitcherEntry,
    ascii: bool,
    tick: u64,
) -> &'static str {
    if entry.is_transcript() {
        return if ascii { "[T]" } else { "T" };
    }
    if entry.status == "running" {
        return spinner_frame_for_tick(ascii, tick);
    }
    if ascii {
        match entry.status {
            "needs-input" => "[?]",
            "completed" => "[x]",
            "cancelled" => "[-]",
            _ => "[!]",
        }
    } else {
        entry.status_glyph()
    }
}

pub(super) fn session_status_glyph(entry: &crate::chat::sessions::SwitcherEntry, ascii: bool) -> &'static str {
    session_status_glyph_for_tick(entry, ascii, current_animation_tick())
}

pub(super) fn active_session_visible_lines(
    view: &crate::chat::sessions::ActiveSessionView,
    visible_rows: usize,
) -> Vec<String> {
    if visible_rows == 0 || view.lines.is_empty() {
        return Vec::new();
    }
    let offset = view.scroll_offset.min(view.lines.len().saturating_sub(visible_rows));
    let end = view.lines.len().saturating_sub(offset).min(view.lines.len());
    let start = end.saturating_sub(visible_rows);
    view.lines
        .get(start..end)
        .map(|lines| lines.to_vec())
        .unwrap_or_default()
}

/// The label of a task's state in the `Viewing` row.
fn viewing_state_label(status: &str) -> String {
    match status {
        "completed" => crate::i18n::tr("chat.session.state_done"),
        "running" => crate::i18n::tr("chat.session.state_running"),
        "needs-input" => crate::i18n::tr("chat.session.state_needs_input"),
        "failed" => crate::i18n::tr("chat.session.state_failed"),
        "cancelled" => crate::i18n::tr("chat.session.state_cancelled"),
        "cancelling" => crate::i18n::tr("chat.session.state_cancelling"),
        "awaiting-commit" => crate::i18n::tr("chat.session.state_awaiting_commit"),
        "ready" => crate::i18n::tr("chat.session.state_ready"),
        other => other.to_owned(),
    }
}

fn short_parent_header_tag(parent_key: &str) -> Option<String> {
    let trimmed = parent_key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let tail = trimmed.rsplit_once(':').map_or(trimmed, |(_, rest)| rest);
    let decoded = tail.replace("%3A", ":");
    let short: String = decoded.chars().take(8).collect();
    (!short.is_empty()).then(|| format!("parent:{short}"))
}

/// The one highlighted row that opens a child view: ` Viewing #<n> <kind> ·
/// [<child_id> · <agent> · <origin>] · parent:<chat_id> · <state> · <elapsed> ·
/// ←→ switch · Esc back to main chat`, padded to `width`.
/// When the width is short, parts drop from the right while keeping explicit
/// child/parent identity whenever space permits.
pub(super) fn viewing_header_text(
    seq: u64,
    kind: &str,
    entry: Option<&crate::chat::sessions::SwitcherEntry>,
    width: u16,
    ascii: bool,
) -> String {
    let sep_char = if ascii { "|" } else { "\u{00B7}" };
    let dot = format!(" {sep_char} ");
    let seq_str = seq.to_string();
    let head = crate::i18n::tr_args("chat.view.viewing_head", &[("seq", &seq_str), ("kind", kind)]);
    let identity = entry
        .and_then(crate::chat::sessions::SwitcherEntry::scoped_identity)
        .or_else(|| crate::chat::sessions::focus::lookup_active_view_identity(seq, kind));
    let (child_full, child_short) = identity.as_ref().map_or((None, None), |id| {
        if id.logical_id.trim().is_empty() {
            return (None, None);
        }
        let short_id: String = id.logical_id.chars().take(8).collect();
        let short_tag = format!("[{short_id}]");
        let mut detail_parts = vec![short_id];
        if let Some(agent) = id.agent_id.as_deref().filter(|a| !a.is_empty()) {
            detail_parts.push(agent.to_string());
        }
        if let Some(origin) = id.origin.as_deref().filter(|o| !o.is_empty()) {
            detail_parts.push(origin.to_string());
        }
        let full_tag = format!("[{}]", detail_parts.join(&dot));
        (Some(full_tag), Some(short_tag))
    });
    let parent_tag = identity
        .as_ref()
        .and_then(|id| id.parent_session_key.as_deref())
        .and_then(short_parent_header_tag);

    let state = entry.map(|entry| viewing_state_label(entry.status));
    let elapsed = entry.map(crate::chat::sessions::SwitcherEntry::elapsed_label);
    let switch_keys = if ascii { "Left/Right" } else { "\u{2190}\u{2192}" };
    let switch = crate::i18n::tr_args("chat.view.hint_switch", &[("keys", switch_keys)]);
    let esc_main = crate::i18n::tr("chat.view.hint_esc_main");
    let esc_back = crate::i18n::tr("chat.view.hint_esc_back");
    let join = |parts: &[Option<&str>]| -> String {
        let mut text = head.clone();
        for part in parts.iter().flatten() {
            text.push_str(&dot);
            text.push_str(part);
        }
        text
    };
    let state = state.as_deref();
    let elapsed = elapsed.as_deref();
    let child_full = child_full.as_deref();
    let child_short = child_short.as_deref();
    let parent_tag = parent_tag.as_deref();
    let candidates = [
        join(&[
            child_full,
            parent_tag,
            state,
            elapsed,
            Some(switch.as_str()),
            Some(esc_main.as_str()),
        ]),
        join(&[
            child_short,
            parent_tag,
            state,
            elapsed,
            Some(switch.as_str()),
            Some(esc_main.as_str()),
        ]),
        join(&[child_full, parent_tag, state, elapsed, Some(esc_main.as_str())]),
        join(&[child_short, parent_tag, state, elapsed, Some(esc_main.as_str())]),
        join(&[child_short, parent_tag, state, Some(esc_main.as_str())]),
        join(&[child_short, parent_tag, state, Some(esc_back.as_str())]),
        join(&[child_short, parent_tag, Some(esc_back.as_str())]),
        join(&[state, elapsed, Some(switch.as_str()), Some(esc_main.as_str())]),
        join(&[state, elapsed, Some(esc_main.as_str())]),
        join(&[state, Some(esc_main.as_str())]),
        join(&[state, Some(esc_back.as_str())]),
        join(&[Some(esc_back.as_str())]),
        head.clone(),
    ];
    let max = usize::from(width);
    let text = candidates
        .into_iter()
        .find(|text| UnicodeWidthStr::width(text.as_str()) <= max)
        .unwrap_or_else(|| truncate_chars_with_ellipsis(&head, width, ascii));
    let pad = max.saturating_sub(UnicodeWidthStr::width(text.as_str()));
    format!("{text}{}", " ".repeat(pad))
}

/// Style of the `Viewing` row: bold on the same deep ink-green bar as the selected task row.
pub(super) fn viewing_header_style() -> Style {
    Style::default()
        .fg(status_style::jade_white())
        .bg(status_style::ink_bg())
        .add_modifier(Modifier::BOLD)
}

#[allow(dead_code)]
pub(super) fn render_active_session_view(
    frame: &mut Frame,
    area: Rect,
    view: &crate::chat::sessions::ActiveSessionView,
    entry: Option<&crate::chat::sessions::SwitcherEntry>,
    ascii: bool,
) {
    render_active_session_view_with_awareness(frame, area, view, entry, None, ascii);
}

pub(super) fn render_active_session_view_with_awareness(
    frame: &mut Frame,
    area: Rect,
    view: &crate::chat::sessions::ActiveSessionView,
    entry: Option<&crate::chat::sessions::SwitcherEntry>,
    awareness_view: Option<&crate::chat::awareness_client::AwarenessViewState>,
    ascii: bool,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let mut lines: Vec<Line<'_>> = Vec::new();
    let max_width = area.width.saturating_sub(1);
    if view.kind == super::awareness_panel::AWARENESS_VIEW_KIND {
        let section_idx = usize::try_from(view.seq.saturating_sub(1)).unwrap_or(0);
        let section = crate::chat::awareness_client::AwarenessSection::ALL
            .get(section_idx)
            .copied()
            .unwrap_or_default();
        let header = super::awareness_panel::awareness_header_text(
            section,
            awareness_view,
            chrono::Utc::now().timestamp_millis(),
            area.width,
            ascii,
        );
        lines.push(Line::from(Span::styled(header, viewing_header_style())));
        let body_rows = usize::from(area.height.saturating_sub(1));
        for line in active_session_visible_lines(view, body_rows) {
            let fg = super::awareness_panel::awareness_body_line_color(&line);
            lines.push(Line::from(Span::styled(
                truncate_chars_with_ellipsis(&line, max_width, ascii),
                Style::default().fg(fg),
            )));
        }
        let widget = Paragraph::new(Text::from(lines)).style(Style::default().bg(Color::Black));
        frame.render_widget(widget, area);
        return;
    }
    let marker = if ascii { ">" } else { "\u{25B8}" };
    let prefix = if view.kind == crate::chat::sessions::model::ManagedKind::Transcript.as_str() {
        let rule = if ascii { "-" } else { "\u{2500}" };
        crate::i18n::tr_args("chat.view.header_transcript", &[("rule", rule)])
    } else if view.kind == crate::chat::sessions::model::ManagedKind::Diff.as_str() {
        crate::i18n::tr_args("chat.view.header_diff", &[("marker", marker)])
    } else if view.kind == crate::chat::sessions::model::ManagedKind::Worker.as_str() {
        let seq = view.seq.to_string();
        crate::i18n::tr_args("chat.view.header_worker", &[("marker", marker), ("seq", &seq)])
    } else {
        String::new()
    };
    let suffix = if view.truncated {
        crate::i18n::tr("chat.view.output_truncated")
    } else {
        String::new()
    };
    let fixed_cols = UnicodeWidthStr::width(prefix.as_str()).saturating_add(UnicodeWidthStr::width(suffix.as_str()));
    let viewing = prefix.is_empty();
    let header = if viewing {
        viewing_header_text(view.seq, &view.kind, entry, area.width, ascii)
    } else if fixed_cols >= usize::from(max_width) {
        truncate_chars_with_ellipsis(&format!("{}{}", prefix.trim_end(), suffix), max_width, ascii)
    } else {
        let title_budget = u16::try_from(usize::from(max_width).saturating_sub(fixed_cols)).unwrap_or(u16::MAX);
        format!(
            "{prefix}{}{suffix}",
            truncate_chars_with_ellipsis(&view.title, title_budget, ascii)
        )
    };
    let header_style = if viewing {
        viewing_header_style()
    } else {
        Style::default()
            .fg(status_style::emerald())
            .add_modifier(Modifier::BOLD)
    };
    lines.push(Line::from(Span::styled(header, header_style)));

    let body_rows = usize::from(area.height.saturating_sub(1));
    for line in active_session_visible_lines(view, body_rows) {
        lines.push(Line::from(Span::styled(
            truncate_chars_with_ellipsis(&line, max_width, ascii),
            Style::default().fg(
                if view.kind == crate::chat::sessions::model::ManagedKind::Worker.as_str() {
                    if matches!(line.as_str(), "completion: ready" | "completion: pending") {
                        status_style::attention()
                    } else {
                        line.strip_prefix("state: ")
                            .map_or(Color::White, status_style::session_color)
                    }
                } else {
                    Color::White
                },
            ),
        )));
    }
    let widget = Paragraph::new(Text::from(lines)).style(Style::default().bg(Color::Black));
    frame.render_widget(widget, area);
}

pub(super) fn render_saved_session_picker_row(
    entry: &crate::chat::session::SavedSessionPickerEntry,
    narrow: bool,
    max_width: u16,
    ascii: bool,
) -> String {
    if max_width == 0 {
        return String::new();
    }
    let title = if entry.title.trim().is_empty() {
        crate::i18n::tr("chat.picker.untitled")
    } else {
        entry.title.clone()
    };
    let title = if entry.is_current {
        crate::i18n::tr_args("chat.picker.current_suffix", &[("title", &title)])
    } else {
        title
    };
    let turns_str = entry.turn_count.to_string();
    let turns_label = crate::i18n::tr_args("chat.picker.turns_meta", &[("count", &turns_str)]);
    let meta = if narrow {
        turns_label
    } else {
        format!(
            "{turns_label} | {}/{} | {}",
            crate::providers::redact_endpoint_userinfo(&entry.provider),
            entry.model,
            entry.updated_at.format("%Y-%m-%d %H:%M")
        )
    };
    truncate_chars_with_ellipsis(&format!("{title} | {meta}"), max_width, ascii)
}

pub(super) fn render_saved_session_picker(
    frame: &mut Frame,
    area: Rect,
    picker: &crate::chat::session::SavedSessionPickerState,
    ascii: bool,
) {
    let marker = session_active_marker(true, ascii);
    let block = Block::default()
        .borders(Borders::TOP)
        .title(crate::i18n::tr("chat.picker.title"))
        .border_style(Style::default().fg(status_style::emerald()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }

    let hint_rows: u16 = 1;
    let list_height = inner.height.saturating_sub(hint_rows) as usize;
    if picker.is_empty() {
        let empty =
            Paragraph::new(crate::i18n::tr("chat.picker.empty")).style(Style::default().fg(status_style::context()));
        frame.render_widget(empty, inner);
        return;
    }

    let total = picker.len();
    let selected = picker.selected.min(total.saturating_sub(1));
    let start = if list_height == 0 || total <= list_height {
        0
    } else {
        let half = list_height / 2;
        selected.saturating_sub(half).min(total.saturating_sub(list_height))
    };
    let end = (start + list_height).min(total);
    let narrow = inner.width < 64;
    let mut lines: Vec<Line<'_>> = Vec::with_capacity(list_height.saturating_add(1));
    for (idx, entry) in picker.entries.get(start..end).unwrap_or(&[]).iter().enumerate() {
        let abs = start + idx;
        let is_selected = abs == selected;
        let head = if is_selected {
            format!("{marker} ")
        } else {
            "  ".to_string()
        };
        let body = render_saved_session_picker_row(entry, narrow, inner.width.saturating_sub(2), ascii);
        let style = if is_selected {
            Style::default()
                .fg(status_style::jade_white())
                .bg(status_style::ink_bg())
                .add_modifier(Modifier::BOLD)
        } else if entry.is_current {
            Style::default().fg(status_style::active())
        } else {
            Style::default().fg(status_style::jade_white())
        };
        lines.push(Line::from(Span::styled(format!("{head}{body}"), style)));
    }

    let hidden = total.saturating_sub(end).saturating_add(start);
    let hint = if hidden > 0 {
        let count = hidden.to_string();
        crate::i18n::tr_args("chat.picker.hint_more", &[("count", &count)])
    } else {
        crate::i18n::tr("chat.picker.hint")
    };
    let hint = if ascii {
        hint.replace('\u{2191}', "Up").replace('\u{2193}', "Down")
    } else {
        hint
    };
    lines.push(Line::from(Span::styled(
        hint,
        Style::default().fg(status_style::context()),
    )));

    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

pub(super) fn slash_menu_command_spans(entry: &SlashMenuEntry, filter: &str, selected: bool) -> Vec<Span<'static>> {
    let style = if selected {
        Style::default()
            .fg(status_style::jade_white())
            .bg(status_style::ink_bg())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(status_style::active()).add_modifier(Modifier::BOLD)
    };
    let highlight = if selected {
        Style::default()
            .fg(status_style::ink_dark())
            .bg(status_style::active())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(status_style::attention())
            .add_modifier(Modifier::BOLD)
    };
    let filter = filter.trim_start_matches('/').to_ascii_lowercase();
    let name = entry.label.clone();
    if filter.is_empty() {
        return vec![Span::styled(name, style)];
    }
    let name_without_slash = entry.label.trim_start_matches('/');
    let Some(pos) = name_without_slash.to_ascii_lowercase().find(&filter) else {
        return vec![Span::styled(name, style)];
    };
    let start = pos.saturating_add(1);
    let end = start.saturating_add(filter.len()).min(entry.label.len());
    let mut spans = Vec::new();
    if let Some(prefix) = entry.label.get(..start)
        && !prefix.is_empty()
    {
        spans.push(Span::styled(prefix.to_string(), style));
    }
    if let Some(matched) = entry.label.get(start..end)
        && !matched.is_empty()
    {
        spans.push(Span::styled(matched.to_string(), highlight));
    }
    if let Some(suffix) = entry.label.get(end..)
        && !suffix.is_empty()
    {
        spans.push(Span::styled(suffix.to_string(), style));
    }
    spans
}

fn render_effort_footer_line(entry: Option<&SlashMenuEntry>, max_width: u16, ascii: bool) -> Line<'static> {
    let budget = usize::from(max_width);
    if budget == 0 {
        return Line::default();
    }
    let label = " Effort  ";
    let label_style = Style::default()
        .fg(status_style::jade_white())
        .add_modifier(Modifier::BOLD);
    let Some(entry) = entry.filter(|entry| !entry.effort_options.is_empty()) else {
        let mut spans = vec![Span::styled(label, label_style)];
        let rest_budget = budget.saturating_sub(UnicodeWidthStr::width(label));
        if rest_budget > 0 {
            let note = truncate_chars_with_ellipsis(
                "not configurable for this model",
                u16::try_from(rest_budget).unwrap_or(u16::MAX),
                ascii,
            );
            spans.push(Span::styled(note, Style::default().fg(status_style::muted_text())));
        }
        return Line::from(spans);
    };

    let left = if ascii { "< " } else { "\u{25C0} " };
    let right = if ascii { " >" } else { " \u{25B6}" };
    let hint = if ascii { "  Left/Right" } else { "  \u{2190}/\u{2192}" };
    let arrow_style = Style::default().fg(status_style::active()).add_modifier(Modifier::BOLD);
    let active_pill_style = Style::default()
        .fg(status_style::ink_dark())
        .bg(status_style::active())
        .add_modifier(Modifier::BOLD);
    let inactive_style = Style::default().fg(status_style::jade_white());
    let hint_style = Style::default().fg(status_style::muted_text());

    let sep = " ";
    let pills_width: usize = entry
        .effort_options
        .iter()
        .map(|opt| UnicodeWidthStr::width(opt.as_str()).saturating_add(2))
        .sum::<usize>()
        .saturating_add(entry.effort_options.len().saturating_sub(1).saturating_mul(sep.len()));
    let base_width = UnicodeWidthStr::width(label)
        .saturating_add(UnicodeWidthStr::width(left))
        .saturating_add(pills_width)
        .saturating_add(UnicodeWidthStr::width(right));
    let hint_width = UnicodeWidthStr::width(hint);

    if base_width <= budget {
        let mut spans = Vec::with_capacity(entry.effort_options.len().saturating_mul(2).saturating_add(4));
        spans.push(Span::styled(label, label_style));
        spans.push(Span::styled(left, arrow_style));
        for (idx, opt) in entry.effort_options.iter().enumerate() {
            if idx > 0 {
                spans.push(Span::raw(sep));
            }
            let style = if idx == entry.effort_index {
                active_pill_style
            } else {
                inactive_style
            };
            spans.push(Span::styled(format!(" {opt} "), style));
        }
        spans.push(Span::styled(right, arrow_style));
        if base_width.saturating_add(hint_width) <= budget {
            spans.push(Span::styled(hint, hint_style));
        }
        return Line::from(spans);
    }

    let current = entry.selected_effort().unwrap_or("");
    let counter = format!(
        " ({}/{})",
        entry.effort_index.saturating_add(1),
        entry.effort_options.len()
    );
    let mut spans = vec![
        Span::styled(label, label_style),
        Span::styled(left, arrow_style),
        Span::styled(format!(" {current} "), active_pill_style),
        Span::styled(right, arrow_style),
        Span::styled(counter, hint_style),
    ];
    let compact_width: usize = spans.iter().map(|s| UnicodeWidthStr::width(s.content.as_ref())).sum();
    if compact_width > budget {
        spans.pop();
    }
    Line::from(spans)
}

pub(super) fn render_slash_menu_row(
    entry: &SlashMenuEntry,
    filter: &str,
    selected: bool,
    max_width: u16,
    ascii: bool,
) -> Line<'static> {
    let base_style = if selected {
        Style::default()
            .fg(status_style::jade_white())
            .bg(status_style::ink_bg())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(status_style::jade_white())
    };
    if max_width == 0 {
        return Line::default();
    }
    let command_width = 18usize.min(usize::from(max_width));
    let mut spans = slash_menu_command_spans(entry, filter, selected);
    let usage_tail = if entry.args_hint.is_empty() {
        String::new()
    } else {
        format!(" {}", entry.args_hint)
    };
    let usage_cols = entry.label.chars().count().saturating_add(usage_tail.chars().count());
    if !usage_tail.is_empty() && usage_cols <= command_width {
        spans.push(Span::styled(usage_tail, base_style));
    }
    let used_cols = usage_cols.min(command_width);
    let prefix_cols = if used_cols < command_width {
        spans.push(Span::styled(" ".repeat(command_width - used_cols), base_style));
        command_width
    } else {
        spans.push(Span::styled(" ", base_style));
        usage_cols.saturating_add(1)
    };
    let description_budget = usize::from(max_width).saturating_sub(prefix_cols);
    if description_budget > 0 {
        let description = truncate_chars_with_ellipsis(
            &entry.description,
            u16::try_from(description_budget).unwrap_or(u16::MAX),
            ascii,
        );
        let desc_cols = UnicodeWidthStr::width(description.as_str());
        let desc_style = if selected {
            base_style
        } else {
            Style::default().fg(status_style::muted_text())
        };
        spans.push(Span::styled(description, desc_style));
        if selected {
            let pad = description_budget.saturating_sub(desc_cols);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), base_style));
            }
        }
    }
    Line::from(spans)
}

pub(super) fn render_slash_menu(frame: &mut Frame, area: Rect, menu: &SlashMenuState, ascii: bool) {
    let title = if menu.has_effort_options() {
        "Models".to_string()
    } else {
        crate::i18n::tr("chat.slash.title")
    };
    let block = Block::default()
        .borders(Borders::TOP)
        .title(title)
        .border_style(Style::default().fg(status_style::emerald()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }

    let show_effort_footer = menu.has_effort_options() && inner.height >= 4;
    let footer_rows: u16 = if show_effort_footer { 3 } else { 1 };
    let list_height = inner.height.saturating_sub(footer_rows) as usize;
    if menu.is_empty() {
        return;
    }

    let total = menu.len();
    let selected = menu.selected.min(total.saturating_sub(1));
    let start = if list_height == 0 || total <= list_height {
        0
    } else {
        let half = list_height / 2;
        selected.saturating_sub(half).min(total.saturating_sub(list_height))
    };
    let end = (start + list_height).min(total);
    let marker = session_active_marker(true, ascii);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(list_height.saturating_add(usize::from(footer_rows)));
    for (idx, entry) in menu.entries.get(start..end).unwrap_or(&[]).iter().enumerate() {
        let abs = start + idx;
        let selected = abs == selected;
        let mut row_spans = Vec::new();
        let head = if selected {
            format!("{marker} ")
        } else {
            "  ".to_string()
        };
        let head_style = if selected {
            Style::default()
                .fg(status_style::jade_white())
                .bg(status_style::ink_bg())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(status_style::jade_white())
        };
        row_spans.push(Span::styled(head, head_style));
        row_spans
            .extend(render_slash_menu_row(entry, &menu.filter, selected, inner.width.saturating_sub(2), ascii).spans);
        lines.push(Line::from(row_spans));
    }

    let hidden = total.saturating_sub(end).saturating_add(start);
    if show_effort_footer {
        let rule = (if ascii { "-" } else { "\u{2500}" }).repeat(usize::from(inner.width));
        lines.push(Line::from(Span::styled(
            rule,
            Style::default().fg(status_style::context()),
        )));
        lines.push(render_effort_footer_line(menu.selected_entry(), inner.width, ascii));
        let more = if hidden > 0 {
            if ascii {
                format!(" | +{hidden} more")
            } else {
                format!(" \u{00B7} +{hidden} more")
            }
        } else {
            String::new()
        };
        let footer_hint = if ascii {
            format!(" Up/Down model | Left/Right effort | Enter apply | Esc close{more}")
        } else {
            format!(
                " \u{2191}/\u{2193} model \u{00B7} \u{2190}/\u{2192} effort \u{00B7} Enter apply \u{00B7} Esc close{more}"
            )
        };
        let footer_hint = truncate_chars_with_ellipsis(&footer_hint, inner.width, ascii);
        lines.push(Line::from(Span::styled(
            footer_hint,
            Style::default().fg(status_style::muted_text()),
        )));
    } else {
        let hint = if hidden > 0 {
            let count = hidden.to_string();
            crate::i18n::tr_args("chat.slash.hint_more", &[("count", &count)])
        } else {
            crate::i18n::tr("chat.slash.hint")
        };
        let hint = if ascii {
            hint.replace('\u{2191}', "Up").replace('\u{2193}', "Down")
        } else {
            hint
        };
        lines.push(Line::from(Span::styled(
            hint,
            Style::default().fg(status_style::muted_text()),
        )));
    }

    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

/// The countdown of the turn's provider wait (`waiting: rate limit 9m58s`),
/// `None` when the turn does not wait or the wait ended.
pub(super) fn render_provider_wait<V: BottomChromeView + ?Sized>(state: &V) -> Option<String> {
    let wait = state.provider_wait()?;
    let left = wait.seconds_left(chrono::Utc::now())?;
    let elapsed = crate::chat::sessions::model::format_elapsed_compact(left);
    Some(crate::i18n::tr_args(
        "chat.status.waiting",
        &[("label", wait.label), ("elapsed", &elapsed)],
    ))
}

pub(super) fn render_main_queue_status(status: MainQueueStatus) -> Option<String> {
    if status.queued == 0 && status.priority == 0 {
        return None;
    }
    let queued = status.queued.to_string();
    if status.priority > 0 {
        let priority = status.priority.to_string();
        Some(crate::i18n::tr_args(
            "chat.status.queue_priority",
            &[("queued", &queued), ("priority", &priority)],
        ))
    } else {
        Some(crate::i18n::tr_args("chat.status.queue", &[("queued", &queued)]))
    }
}

pub(crate) fn turn_elapsed_ms(started_at_ms: i64) -> u64 {
    let elapsed_ms = chrono::Utc::now()
        .timestamp_millis()
        .saturating_sub(started_at_ms)
        .max(0);
    u64::try_from(elapsed_ms).unwrap_or(u64::MAX)
}

/// The turn timer: `0.8s`, `5s`, `1m07s`.
pub(super) fn format_turn_duration(duration_ms: u64) -> String {
    if duration_ms < 1_000 {
        return format!("0.{}s", duration_ms / 100);
    }
    let seconds = duration_ms / 1_000;
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    }
}

pub(super) fn format_worker_tokens_compact(tokens: u64) -> String {
    if tokens >= 1_000 {
        let whole = tokens / 1_000;
        let decimal = (tokens % 1_000) / 100;
        if decimal == 0 {
            format!("{whole}k")
        } else {
            format!("{whole}.{decimal}k")
        }
    } else {
        tokens.to_string()
    }
}

pub fn execution_activity_active_for_view<V: BottomChromeView + ?Sized>(state: &V) -> bool {
    state.streaming().is_some()
        || state.conversation_lines().iter().any(|line| {
            matches!(
                line,
                ConversationLine::ToolResult {
                    status: ToolStatus::Running,
                    ..
                }
            )
        })
}

pub fn bottom_running_entry_active_for_view<V: BottomChromeView + ?Sized>(state: &V) -> bool {
    bottom_chrome_session_entries_with_workers(state.sessions_entries(), state.provider_worker_status(), state.focus())
        .iter()
        .any(|entry| entry.status == "running")
}

pub fn periodic_redraw_active_for_view<V: BottomChromeView + ?Sized>(state: &V) -> bool {
    execution_activity_active_for_view(state)
        || bottom_running_entry_active_for_view(state)
        || render_provider_wait(state).is_some()
        || super::exit_confirm::armed()
}

pub(super) const fn cycle_chat_mode(mode: ChatMode) -> ChatMode {
    match mode {
        ChatMode::Plan => ChatMode::Edit,
        ChatMode::Edit => ChatMode::Auto,
        ChatMode::Auto => ChatMode::Plan,
    }
}
