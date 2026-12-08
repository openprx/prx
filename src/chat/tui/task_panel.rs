//! Background-task block of the fullscreen chat: the last rows of the screen,
//! under the status line (one blank row between them on a tall terminal).
//!
//! Default passive mode shows **only** active (`!is_terminal()`) agent tasks of
//! the current chat session; terminal rows leave the passive list immediately on
//! completion/failure/cancellation and never repopulate when a new worker starts.
//! Focused mode (`Ctrl+G` / `Alt+G` / `F2` / `Down`) separates `Active` and
//! `History` into explicit tabs toggled with `Tab` or `Left`/`Right`, deduplicated
//! by scoped logical `(parent_session_key, logical_id)` identity.

use super::layout::BottomChromeView;
use super::render_chrome::{session_active_marker, session_status_glyph, truncate_chars_with_ellipsis};
use super::status_style;
use super::views::switcher_entry_display_id;
use crate::chat::sessions::SwitcherEntry;
use crate::chat::sessions::focus::{SWITCHER_SELECT_EMPTY_ACTIVE_TAB, SWITCHER_SELECT_EMPTY_HISTORY_TAB, SwitcherTab};
use crate::chat::sessions::model::ManagedKind;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;
use std::collections::HashSet;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Task rows of the passive panel.
pub(super) const PASSIVE_MAX_ROWS: usize = 5;
/// Task rows of the focused list.
pub(super) const FOCUSED_MAX_ROWS: usize = 10;
/// The pane height minus this many rows is the most the block may take.
pub(super) const MIN_CONVERSATION_ROWS: u16 = 6;
/// Under this many pane rows the block is not shown.
pub(super) const MIN_BLOCK_TERMINAL_ROWS: u16 = 6;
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

/// Deduplicate task rows by scoped logical `(parent_session_key, logical_id)`,
/// keeping the latest state snapshot when duplicates exist.
pub(super) fn dedup_tasks_by_scoped_key(entries: &mut Vec<SwitcherEntry>) {
    let mut seen: HashSet<(String, String)> = HashSet::with_capacity(entries.len());
    let mut keep_flags = vec![false; entries.len()];
    for idx in (0..entries.len()).rev() {
        if let Some(entry) = entries.get(idx)
            && seen.insert(entry.scoped_key())
            && let Some(flag) = keep_flags.get_mut(idx)
        {
            *flag = true;
        }
    }
    let mut iter = keep_flags.into_iter();
    entries.retain(|_| iter.next().unwrap_or(false));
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

/// Every task of the session, deduplicated by scoped logical ID and ordered.
pub(super) fn session_task_entries(entries: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    let mut tasks: Vec<SwitcherEntry> = entries.iter().filter(|entry| is_task(entry)).cloned().collect();
    dedup_tasks_by_scoped_key(&mut tasks);
    order_tasks(&mut tasks);
    tasks
}

/// Strictly non-terminal tasks (`running` / `needs-input`) of the current chat.
pub(super) fn active_task_entries(entries: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    let mut tasks: Vec<SwitcherEntry> = entries
        .iter()
        .filter(|entry| is_task(entry) && !entry.is_terminal())
        .cloned()
        .collect();
    dedup_tasks_by_scoped_key(&mut tasks);
    order_tasks(&mut tasks);
    tasks
}

/// Strictly terminal tasks (`completed` / `failed` / `cancelled`) of the current chat.
pub(super) fn history_task_entries(entries: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    let mut tasks: Vec<SwitcherEntry> = entries
        .iter()
        .filter(|entry| is_task(entry) && entry.is_terminal())
        .cloned()
        .collect();
    dedup_tasks_by_scoped_key(&mut tasks);
    order_tasks(&mut tasks);
    tasks
}

/// The passive block shows strictly active (`!is_terminal()`) agent workers.
/// Terminal workers never remain in or repopulate the default passive panel.
pub(super) fn passive_task_entries(entries: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    let mut tasks: Vec<SwitcherEntry> = entries
        .iter()
        .filter(|entry| entry.kind == ManagedKind::Agent.as_str() && !entry.is_terminal())
        .cloned()
        .collect();
    dedup_tasks_by_scoped_key(&mut tasks);
    order_tasks(&mut tasks);
    tasks
}

/// Whether an active agent task is running or awaiting input (passive panel shown).
pub fn task_panel_has_running(entries: &[SwitcherEntry]) -> bool {
    entries
        .iter()
        .any(|entry| entry.kind == ManagedKind::Agent.as_str() && !entry.is_terminal())
}

/// Entries the focused list starts with: every task of the current chat session.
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
        let entries = focused_display_for_tab(switcher.tab, &switcher.entries, state.sessions_entries());
        return Some(Plan::new(entries.len(), FOCUSED_MAX_ROWS, max_height));
    }
    let passive = passive_task_entries(state.sessions_entries()).len();
    if passive == 0 || state.pending_tool_approval().is_some() || state.active_session_view().is_some() {
        return None;
    }
    Some(Plan::new(passive, PASSIVE_MAX_ROWS, max_height))
}

