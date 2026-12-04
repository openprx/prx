//! Background-task block of the fullscreen chat: the last rows of the screen,
//! under the status line (one blank row between them on a tall terminal).
//!
//! One list for both states: every task of the chat session, running tasks by
//! task number first, then finished tasks, newest finished first, re-ordered
//! on every frame. A title row (`Background tasks - N running - M done`, the
//! key hint right-aligned), then one row per task in three columns (marker, id
//! and kind; summary; time at the right edge): at most [`PASSIVE_MAX_ROWS`] rows while the input keeps
//! the focus, [`FOCUSED_MAX_ROWS`] with the selection when the block has the
//! focus (Down at the end of the conversation, or Ctrl+G), and a dim
//! `... N more` row when more exist. The block is part of the bottom layout:
//! the conversation viewport shrinks by its height.

use super::layout::BottomChromeView;
use super::render_chrome::{session_active_marker, session_status_glyph, truncate_chars_with_ellipsis};
use super::status_style;
use super::views::switcher_entry_display_id;
use crate::chat::sessions::SwitcherEntry;
use crate::chat::sessions::model::ManagedKind;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Task rows of the passive panel.
pub(super) const PASSIVE_MAX_ROWS: usize = 5;
/// Task rows of the focused list.
pub(super) const FOCUSED_MAX_ROWS: usize = 10;
/// The pane height minus this many rows is the most the block may take.
pub(super) const MIN_CONVERSATION_ROWS: u16 = 6;
/// Under this many pane rows the block is not shown.
const MIN_BLOCK_TERMINAL_ROWS: u16 = 6;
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

/// The block's order: tasks that have not finished by task number, then
/// finished tasks, newest finished first.
pub(super) fn order_tasks(entries: &mut [SwitcherEntry]) {
    entries.sort_by(|a, b| {
        a.is_terminal().cmp(&b.is_terminal()).then_with(|| {
            if a.is_terminal() {
                b.updated_at
                    .timestamp_millis()
                    .cmp(&a.updated_at.timestamp_millis())
                    .then(b.seq.cmp(&a.seq))
            } else {
                a.seq.cmp(&b.seq)
            }
        })
    });
}

/// Every task of the session, in the block's order.
pub(super) fn session_task_entries(entries: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    let mut tasks: Vec<SwitcherEntry> = entries.iter().filter(|entry| is_task(entry)).cloned().collect();
    order_tasks(&mut tasks);
    tasks
}

/// The list of the passive block: every task of the session while at least one
/// runs, empty otherwise.
pub(super) fn passive_task_entries(entries: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    if entries.iter().any(|entry| is_task(entry) && entry.status == "running") {
        session_task_entries(entries)
    } else {
        Vec::new()
    }
}

/// Whether a background task is running (the passive panel is shown).
pub fn task_panel_has_running(entries: &[SwitcherEntry]) -> bool {
    entries.iter().any(|entry| is_task(entry) && entry.status == "running")
}

/// Entries the focused list starts with: every task of the session.
pub(super) fn entries_for_panel_focus(sessions: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    session_task_entries(sessions)
}

struct Plan {
    title: bool,
    rows: usize,
    more: bool,
    total: usize,
}

impl Plan {
    /// Rows are dropped from the bottom (the more-row counts them) before the
    /// title row goes; the least block is the title and the more-row, and with
    /// one row left the title alone.
    fn new(total: usize, cap: usize, max_height: u16) -> Self {
        let max = usize::from(max_height);
        if total == 0 {
            return Self {
                title: max >= 1,
                rows: 0,
                more: false,
                total,
            };
        }
        let height = |rows: usize| 1usize.saturating_add(rows).saturating_add(usize::from(rows < total));
        let mut rows = total.min(cap);
        while rows > 0 && height(rows) > max {
            rows = rows.saturating_sub(1);
        }
        Self {
            title: max >= 1,
            rows,
            more: rows < total && height(rows) <= max,
            total,
        }
    }

    fn height(&self) -> u16 {
        let height = if self.total == 0 {
            usize::from(self.title).saturating_add(usize::from(self.title))
        } else {
            usize::from(self.title)
                .saturating_add(self.rows)
                .saturating_add(usize::from(self.more))
        };
        u16::try_from(height).unwrap_or(u16::MAX)
    }
}

