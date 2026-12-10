#![cfg(test)]

use super::*;

#[test]
fn fullscreen_waiting_activity_is_clear_at_compact_and_wide_widths() {
    for width in [40, 80, 120] {
        let mut state = TuiState::new("provider", "model");
        state.push_user_message("check service status");
        state.start_stream("draft-waiting");
        state.stream_started_at_ms = Some(chrono::Utc::now().timestamp_millis().saturating_sub(2_000));
        let mut scroll = FullscreenTranscriptScroll::default();

        let rows = fullscreen_rows(&state, width, 16, &mut scroll);
        let rendered = rows.join("\n");

        assert!(
            rendered.contains("Working · 2s · Esc to interrupt"),
            "width {width}: {rows:?}"
        );
        assert!(!rendered.contains("Thinking"), "width {width}: {rows:?}");
        assert!(!rendered.contains("● ▌"), "width {width}: {rows:?}");
        assert!(!rendered.contains("turns"), "width {width}: {rows:?}");
        assert!(rendered.contains("› "), "width {width}: main input prompt: {rows:?}");
    }
}

#[test]
fn fullscreen_thinking_progress_replaces_working_line() {
    let mut state = TuiState::new("provider", "model");
    state.push_user_message("check service status");
    state.start_stream("draft-thinking");
    state.stream_started_at_ms = Some(chrono::Utc::now().timestamp_millis().saturating_sub(3_000));
    let draft = state.streaming.as_mut().expect("test: draft present");
    crate::chat::state::apply_reasoning_progress(draft, "\u{ac00}\u{ac01}\u{ac02}\u{ac03} \u{2705} ");
    crate::chat::state::apply_reasoning_progress(draft, "\u{ac04}\u{ac05}\u{ac06}");

    let mut scroll = FullscreenTranscriptScroll::default();
    let rows = fullscreen_rows(&state, 100, 18, &mut scroll);
    let rendered = rows.join("\n");

    assert!(rendered.contains("Thinking"), "thinking label: {rows:?}");
    assert!(
        !rendered.contains("Working"),
        "Working must not be shown while thinking: {rows:?}"
    );
    assert!(rendered.contains('~'), "estimated token count: {rows:?}");
    assert!(rendered.contains("tok"), "estimated token unit: {rows:?}");
    assert!(
        rendered.contains("Esc to interrupt"),
        "interrupt hint is preserved: {rows:?}"
    );
    // While collapsed, raw reasoning tail must NOT be dumped into the transcript.
    let compact: String = rendered.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert!(
        !compact.contains("\u{ac04}\u{ac05}\u{ac06}"),
        "collapsed live thinking must not dump raw reasoning tail: {rows:?}"
    );

    // Expanding the live Turn Process block reveals the bounded reasoning preview.
    let _ = state.toggle_latest_process_block();
    let expanded_rows = fullscreen_rows(&state, 100, 18, &mut scroll);
    let expanded_compact: String = expanded_rows
        .join("\n")
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    assert!(
        expanded_compact.contains("\u{ac04}\u{ac05}\u{ac06}"),
        "expanded live block reveals bounded reasoning preview: {expanded_rows:?}"
    );
}

#[test]
fn fullscreen_activity_line_stays_working_without_reasoning() {
    let mut state = TuiState::new("provider", "model");
    state.push_user_message("check service status");
    state.start_stream("draft-plain-wait");
    state.stream_started_at_ms = Some(chrono::Utc::now().timestamp_millis().saturating_sub(1_000));

    let mut scroll = FullscreenTranscriptScroll::default();
    let rows = fullscreen_rows(&state, 100, 18, &mut scroll);
    let rendered = rows.join("\n");

    assert!(
        rendered.contains("Working · 1s · Esc to interrupt"),
        "plain timed Working label when waiting for first token: {rows:?}"
    );
    assert!(
        !rendered.contains("Thinking"),
        "waiting without reasoning must not say Thinking: {rows:?}"
    );
    assert!(
        !rendered.contains('~'),
        "no thinking token counter when there is no reasoning: {rows:?}"
    );
}

#[test]
fn thinking_preview_is_bounded_to_one_clipped_line() {
    let mut draft = StreamingDraft::new("d");
    for round in 0..40 {
        crate::chat::state::apply_reasoning_progress(
            &mut draft,
            &format!("\u{ac00}\u{ac01} {round} \u{ac02}\u{ac03}\u{ac04}\u{ac05} \u{1f600}\n"),
        );
    }
    let preview = draft.reasoning_preview().expect("test: preview present");
    assert!(!preview.contains('\n'), "preview folds into a single line: {preview}");
    assert_eq!(
        draft.reasoning_tail.chars().count(),
        REASONING_TAIL_MAX_CHARS,
        "tail is bounded"
    );
    let clipped = crate::util::truncate_with_ellipsis(&preview, THINKING_PREVIEW_MAX_CHARS);
    assert!(
        clipped.chars().count() <= THINKING_PREVIEW_MAX_CHARS.saturating_add(3),
        "clipped once more before rendering: {clipped}"
    );
}