/// Rows the block takes under the status line, given the frame height and the
/// height of the rest of the bottom chrome.
pub(super) fn task_panel_rows<V: BottomChromeView + ?Sized>(
    state: &V,
    total_height: u16,
    chrome_height: u16,
) -> PanelRows {
    let none = PanelRows { blank: 0, block: 0 };
    if total_height < MIN_BLOCK_TERMINAL_ROWS {
        return none;
    }
    let avail = total_height.saturating_sub(chrome_height);
    let space = total_height
        .saturating_sub(MIN_CONVERSATION_ROWS)
        .max(2)
        .min(avail.saturating_sub(1));
    let Some(full) = panel_plan(state, u16::MAX) else {
        return none;
    };
    let blank_wanted = u16::from(total_height >= BLANK_ROW_MIN_TERMINAL_ROWS);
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

/// Sync `entries` with `live` by scoped logical task identity, updating changed
/// status/timestamps in place and appending newly observed tasks.
pub(super) fn append_new_tasks(entries: &mut Vec<SwitcherEntry>, live: &[SwitcherEntry]) -> bool {
    let mut changed = false;
    for entry in entries.iter_mut() {
        let key = entry.scoped_key();
        if let Some(fresh) = live
            .iter()
            .rev()
            .find(|candidate| is_task(candidate) && candidate.scoped_key() == key)
            && entry != fresh
        {
            *entry = fresh.clone();
            changed = true;
        }
    }
    let before_len = entries.len();
    dedup_tasks_by_scoped_key(entries);
    if entries.len() != before_len {
        changed = true;
    }
    let mut new: Vec<SwitcherEntry> = live
        .iter()
        .filter(|entry| is_task(entry) && !entries.iter().any(|known| known.scoped_key() == entry.scoped_key()))
        .cloned()
        .collect();
    dedup_tasks_by_scoped_key(&mut new);
    new.sort_by_key(|entry| entry.created_at);
    if !new.is_empty() {
        changed = true;
        entries.extend(new);
    }
    changed
}

fn live_entry<'a>(live: &'a [SwitcherEntry], entry: &'a SwitcherEntry) -> &'a SwitcherEntry {
    let key = entry.scoped_key();
    live.iter()
        .rev()
        .find(|candidate| is_task(candidate) && candidate.scoped_key() == key)
        .unwrap_or(entry)
}

/// Merged live + held task rows across both tabs, deduplicated and ordered.
pub(super) fn focused_display(held: &[SwitcherEntry], live: &[SwitcherEntry]) -> Vec<SwitcherEntry> {
    let mut entries: Vec<SwitcherEntry> = held
        .iter()
        .filter(|entry| is_task(entry))
        .map(|entry| live_entry(live, entry).clone())
        .collect();
    append_new_tasks(&mut entries, live);
    dedup_tasks_by_scoped_key(&mut entries);
    order_tasks(&mut entries);
    entries
}

/// Rows visible on the requested `SwitcherTab` (`Active` vs `History`).
pub(super) fn focused_display_for_tab(
    tab: SwitcherTab,
    held: &[SwitcherEntry],
    live: &[SwitcherEntry],
) -> Vec<SwitcherEntry> {
    let want_terminal = tab == SwitcherTab::History;
    focused_display(held, live)
        .into_iter()
        .filter(|entry| entry.is_terminal() == want_terminal)
        .collect()
}

/// Toggle `switcher.tab` between `Active` and `History`, returning the action
/// `selected` value (or empty-tab sentinel) for reducer synchronization.
pub(super) fn switch_panel_tab(switcher: &mut crate::chat::sessions::SwitcherState, live: &[SwitcherEntry]) -> usize {
    let _ = append_new_tasks(&mut switcher.entries, live);
    let next_tab = switcher.tab.toggled();
    switcher.tab = next_tab;
    let display = focused_display_for_tab(next_tab, &switcher.entries, live);
    if let Some(first) = display.first() {
        let first_key = first.scoped_key();
        if let Some(idx) = switcher.entries.iter().position(|held| held.scoped_key() == first_key) {
            switcher.selected = idx;
            return idx;
        }
    }
    switcher.selected = 0;
    match next_tab {
        SwitcherTab::Active => SWITCHER_SELECT_EMPTY_ACTIVE_TAB,
        SwitcherTab::History => SWITCHER_SELECT_EMPTY_HISTORY_TAB,
    }
}

/// Resolve the highlighted row inside `switcher.tab`, returning `None` if the
/// active tab currently has zero rows.
pub(super) fn selected_panel_entry(
    switcher: &crate::chat::sessions::SwitcherState,
    live: &[SwitcherEntry],
) -> Option<SwitcherEntry> {
    let display = focused_display_for_tab(switcher.tab, &switcher.entries, live);
    if display.is_empty() {
        return None;
    }
    let selected_key = switcher.entries.get(switcher.selected).map(SwitcherEntry::scoped_key);
    selected_key
        .and_then(|key| display.iter().find(|entry| entry.scoped_key() == key).cloned())
        .or_else(|| display.first().cloned())
}

/// What a vertical key does in the focused list.
pub(super) enum PanelMove {
    /// The selection moved to this index of the held entries.
    To(usize),
    /// Up on the first row: the focus returns to the input.
    Close,
}

/// Move the selection one displayed row within `switcher.tab`, tracking tasks
/// by scoped logical identity (`scoped_key()`).
pub(super) fn move_panel_selection(
    switcher: &mut crate::chat::sessions::SwitcherState,
    live: &[SwitcherEntry],
    up: bool,
) -> PanelMove {
    let _ = append_new_tasks(&mut switcher.entries, live);
    let display = focused_display_for_tab(switcher.tab, &switcher.entries, live);
    if display.is_empty() {
        return if up {
            PanelMove::Close
        } else {
            let sentinel = match switcher.tab {
                SwitcherTab::Active => SWITCHER_SELECT_EMPTY_ACTIVE_TAB,
                SwitcherTab::History => SWITCHER_SELECT_EMPTY_HISTORY_TAB,
            };
            PanelMove::To(sentinel)
        };
    }
    let current_key = switcher.entries.get(switcher.selected).map(SwitcherEntry::scoped_key);
    let pos = current_key
        .and_then(|key| display.iter().position(|entry| entry.scoped_key() == key))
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
        .and_then(|entry| {
            let key = entry.scoped_key();
            switcher.entries.iter().position(|held| held.scoped_key() == key)
        })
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

fn summary_text(
    text: &str,
    own_key: &(String, String),
    siblings: &[((String, String), String)],
    room: usize,
    ascii: bool,
) -> String {
    if column_width(text) <= room {
        return text.to_owned();
    }
    let head = head_form(text, room, ascii);
    if room < 12 {
        return head;
    }
    let common = siblings
        .iter()
        .filter(|(key, other)| key != own_key && head_form(other, room, ascii) == head)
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

fn fit_title_with_hints(left_candidates: &[String], hints: &[String], width: usize, ascii: bool) -> Line<'static> {
    let title_style = Style::default().add_modifier(Modifier::BOLD);
    for hint in hints {
        let hint_w = column_width(hint);
        for left in left_candidates {
            let left_w = column_width(left);
            if left_w.saturating_add(2).saturating_add(hint_w) <= width {
                let gap = width.saturating_sub(left_w).saturating_sub(hint_w).saturating_sub(1);
                return Line::from(vec![
                    Span::styled(left.clone(), title_style),
                    Span::raw(" ".repeat(gap)),
                    Span::styled(hint.clone(), Style::default().fg(status_style::context())),
                    Span::raw(" "),
                ]);
            }
        }
    }
    let fallback = left_candidates.first().map_or("", String::as_str);
    let max = u16::try_from(width).unwrap_or(u16::MAX);
    Line::from(Span::styled(
        truncate_chars_with_ellipsis(fallback, max, ascii),
        title_style,
    ))
}

fn passive_title_line(running: usize, hints: &[String], width: usize, ascii: bool) -> Line<'static> {
    let sep = if ascii { "-" } else { "\u{00B7}" };
    let mut left = crate::i18n::tr("chat.tasks.title");
    if running > 0 {
        let count = running.to_string();
        left.push_str(&format!(
            " {sep} {}",
            crate::i18n::tr_args("chat.tasks.running", &[("count", &count)])
        ));
    }
    fit_title_with_hints(&[left], hints, width, ascii)
}

fn focused_title_line(
    tab: SwitcherTab,
    active_count: usize,
    history_count: usize,
    hints: &[String],
    width: usize,
    ascii: bool,
) -> Line<'static> {
    let sep = if ascii { "|" } else { "\u{00B7}" };
    let active_str = active_count.to_string();
    let history_str = history_count.to_string();
    let left_candidates = match tab {
        SwitcherTab::Active => vec![
            crate::i18n::tr_args(
                "chat.tasks.tab_active_title",
                &[("active", &active_str), ("history", &history_str), ("sep", sep)],
            ),
            format!(" Active tasks (chat: {active_count}) {sep} History ({history_count})"),
            format!(" Active ({active_count}) {sep} History ({history_count})"),
        ],
        SwitcherTab::History => vec![
            crate::i18n::tr_args(
                "chat.tasks.tab_history_title",
                &[("history", &history_str), ("active", &active_str), ("sep", sep)],
            ),
            format!(" Task history (chat: {history_count}) {sep} Active ({active_count})"),
            format!(" History ({history_count}) {sep} Active ({active_count})"),
        ],
    };
    fit_title_with_hints(&left_candidates, hints, width, ascii)
}

