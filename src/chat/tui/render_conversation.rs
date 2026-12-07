use super::layout::{
    BOTTOM_CHROME_MAX_HEIGHT, BOTTOM_CHROME_MIN_HEIGHT, BottomChromeView, FullscreenTranscriptScroll,
    TRANSCRIPT_CHROME_GAP_HEIGHT, TranscriptSelection, fullscreen_tail_marker, fullscreen_transcript_area,
    fullscreen_transcript_top_scroll, wrapped_rows_for_lines,
};
use super::render_chrome::{
    current_animation_tick, format_turn_duration, render_active_session_view, render_fullscreen_overlays,
    spinner_frame_for_tick, turn_elapsed_ms, viewing_header_style, viewing_header_text,
};
use super::render_input::{input_visual_rows_for_width, render_approval, render_input, render_new_output_notice};
use super::status_line::render_status_line;
use super::status_style;
use super::task_panel::{PanelRows, render_task_panel, task_panel_rows};
use super::tool_card::{estimate_reasoning_tokens, render_reasoning_card, tool_card_glyphs};
use super::tool_rows::{ToolCallView, push_tool_run};
use super::{
    ASSISTANT_MARKDOWN_CACHE_CAPACITY, ConversationLine, INPUT_MAX_VISIBLE_ROWS,
    STREAMING_MARKDOWN_HIGHLIGHT_MAX_BYTES, StreamingDraft, ToolStatus,
};
use parking_lot::Mutex;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Clear, Paragraph, Widget, Wrap};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock};

pub(super) static ASSISTANT_MARKDOWN_CACHE: LazyLock<Mutex<AssistantMarkdownCache>> =
    LazyLock::new(|| Mutex::new(AssistantMarkdownCache::new(ASSISTANT_MARKDOWN_CACHE_CAPACITY)));

#[derive(Debug)]
pub(super) struct AssistantMarkdownCache {
    pub(super) capacity: usize,
    pub(super) order: VecDeque<String>,
    pub(super) entries: HashMap<String, Arc<Vec<Line<'static>>>>,
}

impl AssistantMarkdownCache {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::new(),
            entries: HashMap::new(),
        }
    }

    pub(super) fn get_or_render(&mut self, content: &str) -> Arc<Vec<Line<'static>>> {
        if let Some(lines) = self.entries.get(content) {
            return Arc::clone(lines);
        }
        let rendered = Arc::new(render_assistant_markdown_lines(content));
        if self.capacity == 0 {
            return rendered;
        }
        while self.entries.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(content.to_string());
        self.entries.insert(content.to_string(), Arc::clone(&rendered));
        rendered
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.order.clear();
        self.entries.clear();
    }
}

pub(crate) fn transcript_render_row_at_point<V: BottomChromeView + ?Sized>(
    state: &V,
    scroll: &FullscreenTranscriptScroll,
    total_width: u16,
    total_height: u16,
    column: u16,
    row: u16,
) -> Option<(usize, usize)> {
    if state.switcher().is_some()
        || state.saved_session_picker().is_some()
        || state.slash_menu().is_some()
        || state.pending_tool_approval().is_some()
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
    Some((
        fullscreen_transcript_top_scroll(state, scroll, area).saturating_add(usize::from(row.saturating_sub(area.y))),
        usize::from(column.saturating_sub(area.x)),
    ))
}

pub(crate) fn transcript_plain_rows<V: BottomChromeView + ?Sized>(state: &V, width: u16) -> Vec<String> {
    let w = width.max(1);
    let mut lines: Vec<Line<'_>> = Vec::new();
    push_conversation_transcript_lines(&mut lines, state, w);
    push_live_turn_transcript_lines(&mut lines, state);
    if lines.is_empty() {
        lines.push(Line::from(crate::i18n::tr("chat.transcript.empty_short")));
    }

    let trailing_blank = lines
        .iter()
        .rev()
        .take_while(|line| line.spans.iter().all(|span| span.content.as_ref().trim().is_empty()))
        .count();
    let char_rows = usize::from(wrapped_rows_for_lines(&lines, w));
    let cap = u16::try_from(char_rows.saturating_add(lines.len()).saturating_add(2))
        .unwrap_or(u16::MAX)
        .max(1);
    let area = Rect::new(0, 0, w, cap);
    let mut buf = Buffer::empty(area);
    let line_count = lines.len();
    Paragraph::new(Text::from(lines))
        .wrap(Wrap { trim: false })
        .render(area, &mut buf);

    let mut last_non_empty: Option<u16> = None;
    for y in 0..cap {
        for x in 0..w {
            if let Some(cell) = buf.cell((x, y))
                && !cell.symbol().trim().is_empty()
            {
                last_non_empty = Some(y);
                break;
            }
        }
    }
    let total_rows = last_non_empty.map_or_else(
        || line_count.min(usize::from(cap)).max(1),
        |last| {
            usize::from(last)
                .saturating_add(1)
                .saturating_add(trailing_blank)
                .min(usize::from(cap))
        },
    );

    let mut rows = Vec::with_capacity(total_rows);
    for y in 0..u16::try_from(total_rows).unwrap_or(cap) {
        let mut row = String::new();
        let mut x: u16 = 0;
        while x < w {
            if let Some(cell) = buf.cell((x, y)) {
                let sym = cell.symbol();
                row.push_str(sym);
                let step = u16::try_from(unicode_width::UnicodeWidthStr::width(sym).max(1)).unwrap_or(1);
                x = x.saturating_add(step);
            } else {
                x = x.saturating_add(1);
            }
        }
        rows.push(row.trim_end().to_owned());
    }
    rows
}