#[test]
fn fullscreen_streaming_tail_is_not_duplicated_in_bottom_chrome() {
    let mut state = TuiState::new("provider", "model");
    state.streaming = Some(StreamingDraft {
        draft_id: "draft-1".to_string(),
        accumulated: "phase2 unique streaming tail".to_string(),
        version: 1,
        reasoning_chars: 0,
        reasoning_tail: String::new(),
        reasoning_active: false,
    });
    let mut scroll = FullscreenTranscriptScroll::default();

    let rows = fullscreen_rows(&state, 72, 16, &mut scroll);
    let occurrences = rows
        .iter()
        .filter(|row| row.contains("phase2 unique streaming tail"))
        .count();
    assert_eq!(
        occurrences, 1,
        "fullscreen should render streaming only at transcript tail, not chrome preview: {rows:?}"
    );
}

#[test]
fn fullscreen_switcher_overlay_renders_over_large_frame_with_chrome_pinned() {
    let mut state = TuiState::new("provider", "model");
    state.switcher = Some(crate::chat::sessions::SwitcherState::new(vec![entry(1), entry(2)]));
    let mut scroll = FullscreenTranscriptScroll::default();

    let rows = fullscreen_rows(&state, 80, 24, &mut scroll);

    assert!(
        rows.iter().any(|row| row.contains("transcript is empty")),
        "the conversation stays visible above the list, which sits below the input: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("task 1")),
        "switcher row rendered: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.starts_with(" edit") && row.contains("full access") && row.contains("ctx:")),
        "the status line stays under the input: {rows:?}"
    );
    assert!(
        rows.last().is_some_and(|row| row.contains("task 2")),
        "the task block is the last rows of the screen: {rows:?}"
    );
}

#[test]
fn fullscreen_saved_session_picker_fits_as_overlay_with_chrome_pinned() {
    let mut state = TuiState::new("provider", "model");
    state.saved_session_picker = Some(crate::chat::session::SavedSessionPickerState::new(vec![
        saved_picker_entry("saved-1", "saved session one", false),
        saved_picker_entry("saved-2", "saved session two", true),
    ]));
    let mut scroll = FullscreenTranscriptScroll::default();

    let rows = fullscreen_rows(&state, 86, 24, &mut scroll);
    assert!(
        rows.iter().any(|row| row.contains("Saved chat sessions")),
        "saved-session picker title rendered: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("saved session one")),
        "saved-session picker rows rendered: {rows:?}"
    );
    assert!(
        rows.last()
            .is_some_and(|row| row.starts_with(" edit") && row.contains("full access") && row.contains("ctx:")),
        "status line remains pinned below the saved picker: {rows:?}"
    );
}

#[test]
fn fullscreen_approval_panel_stays_visible_above_input_when_transcript_scrolled() {
    let mut state = TuiState::new("provider", "model");
    state.conversation_lines.push(ConversationLine::Assistant {
        content: (0..60)
            .map(|idx| format!("approval line {idx:03}"))
            .collect::<Vec<_>>()
            .join("\n"),
    });
    state.focus = crate::chat::sessions::FocusTarget::Approval;
    state.pending_tool_approval = Some(crate::chat::sessions::PendingToolApprovalView {
        task_id: None,
        tool_id: "tool-1".to_string(),
        name: "danger_tool".to_string(),
        args: "{\"path\":\"/tmp/demo\"}".to_string(),
        selected_approval: false,
    });
    let mut scroll = FullscreenTranscriptScroll::default();
    scroll.jump_top();

    let rows = fullscreen_rows(&state, 80, 24, &mut scroll);
    assert!(
        rows.iter().any(|row| row.contains("Tool Approval")),
        "approval panel visible outside transcript scroll: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("selected: deny") && row.contains("Enter confirm")),
        "approval panel exposes arrow selection state and Enter confirmation: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("danger_tool")),
        "approval tool name visible: {rows:?}"
    );
    assert!(
        rows.last()
            .is_some_and(|row| row.starts_with(" edit") && row.contains("full access") && row.contains("ctx:")),
        "status line remains pinned below the approval panel: {rows:?}"
    );
}

