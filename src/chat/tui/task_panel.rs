//! Background-task block of the fullscreen chat: the last rows of the screen,
//! under the status line (one blank row between them on a tall terminal).
//!
//! A title row (`Background tasks - N running`, the key hint right-aligned),
//! then one row per task in three columns (marker, id and kind; summary; time
//! at the right edge): at most [`PASSIVE_MAX_ROWS`] rows while the input keeps
//! the focus, [`FOCUSED_MAX_ROWS`] with the selection when the block has the
//! focus (Down at the end of the conversation, or Ctrl+G), and a dim
//! `... N more` row when more exist. The block is part of the bottom layout:
//! the conversation viewport shrinks by its height.

use super::layout::BottomChromeView;
use super::render_chrome::{session_active_marker, session_status_glyph, truncate_chars_with_ellipsis};
use super::status_style;
use super::views::{switcher_entry_display_id, switcher_task_entries};
use crate::chat::sessions::SwitcherEntry;
use crate::chat::sessions::model::ManagedKind;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

/// Task rows of the passive panel.
pub(super) const PASSIVE_MAX_ROWS: usize = 5;
/// Task rows of the focused list.
pub(super) const FOCUSED_MAX_ROWS: usize = 10;
/// Conversation rows the panel leaves free on a short terminal.
pub(super) const MIN_CONVERSATION_ROWS: u16 = 6;
/// The blank row above the block is dropped below this many terminal rows.
const BLANK_ROW_MIN_TERMINAL_ROWS: u16 = 16;

/// Rows the block takes under the status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PanelRows {
    /// The blank separator row between the status line and the block.
    pub blank: u16,
    /// The block itself (title and task rows).
    pub block: u16,
}

impl PanelRows {
    pub(super) const fn total(self) -> u16 {
        self.blank.saturating_add(self.block)
    }
}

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
    rows: usize,
    total: usize,
}

impl Plan {
    /// Title, `rows` task rows and a more-row when tasks are hidden. The rows
    /// shrink (never below one) before the title row is dropped.
    fn new(total: usize, cap: usize, max_height: u16) -> Self {
        let max = usize::from(max_height);
        let height = |rows: usize| 1usize.saturating_add(rows).saturating_add(usize::from(rows < total));
        let mut rows = total.min(cap);
        while rows > 1 && height(rows) > max {
            rows = rows.saturating_sub(1);
        }
        Self {
            title: total == 0 || height(rows) <= max,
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
        };
        u16::try_from(height).unwrap_or(u16::MAX)
    }
}

fn panel_plan<V: BottomChromeView + ?Sized>(state: &V, max_height: u16) -> Option<Plan> {
    if state.saved_session_picker().is_some() {
        return None;
    }
    if let Some(switcher) = state.switcher() {
        let mut entries = switcher.entries.clone();
        append_new_tasks(&mut entries, state.sessions_entries());
        return Some(Plan::new(entries.len(), FOCUSED_MAX_ROWS, max_height));
    }
    let passive = passive_task_entries(state.sessions_entries()).len();
    if passive == 0 || state.pending_tool_approval().is_some() || state.active_session_view().is_some() {
        return None;
    }
    Some(Plan::new(passive, PASSIVE_MAX_ROWS, max_height))
}

/// Whether the block is on screen. While it is, the status line leaves out the
/// background-task segments the block replaces.
pub(super) fn task_block_shown<V: BottomChromeView + ?Sized>(state: &V) -> bool {
    panel_plan(state, u16::MAX).is_some()
}

/// Rows the block takes under the status line, given the frame height and the
/// height of the rest of the bottom chrome. Keeps [`MIN_CONVERSATION_ROWS`]
/// when the rows can be reduced and never leaves the conversation without a
/// row.
pub(super) fn task_panel_rows<V: BottomChromeView + ?Sized>(
    state: &V,
    total_height: u16,
    chrome_height: u16,
) -> PanelRows {
    let none = PanelRows { blank: 0, block: 0 };
    let avail = total_height.saturating_sub(chrome_height);
    let blank = u16::from(total_height >= BLANK_ROW_MIN_TERMINAL_ROWS);
    let max = avail.saturating_sub(MIN_CONVERSATION_ROWS).saturating_sub(blank);
    let Some(plan) = panel_plan(state, max) else {
        return none;
    };
    let block = plan.height().min(avail.saturating_sub(1).saturating_sub(blank));
    if block == 0 {
        return none;
    }
    PanelRows { blank, block }
}