fn panel_plan<V: BottomChromeView + ?Sized>(state: &V, max_height: u16) -> Option<Plan> {
    if state.saved_session_picker().is_some() {
        return None;
    }
    if let Some(switcher) = state.switcher() {
        let entries = focused_display(&switcher.entries, state.sessions_entries());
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
    // The block is hidden only on a pane under six rows.
    if total_height < MIN_BLOCK_TERMINAL_ROWS {
        return none;
    }
    let avail = total_height.saturating_sub(chrome_height);
    // Rows for the blank row and the block: what is needed, at most the pane
    // height minus six (at least two), and always one conversation row.
    let space = total_height
        .saturating_sub(MIN_CONVERSATION_ROWS)
        .max(2)
        .min(avail.saturating_sub(1));
    let Some(full) = panel_plan(state, u16::MAX) else {
        return none;
    };
    let blank_wanted = u16::from(total_height >= BLANK_ROW_MIN_TERMINAL_ROWS);
    // The blank row goes first, then task rows from the bottom, the title last.
    let (blank, block) = if full.height().saturating_add(blank_wanted) <= space {
        (blank_wanted, full.height())
    } else {
        let plan = panel_plan(state, space);
        (0, plan.map_or(0, |plan| plan.height().min(space)))
    };
    if block == 0 {
        return none;
    }
    PanelRows { blank, block }
}

/// Append the tasks of `live` the focused list does not hold yet. Returns
/// whether the list grew.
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

/// The rows of the focused list at this moment: the tasks it holds (state and
/// time read live by task id), tasks started since, all in the block's order.
pub(super) fn focused_display(held: &[SwitcherEntry], live: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    let mut entries: Vec<SwitcherEntry> = held.iter().map(|entry| live_entry(live, entry).clone()).collect();
    append_new_tasks(&mut entries, live);
    order_tasks(&mut entries);
    entries
}

/// What a vertical key does in the focused list.
pub(super) enum PanelMove {
    /// The selection moved to this index of the held entries.
    To(usize),
    /// Up on the first row: the focus returns to the input.
    Close,
}

/// Move the selection one displayed row. The selection is a task id: the held
/// entry at `selected` is the task, and the move follows the displayed order.
pub(super) fn move_panel_selection(
    switcher: &mut crate::chat::sessions::SwitcherState,
    live: &[SwitcherEntry],
    up: bool,
) -> PanelMove {
    append_new_tasks(&mut switcher.entries, live);
    let display = focused_display(&switcher.entries, live);
    let current = switcher.entries.get(switcher.selected).map(|entry| entry.seq);
    let pos = current
        .and_then(|seq| display.iter().position(|entry| entry.seq == seq))
        .unwrap_or(0);
    let target = if up {
        if pos == 0 {
            return PanelMove::Close;
        }
        display.get(pos.saturating_sub(1))
    } else {
        display.get(pos.saturating_add(1)).or_else(|| display.last())
    };
    let index = target
        .and_then(|entry| switcher.entries.iter().position(|held| held.seq == entry.seq))
        .unwrap_or(switcher.selected);
    switcher.selected = index;
    PanelMove::To(index)
}

fn column_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn pad_to(text: &str, width: usize) -> String {
    let pad = width.saturating_sub(column_width(text));
    format!("{text}{}", " ".repeat(pad))
}

/// The summary of a task cut to `room` columns, head first. A summary that
/// fits is shown whole. Otherwise its head form is the first `room - 1`
/// columns and an ellipsis, cut at a space when one lies within the last ten
/// columns. When another task's head form is the same, the row shows from the
/// word where the two prompts part (`...` first), so rows can be told apart.
fn summary_text(text: &str, own_seq: u64, siblings: &[(u64, String)], room: usize, ascii: bool) -> String {
    if column_width(text) <= room {
        return text.to_owned();
    }
    let head = head_form(text, room, ascii);
    if room < 12 {
        return head;
    }
    let common = siblings
        .iter()
        .filter(|(seq, other)| *seq != own_seq && head_form(other, room, ascii) == head)
        .map(|(_, other)| text.chars().zip(other.chars()).take_while(|(a, b)| a == b).count())
        .max();
    let Some(common) = common else {
        return head;
    };
    let chars: Vec<char> = text.chars().collect();
    let word_start = chars
        .get(..common.min(chars.len()))
        .and_then(|prefix| prefix.iter().rposition(|ch| *ch == ' '))
        .map_or(0, |space| space.saturating_add(1));
    let rest: String = chars.get(word_start..).unwrap_or(&[]).iter().collect();
    let ellipsis = if ascii { "..." } else { "\u{2026}" };
    let inner = head_form(&rest, room.saturating_sub(column_width(ellipsis)), ascii);
    format!("{ellipsis}{inner}")
}

/// The first `room - 1` columns of `text` and an ellipsis, cut at a space when
/// one lies within the last ten columns of the cut; `text` itself when it fits.
fn head_form(text: &str, room: usize, ascii: bool) -> String {
    if column_width(text) <= room {
        return text.to_owned();
    }
    let ellipsis = if ascii { "..." } else { "\u{2026}" };
    let keep = room.saturating_sub(column_width(ellipsis));
    if keep == 0 {
        return truncate_chars_with_ellipsis(text, u16::try_from(room).unwrap_or(u16::MAX), ascii);
    }
    let mut cut: Vec<char> = Vec::new();
    let mut cols = 0usize;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cols.saturating_add(w) > keep {
            break;
        }
        cut.push(ch);
        cols = cols.saturating_add(w);
    }
    // A space within the last ten columns of the cut: cut there instead.
    let mut tail_cols = 0usize;
    let mut at = None;
    for (idx, ch) in cut.iter().enumerate().rev() {
        if tail_cols >= 10 {
            break;
        }
        if *ch == ' ' {
            at = Some(idx);
            break;
        }
        tail_cols = tail_cols.saturating_add(UnicodeWidthChar::width(*ch).unwrap_or(0));
    }
    if let Some(idx) = at {
        cut.truncate(idx);
    }
    format!("{}{ellipsis}", cut.into_iter().collect::<String>())
}