#[test]
fn fullscreen_child_and_diff_views_use_large_panel_above_input() {
    let mut state = TuiState::new("provider", "model");
    state.conversation_lines.push(ConversationLine::User {
        content: "main transcript".to_string(),
    });
    state.focus = crate::chat::sessions::FocusTarget::Session { seq: 7 };
    state.active_session_view = Some(crate::chat::sessions::ActiveSessionView {
        turns: Vec::new(),
        seq: 7,
        kind: "agent".to_string(),
        title: "phase2 child".to_string(),
        lines: (0..40).map(|idx| format!("child-line-{idx:03}")).collect(),
        truncated: false,
        scroll_offset: 0,
    });
    let mut scroll = FullscreenTranscriptScroll::default();
    let child_rows = fullscreen_rows(&state, 84, 26, &mut scroll);
    assert!(
        child_rows.iter().any(|row| row.contains("Viewing #7 agent")),
        "child view opens with the Viewing row: {child_rows:?}"
    );
    assert!(
        child_rows.iter().any(|row| row.contains("child-line-039")),
        "child view tail rendered in fullscreen panel: {child_rows:?}"
    );

    state.focus = crate::chat::sessions::FocusTarget::Diff;
    state.active_session_view = Some(crate::chat::sessions::ActiveSessionView {
        turns: Vec::new(),
        seq: DIFF_SESSION_SEQ,
        kind: crate::chat::sessions::model::ManagedKind::Diff.as_str().to_string(),
        title: "workspace diff".to_string(),
        lines: vec!["diff --git a/src/lib.rs b/src/lib.rs".to_string()],
        truncated: false,
        scroll_offset: 0,
    });
    let diff_rows = fullscreen_rows(&state, 84, 26, &mut scroll);
    assert!(
        diff_rows.iter().any(|row| row.contains("diff workspace diff")),
        "diff view header rendered in fullscreen panel: {diff_rows:?}"
    );
    assert!(
        diff_rows.iter().any(|row| row.contains("diff --git")),
        "diff body rendered in fullscreen panel: {diff_rows:?}"
    );
}

#[test]
fn fullscreen_scroll_focus_rules_do_not_steal_input_or_child_keys() {
    let mut input_state = TuiState::new("provider", "model");
    input_state.input.set_text("draft");
    assert!(
        !fullscreen_transcript_scroll_available(&input_state),
        "draft input keeps Home/End/Page keys for the input box"
    );

    let mut history_state = TuiState::new("provider", "model");
    history_state.input.history = vec!["older".to_string().into(), "newer".to_string().into()];
    let out = dispatch_global_key(key(KeyCode::Up), &mut history_state);
    assert_eq!(out, KeyDispatch::ScrollTranscriptUp);
    assert!(history_state.input.is_empty());
    let out = dispatch_global_key(key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL), &mut history_state);
    assert_eq!(out, KeyDispatch::Consumed);
    assert_eq!(history_state.input.text(), "newer", "Ctrl+P navigates input history");

    let mut strip_state = TuiState::new("provider", "model");
    strip_state.sessions_cache = vec![entry(1)];
    strip_state.input.history = vec!["older".to_string().into(), "newer".to_string().into()];
    let out = dispatch_global_key(key(KeyCode::Down), &mut strip_state);
    assert_eq!(
        out,
        KeyDispatch::TaskPanelDown,
        "bare Down with a running task asks the loop to focus the task block"
    );
    assert!(strip_state.input.is_empty());

    let mut child_state = TuiState::new("provider", "model");
    child_state.focus = crate::chat::sessions::FocusTarget::Session { seq: 3 };
    child_state.active_session_view = Some(crate::chat::sessions::ActiveSessionView {
        turns: Vec::new(),
        seq: 3,
        kind: "agent".to_string(),
        title: "child".to_string(),
        lines: vec!["child output".to_string()],
        truncated: false,
        scroll_offset: 0,
    });
    assert!(
        fullscreen_transcript_scroll_available(&child_state),
        "focused child transcript supports PageUp/PageDown in fullscreen"
    );
    assert_eq!(
        dispatch_global_key(key(KeyCode::PageUp), &mut child_state),
        KeyDispatch::PageSessionUp
    );
}

#[test]
fn child_sessions_add_no_rows_between_transcript_and_input() {
    // The session strip and its navigation hint are gone: nothing sits between
    // the transcript and the input box, whatever the number of child sessions.
    let mut state = TuiState::new("p", "m");
    let idle = fullscreen_bottom_chrome_height(&state);

    state.sessions_cache = vec![entry(1)];
    assert_eq!(
        fullscreen_bottom_chrome_height(&state),
        idle,
        "one child session adds no row to the bottom chrome"
    );
    state.sessions_cache = vec![entry(1), entry(2), entry(3)];
    assert_eq!(
        fullscreen_bottom_chrome_height(&state),
        idle,
        "three child sessions add no rows either"
    );
    let mut scroll = FullscreenTranscriptScroll::default();
    let rows = fullscreen_rows(&state, 100, 24, &mut scroll);
    let input_row = rows
        .iter()
        .position(|row| row.contains('\u{203A}'))
        .expect("test: input prompt row");
    assert!(
        rows.get(input_row.saturating_sub(1))
            .is_some_and(|row| row.contains('\u{2500}')),
        "the input rule sits directly above the prompt: {rows:?}"
    );
    assert!(
        rows.get(input_row.saturating_add(1))
            .is_some_and(|row| row.contains('\u{2500}')),
        "the bottom rule sits directly below the prompt: {rows:?}"
    );
    assert!(
        rows.last().is_some_and(|row| row.contains("#3")) && !rows.iter().any(|row| row.contains("main chat")),
        "the task block is the last rows of the screen, below the status line: {rows:?}"
    );
}