/// Append the tasks of `live` the focused list does not hold yet, oldest
/// first, so the rows already listed keep their place. Returns whether the
/// list grew.
pub(super) fn append_new_tasks(entries: &mut Vec<SwitcherEntry>, live: &[SwitcherEntry]) -> bool {
    let mut new: Vec<&SwitcherEntry> = live
        .iter()
        .filter(|entry| is_task(entry) && !entries.iter().any(|known| known.seq == entry.seq))
        .collect();
    new.sort_by_key(|entry| entry.created_at);
    let grew = !new.is_empty();
    entries.extend(new.into_iter().cloned());
    grew
}

fn live_entry<'a>(live: &'a [SwitcherEntry], entry: &'a SwitcherEntry) -> &'a SwitcherEntry {
    live.iter()
        .find(|candidate| candidate.seq == entry.seq)
        .unwrap_or(entry)
}

fn column_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn pad_to(text: &str, width: usize) -> String {
    let pad = width.saturating_sub(column_width(text));
    format!("{text}{}", " ".repeat(pad))
}

fn title_line(running: usize, done: usize, hint: &str, width: usize, ascii: bool) -> Line<'static> {
    let sep = if ascii { "-" } else { "\u{00B7}" };
    let mut left = format!(" Background tasks {sep} {running} running");
    if done > 0 {
        left.push_str(&format!(" {sep} {done} done"));
    }
    let left_w = column_width(&left);
    let hint_w = column_width(hint);
    let title_style = Style::default().add_modifier(Modifier::BOLD);
    if left_w.saturating_add(2).saturating_add(hint_w) <= width {
        let gap = width.saturating_sub(left_w).saturating_sub(hint_w).saturating_sub(1);
        return Line::from(vec![
            Span::styled(left, title_style),
            Span::raw(" ".repeat(gap)),
            Span::styled(hint.to_owned(), Style::default().fg(Color::DarkGray)),
            Span::raw(" "),
        ]);
    }
    let max = u16::try_from(width).unwrap_or(u16::MAX);
    Line::from(Span::styled(
        truncate_chars_with_ellipsis(&left, max, ascii),
        title_style,
    ))
}

/// One task row: `<lead><marker> #<n> <kind>  <summary>  <time>`, the summary
/// truncated to the room left and the time at the right edge.
fn task_row(entry: &SwitcherEntry, selected: bool, kind_width: usize, width: usize, ascii: bool) -> Line<'static> {
    let lead = if selected {
        format!("{} ", session_active_marker(true, ascii))
    } else {
        "  ".to_owned()
    };
    let glyph = session_status_glyph(entry, ascii);
    let id = switcher_entry_display_id(entry);
    let head = format!("{lead}{glyph} {id} {}", pad_to(entry.kind, kind_width));
    let time = match entry.status {
        "failed" | "cancelled" => format!("{} {}", entry.status, entry.elapsed_label()),
        _ => entry.elapsed_label(),
    };
    let head_w = column_width(&head);
    let time_w = column_width(&time);
    let summary_room = width.saturating_sub(head_w).saturating_sub(time_w).saturating_sub(3);
    let color = status_style::session_color(entry.status);
    let mut base = Style::default().fg(color);
    let mut plain = Style::default();
    let mut dim = Style::default().fg(Color::DarkGray);
    if selected {
        base = base.bg(Color::DarkGray).add_modifier(Modifier::BOLD);
        plain = plain.bg(Color::DarkGray).add_modifier(Modifier::BOLD);
        dim = dim.fg(Color::White).bg(Color::DarkGray);
    }
    if head_w.saturating_add(time_w).saturating_add(1) > width {
        // No room for the columns: the head alone, cut on a character boundary.
        let max = u16::try_from(width).unwrap_or(u16::MAX);
        return Line::from(Span::styled(truncate_chars_with_ellipsis(&head, max, ascii), base));
    }
    let single_line: String = entry.title.split_whitespace().collect::<Vec<_>>().join(" ");
    let summary = if summary_room == 0 {
        String::new()
    } else {
        truncate_chars_with_ellipsis(&single_line, u16::try_from(summary_room).unwrap_or(u16::MAX), ascii)
    };
    let gap = width
        .saturating_sub(head_w)
        .saturating_sub(column_width(&summary))
        .saturating_sub(time_w)
        .saturating_sub(1);
    let summary_text = if summary.is_empty() {
        String::new()
    } else {
        format!(" {summary}")
    };
    let gap = gap.saturating_sub(usize::from(!summary_text.is_empty()));
    Line::from(vec![
        Span::styled(head, base),
        Span::styled(summary_text, plain),
        Span::styled(" ".repeat(gap), plain),
        Span::styled(time, dim),
        Span::styled(" ", plain),
    ])
}