fn title_line(running: usize, done: usize, hints: &[String], width: usize, ascii: bool) -> Line<'static> {
    let sep = if ascii { "-" } else { "\u{00B7}" };
    let mut left = crate::i18n::tr("chat.tasks.title");
    if running > 0 {
        let count = running.to_string();
        left.push_str(&format!(
            " {sep} {}",
            crate::i18n::tr_args("chat.tasks.running", &[("count", &count)])
        ));
    }
    if done > 0 {
        let count = done.to_string();
        left.push_str(&format!(
            " {sep} {}",
            crate::i18n::tr_args("chat.tasks.done", &[("count", &count)])
        ));
    }
    let left_w = column_width(&left);
    let title_style = Style::default().add_modifier(Modifier::BOLD);
    for hint in hints {
        let hint_w = column_width(hint);
        if left_w.saturating_add(2).saturating_add(hint_w) <= width {
            let gap = width.saturating_sub(left_w).saturating_sub(hint_w).saturating_sub(1);
            return Line::from(vec![
                Span::styled(left, title_style),
                Span::raw(" ".repeat(gap)),
                Span::styled(hint.clone(), Style::default().fg(status_style::context())),
                Span::raw(" "),
            ]);
        }
    }
    let max = u16::try_from(width).unwrap_or(u16::MAX);
    Line::from(Span::styled(
        truncate_chars_with_ellipsis(&left, max, ascii),
        title_style,
    ))
}

/// Column widths shared by the rows shown.
struct Columns {
    id: usize,
    kind: usize,
    time: usize,
}

fn time_text(entry: &SwitcherEntry) -> String {
    match entry.status {
        "failed" => format!(
            "{} {}",
            crate::i18n::tr("chat.session.state_failed"),
            entry.elapsed_label()
        ),
        "cancelled" => format!(
            "{} {}",
            crate::i18n::tr("chat.session.state_cancelled"),
            entry.elapsed_label()
        ),
        _ => entry.elapsed_label(),
    }
}

/// One task row: `<lead><marker> #<n> <kind>  <summary>  <time>`, the summary
/// cut in the middle to the room left and the time right-aligned in a column of
/// one width for all rows.
fn task_row(
    entry: &SwitcherEntry,
    selected: bool,
    columns: &Columns,
    siblings: &[(u64, String)],
    width: usize,
    ascii: bool,
) -> Line<'static> {
    let lead = if selected {
        format!("{} ", session_active_marker(true, ascii))
    } else {
        "  ".to_owned()
    };
    let glyph = session_status_glyph(entry, ascii);
    let id = switcher_entry_display_id(entry);
    let head = format!(
        "{lead}{glyph} {} {}",
        pad_to(&id, columns.id),
        pad_to(entry.kind, columns.kind)
    );
    let time = format!("{:>w$}", time_text(entry), w = columns.time);
    let head_w = column_width(&head);
    let time_w = column_width(&time);
    let summary_room = width.saturating_sub(head_w).saturating_sub(time_w).saturating_sub(3);
    let color = status_style::session_color(entry.status);
    let mut base = Style::default().fg(color);
    let mut plain = if entry.is_terminal() {
        Style::default().fg(status_style::muted_text())
    } else {
        Style::default()
    };
    let mut dim = Style::default().fg(status_style::context());
    if selected {
        base = base.bg(status_style::ink_bg()).add_modifier(Modifier::BOLD);
        plain = plain
            .fg(status_style::jade_white())
            .bg(status_style::ink_bg())
            .add_modifier(Modifier::BOLD);
        dim = dim.fg(status_style::jade_white()).bg(status_style::ink_bg());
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
        summary_text(&single_line, entry.seq, siblings, summary_room, ascii)
    };
    let summary_text = if summary.is_empty() {
        String::new()
    } else {
        format!(" {summary}")
    };
    let gap = width
        .saturating_sub(head_w)
        .saturating_sub(column_width(&summary_text))
        .saturating_sub(time_w)
        .saturating_sub(1);
    Line::from(vec![
        Span::styled(head, base),
        Span::styled(summary_text, plain),
        Span::styled(" ".repeat(gap), plain),
        Span::styled(time, dim),
        Span::styled(" ", plain),
    ])
}