#[test]
fn bottom_chrome_stays_within_height_budget_with_many_sessions_and_a_tall_draft() {
    let mut state = TuiState::new("p", "m");
    state.sessions_cache = (1..=30).map(entry).collect();
    state.start_stream("d");
    for _ in 0..(INPUT_MAX_VISIBLE_ROWS + 4) {
        state.input.lines.push(String::new());
    }
    assert!(fullscreen_bottom_chrome_height(&state) <= BOTTOM_CHROME_MAX_HEIGHT);
}

#[test]
fn status_bar_renders_reported_tokens_and_cost() {
    let mut state = TuiState::new("provider", "model");
    state.session_title = "tokens".to_string();
    state.token_usage_summary = MainSessionTokenUsageSummary {
        prompt_tokens: 1_000,
        completion_tokens: 500,
        total_tokens: 1_500,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        reported_tokens: 1_500,
        estimated_tokens: 0,
        request_count: 1,
        known_cost_usd: 0.0105,
        unknown_cost_requests: 0,
        subscription_requests: 0,
    };

    let line = render_status_bar_text(&state, 120);
    assert!(
        line.contains("1.5k tok used · provider/model · $0.01"),
        "status should include cumulative reported tokens and cost: {line}"
    );
    assert!(
        !line.contains("~1.5k"),
        "reported-only usage must not be marked estimated: {line}"
    );
}

#[test]
fn status_bar_renders_chat_mode_and_autonomy_ceiling() {
    let mut state = TuiState::new("provider", "model");
    state.chat_mode = ChatMode::Auto;
    state.autonomy_level = AutonomyLevel::ReadOnly;

    let line = render_status_bar_text(&state, 120);

    assert!(
        line.contains("auto (Shift+Tab) \u{00B7} read-only access"),
        "permission status missing: {line}"
    );
    assert!(
        !line.contains("bypass"),
        "status copy must not imply permissions are bypassed: {line}"
    );
}

#[test]
fn status_bar_renders_main_queue_status_when_present() {
    let mut state = TuiState::new("provider", "model");
    state.main_queue_status = MainQueueStatus { queued: 4, priority: 1 };

    let line = render_status_bar_text(&state, 140);

    assert!(
        line.contains("queue:4 priority:1"),
        "status should expose main input backlog: {line}"
    );
}

#[test]
fn status_bar_keeps_queue_and_omits_provider_worker_detail() {
    let mut state = TuiState::new("provider", "model");
    state.main_queue_status = MainQueueStatus { queued: 2, priority: 0 };
    state.provider_worker_status = ProviderWorkerStatus {
        running: 1,
        cancelling: 1,
        awaiting_commit: 1,
        finalized_payloads: 1,
        finalized_total_tokens: 1_250,
        oldest_started_at_ms: Some(chrono::Utc::now().timestamp_millis().saturating_sub(3_000)),
        rows: vec![
            ProviderWorkerStatusRow {
                task_id: 77,
                sequence: 7,
                kind: crate::chat::action::ProviderWorkerRowKind::ForegroundAwaited,
                state: ProviderWorkerRowState::Running,
                started_at_ms: chrono::Utc::now().timestamp_millis().saturating_sub(3_000),
                finalized_total_tokens: None,
                completion_ready: false,
                recent_tool_call: None,
            },
            ProviderWorkerStatusRow {
                task_id: 88,
                sequence: 8,
                kind: crate::chat::action::ProviderWorkerRowKind::Detached,
                state: ProviderWorkerRowState::Committed,
                started_at_ms: chrono::Utc::now().timestamp_millis().saturating_sub(9_000),
                finalized_total_tokens: Some(1_250),
                completion_ready: true,
                recent_tool_call: None,
            },
        ],
    };

    let line = render_status_bar_text(&state, 220);

    assert!(line.contains("queue:2"), "status should retain queue status: {line}");
    // The one status line carries no provider-worker telemetry.
    for worker_detail in ["workers:", "cancelling:", "commit:", "welapsed:", "wtok:", "w#7", "w#8"] {
        assert!(
            !line.contains(worker_detail),
            "status line must not carry provider worker detail {worker_detail}: {line}"
        );
    }
}

#[test]
fn status_bar_hides_terminal_only_worker_accounting() {
    let mut state = TuiState::new("provider", "model");
    state.provider_worker_status = ProviderWorkerStatus {
        running: 0,
        cancelling: 0,
        awaiting_commit: 0,
        finalized_payloads: 1,
        finalized_total_tokens: 68_800,
        oldest_started_at_ms: None,
        rows: Vec::new(),
    };

    let line = render_status_bar_text(&state, 180);

    assert!(!line.contains("wtok:"), "terminal worker usage is stale chrome: {line}");
    assert!(
        !line.contains("wpayload:"),
        "terminal payload count is stale chrome: {line}"
    );
}

