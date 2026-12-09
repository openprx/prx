use super::input::TuiInput;
use super::process_block::FoldableHit;
use super::render_conversation::{
    build_transcript_lines, fullscreen_bottom_chrome_base_height, fullscreen_bottom_chrome_height_for_width,
    fullscreen_content_areas, measure_wrapped_rows,
};
use super::slash_menu::SlashMenuState;
use super::{ConversationLine, StreamingDraft, TuiState};
use crate::agent::turn_contracts::ChatMode;
use crate::chat::action::{MainQueueStatus, ProviderWorkerStatus};
use crate::chat::session::MainSessionTokenUsageSummary;
use crate::security::AutonomyLevel;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// Count the visible rows a `Vec<Line>` will consume at the given
/// width, assuming `Paragraph::wrap(Wrap { trim: false })` semantics:
/// each `Line` takes `ceil(display_width / width)` rows, or `1` if
/// empty. Saturates at `u16::MAX`.
pub(super) fn wrapped_rows_for_lines(lines: &[Line<'_>], width: u16) -> u16 {
    let w = usize::from(width.max(1));
    let mut total: usize = 0;
    for line in lines {
        let display_width: usize = line
            .iter()
            .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
            .sum();
        let rows = if display_width == 0 {
            1
        } else {
            display_width.div_ceil(w)
        };
        total = total.saturating_add(rows);
    }
    u16::try_from(total).unwrap_or(u16::MAX)
}

/// Render-source abstraction: lets the fullscreen renderer support both `TuiState`
/// (the chat_mirror path) and `UiSnapshot` (the S4-A Pure-mode watch path).
///
/// S4-A Commit 2: extracts the minimal field set the renderer needs into a trait and
/// generifies every `&TuiState` parameter into `&V: BottomChromeView`. This commit does
/// not switch the render source yet; it only generifies the function signatures and adds
/// the two impls, with no behaviour change.
pub trait BottomChromeView {
    fn provider(&self) -> &str;
    fn model(&self) -> &str;
    /// Effective provider shown in the status line (resolves `hint:<route>` against `model_routes`).
    fn display_provider(&self) -> &str {
        self.provider()
    }
    /// Target model when `model()` is a `hint:<route>` matching `model_routes`.
    fn route_target_model(&self) -> Option<&str> {
        None
    }
    /// Active reasoning effort / model level label for the status line, when explicitly set.
    fn model_level(&self) -> Option<&str> {
        None
    }
    /// Whether native terminal mouse selection is active (in-app mouse capture disabled).
    fn native_mouse_selection(&self) -> bool {
        false
    }
    fn chat_mode(&self) -> ChatMode;
    fn autonomy_level(&self) -> AutonomyLevel;
    fn session_title(&self) -> &str;
    fn turn_count(&self) -> usize;
    fn ascii_fallback(&self) -> bool;
    fn conversation_lines(&self) -> &[ConversationLine];
    fn streaming(&self) -> Option<&StreamingDraft>;
    /// Wall-clock start of the active main turn, when available.
    fn active_turn_started_at_ms(&self) -> Option<i64> {
        None
    }
    /// Duration of the most recently completed main turn, if any.
    fn last_turn_duration_ms(&self) -> Option<u64> {
        None
    }
    /// The provider wait the turn indicator counts down, if the turn waits.
    fn provider_wait(&self) -> Option<crate::chat::action::ProviderWaitCountdown> {
        None
    }
    fn input(&self) -> &TuiInput;
    /// Persistent child-session status line (v1b). Empty hides the row.
    fn sessions_status(&self) -> &str;
    /// Structured child-session entries for the always-visible P1 strip.
    fn sessions_entries(&self) -> &[crate::chat::sessions::SwitcherEntry];
    /// Main-session input backlog status.
    fn main_queue_status(&self) -> MainQueueStatus;
    /// Main-session provider worker status.
    fn provider_worker_status(&self) -> ProviderWorkerStatus;
    /// Focused line-session viewport (P2), if any.
    fn active_session_view(&self) -> Option<&crate::chat::sessions::ActiveSessionView>;
    /// Foreground tool approval prompt (P6c1), if any.
    fn pending_tool_approval(&self) -> Option<&crate::chat::sessions::PendingToolApprovalView>;
    /// Current planned context usage for UI-only status budget display.
    fn context_used_tokens(&self) -> Option<usize>;
    /// Effective context window for UI-only status budget display.
    fn context_window_tokens(&self) -> Option<usize>;
    /// Main-session cumulative token/cost summary.
    fn token_usage_summary(&self) -> MainSessionTokenUsageSummary;
    /// MCP tasks of this process still running in the background (their end
    /// is delivered to the session as a message).
    fn mcp_background_tasks(&self) -> usize {
        crate::tools::mcp::live_background_task_count()
    }
    /// Current input-routing target (v1.1b). Drives the prompt's colour+glyph
    /// target indicator (`main >` vs `<kind> #N ▸`).
    fn focus(&self) -> crate::chat::sessions::FocusTarget;
    /// Open Ctrl+G session switcher overlay (v1.1b), or `None` when closed.
    fn switcher(&self) -> Option<&crate::chat::sessions::SwitcherState>;
    /// Open slash-command menu overlay, or `None` when closed.
    fn slash_menu(&self) -> Option<&SlashMenuState>;
    /// Open saved chat-session picker overlay (P7c), or `None` when closed.
    fn saved_session_picker(&self) -> Option<&crate::chat::session::SavedSessionPickerState>;
    /// Whether the Turn Process block anchored at `anchor_idx` is expanded.
    fn is_process_block_expanded(&self, anchor_idx: usize) -> bool {
        let _ = anchor_idx;
        false
    }
    /// Whether global `Ctrl+T` process expansion is currently active.
    fn all_process_expanded(&self) -> bool {
        false
    }
    /// Instance-wide operational awareness snapshot (`None` when disabled).
    fn awareness_view(&self) -> Option<&crate::chat::awareness_client::AwarenessViewState> {
        None
    }
}

impl BottomChromeView for TuiState {
    fn provider(&self) -> &str {
        &self.provider
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn display_provider(&self) -> &str {
        crate::chat::model_commands::effective_route_attribution(&self.provider, &self.model, &self.model_routes).0
    }
    fn route_target_model(&self) -> Option<&str> {
        crate::chat::model_commands::effective_route_attribution(&self.provider, &self.model, &self.model_routes)
            .2
            .map(|route| route.model.trim())
    }
    fn model_level(&self) -> Option<&str> {
        self.model_level.as_deref()
    }
    fn native_mouse_selection(&self) -> bool {
        self.native_mouse_selection
    }
    fn chat_mode(&self) -> ChatMode {
        self.chat_mode
    }
    fn autonomy_level(&self) -> AutonomyLevel {
        self.autonomy_level
    }
    fn session_title(&self) -> &str {
        &self.session_title
    }
    fn turn_count(&self) -> usize {
        self.turn_count
    }
    fn ascii_fallback(&self) -> bool {
        self.ascii_fallback
    }
    fn conversation_lines(&self) -> &[ConversationLine] {
        &self.conversation_lines
    }
    fn streaming(&self) -> Option<&StreamingDraft> {
        self.streaming.as_ref()
    }
    fn active_turn_started_at_ms(&self) -> Option<i64> {
        self.stream_started_at_ms
    }
    fn provider_wait(&self) -> Option<crate::chat::action::ProviderWaitCountdown> {
        self.provider_wait
    }
    fn input(&self) -> &TuiInput {
        &self.input
    }
    fn sessions_status(&self) -> &str {
        &self.sessions_status
    }
    fn sessions_entries(&self) -> &[crate::chat::sessions::SwitcherEntry] {
        &self.sessions_cache
    }
    fn main_queue_status(&self) -> MainQueueStatus {
        self.main_queue_status
    }
    fn provider_worker_status(&self) -> ProviderWorkerStatus {
        self.provider_worker_status.clone()
    }
    fn active_session_view(&self) -> Option<&crate::chat::sessions::ActiveSessionView> {
        self.active_session_view.as_ref()
    }
    fn pending_tool_approval(&self) -> Option<&crate::chat::sessions::PendingToolApprovalView> {
        self.pending_tool_approval.as_ref()
    }
    fn context_used_tokens(&self) -> Option<usize> {
        self.context_used_tokens
    }
    fn context_window_tokens(&self) -> Option<usize> {
        self.context_window_tokens
    }
    fn token_usage_summary(&self) -> MainSessionTokenUsageSummary {
        self.token_usage_summary
    }
    fn focus(&self) -> crate::chat::sessions::FocusTarget {
        self.focus
    }
    fn switcher(&self) -> Option<&crate::chat::sessions::SwitcherState> {
        self.switcher.as_ref()
    }
    fn slash_menu(&self) -> Option<&SlashMenuState> {
        self.slash_menu.as_ref()
    }
    fn saved_session_picker(&self) -> Option<&crate::chat::session::SavedSessionPickerState> {
        self.saved_session_picker.as_ref()
    }
    fn is_process_block_expanded(&self, anchor_idx: usize) -> bool {
        self.all_process_expanded ^ self.expanded_process_blocks.contains(&anchor_idx)
    }
    fn all_process_expanded(&self) -> bool {
        self.all_process_expanded
    }
    fn awareness_view(&self) -> Option<&crate::chat::awareness_client::AwarenessViewState> {
        self.awareness_view.as_deref()
    }
}

impl BottomChromeView for crate::chat::state::UiSnapshot {
    fn provider(&self) -> &str {
        &self.provider
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn display_provider(&self) -> &str {
        crate::chat::model_commands::effective_route_attribution(&self.provider, &self.model, &self.model_routes).0
    }
    fn route_target_model(&self) -> Option<&str> {
        crate::chat::model_commands::effective_route_attribution(&self.provider, &self.model, &self.model_routes)
            .2
            .map(|route| route.model.trim())
    }
    fn model_level(&self) -> Option<&str> {
        self.model_level.as_deref()
    }
    fn native_mouse_selection(&self) -> bool {
        self.native_mouse_selection
    }
    fn chat_mode(&self) -> ChatMode {
        self.chat_mode
    }
    fn autonomy_level(&self) -> AutonomyLevel {
        self.autonomy_level
    }
    fn session_title(&self) -> &str {
        &self.session_title
    }
    fn turn_count(&self) -> usize {
        self.turn_count
    }
    fn ascii_fallback(&self) -> bool {
        self.ascii_fallback
    }
    fn conversation_lines(&self) -> &[ConversationLine] {
        &self.conversation_lines
    }
    fn streaming(&self) -> Option<&StreamingDraft> {
        self.streaming.as_ref()
    }
    fn active_turn_started_at_ms(&self) -> Option<i64> {
        self.active_turn_started_at_ms
    }
    fn last_turn_duration_ms(&self) -> Option<u64> {
        self.last_turn_duration_ms
    }
    fn provider_wait(&self) -> Option<crate::chat::action::ProviderWaitCountdown> {
        self.provider_wait
    }
    fn input(&self) -> &TuiInput {
        &self.input
    }
    fn sessions_status(&self) -> &str {
        &self.sessions_status
    }
    fn sessions_entries(&self) -> &[crate::chat::sessions::SwitcherEntry] {
        self.sessions_entries.as_slice()
    }
    fn main_queue_status(&self) -> MainQueueStatus {
        self.main_queue_status
    }
    fn provider_worker_status(&self) -> ProviderWorkerStatus {
        self.provider_worker_status.clone()
    }
    fn active_session_view(&self) -> Option<&crate::chat::sessions::ActiveSessionView> {
        self.active_session_view.as_ref()
    }
    fn pending_tool_approval(&self) -> Option<&crate::chat::sessions::PendingToolApprovalView> {
        self.pending_tool_approval.as_ref()
    }
    fn context_used_tokens(&self) -> Option<usize> {
        self.context_used_tokens
    }
    fn context_window_tokens(&self) -> Option<usize> {
        self.context_window_tokens
    }
    fn token_usage_summary(&self) -> MainSessionTokenUsageSummary {
        self.token_usage_summary
    }
    fn focus(&self) -> crate::chat::sessions::FocusTarget {
        self.focus
    }
    fn switcher(&self) -> Option<&crate::chat::sessions::SwitcherState> {
        self.switcher.as_ref()
    }
    fn slash_menu(&self) -> Option<&SlashMenuState> {
        self.slash_menu.as_ref()
    }
    fn saved_session_picker(&self) -> Option<&crate::chat::session::SavedSessionPickerState> {
        self.saved_session_picker.as_ref()
    }
    fn is_process_block_expanded(&self, anchor_idx: usize) -> bool {
        self.all_process_expanded ^ self.expanded_process_blocks.contains(&anchor_idx)
    }
    fn all_process_expanded(&self) -> bool {
        self.all_process_expanded
    }
    fn awareness_view(&self) -> Option<&crate::chat::awareness_client::AwarenessViewState> {
        self.awareness_view.as_deref()
    }
}

/// One row separating conversation output from the persistent chrome. Blank,
/// except while the transcript is scrolled up and new output arrived.
pub(super) const TRANSCRIPT_CHROME_GAP_HEIGHT: u16 = 1;

/// Minimum height (rows) of the pinned fullscreen bottom chrome. Reserves space
/// for the transcript gap, the input box (two borders and one row), and the status
/// line.
pub const BOTTOM_CHROME_MIN_HEIGHT: u16 = 5;

/// Hard upper bound on the pinned fullscreen bottom chrome height.
pub const BOTTOM_CHROME_MAX_HEIGHT: u16 = 25;

/// Desired body height for the focused line-session viewport (P2). Header is
/// additional. The actual render height is capped by the available terminal
/// area so short terminals degrade without overlapping input/footer.
pub const ACTIVE_SESSION_VIEW_DESIRED_ROWS: u16 = 10;

/// Fullscreen transcript scroll state.
///
/// Stored as rows from the tail so new output naturally follows when the offset
/// is zero. Phase 1 keeps this renderer-local; later phases can lift it into UI
/// state if richer scroll focus/search needs reducer ownership.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FullscreenTranscriptScroll {
    pub offset_from_bottom: usize,
    pub(super) anchor_top_row: Option<usize>,
    pub(super) last_tail_marker: usize,
    pub new_output_below: bool,
}

impl FullscreenTranscriptScroll {
    pub fn line_up(&mut self) {
        self.page_up(1);
    }

    pub fn line_down(&mut self) {
        self.page_down(1);
    }

    pub fn page_up(&mut self, rows: usize) {
        self.offset_from_bottom = self.offset_from_bottom.saturating_add(rows.max(1));
        self.anchor_top_row = None;
    }

    pub fn page_down(&mut self, rows: usize) {
        self.offset_from_bottom = self.offset_from_bottom.saturating_sub(rows.max(1));
        self.anchor_top_row = None;
        if self.offset_from_bottom == 0 {
            self.new_output_below = false;
        }
    }

    pub const fn jump_top(&mut self) {
        self.offset_from_bottom = usize::MAX;
        self.anchor_top_row = None;
    }

    pub const fn jump_bottom(&mut self) {
        self.offset_from_bottom = 0;
        self.anchor_top_row = None;
        self.new_output_below = false;
    }
}

/// A mouse drag selection over rendered transcript rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptSelection {
    pub(super) anchor_row: usize,
    pub(super) anchor_column: usize,
    pub(super) active_row: usize,
    pub(super) active_column: usize,
}

impl TranscriptSelection {
    #[must_use]
    pub const fn new(row: usize, column: usize) -> Self {
        Self {
            anchor_row: row,
            anchor_column: column,
            active_row: row,
            active_column: column,
        }
    }

    pub const fn update(&mut self, row: usize, column: usize) {
        self.active_row = row;
        self.active_column = column;
    }

    #[must_use]
    pub const fn moved(self) -> bool {
        self.anchor_row != self.active_row || self.anchor_column != self.active_column
    }

    #[must_use]
    pub fn ordered_points(self) -> ((usize, usize), (usize, usize)) {
        if (self.anchor_row, self.anchor_column) <= (self.active_row, self.active_column) {
            (
                (self.anchor_row, self.anchor_column),
                (self.active_row, self.active_column),
            )
        } else {
            (
                (self.active_row, self.active_column),
                (self.anchor_row, self.anchor_column),
            )
        }
    }

    #[must_use]
    pub fn columns_for_row(self, row: usize, width: usize) -> Option<(usize, usize)> {
        let ((start_row, start_column), (end_row, end_column)) = self.ordered_points();
        if row < start_row || row > end_row {
            return None;
        }
        if start_row == end_row {
            return Some((start_column, end_column.saturating_add(1).min(width)));
        }
        if row == start_row {
            Some((start_column, width))
        } else if row == end_row {
            Some((0, end_column.saturating_add(1).min(width)))
        } else {
            Some((0, width))
        }
    }
}

pub(crate) fn fullscreen_transcript_area<V: BottomChromeView + ?Sized>(
    state: &V,
    total_width: u16,
    total_height: u16,
) -> Rect {
    let chrome_height = fullscreen_bottom_chrome_height_for_width(state, total_width).min(total_height);
    let panel_height = super::task_panel::task_panel_rows(state, total_height, chrome_height).total();
    let content_area = Rect {
        x: 0,
        y: 0,
        width: total_width,
        height: total_height.saturating_sub(chrome_height.saturating_add(panel_height)),
    };
    let (_, inner_content) =
        super::awareness_panel::split_content_with_awareness_ribbon(content_area, total_height, state);
    fullscreen_content_areas(inner_content, state).0
}

pub(super) fn fullscreen_tail_marker<V: BottomChromeView + ?Sized>(state: &V) -> usize {
    let finalized = state.conversation_lines().len().saturating_mul(1_000_000);
    let streaming_chars = state
        .streaming()
        .map_or(0usize, |streaming| streaming.accumulated.chars().count());
    finalized.saturating_add(streaming_chars)
}

/// Height of the pinned bottom chrome in fullscreen mode.
///
/// Ctrl+G and saved-session picker do not replace the chrome here; they render
/// as overlays above the full frame.
pub fn fullscreen_bottom_chrome_height<V: BottomChromeView + ?Sized>(state: &V) -> u16 {
    fullscreen_bottom_chrome_base_height(state).clamp(BOTTOM_CHROME_MIN_HEIGHT, BOTTOM_CHROME_MAX_HEIGHT)
}

pub fn fullscreen_transcript_page_rows<V: BottomChromeView + ?Sized>(state: &V, total_height: u16) -> usize {
    let chrome_height = fullscreen_bottom_chrome_height(state).min(total_height);
    let panel_height = super::task_panel::task_panel_rows(state, total_height, chrome_height).total();
    let content_height = total_height.saturating_sub(chrome_height.saturating_add(panel_height));
    let ribbon_row = u16::from(super::awareness_panel::awareness_ribbon_visible(
        state,
        total_height,
        content_height,
    ));
    usize::from(content_height.saturating_sub(ribbon_row).max(1))
}

/// Body rows of the focused viewport (the Ctrl+O transcript, a child session) at
/// this terminal size: its panel without the header row, or the fixed default
/// when the view is drawn as the main transcript.
pub fn fullscreen_session_view_rows<V: BottomChromeView + ?Sized>(
    state: &V,
    total_width: u16,
    total_height: u16,
) -> usize {
    let chrome_height = fullscreen_bottom_chrome_height_for_width(state, total_width).min(total_height);
    let panel_height = super::task_panel::task_panel_rows(state, total_height, chrome_height).total();
    let content_area = Rect {
        x: 0,
        y: 0,
        width: total_width,
        height: total_height.saturating_sub(chrome_height.saturating_add(panel_height)),
    };
    let (_, inner_content) =
        super::awareness_panel::split_content_with_awareness_ribbon(content_area, total_height, state);
    fullscreen_content_areas(inner_content, state).1.map_or_else(
        || usize::from(ACTIVE_SESSION_VIEW_DESIRED_ROWS),
        |area| usize::from(area.height.saturating_sub(1)).max(1),
    )
}

pub fn fullscreen_transcript_scroll_available<V: BottomChromeView + ?Sized>(state: &V) -> bool {
    state.input().is_empty()
        && state.switcher().is_none()
        && state.saved_session_picker().is_none()
        && state.pending_tool_approval().is_none()
        && state.active_session_view().is_none_or(|view| view.kind == "agent")
        && (!state.focus().is_child_view() || state.focus().is_session())
}

/// Hit-test a fullscreen terminal coordinate `(column, row)` against the exact
/// rendered/wrapped transcript rows of `state`. Returns the [`FoldableHit`]
/// (Turn Process block header, nested tool card row, or nested reasoning row)
/// when the click lands on an interactive row.
pub fn hit_test_foldable_at_fullscreen_point<V: BottomChromeView + ?Sized>(
    state: &V,
    scroll: &FullscreenTranscriptScroll,
    total_width: u16,
    total_height: u16,
    column: u16,
    row: u16,
) -> Option<FoldableHit> {
    if state.switcher().is_some()
        || state.saved_session_picker().is_some()
        || state.slash_menu().is_some()
        || state.pending_tool_approval().is_some()
        || state.active_session_view().is_some_and(|view| view.kind == "agent")
    {
        return None;
    }
    let area = fullscreen_transcript_area(state, total_width, total_height);
    if area.width == 0
        || area.height == 0
        || column < area.x
        || column >= area.x.saturating_add(area.width)
        || row < area.y
        || row >= area.y.saturating_add(area.height)
    {
        return None;
    }
    let width = area.width.max(1);
    let tagged = build_transcript_lines(state, width);
    if tagged.is_empty() {
        return None;
    }
    let plain_lines: Vec<Line<'_>> = tagged.iter().map(|item| item.line.clone()).collect();
    let total_rows = usize::from(measure_wrapped_rows(&plain_lines, width));
    let visible_rows = usize::from(area.height.max(1));
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let top_scroll = if max_scroll == 0 {
        0
    } else if scroll.offset_from_bottom == 0 {
        max_scroll
    } else if let Some(anchor_top_row) = scroll.anchor_top_row {
        anchor_top_row.min(max_scroll)
    } else {
        max_scroll.saturating_sub(scroll.offset_from_bottom.min(max_scroll))
    };
    let target_row = top_scroll.saturating_add(usize::from(row.saturating_sub(area.y)));
    let mut cursor_row = 0usize;
    for item in &tagged {
        let row_span = usize::from(measure_wrapped_rows(std::slice::from_ref(&item.line), width));
        let end_row = cursor_row.saturating_add(row_span);
        if target_row >= cursor_row && target_row < end_row {
            return item.hit;
        }
        cursor_row = end_row;
    }
    None
}

/// Apply a fullscreen click against `TuiState` directly (used by tests and
/// mirror-mode helpers; live `tui_loop.rs` dispatches reducer `Action`s via
/// [`hit_test_foldable_at_fullscreen_point`]).
pub fn toggle_reasoning_at_fullscreen_point(
    state: &mut TuiState,
    scroll: &FullscreenTranscriptScroll,
    total_width: u16,
    total_height: u16,
    column: u16,
    row: u16,
) -> bool {
    let Some(hit) = hit_test_foldable_at_fullscreen_point(state, scroll, total_width, total_height, column, row) else {
        return false;
    };
    match hit {
        FoldableHit::ProcessBlock { anchor_idx } => {
            let _ = state.toggle_process_block(anchor_idx);
            true
        }
        FoldableHit::ToolCard { line_idx } => state.toggle_tool_card_at(line_idx).is_some(),
        FoldableHit::ReasoningCard { line_idx } => state.toggle_reasoning_card_at(line_idx).is_some(),
    }
}

pub(super) fn fullscreen_transcript_top_scroll<V: BottomChromeView + ?Sized>(
    state: &V,
    scroll: &FullscreenTranscriptScroll,
    area: Rect,
) -> usize {
    if area.height == 0 {
        return 0;
    }
    let mut lines: Vec<Line<'_>> = build_transcript_lines(state, area.width.max(1))
        .into_iter()
        .map(|item| item.line)
        .collect();
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            crate::i18n::tr("chat.transcript.empty"),
            Style::default().fg(Color::DarkGray),
        )));
    }
    let total_rows = usize::from(measure_wrapped_rows(&lines, area.width.max(1)));
    let visible_rows = usize::from(area.height.max(1));
    let max_scroll = total_rows.saturating_sub(visible_rows);
    if max_scroll == 0 {
        return 0;
    }
    if scroll.offset_from_bottom == 0 {
        return max_scroll;
    }
    if let Some(anchor_top_row) = scroll.anchor_top_row {
        return anchor_top_row.min(max_scroll);
    }
    max_scroll.saturating_sub(scroll.offset_from_bottom.min(max_scroll))
}