/// The transcript rows of the finalized conversation at `width` columns.
///
/// Consecutive tool calls are rendered together as compact rows
/// ([`push_tool_run`]), which fold same-tool runs and give the last call of a
/// turn its output preview.
pub(super) fn push_conversation_transcript_lines<'a, V: BottomChromeView + ?Sized>(
    lines: &mut Vec<Line<'a>>,
    state: &'a V,
    width: u16,
) {
    if let Some(view) = state.active_session_view().filter(|view| view.kind == "agent") {
        for turn in &view.turns {
            render_public_message_for_width(lines, &turn.role, &turn.content, width, state.ascii_fallback());
        }
        return;
    }
    let conversation = state.conversation_lines();
    let ascii = state.ascii_fallback();
    // For each line: does a later tool call follow within the same turn
    // (before the next user message)?
    let mut later_tool_in_turn = vec![false; conversation.len()];
    let mut seen_tool = false;
    for (idx, line) in conversation.iter().enumerate().rev() {
        if let Some(slot) = later_tool_in_turn.get_mut(idx) {
            *slot = seen_tool;
        }
        match line {
            ConversationLine::User { .. } => seen_tool = false,
            ConversationLine::ToolResult { .. } => seen_tool = true,
            _ => {}
        }
    }
    let turn_running = state.streaming().is_some();
    let mut run: Vec<ToolCallView<'a>> = Vec::new();
    let mut run_last_idx = 0usize;
    for (idx, line) in conversation.iter().enumerate() {
        // Reasoning is diagnostic data, not a second completion summary. Keep
        // it in the backing conversation for Ctrl+O's verbose transcript, but
        // omit it from the primary conversation flow.
        if matches!(line, ConversationLine::Reasoning { .. }) {
            continue;
        }
        // A queued-prompt notice is drawn once, after the running turn's
        // rows, while its prompt waits (`push_waiting_queued_lines`); once its
        // turn has started the prompt's own user row replaces it.
        if queued_notice_text(line).is_some() {
            continue;
        }
        // The spawn tool's `Sub-agent spawned (run_id: …)` text repeats the
        // `agent #N started` row with an internal id; it is never drawn.
        if is_spawn_boilerplate(line) {
            continue;
        }
        if let ConversationLine::ToolResult {
            tool_name,
            args_preview,
            args_full,
            result,
            status,
            elapsed_ms,
            folded,
        } = line
        {
            run.push(ToolCallView {
                name: tool_name,
                args_preview,
                args_full,
                result: result.as_deref().filter(|text| !is_spawn_boilerplate_text(text)),
                status: *status,
                elapsed_ms: *elapsed_ms,
                folded: *folded,
            });
            run_last_idx = idx;
            continue;
        }
        if !run.is_empty() {
            let last_of_turn = !later_tool_in_turn.get(run_last_idx).copied().unwrap_or(false);
            push_tool_run(lines, &run, last_of_turn, width, ascii);
            run.clear();
        }
        render_conversation_line_for_width(lines, line, width, ascii);
    }
    if !run.is_empty() {
        // A run at the very end belongs to a turn that is over only when no
        // turn is streaming.
        let last_of_turn = !turn_running && !later_tool_in_turn.get(run_last_idx).copied().unwrap_or(false);
        push_tool_run(lines, &run, last_of_turn, width, ascii);
    }
}

/// The spawn tool's start text surfaced as a notice.
fn is_spawn_boilerplate(line: &ConversationLine) -> bool {
    matches!(line, ConversationLine::System { content } if is_spawn_boilerplate_text(content))
}

/// The spawn tool's start text (`Sub-agent spawned (run_id: ...)`). Display
/// layers hide it; the model still receives it as the tool result.
pub(super) fn is_spawn_boilerplate_text(text: &str) -> bool {
    text.starts_with("Sub-agent spawned")
}

/// The prompt text of a queued-prompt notice (`queued > <text>`), if `line`
/// is one.
fn queued_notice_text(line: &ConversationLine) -> Option<&str> {
    let ConversationLine::System { content } = line else {
        return None;
    };
    ["queued: ", "priority queued: ", "control queued: "]
        .iter()
        .find_map(|label| content.strip_prefix(label))
}

/// Whether a later user row is the queued prompt `preview` (the notice keeps
/// a collapsed, possibly shortened copy of the prompt).
fn queued_prompt_started(preview: &str, later: &[ConversationLine]) -> bool {
    let preview = preview.trim_end_matches('\u{2026}').trim_end_matches("...");
    later.iter().any(|line| match line {
        ConversationLine::User { content } => content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .starts_with(preview),
        _ => false,
    })
}

/// Queued prompts still waiting for their turn, drawn once after the running
/// turn's rows so a prompt never sits above an answer that is not its own.
fn push_waiting_queued_lines<'a, V: BottomChromeView + ?Sized>(lines: &mut Vec<Line<'a>>, state: &'a V) {
    if state.active_session_view().is_some_and(|view| view.kind == "agent") {
        return;
    }
    let conversation = state.conversation_lines();
    for (idx, line) in conversation.iter().enumerate() {
        let Some(preview) = queued_notice_text(line) else {
            continue;
        };
        if queued_prompt_started(preview, conversation.get(idx.saturating_add(1)..).unwrap_or(&[])) {
            continue;
        }
        if let ConversationLine::System { content } = line {
            push_blank_line_if_needed(lines);
            lines.push(Line::from(vec![
                Span::styled("\u{b7} ", Style::default().fg(Color::DarkGray)),
                Span::styled(content.as_str(), Style::default().fg(Color::DarkGray)),
            ]));
        }
    }
}

pub(super) fn push_live_turn_transcript_lines<'a, V: BottomChromeView + ?Sized>(
    lines: &mut Vec<Line<'a>>,
    state: &'a V,
) {
    push_live_turn_rows(lines, state);
    push_waiting_queued_lines(lines, state);
}