#[test]
fn status_bar_renders_completion_ready_worker_row() {
    let mut state = TuiState::new("provider", "model");
    state.provider_worker_status = ProviderWorkerStatus {
        running: 1,
        cancelling: 0,
        awaiting_commit: 0,
        finalized_payloads: 0,
        finalized_total_tokens: 0,
        oldest_started_at_ms: Some(chrono::Utc::now().timestamp_millis().saturating_sub(3_000)),
        rows: vec![ProviderWorkerStatusRow {
            task_id: 77,
            sequence: 7,
            kind: crate::chat::action::ProviderWorkerRowKind::Detached,
            state: ProviderWorkerRowState::Running,
            started_at_ms: chrono::Utc::now().timestamp_millis().saturating_sub(3_000),
            finalized_total_tokens: None,
            completion_ready: true,
            recent_tool_call: None,
        }],
    };

    let line = render_status_bar_text(&state, 180);

    assert!(
        !line.contains("workers:") && !line.contains("w#7:"),
        "one ordinary main-turn worker is transcript activity, not persistent chrome: {line}"
    );
}

#[test]
fn status_bar_keeps_queue_status_without_duplicate_generation_activity() {
    let mut state = TuiState::new("provider-with-long-name", "model-with-long-name");
    state.session_title = "long running orchestration title".to_string();
    state.main_queue_status = MainQueueStatus { queued: 5, priority: 0 };
    state.start_stream("draft-queue");

    let line = render_status_bar_text(&state, 72);

    assert!(
        line.contains("queue:5"),
        "compact active status should retain queue: {line}"
    );
    assert!(!line.contains("generating"), "activity belongs in transcript: {line}");
}

#[test]
fn status_bar_hides_single_main_worker_without_duplicate_activity() {
    let mut state = TuiState::new("provider-with-long-name", "model-with-long-name");
    state.session_title = "long running orchestration title".to_string();
    state.provider_worker_status = ProviderWorkerStatus {
        running: 1,
        cancelling: 0,
        awaiting_commit: 0,
        finalized_payloads: 0,
        finalized_total_tokens: 0,
        oldest_started_at_ms: Some(chrono::Utc::now().timestamp_millis().saturating_sub(2_000)),
        rows: vec![ProviderWorkerStatusRow {
            task_id: 1,
            sequence: 1,
            kind: crate::chat::action::ProviderWorkerRowKind::ForegroundAwaited,
            state: ProviderWorkerRowState::Running,
            started_at_ms: chrono::Utc::now().timestamp_millis().saturating_sub(2_000),
            finalized_total_tokens: None,
            completion_ready: false,
            recent_tool_call: None,
        }],
    };
    state.start_stream("draft-worker");

    let line = render_status_bar_text(&state, 72);

    assert!(
        !line.contains("workers:1"),
        "single main worker must stay out of chrome: {line}"
    );
    assert!(!line.contains("generating"), "activity belongs in transcript: {line}");
}

#[test]
fn status_bar_permission_status_degrades_at_narrow_width() {
    let mut state = TuiState::new("provider", "model");
    state.chat_mode = ChatMode::Plan;
    state.autonomy_level = AutonomyLevel::Full;
    state.token_usage_summary = MainSessionTokenUsageSummary {
        total_tokens: 1_500,
        estimated_tokens: 1_500,
        known_cost_usd: 0.0006,
        request_count: 1,
        ..MainSessionTokenUsageSummary::default()
    };

    let line = render_status_bar_text(&state, 32);

    assert!(
        UnicodeWidthStr::width(line.as_str()) <= 32,
        "narrow status must fit display width: {line:?}"
    );
    assert!(
        line.trim_start().starts_with("plan \u{00B7} full access"),
        "minimal status should retain the bare mode word (no key hint) before truncation: {line}"
    );
}

#[test]
fn status_bar_marks_estimated_usage_with_tilde() {
    let mut state = TuiState::new("provider", "model");
    state.token_usage_summary = MainSessionTokenUsageSummary {
        prompt_tokens: 1_000,
        completion_tokens: 1_000,
        total_tokens: 2_000,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        reported_tokens: 0,
        estimated_tokens: 2_000,
        request_count: 1,
        known_cost_usd: 0.002,
        unknown_cost_requests: 0,
        subscription_requests: 0,
    };

    let line = render_status_bar_text(&state, 120);
    assert!(
        line.contains("~2.0k tok used · provider/model · $0.0020"),
        "estimated usage should be marked: {line}"
    );
}

#[test]
fn status_bar_renders_context_budget_percent_from_current_context_source() {
    let mut state = TuiState::new("provider", "model");
    state.context_used_tokens = Some(8_500);
    state.context_window_tokens = Some(10_000);
    state.token_usage_summary = MainSessionTokenUsageSummary {
        total_tokens: 50_000,
        estimated_tokens: 50_000,
        request_count: 1,
        known_cost_usd: 0.002,
        ..MainSessionTokenUsageSummary::default()
    };

    let line = render_status_bar_text(&state, 140);

    assert!(
        line.contains("~50.0k tok"),
        "estimated token count remains marked: {line}"
    );
    assert!(
        line.contains("ctx:85%"),
        "context budget uses current context numerator, not cumulative tokens: {line}"
    );
    assert!(
        !line.contains("~ctx") && !line.contains("ctx:100"),
        "context budget should not inherit token estimate marker or cumulative total: {line}"
    );
}

