//! Background-task panel of the fullscreen chat: the rows between the input and
//! the status line.
//!
//! Passive state: shown whenever a background task runs, rows only (no title,
//! no hint), at most [`PASSIVE_MAX_ROWS`] rows and a dim `... N more` row. The
//! input keeps the focus. Focused state (Down at the end of the conversation,
//! or Ctrl+G): the same place, a selection marker, up to [`FOCUSED_MAX_ROWS`]
//! rows and one hint row. With no task running, Ctrl+G lists the finished
//! tasks under a title row. The panel is part of the bottom layout: the
//! conversation viewport shrinks by its height.

use super::layout::BottomChromeView;
use super::render_chrome::{render_switcher_row, session_active_marker, session_status_glyph};
use super::status_style;
use super::views::switcher_task_entries;
use crate::chat::sessions::SwitcherEntry;
use crate::chat::sessions::model::ManagedKind;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Paragraph};

/// Task rows of the passive panel.
pub(super) const PASSIVE_MAX_ROWS: usize = 5;
/// Task rows of the focused list.
pub(super) const FOCUSED_MAX_ROWS: usize = 10;
/// Conversation rows the panel leaves free on a short terminal.
pub(super) const MIN_CONVERSATION_ROWS: u16 = 6;

fn is_task(entry: &SwitcherEntry) -> bool {
    [ManagedKind::Agent, ManagedKind::Shell, ManagedKind::Pty]
        .iter()
        .any(|kind| entry.kind == kind.as_str())
}

/// Rows of the passive panel: the running tasks (oldest first), then the tasks
/// that finished after the oldest running one started. Empty when no task runs.
pub(super) fn passive_task_entries(entries: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    let mut running: Vec<&SwitcherEntry> = entries
        .iter()
        .filter(|entry| is_task(entry) && entry.status == "running")
        .collect();
    running.sort_by_key(|entry| entry.created_at);
    let Some(oldest) = running.first().map(|entry| entry.created_at) else {
        return Vec::new();
    };
    let mut finished: Vec<&SwitcherEntry> = entries
        .iter()
        .filter(|entry| is_task(entry) && entry.is_terminal() && entry.updated_at >= oldest)
        .collect();
    finished.sort_by_key(|entry| entry.created_at);
    running.into_iter().chain(finished).cloned().collect()
}

/// Whether a background task is running (the passive panel is shown).
pub fn task_panel_has_running(entries: &[SwitcherEntry]) -> bool {
    !passive_task_entries(entries).is_empty()
}

/// Entries of the focused list: the passive rows while a task runs, otherwise
/// every task (the finished ones).
pub(super) fn entries_for_panel_focus(sessions: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    let passive = passive_task_entries(sessions);
    if passive.is_empty() {
        switcher_task_entries(sessions)
    } else {
        passive
    }
}

struct Plan {
    title: bool,
    hint: bool,
    rows: usize,
    total: usize,
}

impl Plan {
    fn new(total: usize, cap: usize, title: bool, hint: bool, max_height: u16) -> Self {
        let fixed = usize::from(title).saturating_add(usize::from(hint));
        let max = usize::from(max_height);
        let mut rows = total.min(cap);
        while rows > 1 && fixed.saturating_add(rows).saturating_add(usize::from(rows < total)) > max {
            rows = rows.saturating_sub(1);
        }
        Self {
            title,
            hint,
            rows,
            total,
        }
    }

    fn height(&self) -> u16 {
        let height = if self.total == 0 {
            usize::from(self.title).saturating_add(1)
        } else {
            usize::from(self.title)
                .saturating_add(self.rows)
                .saturating_add(usize::from(self.rows < self.total))
                .saturating_add(usize::from(self.hint))
        };
        u16::try_from(height).unwrap_or(u16::MAX)
    }
}