pub(super) fn render_task_panel<V: BottomChromeView + ?Sized>(frame: &mut Frame, area: Rect, state: &V) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let Some(plan) = panel_plan(state, area.height) else {
        return;
    };
    let ascii = state.ascii_fallback();
    let width = usize::from(area.width);
    let live = state.sessions_entries();
    let (entries, selected, focused): (Vec<SwitcherEntry>, usize, bool) = state.switcher().map_or_else(
        || (passive_task_entries(live), usize::MAX, false),
        |switcher| {
            // Rows keep their set and order; state, marker and time are read
            // from the live session data every frame, matched by task id.
            let mut entries: Vec<SwitcherEntry> = switcher
                .entries
                .iter()
                .map(|entry| live_entry(live, entry).clone())
                .collect();
            append_new_tasks(&mut entries, live);
            let selected = switcher.selected.min(entries.len().saturating_sub(1));
            (entries, selected, true)
        },
    );
    let running = entries.iter().filter(|entry| entry.status == "running").count();
    let done = entries.iter().filter(|entry| entry.is_terminal()).count();
    let hint = match (focused, ascii) {
        (false, false) => "\u{2193} select \u{00B7} Enter open",
        (false, true) => "Down select | Enter open",
        (true, false) => "\u{2191}\u{2193} move \u{00B7} Enter open \u{00B7} Esc back",
        (true, true) => "Up/Down move | Enter open | Esc back",
    };
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(usize::from(area.height));
    if plan.title {
        lines.push(title_line(running, done, hint, width, ascii));
    }
    if entries.is_empty() {
        lines.push(Line::from(Span::styled(
            " No background tasks. Start one with /bg <prompt>. Esc back to chat. ",
            Style::default().fg(Color::DarkGray),
        )));
        frame.render_widget(Paragraph::new(Text::from(lines)), area);
        return;
    }
    let total = entries.len();
    let rows = plan.rows;
    let start = if rows == 0 || total <= rows {
        0
    } else if focused {
        selected.saturating_sub(rows / 2).min(total.saturating_sub(rows))
    } else {
        0
    };
    let end = start.saturating_add(rows).min(total);
    let shown = entries.get(start..end).unwrap_or(&[]);
    let kind_width = shown.iter().map(|entry| column_width(entry.kind)).max().unwrap_or(0);
    for (idx, entry) in shown.iter().enumerate() {
        let is_selected = focused && selected == start.saturating_add(idx);
        lines.push(task_row(entry, is_selected, kind_width, width, ascii));
    }
    let hidden = total.saturating_sub(end).saturating_add(start);
    if hidden > 0 {
        let ellipsis = if ascii { "..." } else { "\u{2026}" };
        lines.push(Line::from(Span::styled(
            format!("  {ellipsis} {hidden} more"),
            Style::default().fg(Color::DarkGray),
        )));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), area);
}