#[test]
fn status_bar_caps_context_budget_percent_at_100() {
    let mut state = TuiState::new("provider", "model");
    state.context_used_tokens = Some(15_000);
    state.context_window_tokens = Some(10_000);

    let line = render_status_bar_text(&state, 140);

    assert!(line.contains("ctx:100%"), "context budget caps at 100%: {line}");
    assert!(!line.contains("ctx:150"), "context budget must not exceed 100%: {line}");
}

#[test]
fn waiting_stream_renders_working_activity_in_transcript() {
    let mut state = TuiState::new("provider", "model");
    state.stream_started_at_ms = Some(chrono::Utc::now().timestamp_millis().saturating_sub(3_000));
    state.start_stream("draft-1");
    state.stream_started_at_ms = Some(chrono::Utc::now().timestamp_millis().saturating_sub(3_000));

    let rows = transcript_plain_rows(&state, 120);
    let rendered = rows.join("\n");

    assert!(
        rendered.contains("Working · 3s · Esc to interrupt"),
        "waiting state is explicit and timed: {rendered}"
    );
    assert!(
        !rendered.contains("● ▌"),
        "empty assistant placeholder must not look stuck: {rendered}"
    );
}

#[test]
fn running_tool_owns_activity_without_duplicate_working_line() {
    let mut state = TuiState::new("provider", "model");
    state.start_stream("draft-1");
    state.push_tool_result_started("shell", "{}");

    let rows = transcript_plain_rows(&state, 120);
    let rendered = rows.join("\n");

    assert!(
        ASCII_SPINNER_FRAMES
            .iter()
            .chain(UNICODE_SPINNER_FRAMES.iter())
            .any(|frame| rendered.contains(frame)),
        "running tool renders an animated marker: {rendered}"
    );
    assert!(
        !rendered.contains("Working"),
        "tool card is the sole activity owner: {rendered}"
    );
}

#[test]
fn status_bar_omits_turn_count_generation_and_completion_activity() {
    let mut snapshot = crate::chat::state::UiSnapshot::initial(Arc::from("provider"), Arc::from("model"));
    snapshot.turn_count = 4;
    snapshot.last_turn_duration_ms = Some(3_200);

    let line = render_status_bar_text(&snapshot, 120);

    assert!(!line.contains("turns"), "turn count is not persistent chrome: {line}");
    assert!(!line.contains("Worked"), "completion belongs in transcript: {line}");
    assert!(!line.contains("generating"), "generation belongs in transcript: {line}");
}

#[test]
fn status_bar_renders_unknown_cost_for_unpriced_usage() {
    let mut state = TuiState::new("provider", "model");
    state.token_usage_summary = MainSessionTokenUsageSummary {
        total_tokens: 42,
        reported_tokens: 42,
        request_count: 1,
        unknown_cost_requests: 1,
        ..MainSessionTokenUsageSummary::default()
    };

    let line = render_status_bar_text(&state, 120);
    assert!(
        line.contains("42 tok used · provider/model · cost unknown"),
        "unknown cost should be explicit: {line}"
    );
}

#[test]
fn status_line_with_two_background_tasks_and_unmeasured_ctx_fits_80_columns_with_the_key_hint() {
    let mut state = TuiState::new("p", "m");
    state.conversation_lines.push(ConversationLine::Assistant {
        content: "restored answer".to_string(),
    });
    state.sessions_cache = vec![entry(1), entry(2)];

    let line = render_status_bar_text(&state, 80);

    assert_eq!(
        line.trim(),
        "edit (Shift+Tab) \u{00B7} full access \u{00B7} ctx:\u{2013} \u{00B7} 0 tok used \u{00B7} p/m \u{00B7} $0.00",
        "the task block replaces the background count and the manage hint, so the room they took goes to tokens, model and cost: {line:?}"
    );
    assert!(UnicodeWidthStr::width(line.as_str()) <= 80, "{line:?}");
}

#[test]
fn status_line_elides_a_long_model_but_keeps_its_suffix_and_skips_the_cost_that_does_not_fit() {
    let state = TuiState::new("openrouter", "nvidia/nemotron-3-ultra-550b-a55b-instruct:free");

    let line = render_status_bar_text(&state, 80);

    assert!(
        line.trim_start().starts_with(
            "edit (Shift+Tab) \u{00B7} full access \u{00B7} ctx:0% \u{00B7} 0 tok used \u{00B7} nemotron-"
        ),
        "tokens come before the model, which is shown as its last path segment: {line:?}"
    );
    assert!(
        line.trim_end().ends_with(":free") && line.contains('\u{2026}'),
        "an elided model keeps its `:free` suffix: {line:?}"
    );
    assert!(
        !line.contains('$'),
        "the cost does not fit, so it is skipped rather than truncated: {line:?}"
    );
    assert!(UnicodeWidthStr::width(line.as_str()) <= 80, "{line:?}");
}