fn panel_plan<V: BottomChromeView + ?Sized>(state: &V, max_height: u16) -> Option<Plan> {
    if state.saved_session_picker().is_some() {
        return None;
    }
    let passive = passive_task_entries(state.sessions_entries()).len();
    if let Some(switcher) = state.switcher() {
        return Some(Plan::new(
            switcher.len(),
            FOCUSED_MAX_ROWS,
            passive == 0,
            true,
            max_height,
        ));
    }
    if passive == 0 || state.pending_tool_approval().is_some() || state.active_session_view().is_some() {
        return None;
    }
    Some(Plan::new(passive, PASSIVE_MAX_ROWS, false, false, max_height))
}

/// Rows the panel takes below the input, given the frame height and the height
/// of the rest of the bottom chrome. Never leaves the conversation without a
/// row; keeps [`MIN_CONVERSATION_ROWS`] when the rows can be reduced.
pub(super) fn task_panel_height<V: BottomChromeView + ?Sized>(state: &V, total_height: u16, chrome_height: u16) -> u16 {
    let avail = total_height.saturating_sub(chrome_height);
    let max = avail.saturating_sub(MIN_CONVERSATION_ROWS);
    panel_plan(state, max).map_or(0, |plan| plan.height().min(avail.saturating_sub(1)))
}

pub(super) fn render_task_panel<V: BottomChromeView + ?Sized>(frame: &mut Frame, area: Rect, state: &V) {
    if area.height == 0 {
        return;
    }
    let Some(plan) = panel_plan(state, area.height) else {
        return;
    };
    let ascii = state.ascii_fallback();
    let (entries, selected) = match state.switcher() {
        Some(switcher) => (switcher.entries.clone(), Some(switcher.selected)),
        None => (passive_task_entries(state.sessions_entries()), None),
    };
    let inner = if plan.title {
        let block = Block::default()
            .borders(Borders::TOP)
            .title(" Background tasks (Ctrl+G) ")
            .border_style(Style::default().fg(Color::Blue));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if inner.height == 0 {
        return;
    }
    if entries.is_empty() {
        let empty = Paragraph::new(" No background tasks. Start one with /bg <prompt>. Esc back to chat. ")
            .style(Style::default().fg(Color::DarkGray));
        frame.render_widget(empty, inner);
        return;
    }

    let marker = session_active_marker(true, ascii);
    let total = entries.len();
    let rows = plan.rows;
    let start = if rows == 0 || total <= rows {
        0
    } else {
        selected
            .unwrap_or(0)
            .saturating_sub(rows / 2)
            .min(total.saturating_sub(rows))
    };
    let end = start.saturating_add(rows).min(total);
    let narrow = inner.width < 48;
    let mut lines: Vec<Line<'_>> = Vec::with_capacity(rows.saturating_add(2));
    for (idx, entry) in entries.get(start..end).unwrap_or(&[]).iter().enumerate() {
        let is_selected = selected == Some(start.saturating_add(idx));
        let head = if is_selected {
            format!("{marker} ")
        } else {
            "  ".to_string()
        };
        let glyph = session_status_glyph(entry, ascii);
        let body = render_switcher_row(entry, glyph, narrow, inner.width.saturating_sub(2));
        let mut style = Style::default().fg(status_style::session_color(entry.status));
        if is_selected {
            style = style.bg(Color::DarkGray).add_modifier(Modifier::BOLD);
            if status_style::session_color(entry.status) == status_style::CONTEXT {
                style = style.fg(Color::White);
            }
        }
        lines.push(Line::from(Span::styled(format!("{head}{body}"), style)));
    }
    let hidden = total.saturating_sub(end).saturating_add(start);
    if hidden > 0 {
        let ellipsis = if ascii { "..." } else { "\u{2026}" };
        lines.push(Line::from(Span::styled(
            format!("  {ellipsis} {hidden} more"),
            Style::default().fg(Color::DarkGray),
        )));
    }
    if plan.hint {
        let hint = " \u{2191}\u{2193} move \u{00B7} Enter open \u{00B7} Esc back to chat ".to_string();
        let hint = if ascii {
            hint.replace('\u{2191}', "Up").replace('\u{2193}', "Down")
        } else {
            hint
        };
        lines.push(Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}