/// The child's output joined into one text, without blank rows right before a
/// closing code fence or at the end (they draw as an empty `|` row).
fn trim_blank_rows_before_closing_fence(lines: &[String]) -> String {
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    let mut in_fence = false;
    for line in lines {
        if line.trim_start().starts_with("```") {
            if in_fence {
                while out.last().is_some_and(|last| last.trim().is_empty()) {
                    out.pop();
                }
            }
            in_fence = !in_fence;
        }
        out.push(line.as_str());
    }
    while out.last().is_some_and(|last| last.trim().is_empty()) {
        out.pop();
    }
    out.join("\n")
}

fn push_live_turn_rows<'a, V: BottomChromeView + ?Sized>(lines: &mut Vec<Line<'a>>, state: &'a V) {
    if let Some(view) = state.active_session_view().filter(|view| view.kind == "agent") {
        if !view.lines.is_empty() {
            let text = trim_blank_rows_before_closing_fence(&view.lines);
            // The stream cursor marks output still arriving: only while the
            // child runs, not once its turn ended or for a finished child.
            let running = state
                .sessions_entries()
                .iter()
                .find(|entry| entry.seq == view.seq)
                .is_some_and(|entry| entry.status == "running");
            let rendered = if running {
                render_streaming_assistant_markdown_lines(&text, state.ascii_fallback())
            } else {
                render_assistant_markdown_lines(&text)
            };
            push_assistant_rendered_lines(lines, rendered, state.ascii_fallback());
        }
        return;
    }
    let Some(streaming) = state.streaming() else {
        return;
    };
    let activity = turn_activity(state);
    if streaming.accumulated.is_empty() {
        render_turn_activity_line(lines, state, streaming, &activity);
        return;
    }
    push_blank_line_if_needed(lines);
    push_assistant_rendered_lines(
        lines,
        render_streaming_assistant_markdown_lines(&streaming.accumulated, state.ascii_fallback()),
        state.ascii_fallback(),
    );
    lines.push(Line::from(""));
    // Streamed text is its own progress; the indicator returns once the turn
    // runs a tool or waits for the provider after that text.
    if !matches!(activity, TurnActivity::Thinking) {
        render_turn_activity_line(lines, state, streaming, &activity);
    }
}

/// What the active main turn is doing, from state the TUI already holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TurnActivity {
    /// A provider request is open (no tool runs, no wait).
    Thinking,
    /// One tool executes.
    Running(String),
    /// Several tools execute at once.
    RunningTools(usize),
    /// A rate-limit, overload or retry wait: its label and the seconds left.
    WaitingForProvider { label: &'static str, seconds_left: u64 },
    /// Every running tool only awaits child results.
    WaitingForAgents(usize),
}

/// Whether a running tool call only waits for child results: `delegate`, or
/// `sessions_spawn` with `action: "join"`.
fn awaits_child_results(tool_name: &str, args_full: &str) -> bool {
    match tool_name {
        "delegate" => true,
        "sessions_spawn" => serde_json::from_str::<serde_json::Value>(args_full)
            .ok()
            .and_then(|args| {
                args.get("action")
                    .and_then(serde_json::Value::as_str)
                    .map(|action| action == "join")
            })
            .unwrap_or(false),
        _ => false,
    }
}

pub(super) fn turn_activity<V: BottomChromeView + ?Sized>(state: &V) -> TurnActivity {
    if let Some(wait) = state.provider_wait()
        && let Some(seconds_left) = wait.seconds_left(chrono::Utc::now())
    {
        return TurnActivity::WaitingForProvider {
            label: wait.label,
            seconds_left,
        };
    }
    let running: Vec<(&str, &str)> = state
        .conversation_lines()
        .iter()
        .filter_map(|line| match line {
            ConversationLine::ToolResult {
                tool_name,
                args_full,
                status: ToolStatus::Running,
                ..
            } => Some((tool_name.as_str(), args_full.as_str())),
            _ => None,
        })
        .collect();
    if !running.is_empty() && running.iter().all(|(name, args)| awaits_child_results(name, args)) {
        let live_children = state
            .sessions_entries()
            .iter()
            .filter(|entry| {
                entry.kind == crate::chat::sessions::model::ManagedKind::Agent.as_str() && !entry.is_terminal()
            })
            .count();
        return TurnActivity::WaitingForAgents(live_children.max(running.len()));
    }
    match running.as_slice() {
        [] => TurnActivity::Thinking,
        [(name, _)] => TurnActivity::Running((*name).to_owned()),
        many => TurnActivity::RunningTools(many.len()),
    }
}

impl TurnActivity {
    fn label(&self) -> String {
        match self {
            Self::Thinking => crate::i18n::tr("chat.activity.thinking"),
            Self::Running(name) => crate::i18n::tr_args("chat.activity.running_one", &[("tool", name)]),
            Self::RunningTools(count) => {
                let count_str = count.to_string();
                crate::i18n::tr_args("chat.activity.running_many", &[("count", &count_str)])
            }
            Self::WaitingForProvider { .. } => crate::i18n::tr("chat.activity.waiting_provider"),
            Self::WaitingForAgents(1) => crate::i18n::tr("chat.activity.waiting_agents_one"),
            Self::WaitingForAgents(count) => {
                let count_str = count.to_string();
                crate::i18n::tr_args("chat.activity.waiting_agents_other", &[("count", &count_str)])
            }
        }
    }
}