#[test]
fn status_line_never_drops_the_queue_marker() {
    let mut state = TuiState::new("provider", "model");
    state.main_queue_status = MainQueueStatus { queued: 3, priority: 0 };

    for width in [40u16, 60, 100] {
        let line = render_status_bar_text(&state, width);
        assert!(line.contains("queue:3"), "width {width}: {line:?}");
        assert!(
            UnicodeWidthStr::width(line.as_str()) <= usize::from(width),
            "width {width}: {line:?}"
        );
    }
    // Below the width of the fixed fields the line is cut with an ellipsis as a
    // last resort, never wrapped.
    let cramped = render_status_bar_text(&state, 30);
    assert!(UnicodeWidthStr::width(cramped.as_str()) <= 30, "{cramped:?}");
    assert!(cramped.starts_with(" edit"), "{cramped:?}");
}

#[test]
fn ctx_stays_zero_in_a_fresh_chat_after_a_command_and_is_unmeasured_only_with_restored_answers() {
    let mut fresh = TuiState::new("p", "m");
    // A typed command such as `/bg` is echoed as a user row but is no turn.
    fresh.conversation_lines.push(ConversationLine::User {
        content: "/bg check the logs".to_string(),
    });
    assert!(
        render_status_bar_text(&fresh, 100).contains("ctx:0%"),
        "a command never changes ctx"
    );

    let mut resumed = TuiState::new("p", "m");
    resumed.conversation_lines.push(ConversationLine::User {
        content: "earlier question".to_string(),
    });
    resumed.conversation_lines.push(ConversationLine::Assistant {
        content: "earlier answer".to_string(),
    });
    assert!(
        render_status_bar_text(&resumed, 100).contains("ctx:\u{2013}"),
        "restored turns are not measured yet"
    );
}

#[test]
fn background_list_overlay_footer_and_empty_text() {
    let mut state = TuiState::new("provider", "model");
    state.switcher = Some(crate::chat::sessions::SwitcherState::new(vec![entry(1)]));
    let mut scroll = FullscreenTranscriptScroll::default();
    let rows = fullscreen_rows(&state, 100, 20, &mut scroll);
    assert!(
        rows.iter()
            .any(|row| row.contains("\u{2191}\u{2193} move \u{00B7} Enter open \u{00B7} Esc back to input")),
        "the title row's hint names Esc as the way back to the input: {rows:?}"
    );
    assert!(
        rows.iter()
            .all(|row| !row.contains("Transcript (read-only)") && !row.contains("T #0")),
        "no transcript viewer row in the list: {rows:?}"
    );

    state.switcher = Some(crate::chat::sessions::SwitcherState::new(Vec::new()));
    let rows = fullscreen_rows(&state, 100, 20, &mut scroll);
    assert!(
        rows.iter()
            .any(|row| row.contains("No background tasks. Start one with /bg <prompt>. Esc back to chat.")),
        "empty list text: {rows:?}"
    );
}

#[test]
fn queued_prompt_notice_is_hidden_from_the_transcript_and_spawn_boilerplate_follows_the_agent_row() {
    let mut state = TuiState::new("p", "m");
    state.conversation_lines.push(ConversationLine::System {
        content: "queued: later prompt".to_string(),
    });
    state.conversation_lines.push(ConversationLine::System {
        content: "Sub-agent spawned (run_id: r-1)".to_string(),
    });
    let alone = transcript_plain_rows(&state, 100).join("\n");
    assert!(
        !alone.contains("Sub-agent spawned"),
        "the spawn text is never drawn: {alone}"
    );
    assert_eq!(
        alone.matches("queued: later prompt").count(),
        1,
        "the queued prompt is drawn once, as `\u{00B7} queued: <text>`: {alone}"
    );
    assert!(alone.contains("\u{00B7} queued: later prompt"), "{alone}");

    state.conversation_lines.push(ConversationLine::System {
        content: "agent #2 started \u{00B7} audit".to_string(),
    });
    let followed = transcript_plain_rows(&state, 100).join("\n");
    assert!(
        !followed.contains("Sub-agent spawned"),
        "the spawn boilerplate is not drawn when the `agent #N started` row follows: {followed}"
    );
    assert!(followed.contains("agent #2 started \u{00B7} audit"), "{followed}");
}

#[test]
fn transcript_viewer_shows_no_input_row() {
    let mut state = TuiState::new("p", "m");
    state.focus = crate::chat::sessions::FocusTarget::Transcript;
    let mut scroll = FullscreenTranscriptScroll::default();

    let rows = fullscreen_rows(&state, 80, 14, &mut scroll);

    assert!(
        rows.iter().all(|row| !row.contains('\u{203A}')),
        "the read-only viewer has no input prompt row: {rows:?}"
    );
    assert!(
        rows.last().is_some_and(|row| row.contains("Esc to close")),
        "the viewer's own hint row sits at the bottom: {rows:?}"
    );
}