/// Column widths shared by the rows shown.
struct Columns {
    id: usize,
    kind: usize,
    time: usize,
}

fn short_parent_owner(parent_key: &str) -> String {
    let trimmed = parent_key.rsplit_once(':').map_or(parent_key, |(_, tail)| tail);
    let decoded = trimmed.replace("%3A", ":");
    let short: String = decoded.chars().take(8).collect();
    format!("chat:{short}")
}

fn time_text(entry: &SwitcherEntry, width: usize, ascii: bool) -> String {
    if !entry.is_terminal() {
        return if entry.status == "needs-input" {
            format!(
                "{} {}",
                crate::i18n::tr("chat.session.state_needs_input"),
                entry.elapsed_label()
            )
        } else {
            entry.elapsed_label()
        };
    }
    let sep = if ascii { "|" } else { "\u{00B7}" };
    let status_word = match entry.status {
        "failed" => crate::i18n::tr("chat.session.state_failed"),
        "cancelled" => crate::i18n::tr("chat.session.state_cancelled"),
        _ => crate::i18n::tr("chat.session.state_done"),
    };
    let stamp = entry.updated_at.format("%H:%M:%S");
    let base = format!("{status_word} {} {sep} {stamp}", entry.elapsed_label());
    if width >= 92
        && let Some(parent) = entry
            .scoped_identity()
            .and_then(|id| id.parent_session_key)
            .filter(|pk| !pk.is_empty())
    {
        format!("{base} {sep} {}", short_parent_owner(&parent))
    } else {
        base
    }
}