/// Draw the block. `scrolled_up` is whether the conversation is scrolled away
/// from its end (Down then scrolls, so the passive hint says so).
pub(super) fn render_task_panel<V: BottomChromeView + ?Sized>(
    frame: &mut Frame,
    area: Rect,
    state: &V,
    scrolled_up: bool,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let Some(plan) = panel_plan(state, area.height) else {
        return;
    };
    let ascii = state.ascii_fallback();
    let width = usize::from(area.width);
    let live = state.sessions_entries();
    let (entries, selected_id, focused): (Vec<SwitcherEntry>, Option<u64>, bool) = state.switcher().map_or_else(
        || (passive_task_entries(live), None, false),
        |switcher| {
            // The tasks the list holds, state and time read live by task id,
            // in the block's order, recomputed every frame; the selection is
            // the held entry's task id.
            let selected_id = switcher.entries.get(switcher.selected).map(|entry| entry.seq);
            (focused_display(&switcher.entries, live), selected_id, true)
        },
    );
    let running = entries.iter().filter(|entry| !entry.is_terminal()).count();
    let done = entries.iter().filter(|entry| entry.is_terminal()).count();
    let sep = if ascii { " | " } else { " \u{00B7} " };
    let down = if ascii { "Down" } else { "\u{2193}" };
    let arrows = if ascii { "Up/Down" } else { "\u{2191}\u{2193}" };
    let hints: Vec<String> = match (focused, scrolled_up) {
        (false, true) => vec![crate::i18n::tr_args("chat.tasks.hint_scroll_down", &[("down", down)])],
        (false, false) => vec![crate::i18n::tr_args(
            "chat.tasks.hint_select_open",
            &[("down", down), ("sep", sep)],
        )],
        (true, _) => vec![
            crate::i18n::tr_args("chat.tasks.hint_move_open_input", &[("arrows", arrows), ("sep", sep)]),
            crate::i18n::tr_args("chat.tasks.hint_move_open_back", &[("arrows", arrows), ("sep", sep)]),
        ],
    };
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(usize::from(area.height));
    if plan.title {
        lines.push(title_line(running, done, &hints, width, ascii));
    }
    if entries.is_empty() {
        lines.push(Line::from(Span::styled(
            crate::i18n::tr("chat.tasks.empty"),
            Style::default().fg(status_style::context()),
        )));
        frame.render_widget(Paragraph::new(Text::from(lines)), area);
        return;
    }
    let total = entries.len();
    let rows = plan.rows;
    let position = selected_id.and_then(|id| entries.iter().position(|entry| entry.seq == id));
    // The window follows the selected task so it stays visible.
    let start = match position {
        Some(pos) if focused && rows > 0 && total > rows => {
            pos.saturating_sub(rows / 2).min(total.saturating_sub(rows))
        }
        _ => 0,
    };
    let end = start.saturating_add(rows).min(total);
    let shown = entries.get(start..end).unwrap_or(&[]);
    let columns = Columns {
        id: shown
            .iter()
            .map(|entry| column_width(&switcher_entry_display_id(entry)))
            .max()
            .unwrap_or(0),
        kind: shown.iter().map(|entry| column_width(entry.kind)).max().unwrap_or(0),
        time: shown
            .iter()
            .map(|entry| column_width(&time_text(entry)))
            .max()
            .unwrap_or(0)
            .max(6),
    };
    // Every task of the list, for telling rows with the same head apart.
    let siblings: Vec<(u64, String)> = entries
        .iter()
        .map(|entry| (entry.seq, entry.title.split_whitespace().collect::<Vec<_>>().join(" ")))
        .collect();
    for entry in shown {
        let is_selected = focused && selected_id == Some(entry.seq);
        lines.push(task_row(entry, is_selected, &columns, &siblings, width, ascii));
    }
    let hidden = total.saturating_sub(shown.len());
    if plan.more && hidden > 0 {
        let ellipsis = if ascii { "..." } else { "\u{2026}" };
        let count = hidden.to_string();
        lines.push(Line::from(Span::styled(
            crate::i18n::tr_args("chat.tasks.more", &[("ellipsis", ellipsis), ("count", &count)]),
            Style::default().fg(status_style::context()),
        )));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), area);
}