/// Render the turn indicator: a per-state label, the turn timer and
/// `Esc to interrupt`.
///
/// `Thinking` while a provider request is open (with the live reasoning
/// counters and a one-line preview when the model streams reasoning),
/// `Running <tool>` / `Running <n> tools` while tools execute, `Waiting for
/// provider` with the countdown during a provider wait, and `Waiting for <n>
/// agents` while every running tool only awaits child results.
pub(super) fn render_turn_activity_line<'a, V: BottomChromeView + ?Sized>(
    lines: &mut Vec<Line<'a>>,
    state: &V,
    streaming: &StreamingDraft,
    activity: &TurnActivity,
) {
    let spinner = spinner_frame_for_tick(state.ascii_fallback(), current_animation_tick());
    let separator = if state.ascii_fallback() { " | " } else { " · " };
    let thinking =
        Some(streaming).filter(|draft| matches!(activity, TurnActivity::Thinking) && draft.reasoning_chars > 0);
    let mut detail = String::new();
    if let Some(started_at_ms) = state.active_turn_started_at_ms() {
        detail.push_str(&format_turn_duration(turn_elapsed_ms(started_at_ms)));
        detail.push_str(separator);
    }
    if let Some(draft) = thinking {
        detail.push_str(&format_thinking_progress(draft.reasoning_chars));
        detail.push_str(separator);
    }
    if let TurnActivity::WaitingForProvider { label, seconds_left } = activity {
        let elapsed = crate::chat::sessions::model::format_elapsed_compact(*seconds_left);
        detail.push_str(&crate::i18n::tr_args(
            "chat.activity.wait_left",
            &[("label", label), ("elapsed", &elapsed)],
        ));
        detail.push_str(separator);
    }
    detail.push_str(&crate::i18n::tr("chat.activity.esc_interrupt"));
    lines.push(Line::from(vec![
        Span::styled(format!("{spinner} "), Style::default().fg(status_style::active())),
        Span::styled(
            activity.label(),
            Style::default().fg(status_style::active()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" \u{00B7} {detail}"),
            Style::default().fg(status_style::context()),
        ),
    ]));
    if let Some(preview) = thinking.and_then(StreamingDraft::reasoning_preview) {
        lines.push(Line::from(Span::styled(
            format!(
                "  {}",
                crate::util::truncate_with_ellipsis(&preview, THINKING_PREVIEW_MAX_CHARS)
            ),
            Style::default().fg(Color::DarkGray).add_modifier(Modifier::ITALIC),
        )));
    }
    lines.push(Line::from(""));
}

/// Maximum width of the live reasoning preview line.
pub(super) const THINKING_PREVIEW_MAX_CHARS: usize = 96;

/// `"1234 chars (~309 tok)"` — live thinking counters for the activity line.
pub(super) fn format_thinking_progress(char_count: usize) -> String {
    let tokens = estimate_reasoning_tokens(char_count);
    let chars_str = char_count.to_string();
    let tokens_str = tokens.to_string();
    crate::i18n::tr_args(
        "chat.activity.thinking_progress",
        &[("chars", &chars_str), ("tokens", &tokens_str)],
    )
}

/// Rows of the one status line under the input box.
pub(super) const STATUS_LINE_HEIGHT: u16 = 1;

pub(super) fn fullscreen_bottom_chrome_base_height<V: BottomChromeView + ?Sized>(state: &V) -> u16 {
    let visible_input_rows = state.input().lines.len().clamp(1, INPUT_MAX_VISIBLE_ROWS);
    let input_height = u16::try_from(visible_input_rows.saturating_add(2)).unwrap_or(3);
    TRANSCRIPT_CHROME_GAP_HEIGHT
        .saturating_add(input_height)
        .saturating_add(STATUS_LINE_HEIGHT)
}

pub(super) fn fullscreen_bottom_chrome_height_for_width<V: BottomChromeView + ?Sized>(state: &V, width: u16) -> u16 {
    let visible_input_rows = input_visual_rows_for_width(state, width).clamp(1, INPUT_MAX_VISIBLE_ROWS);
    let input_height = u16::try_from(visible_input_rows.saturating_add(2)).unwrap_or(3);
    TRANSCRIPT_CHROME_GAP_HEIGHT
        .saturating_add(input_height)
        .saturating_add(STATUS_LINE_HEIGHT)
        .clamp(BOTTOM_CHROME_MIN_HEIGHT, BOTTOM_CHROME_MAX_HEIGHT)
}

/// Bottom chrome, top to bottom: the gap row (the "new output below" notice
/// while scrolled up), the input box, the one status line and, while
/// background tasks run, a blank row and the task block as the last rows.
pub(super) fn render_fullscreen_bottom_chrome_at<V: BottomChromeView + ?Sized>(
    frame: &mut Frame,
    area: Rect,
    state: &V,
    show_new_output_below: bool,
    scrolled_up: bool,
    panel: PanelRows,
) {
    let visible_input_rows = input_visual_rows_for_width(state, area.width).clamp(1, INPUT_MAX_VISIBLE_ROWS);
    let input_height = u16::try_from(visible_input_rows.saturating_add(2)).unwrap_or(3);
    let fixed_rows = TRANSCRIPT_CHROME_GAP_HEIGHT
        .saturating_add(input_height)
        .saturating_add(STATUS_LINE_HEIGHT);
    let block_rows = panel.block.min(area.height.saturating_sub(fixed_rows));
    let blank_rows = panel
        .blank
        .min(area.height.saturating_sub(fixed_rows).saturating_sub(block_rows));
    let spacer_rows = area
        .height
        .saturating_sub(fixed_rows.saturating_add(block_rows).saturating_add(blank_rows));

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(TRANSCRIPT_CHROME_GAP_HEIGHT),
            Constraint::Length(spacer_rows),
            Constraint::Length(input_height),
            Constraint::Length(STATUS_LINE_HEIGHT),
            Constraint::Length(blank_rows),
            Constraint::Length(block_rows),
        ])
        .split(area);

    let (Some(&gap_area), Some(&input_area), Some(&status_area), Some(&panel_area)) =
        (chunks.first(), chunks.get(2), chunks.get(3), chunks.get(5))
    else {
        return;
    };
    if show_new_output_below {
        render_new_output_notice(frame, gap_area, state.ascii_fallback());
    }
    // The transcript viewer (Ctrl+O) is read-only: no input row while open.
    if !matches!(state.focus(), crate::chat::sessions::FocusTarget::Transcript) {
        render_input(frame, input_area, state);
    }
    render_status_line(frame, status_area, state);
    render_task_panel(frame, panel_area, state, scrolled_up);
}