#[test]
fn shell_status_is_independent_of_passive_agent_panel() {
    let mut state = TuiState::new("p", "m");
    let mut shell = entry(1);
    shell.kind = "shell";
    state.sessions_cache = vec![shell];
    assert!(
        !crate::chat::tui::task_panel_has_running(&state.sessions_cache),
        "shell alone must not open passive panel"
    );
    for include_agent in [false, true] {
        if include_agent {
            state.sessions_cache.push(entry(2));
        }
        let line = render_status_bar_text(&state, 160);
        assert!(
            line.contains("full access · 1 background task"),
            "shell indicator follows autonomy: {line}"
        );
        let mut scroll = FullscreenTranscriptScroll::default();
        let rows = fullscreen_rows(&state, 120, 24, &mut scroll);
        assert!(
            !rows.iter().any(|row| row.contains("#1 shell")),
            "passive panel excludes shell: {rows:?}"
        );
        assert_eq!(
            rows.iter().any(|row| row.contains("#2")),
            include_agent,
            "agent panel visibility: {rows:?}"
        );
    }
}

#[test]
fn status_bar_and_slash_menu_preserve_base_provider_for_cross_provider_route() {
    let mut cfg = crate::config::Config::default();
    cfg.default_provider = Some("openai-codex".to_string());
    cfg.default_model = Some("gpt-6.2-sol".to_string());
    cfg.model_routes.push(crate::config::ModelRouteConfig {
        settings: Default::default(),
        hint: "qwen4-fast".to_string(),
        provider: "custom:https://user:secret_pw@example.test/v1".to_string(),
        model: "qwen4-35b-a3b".to_string(),
        api_key: None,
        credential_ref: None,
    });

    let mut state = TuiState::new("openai-codex", "hint:qwen4-fast");
    state.provider_model_catalog = crate::chat::tui::slash_provider_model_catalog_from_config(&cfg);
    state.model_routes = std::sync::Arc::from(cfg.model_routes.as_slice());

    let wide = render_status_bar_text(&state, 180);
    assert!(
        wide.contains("custom:https://[redacted]@example.test/v1/hint:qwen4-fast (qwen4-35b-a3b)"),
        "wide status bar must show effective route provider and target model: {wide}"
    );
    assert!(!wide.contains("openai-codex"), "{wide}");
    assert!(!wide.contains("secret_pw"), "{wide}");

    // Medium width (fits provider/hint at ~113 cols, too narrow for ` (qwen4-35b-a3b)` at ~129 cols)
    // drops `(<target_model>)` cleanly before losing provider prefix.
    let medium = render_status_bar_text(&state, 118);
    assert!(
        medium.contains("custom:https://[redacted]@example.test/v1/hint:qwen4-fast")
            && !medium.contains("(qwen4-35b-a3b)"),
        "medium status bar must keep route provider/hint without broken parens: {medium}"
    );

    // Compact width drops long custom URL prefix while preserving resolved target model.
    let compact = render_status_bar_text(&state, 96);
    assert!(
        compact.contains("hint:qwen4-fast (qwen4-35b-a3b)") && !compact.contains("custom:"),
        "compact status bar must show hint:<name> (<target_model>): {compact}"
    );

    // Narrow width drops target parens cleanly to `hint:qwen4-fast` without broken parens.
    let narrow = render_status_bar_text(&state, 80);
    assert!(
        narrow.contains("hint:qwen4-fast") && !narrow.contains("qwen4-35b-a3b"),
        "narrow status bar must shorten to hint:<name> without trailing parens: {narrow}"
    );

    // `/model ` slash menu still lists primary `openai-codex` models so switching back works.
    type_str(&mut state.input, "/model ");
    state.sync_slash_menu();
    let menu = state.slash_menu.as_ref().expect("/model slash menu must open");
    let candidate_labels: Vec<&str> = menu.entries.iter().map(|e| e.insert_text.as_str()).collect();
    assert!(
        candidate_labels.iter().any(|c| c.contains("gpt-6.2-sol")),
        "primary provider models must remain available in /model menu while on hint route: {candidate_labels:?}"
    );
    assert!(
        candidate_labels.iter().any(|c| c.contains("hint:qwen4-fast")),
        "configured hint route must also appear in /model menu: {candidate_labels:?}"
    );

    // Switching back to a primary provider model restores base provider attribution in status bar.
    state.model = "gpt-6.2-sol".to_string();
    let restored = render_status_bar_text(&state, 140);
    assert!(
        restored.contains("openai-codex/gpt-6.2-sol"),
        "switching back must restore primary provider label: {restored}"
    );

    // Pure-Redux UiSnapshot path renders identical cross-provider route attribution.
    let mut chat_state = crate::chat::state::ChatState::new(
        "openai-codex".into(),
        "hint:qwen4-fast".into(),
        tokio_util::sync::CancellationToken::new(),
    );
    chat_state.ui.model_routes = std::sync::Arc::from(cfg.model_routes.as_slice());
    let snap = chat_state.build_ui_snapshot(1);
    let snap_line = render_status_bar_text(&snap, 180);
    assert!(
        snap_line.contains("custom:https://[redacted]@example.test/v1/hint:qwen4-fast (qwen4-35b-a3b)"),
        "UiSnapshot status bar must match route attribution: {snap_line}"
    );
}