fn display_row_id(entry: &SwitcherEntry, width: usize) -> String {
    let base = switcher_entry_display_id(entry);
    if width >= 76
        && let Some(short_id) = entry.short_logical_id()
    {
        format!("{base} [{short_id}]")
    } else {
        base
    }
}

fn task_row(
    entry: &SwitcherEntry,
    selected: bool,
    columns: &Columns,
    siblings: &[((String, String), String)],
    width: usize,
    ascii: bool,
) -> Line<'static> {
    let lead = if selected {
        format!("{} ", session_active_marker(true, ascii))
    } else {
        "  ".to_owned()
    };
    let glyph = session_status_glyph(entry, ascii);
    let id = display_row_id(entry, width);
    let head = format!(
        "{lead}{glyph} {} {}",
        pad_to(&id, columns.id),
        pad_to(entry.kind, columns.kind)
    );
    let time = format!("{:>w$}", time_text(entry, width, ascii), w = columns.time);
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
        let max = u16::try_from(width).unwrap_or(u16::MAX);
        return Line::from(Span::styled(truncate_chars_with_ellipsis(&head, max, ascii), base));
    }
    let single_line: String = entry.title.split_whitespace().collect::<Vec<_>>().join(" ");
    let own_key = entry.scoped_key();
    let summary = if summary_room == 0 {
        String::new()
    } else {
        summary_text(&single_line, &own_key, siblings, summary_room, ascii)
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
    let sep = if ascii { " | " } else { " \u{00B7} " };
    let down = if ascii { "Down" } else { "\u{2193}" };
    let arrows = if ascii { "Up/Down" } else { "\u{2191}\u{2193}" };

    let (entries, selected_key, focused, tab, active_total, history_total) = state.switcher().map_or_else(
        || {
            let passive = passive_task_entries(live);
            let history_len = history_task_entries(live).len();
            let passive_len = passive.len();
            (passive, None, false, SwitcherTab::Active, passive_len, history_len)
        },
        |switcher| {
            let all = focused_display(&switcher.entries, live);
            let active_len = all.iter().filter(|e| !e.is_terminal()).count();
            let history_len = all.iter().filter(|e| e.is_terminal()).count();
            let tab_entries: Vec<SwitcherEntry> = all
                .into_iter()
                .filter(|e| e.is_terminal() == (switcher.tab == SwitcherTab::History))
                .collect();
            let key = switcher
                .entries
                .get(switcher.selected)
                .map(SwitcherEntry::scoped_key)
                .filter(|k| tab_entries.iter().any(|e| &e.scoped_key() == k))
                .or_else(|| tab_entries.first().map(SwitcherEntry::scoped_key));
            (tab_entries, key, true, switcher.tab, active_len, history_len)
        },
    );

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(usize::from(area.height));
    if plan.title {
        if focused {
            let hints = match tab {
                SwitcherTab::Active => vec![
                    crate::i18n::tr_args("chat.tasks.hint_tab_history_input", &[("arrows", arrows), ("sep", sep)]),
                    crate::i18n::tr_args("chat.tasks.hint_tab_history_back", &[("arrows", arrows), ("sep", sep)]),
                    crate::i18n::tr_args("chat.tasks.hint_move_open_input", &[("arrows", arrows), ("sep", sep)]),
                    crate::i18n::tr_args("chat.tasks.hint_move_open_back", &[("arrows", arrows), ("sep", sep)]),
                ],
                SwitcherTab::History => vec![
                    crate::i18n::tr_args("chat.tasks.hint_tab_active_input", &[("arrows", arrows), ("sep", sep)]),
                    crate::i18n::tr_args("chat.tasks.hint_tab_active_back", &[("arrows", arrows), ("sep", sep)]),
                    crate::i18n::tr_args("chat.tasks.hint_move_open_input", &[("arrows", arrows), ("sep", sep)]),
                    crate::i18n::tr_args("chat.tasks.hint_move_open_back", &[("arrows", arrows), ("sep", sep)]),
                ],
            };
            lines.push(focused_title_line(
                tab,
                active_total,
                history_total,
                &hints,
                width,
                ascii,
            ));
        } else {
            let hints = if scrolled_up {
                vec![crate::i18n::tr_args("chat.tasks.hint_scroll_down", &[("down", down)])]
            } else if history_total > 0 {
                let history_str = history_total.to_string();
                vec![
                    crate::i18n::tr_args(
                        "chat.tasks.hint_select_open_history",
                        &[("down", down), ("sep", sep), ("count", &history_str)],
                    ),
                    crate::i18n::tr_args("chat.tasks.hint_select_open", &[("down", down), ("sep", sep)]),
                ]
            } else {
                vec![crate::i18n::tr_args(
                    "chat.tasks.hint_select_open",
                    &[("down", down), ("sep", sep)],
                )]
            };
            lines.push(passive_title_line(active_total, &hints, width, ascii));
        }
    }

    if entries.is_empty() {
        let empty_msg = if active_total == 0 && history_total == 0 {
            crate::i18n::tr("chat.tasks.empty")
        } else if tab == SwitcherTab::Active {
            crate::i18n::tr("chat.tasks.empty_active_has_history")
        } else {
            crate::i18n::tr("chat.tasks.empty_history_has_active")
        };
        lines.push(Line::from(Span::styled(
            empty_msg,
            Style::default().fg(status_style::context()),
        )));
        frame.render_widget(Paragraph::new(Text::from(lines)), area);
        return;
    }

    let total = entries.len();
    let rows = plan.rows;
    let position = selected_key
        .as_ref()
        .and_then(|key| entries.iter().position(|entry| &entry.scoped_key() == key));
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
            .map(|entry| column_width(&display_row_id(entry, width)))
            .max()
            .unwrap_or(0),
        kind: shown.iter().map(|entry| column_width(entry.kind)).max().unwrap_or(0),
        time: shown
            .iter()
            .map(|entry| column_width(&time_text(entry, width, ascii)))
            .max()
            .unwrap_or(0)
            .max(6),
    };
    let siblings: Vec<((String, String), String)> = entries
        .iter()
        .map(|entry| {
            (
                entry.scoped_key(),
                entry.title.split_whitespace().collect::<Vec<_>>().join(" "),
            )
        })
        .collect();
    for entry in shown {
        let is_selected = focused && selected_key.as_ref() == Some(&entry.scoped_key());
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