pub fn render_fullscreen_chat<V: BottomChromeView + ?Sized>(
    frame: &mut Frame,
    state: &V,
    scroll: &mut FullscreenTranscriptScroll,
) {
    render_fullscreen_chat_with_selection(frame, state, scroll, None);
}

pub fn render_fullscreen_chat_with_selection<V: BottomChromeView + ?Sized>(
    frame: &mut Frame,
    state: &V,
    scroll: &mut FullscreenTranscriptScroll,
    selection: Option<&TranscriptSelection>,
) {
    let frame_area = frame.area();
    frame.render_widget(Clear, frame_area);

    let chrome_height = fullscreen_bottom_chrome_height_for_width(state, frame_area.width).min(frame_area.height);
    let panel_rows = task_panel_rows(state, frame_area.height, chrome_height);
    let chrome_height = chrome_height.saturating_add(panel_rows.total()).min(frame_area.height);
    let content_height = frame_area.height.saturating_sub(chrome_height);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(content_height), Constraint::Length(chrome_height)])
        .split(frame_area);

    let (Some(&content_area), Some(&chrome_area)) = (chunks.first(), chunks.get(1)) else {
        return;
    };
    let (transcript_area, panel_area) = fullscreen_content_areas(content_area, state);
    render_fullscreen_transcript(frame, transcript_area, state, scroll, selection);
    render_fullscreen_panel(frame, panel_area, state);
    if let Some(view) = state.active_session_view().filter(|view| view.kind == "agent")
        && content_area.height >= 2
    {
        let entry = state.sessions_entries().iter().find(|entry| entry.seq == view.seq);
        let text = viewing_header_text(view.seq, &view.kind, entry, content_area.width, state.ascii_fallback());
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(text, viewing_header_style()))),
            Rect {
                height: 1,
                ..content_area
            },
        );
    }
    render_fullscreen_bottom_chrome_at(
        frame,
        chrome_area,
        state,
        scroll.new_output_below,
        scroll.offset_from_bottom > 0,
        panel_rows,
    );
    render_fullscreen_overlays(frame, content_area, state);
}

pub(super) fn fullscreen_content_areas<V: BottomChromeView + ?Sized>(area: Rect, state: &V) -> (Rect, Option<Rect>) {
    if state.active_session_view().is_some_and(|view| view.kind == "agent") {
        // The child's conversation under the one `Viewing` row.
        let header = u16::from(area.height >= 2);
        return (
            Rect {
                y: area.y.saturating_add(header),
                height: area.height.saturating_sub(header),
                ..area
            },
            None,
        );
    }
    // The transcript viewer (Ctrl+O) takes the whole area above the input, so
    // the live chat is not shown twice.
    if state.pending_tool_approval().is_none()
        && state
            .active_session_view()
            .is_some_and(|view| view.kind == crate::chat::sessions::model::ManagedKind::Transcript.as_str())
    {
        return (Rect { height: 0, ..area }, Some(area));
    }
    if area.height == 0 || (state.pending_tool_approval().is_none() && state.active_session_view().is_none()) {
        return (area, None);
    }
    let min_panel = if state.pending_tool_approval().is_some() { 6 } else { 8 };
    let desired = if state.pending_tool_approval().is_some() {
        area.height.saturating_mul(35).checked_div(100).unwrap_or(0)
    } else {
        area.height.saturating_mul(55).checked_div(100).unwrap_or(0)
    };
    let max_panel = area.height.saturating_sub(1);
    let panel_height = desired.max(min_panel.min(area.height)).min(max_panel);
    if panel_height == 0 {
        return (area, None);
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(area.height.saturating_sub(panel_height)),
            Constraint::Length(panel_height),
        ])
        .split(area);
    match (chunks.first(), chunks.get(1)) {
        (Some(&transcript_area), Some(&panel_area)) => (transcript_area, Some(panel_area)),
        _ => (area, None),
    }
}

pub(super) fn render_fullscreen_panel<V: BottomChromeView + ?Sized>(frame: &mut Frame, area: Option<Rect>, state: &V) {
    let Some(area) = area else {
        return;
    };
    frame.render_widget(Clear, area);
    if let Some(approval) = state.pending_tool_approval() {
        render_approval(
            frame,
            area,
            &approval.name,
            &approval.args,
            approval.selected_approval,
            state.ascii_fallback(),
        );
    } else if let Some(view) = state.active_session_view() {
        let entry = state.sessions_entries().iter().find(|entry| entry.seq == view.seq);
        render_active_session_view(frame, area, view, entry, state.ascii_fallback());
    }
}

pub(super) fn render_fullscreen_transcript<V: BottomChromeView + ?Sized>(
    frame: &mut Frame,
    area: Rect,
    state: &V,
    scroll: &mut FullscreenTranscriptScroll,
    selection: Option<&TranscriptSelection>,
) {
    if area.height == 0 {
        scroll.offset_from_bottom = 0;
        scroll.anchor_top_row = None;
        return;
    }

    let mut lines: Vec<Line<'_>> = Vec::new();
    push_conversation_transcript_lines(&mut lines, state, area.width.max(1));
    push_live_turn_transcript_lines(&mut lines, state);
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            crate::i18n::tr("chat.transcript.empty"),
            Style::default().fg(Color::DarkGray),
        )));
    }

    let total_rows = usize::from(measure_wrapped_rows(&lines, area.width.max(1)));
    let visible_rows = usize::from(area.height.max(1));
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let tail_marker = fullscreen_tail_marker(state);
    let tail_advanced = tail_marker > scroll.last_tail_marker && scroll.last_tail_marker > 0;

    let top_scroll = if max_scroll == 0 {
        scroll.offset_from_bottom = 0;
        scroll.anchor_top_row = None;
        0
    } else if scroll.offset_from_bottom == 0 {
        scroll.anchor_top_row = None;
        max_scroll
    } else if let Some(anchor_top_row) = scroll.anchor_top_row {
        let top_scroll = anchor_top_row.min(max_scroll);
        scroll.offset_from_bottom = max_scroll.saturating_sub(top_scroll);
        top_scroll
    } else {
        scroll.offset_from_bottom = scroll.offset_from_bottom.min(max_scroll);
        let top_scroll = max_scroll.saturating_sub(scroll.offset_from_bottom);
        scroll.anchor_top_row = Some(top_scroll);
        top_scroll
    };

    if scroll.offset_from_bottom == 0 {
        scroll.new_output_below = false;
        scroll.anchor_top_row = None;
    } else if tail_advanced {
        scroll.new_output_below = true;
    }
    scroll.last_tail_marker = tail_marker;
    let top_scroll = u16::try_from(top_scroll).unwrap_or(u16::MAX);

    // A child transcript shorter than the view sits at the bottom of it, above
    // the input.
    let child_view = state.active_session_view().is_some_and(|view| view.kind == "agent");
    let area = if child_view && total_rows < visible_rows {
        let pad = u16::try_from(visible_rows.saturating_sub(total_rows)).unwrap_or(0);
        Rect {
            y: area.y.saturating_add(pad),
            height: area.height.saturating_sub(pad),
            ..area
        }
    } else {
        area
    };
    let paragraph = Paragraph::new(Text::from(lines))
        .wrap(Wrap { trim: false })
        .scroll((top_scroll, 0));
    frame.render_widget(paragraph, area);
    if let Some(selection) = selection {
        let top_scroll = usize::from(top_scroll);
        let highlight = Style::default().add_modifier(Modifier::REVERSED);
        for screen_row in 0..area.height {
            let rendered_row = top_scroll.saturating_add(usize::from(screen_row));
            if let Some((start, end)) = selection.columns_for_row(rendered_row, usize::from(area.width)) {
                for column in start..end {
                    if let Some(cell) = frame.buffer_mut().cell_mut((
                        area.x.saturating_add(u16::try_from(column).unwrap_or(u16::MAX)),
                        area.y.saturating_add(screen_row),
                    )) {
                        cell.set_style(highlight);
                    }
                }
            }
        }
    }
}

/// Count the exact number of rows ratatui's word-wrapping
/// (`Wrap { trim: false }`) needs to render `lines` at `width`.
///
/// [`wrapped_rows_for_lines`] divides display width by terminal width and
/// is therefore only an *upper bound* — ratatui breaks at word boundaries,
/// so the real row count is usually smaller. The streaming preview scroll
/// must use the real count (not the upper bound), otherwise it scrolls past
/// the newest tokens. We obtain the ground truth by rendering into an
/// off-screen scratch [`Buffer`] sized to the safe upper bound (so nothing
/// is clipped) and reading back the populated height.
pub(super) fn measure_wrapped_rows(lines: &[Line<'_>], width: u16) -> u16 {
    let w = width.max(1);
    // Word-wrapping (`trim: false`) can produce MORE rows than the
    // char-count estimate: breaking before a word that does not fit pushes
    // it to the next row, wasting trailing columns. A guaranteed upper bound
    // is therefore the char estimate PLUS one extra row per source line (the
    // worst case is each line losing up to a full row to word boundaries),
    // with a small constant margin so the scratch buffer never clips.
    let char_rows = usize::from(wrapped_rows_for_lines(lines, w));
    let cap = u16::try_from(char_rows.saturating_add(lines.len()).saturating_add(2))
        .unwrap_or(u16::MAX)
        .max(1);
    let area = Rect {
        x: 0,
        y: 0,
        width: w,
        height: cap,
    };
    let mut buf = Buffer::empty(area);
    Paragraph::new(Text::from(lines.to_vec()))
        .wrap(Wrap { trim: false })
        .render(area, &mut buf);
    // The highest row index that received any non-space cell is the last
    // visible content row; rows below it are unused padding from the upper
    // bound. `+1` converts the index into a row count.
    let mut used: u16 = 0;
    for y in 0..cap {
        let mut populated = false;
        for x in 0..w {
            if let Some(cell) = buf.cell((x, y)) {
                if !cell.symbol().trim().is_empty() {
                    populated = true;
                    break;
                }
            }
        }
        if populated {
            used = y.saturating_add(1);
        }
    }
    used.max(1)
}

/// Render a single conversation line into the ratatui `lines` buffer.
///
/// Pure function (apart from the &mut push target) — kept outside
/// [`render_fullscreen_transcript`] so unit tests can drive it with a
/// `Vec<Line<'_>>` sink.
fn render_public_message_for_width<'a>(
    lines: &mut Vec<Line<'a>>,
    role: &str,
    content: &'a str,
    width: u16,
    ascii: bool,
) {
    match role {
        "user" => {
            // A message that woke the turn (another session, a scheduled
            // result) is not text the user typed: its own row and glyph.
            if !super::wake_rows::push_wake_message(lines, content, ascii) {
                if width == u16::MAX {
                    super::user_rows::push_user_message(lines, content, ascii);
                } else {
                    super::user_rows::push_user_message_for_width(lines, content, width, ascii);
                }
            }
        }
        "assistant" => {
            // PRX chat uses an explicit actor marker for assistant-authored
            // prose so it is visually distinct from tool IO and child-session
            // output when scanning a dense orchestration transcript.
            push_blank_line_if_needed(lines);
            let rendered = cached_finalized_assistant_markdown_lines(content);
            push_assistant_rendered_lines(lines, rendered.iter().cloned(), ascii);
            lines.push(Line::from(""));
        }
        _ => {
            for text in content.lines() {
                lines.push(Line::from(Span::styled(text, Style::default().fg(Color::DarkGray))));
            }
        }
    }
}

#[cfg(test)]
pub(super) fn render_conversation_line<'a>(lines: &mut Vec<Line<'a>>, conv_line: &'a ConversationLine, ascii: bool) {
    render_conversation_line_for_width(lines, conv_line, u16::MAX, ascii);
}

pub(super) fn render_conversation_line_for_width<'a>(
    lines: &mut Vec<Line<'a>>,
    conv_line: &'a ConversationLine,
    width: u16,
    ascii: bool,
) {
    match conv_line {
        ConversationLine::User { content } => render_public_message_for_width(lines, "user", content, width, ascii),
        ConversationLine::Assistant { content } => {
            render_public_message_for_width(lines, "assistant", content, width, ascii);
        }
        ConversationLine::StreamingAssistant { content } => {
            // Same actor marker as finalized assistant text. A trailing cursor
            // glyph (`▌`, or `_` in ASCII mode) signals that more bytes are
            // still inbound; once the stream finalises the variant becomes
            // `Assistant` and the cursor disappears.
            push_blank_line_if_needed(lines);
            push_assistant_rendered_lines(lines, render_streaming_assistant_markdown_lines(content, ascii), ascii);
            lines.push(Line::from(""));
        }
        ConversationLine::Status { content, status } => {
            for text in content.lines() {
                lines.push(Line::from(Span::styled(
                    text,
                    Style::default().fg(status_style::tool_color(*status)),
                )));
            }
            lines.push(Line::from(""));
        }
        ConversationLine::System { content } => {
            // Default foreground, no background. A dim `· ` marker on the
            // first row tells it apart from assistant text; later explicit
            // rows are indented two cells to keep the text column aligned.
            // Rows the widget wraps are not indented.
            for (index, text_line) in content.lines().enumerate() {
                if index == 0 {
                    lines.push(Line::from(vec![
                        Span::styled("\u{b7} ", Style::default().fg(Color::DarkGray)),
                        Span::raw(text_line.to_string()),
                    ]));
                } else {
                    lines.push(Line::from(Span::raw(format!("  {text_line}"))));
                }
            }
            lines.push(Line::from(""));
        }
        ConversationLine::Tool { name, success } => {
            // Legacy single-line tool indicator. Same bullet shape as the
            // richer ToolResult card so the two stay visually consistent.
            let (bullet, _) = tool_card_glyphs(ascii);
            let color = if *success { Color::Green } else { Color::Red };
            lines.push(Line::from(vec![
                Span::styled(format!("{bullet} "), Style::default().fg(color)),
                Span::raw(name.as_str()),
            ]));
        }
        ConversationLine::ToolResult {
            tool_name,
            args_preview,
            args_full,
            result,
            status,
            elapsed_ms,
            folded,
        } => push_tool_run(
            lines,
            &[ToolCallView {
                name: tool_name,
                args_preview,
                args_full,
                result: result.as_deref(),
                status: *status,
                elapsed_ms: *elapsed_ms,
                folded: *folded,
            }],
            false,
            width,
            ascii,
        ),
        ConversationLine::Reasoning {
            content,
            char_count,
            folded,
        } => render_reasoning_card(lines, content, *char_count, *folded, ascii),
    }
}

pub(super) fn push_assistant_rendered_lines<'a, I>(lines: &mut Vec<Line<'a>>, rendered: I, ascii: bool)
where
    I: IntoIterator<Item = Line<'static>>,
{
    // Assistant prose has its own glyph, distinct from a done tool row (●).
    let marker = if ascii { "*" } else { "\u{23FA}" }; // ⏺
    let marker_style = Style::default().fg(status_style::context());
    let continuation_style = Style::default().fg(status_style::context());
    let mut any = false;
    for (idx, line) in rendered.into_iter().enumerate() {
        any = true;
        let mut spans: Vec<Span<'a>> = Vec::with_capacity(line.spans.len().saturating_add(1));
        if idx == 0 {
            spans.push(Span::styled(format!("{marker} "), marker_style));
        } else {
            spans.push(Span::styled("  ", continuation_style));
        }
        spans.extend(line.spans);
        lines.push(Line::from(spans));
    }
    if !any {
        lines.push(Line::from(Span::styled(format!("{marker} "), marker_style)));
    }
}

pub(super) fn push_blank_line_if_needed(lines: &mut Vec<Line<'_>>) {
    let last_is_blank = lines
        .last()
        .is_none_or(|line| line.spans.iter().all(|span| span.content.as_ref().trim().is_empty()));
    if !last_is_blank {
        lines.push(Line::from(""));
    }
}

pub(super) fn cached_finalized_assistant_markdown_lines(content: &str) -> Arc<Vec<Line<'static>>> {
    ASSISTANT_MARKDOWN_CACHE.lock().get_or_render(content)
}

pub(super) fn render_streaming_assistant_markdown_lines(content: &str, ascii: bool) -> Vec<Line<'static>> {
    let cursor = if ascii { "_" } else { "\u{258C}" }; // ▌
    let large_plain = content.len() > STREAMING_MARKDOWN_HIGHLIGHT_MAX_BYTES;
    let mut lines = if large_plain {
        content
            .split('\n')
            .map(|line| Line::from(line.to_string()))
            .collect::<Vec<_>>()
    } else {
        render_assistant_markdown_lines(content)
    };
    let cursor_span = if large_plain {
        Span::raw(cursor.to_string())
    } else {
        Span::styled(cursor.to_string(), Style::default().fg(status_style::active()))
    };
    if let Some(last) = lines.last_mut() {
        last.spans.push(cursor_span);
    } else {
        lines.push(Line::from(cursor_span));
    }
    lines
}

pub(super) fn render_assistant_markdown_lines(content: &str) -> Vec<Line<'static>> {
    let rendered = crate::chat::renderer::render_markdown_with_highlighting(content);
    ansi_sgr_to_lines(&rendered)
}

pub(super) fn ansi_sgr_to_lines(input: &str) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut segment = String::new();
    let mut style = Style::default();
    let mut idx = 0usize;

    while idx < input.len() {
        if input[idx..].starts_with("\x1b[")
            && let Some((end_rel, final_byte)) = find_csi_final(&input[idx + 2..])
        {
            flush_ansi_segment(&mut spans, &mut segment, style);
            if final_byte == b'm' {
                let codes = &input[idx + 2..idx + 2 + end_rel];
                style = apply_sgr_codes(style, codes);
            }
            idx += 2 + end_rel + 1;
            continue;
        }

        let Some(ch) = input[idx..].chars().next() else {
            break;
        };
        idx += ch.len_utf8();
        match ch {
            '\n' => {
                flush_ansi_segment(&mut spans, &mut segment, style);
                lines.push(Line::from(std::mem::take(&mut spans)));
            }
            '\r' => {}
            _ => segment.push(ch),
        }
    }

    flush_ansi_segment(&mut spans, &mut segment, style);
    if !spans.is_empty() {
        lines.push(Line::from(spans));
    }
    lines
}

pub(super) fn find_csi_final(input: &str) -> Option<(usize, u8)> {
    input.bytes().enumerate().find(|(_, byte)| (0x40..=0x7e).contains(byte))
}

pub(super) fn flush_ansi_segment(spans: &mut Vec<Span<'static>>, segment: &mut String, style: Style) {
    if segment.is_empty() {
        return;
    }
    spans.push(Span::styled(std::mem::take(segment), style));
}

pub(super) fn apply_sgr_codes(mut style: Style, codes: &str) -> Style {
    let values = parse_sgr_values(codes);
    if values.is_empty() {
        return Style::default();
    }
    let mut idx = 0usize;
    while idx < values.len() {
        let Some(code) = values.get(idx).copied() else {
            break;
        };
        match code {
            0 => style = Style::default(),
            1 => style = style.add_modifier(Modifier::BOLD),
            3 => style = style.add_modifier(Modifier::ITALIC),
            4 => style = style.add_modifier(Modifier::UNDERLINED),
            22 => style = style.remove_modifier(Modifier::BOLD),
            23 => style = style.remove_modifier(Modifier::ITALIC),
            24 => style = style.remove_modifier(Modifier::UNDERLINED),
            30..=37 => {
                style = style.fg(ansi_basic_color(code, false));
            }
            39 => style = style.fg(Color::Reset),
            90..=97 => {
                style = style.fg(ansi_basic_color(code - 60, true));
            }
            40..=47 => {
                style = style.bg(ansi_basic_color(code - 10, false));
            }
            49 => style = style.bg(Color::Reset),
            100..=107 => {
                style = style.bg(ansi_basic_color(code - 70, true));
            }
            38 | 48 => match values.get(idx + 1).copied() {
                Some(2) => {
                    if let (Some(r), Some(g), Some(b)) = (
                        values.get(idx + 2).copied(),
                        values.get(idx + 3).copied(),
                        values.get(idx + 4).copied(),
                    ) {
                        let color = Color::Rgb(r.min(255) as u8, g.min(255) as u8, b.min(255) as u8);
                        if code == 38 {
                            style = style.fg(color);
                        } else {
                            style = style.bg(color);
                        }
                        idx += 4;
                    }
                }
                Some(5) => {
                    if let Some(indexed) = values.get(idx + 2).copied() {
                        let color = Color::Indexed(indexed.min(255) as u8);
                        if code == 38 {
                            style = style.fg(color);
                        } else {
                            style = style.bg(color);
                        }
                        idx += 2;
                    }
                }
                _ => {}
            },
            _ => {}
        }
        idx += 1;
    }
    style
}

pub(super) fn parse_sgr_values(codes: &str) -> Vec<u16> {
    if codes.is_empty() {
        return Vec::new();
    }
    codes
        .split(';')
        .filter_map(|part| {
            if part.is_empty() {
                Some(0)
            } else {
                part.parse::<u16>().ok()
            }
        })
        .collect()
}

pub(super) const fn ansi_basic_color(code: u16, bright: bool) -> Color {
    match (code, bright) {
        (30, false) => Color::Black,
        (31, false) => Color::Red,
        (32, false) => Color::Green,
        (33, false) => Color::Yellow,
        (34, false) => Color::Blue,
        (35, false) => Color::Magenta,
        (36, false) => Color::Cyan,
        (37, false) => Color::Gray,
        (30, true) => Color::DarkGray,
        (31, true) => Color::LightRed,
        (32, true) => Color::LightGreen,
        (33, true) => Color::LightYellow,
        (34, true) => Color::LightBlue,
        (35, true) => Color::LightMagenta,
        (36, true) => Color::LightCyan,
        (37, true) => Color::White,
        _ => Color::Reset,
    }
}
