#![cfg(test)]

use super::*;
use crate::chat::action::{Action, ProviderWaitCountdown};
use crate::chat::state::{ChatState, Effect};
use crate::providers::retry_notice::ProviderRetryClass;
use tokio_util::sync::CancellationToken;

fn chat_state() -> ChatState {
    ChatState::new(
        Arc::from("openrouter"),
        Arc::from("test-model"),
        CancellationToken::new(),
    )
}

// ── 1. Claude-CLI categorized live status ───────────────────────────────────

#[test]
fn classify_tool_mirrors_console_categories() {
    assert_eq!(classify_tool("file_read"), ToolCategory::Read);
    assert_eq!(classify_tool("glob"), ToolCategory::Read);
    assert_eq!(classify_tool("grep"), ToolCategory::Search);
    assert_eq!(classify_tool("search_files"), ToolCategory::Search);
    assert_eq!(classify_tool("file_edit"), ToolCategory::Edit);
    assert_eq!(classify_tool("file_write"), ToolCategory::Edit);
    assert_eq!(classify_tool("shell"), ToolCategory::Shell);
    assert_eq!(classify_tool("bash"), ToolCategory::Shell);
    assert_eq!(classify_tool("web_fetch"), ToolCategory::Web);
    assert_eq!(classify_tool("web_search"), ToolCategory::Web);
    assert_eq!(classify_tool("delegate"), ToolCategory::Agent);
    assert_eq!(classify_tool("sessions_spawn"), ToolCategory::Agent);
    assert_eq!(classify_tool("memory_recall"), ToolCategory::Memory);
    assert_eq!(classify_tool("memory_search"), ToolCategory::Memory);
    assert_eq!(classify_tool("mcp__github__list_issues"), ToolCategory::Mcp);
    assert_eq!(classify_tool("mcp:sylvode:read"), ToolCategory::Mcp);
    assert_eq!(classify_tool("custom_calc"), ToolCategory::Other);
}

#[test]
fn live_status_single_tool_categories_and_priority() {
    let now = chrono::Utc::now();

    // Default waiting-for-first-token is Working (NOT Thinking).
    let mut state = TuiState::new("p", "m");
    state.start_stream("d1");
    assert_eq!(classify_turn_activity(&state, now), TurnActivity::Working);
    assert_eq!(classify_turn_activity(&state, now).label(false), "Working");

    // Active reasoning -> Thinking.
    let draft = state.streaming.as_mut().expect("test: draft present");
    crate::chat::state::apply_reasoning_progress(draft, "analyzing code");
    assert_eq!(classify_turn_activity(&state, now), TurnActivity::Thinking);
    assert_eq!(classify_turn_activity(&state, now).label(false), "Thinking");

    // Streaming answer text without active reasoning -> Responding.
    let draft = state.streaming.as_mut().expect("test: draft present");
    draft.reasoning_active = false;
    draft.accumulated.push_str("Here is the answer");
    assert_eq!(classify_turn_activity(&state, now), TurnActivity::Responding);
    assert_eq!(classify_turn_activity(&state, now).label(false), "Responding");

    // Single tool categories.
    let cases = [
        ("file_read", r#"{"path":"src/lib.rs"}"#, "Reading src/lib.rs"),
        ("grep", r#"{"pattern":"TurnActivity"}"#, "Searching TurnActivity"),
        ("file_edit", r#"{"path":"src/main.rs"}"#, "Editing src/main.rs"),
        ("shell", r#"{"command":"cargo check"}"#, "Running cargo check"),
        (
            "web_fetch",
            r#"{"url":"https://example.com/docs"}"#,
            "Fetching example.com/docs",
        ),
        ("delegate", r#"{"agent":"researcher"}"#, "Delegating researcher"),
        ("memory_recall", r#"{"query":"release notes"}"#, "Querying memory"),
        (
            "mcp__sylvode__search",
            r#"{"query":"PRX-126"}"#,
            "Calling MCP mcp__sylvode__search",
        ),
        ("custom_calc", r#"{"x":42}"#, "Working (custom_calc)"),
    ];
    for (tool, args, expected) in cases {
        let mut s = TuiState::new("p", "m");
        s.start_stream("d");
        s.push_tool_result_started(tool, args);
        assert_eq!(
            classify_turn_activity(&s, now).label(false),
            expected,
            "single running tool {tool} should classify accurately"
        );
    }

    // ProviderWait takes highest priority over running tools, with attempt > 0 and attempt == 0.
    let mut s = TuiState::new("p", "m");
    s.start_stream("d");
    s.push_tool_result_started("shell", r#"{"command":"ls"}"#);
    s.provider_wait = Some(ProviderWaitCountdown {
        attempt: 2,
        label: "rate limit",
        retry_at: now + chrono::TimeDelta::seconds(5),
    });
    assert_eq!(
        classify_turn_activity(&s, now).label(false),
        "Retrying #2 (rate limit · 5s)"
    );

    s.provider_wait = Some(ProviderWaitCountdown {
        attempt: 0,
        label: "overload",
        retry_at: now + chrono::TimeDelta::seconds(3),
    });
    assert_eq!(classify_turn_activity(&s, now).label(false), "Retrying (overload · 3s)");
}

#[test]
fn live_status_homogeneous_and_mixed_parallel_tools() {
    let now = chrono::Utc::now();

    // Homogeneous parallel reads.
    let mut same = TuiState::new("p", "m");
    same.start_stream("d1");
    same.push_tool_result_started("file_read", r#"{"path":"a.rs"}"#);
    same.push_tool_result_started("file_read", r#"{"path":"b.rs"}"#);
    same.push_tool_result_started("glob", r#"{"pattern":"*.rs"}"#);
    assert_eq!(classify_turn_activity(&same, now).label(false), "Reading 3 files");

    // Homogeneous parallel searches.
    let mut searches = TuiState::new("p", "m");
    searches.start_stream("d2");
    for _ in 0..4 {
        searches.push_tool_result_started("grep", r#"{"pattern":"foo"}"#);
    }
    assert_eq!(
        classify_turn_activity(&searches, now).label(false),
        "Searching 4 targets"
    );

    // Mixed parallel categories: 2 reads + 2 searches -> top 2 categories + total count.
    let mut mixed = TuiState::new("p", "m");
    mixed.start_stream("d3");
    mixed.push_tool_result_started("file_read", r#"{"path":"a.rs"}"#);
    mixed.push_tool_result_started("file_read", r#"{"path":"b.rs"}"#);
    mixed.push_tool_result_started("grep", r#"{"pattern":"foo"}"#);
    mixed.push_tool_result_started("search_files", r#"{"query":"bar"}"#);
    assert_eq!(
        classify_turn_activity(&mixed, now).label(false),
        "Reading & searching (4 tools)"
    );
}

#[test]
fn reduce_tool_started_resets_reasoning_active_and_tail_and_clears_provider_wait() {
    let mut state = chat_state();
    let _ = state.reduce(Action::TurnStarted {
        draft_id: "d1".to_owned(),
        cancel: CancellationToken::new(),
    });
    let _ = state.reduce(Action::StreamReasoningReceived {
        draft_id: "d1".to_owned(),
        delta: "thinking hard about next step".to_owned(),
        version: 1,
    });
    let _ = state.reduce(Action::StreamRetryAttempt {
        attempt: 1,
        class: ProviderRetryClass::RateLimit,
        wait_ms: Some(4_000),
        retry_at: Some(chrono::Utc::now() + chrono::TimeDelta::seconds(4)),
    });
    let draft = state.stream.primary_streaming_draft().expect("test: draft exists");
    assert!(draft.reasoning_active);
    assert!(!draft.reasoning_tail.is_empty());
    assert!(state.ui.provider_wait.is_some());

    let _ = state.reduce(Action::ToolStarted {
        task_id: None,
        sequence: None,
        tool_call_id: Some("call-1".to_owned()),
        name: "file_read".to_owned(),
        args: r#"{"path":"Cargo.toml"}"#.to_owned(),
    });
    let draft = state.stream.primary_streaming_draft().expect("test: draft exists");
    assert!(
        !draft.reasoning_active,
        "ToolStarted must clear reasoning_active so Thinking does not bleed past tools"
    );
    assert!(draft.reasoning_tail.is_empty(), "ToolStarted must clear reasoning_tail");
    assert!(
        state.ui.provider_wait.is_none(),
        "ToolStarted must clear any active provider_wait countdown"
    );
}

// ── 2. Parallel same-name tool out-of-order attribution by tool_call_id ─────

#[test]
fn parallel_same_name_tools_finish_out_of_order_by_tool_call_id_in_reducer() {
    let mut state = chat_state();
    let _ = state.reduce(Action::TurnStarted {
        draft_id: "d-par".to_owned(),
        cancel: CancellationToken::new(),
    });

    // Two parallel `file_read` calls start in order call-1, call-2.
    let _ = state.reduce(Action::ToolStarted {
        task_id: None,
        sequence: None,
        tool_call_id: Some("call-1".to_owned()),
        name: "file_read".to_owned(),
        args: r#"{"path":"first.rs"}"#.to_owned(),
    });
    let _ = state.reduce(Action::ToolStarted {
        task_id: None,
        sequence: None,
        tool_call_id: Some("call-2".to_owned()),
        name: "file_read".to_owned(),
        args: r#"{"path":"second.rs"}"#.to_owned(),
    });

    // call-1 finishes FIRST (out of LIFO order) with Error and 15ms.
    let _ = state.reduce(Action::ToolFinished {
        task_id: None,
        sequence: None,
        tool_call_id: Some("call-1".to_owned()),
        name: "file_read".to_owned(),
        success: false,
        duration_ms: 15,
        result: Some("first failed".to_owned()),
    });

    // Card 0 (call-1) must be Error/15ms/"first failed"; card 1 (call-2) must remain Running!
    match state.ui.conversation_lines.first() {
        Some(ConversationLine::ToolResult {
            tool_call_id,
            status,
            elapsed_ms,
            result,
            ..
        }) => {
            assert_eq!(tool_call_id.as_deref(), Some("call-1"));
            assert_eq!(*status, ToolStatus::Error);
            assert_eq!(*elapsed_ms, Some(15));
            assert_eq!(result.as_deref(), Some("first failed"));
        }
        other => panic!("test: expected first ToolResult, got {other:?}"),
    }
    match state.ui.conversation_lines.get(1) {
        Some(ConversationLine::ToolResult {
            tool_call_id,
            status,
            elapsed_ms,
            result,
            ..
        }) => {
            assert_eq!(tool_call_id.as_deref(), Some("call-2"));
            assert_eq!(*status, ToolStatus::Running);
            assert_eq!(*elapsed_ms, None);
            assert_eq!(result.as_deref(), None);
        }
        other => panic!("test: expected second ToolResult, got {other:?}"),
    }

    // Now call-2 finishes with Done and 80ms.
    let _ = state.reduce(Action::ToolFinished {
        task_id: None,
        sequence: None,
        tool_call_id: Some("call-2".to_owned()),
        name: "file_read".to_owned(),
        success: true,
        duration_ms: 80,
        result: Some("second ok".to_owned()),
    });
    match state.ui.conversation_lines.get(1) {
        Some(ConversationLine::ToolResult {
            status,
            elapsed_ms,
            result,
            ..
        }) => {
            assert_eq!(*status, ToolStatus::Done);
            assert_eq!(*elapsed_ms, Some(80));
            assert_eq!(result.as_deref(), Some("second ok"));
        }
        other => panic!("test: expected second ToolResult finished, got {other:?}"),
    }
}

#[test]
fn tui_state_parallel_same_name_tools_match_by_tool_call_id() {
    let mut tui = TuiState::new("p", "m");
    tui.push_tool_result_started_with_id(Some("c1".to_owned()), "shell", r#"{"command":"echo 1"}"#);
    tui.push_tool_result_started_with_id(Some("c2".to_owned()), "shell", r#"{"command":"echo 2"}"#);

    assert!(tui.mark_tool_result_finished_with_id(Some("c1"), "shell", true, 22, Some("out-1".to_owned())));
    match tui.conversation_lines.first() {
        Some(ConversationLine::ToolResult {
            status,
            elapsed_ms,
            result,
            ..
        }) => {
            assert_eq!(*status, ToolStatus::Done);
            assert_eq!(*elapsed_ms, Some(22));
            assert_eq!(result.as_deref(), Some("out-1"));
        }
        other => panic!("test: expected c1 done, got {other:?}"),
    }
    match tui.conversation_lines.get(1) {
        Some(ConversationLine::ToolResult { status, .. }) => assert_eq!(*status, ToolStatus::Running),
        other => panic!("test: expected c2 still running, got {other:?}"),
    }
}

// ── 3. Collapsed Turn Process blocks + click hit-testing via reducer Actions ─

#[test]
fn collapsed_turn_process_block_and_click_hit_testing_via_reducer_actions() {
    let mut state = chat_state();
    let _ = state.reduce(Action::UserMessageEchoed("inspect repo".to_owned()));
    let _ = state.reduce(Action::TurnStarted {
        draft_id: "d-proc".to_owned(),
        cancel: CancellationToken::new(),
    });
    let _ = state.reduce(Action::ToolStarted {
        task_id: None,
        sequence: None,
        tool_call_id: Some("t1".to_owned()),
        name: "file_read".to_owned(),
        args: r#"{"path":"Cargo.toml"}"#.to_owned(),
    });
    let _ = state.reduce(Action::ToolFinished {
        task_id: None,
        sequence: None,
        tool_call_id: Some("t1".to_owned()),
        name: "file_read".to_owned(),
        success: true,
        duration_ms: 40,
        result: Some("package = openprx\nline-two".to_owned()),
    });
    let _ = state.reduce(Action::ToolStarted {
        task_id: None,
        sequence: None,
        tool_call_id: Some("t2".to_owned()),
        name: "shell".to_owned(),
        args: r#"{"command":"cargo check"}"#.to_owned(),
    });

    // While live and collapsed: single compact header row, no scattered tool cards or output previews.
    let live_snap = state.build_ui_snapshot(1);
    let live_rows = transcript_plain_rows(&live_snap, 100);
    let live_text = live_rows.join("\n");
    assert!(
        live_text.contains("\u{25B8}") && live_text.contains("Running cargo check") && live_text.contains("2 tools"),
        "collapsed live block shows categorized header: {live_rows:?}"
    );
    assert!(
        !live_text.contains("package = openprx"),
        "collapsed live block must hide tool output previews: {live_rows:?}"
    );

    // Finish second tool and complete turn with reasoning + assistant text.
    let _ = state.reduce_tracked(Action::ToolFinished {
        task_id: None,
        sequence: None,
        tool_call_id: Some("t2".to_owned()),
        name: "shell".to_owned(),
        success: true,
        duration_ms: 160,
        result: Some("Finished dev".to_owned()),
    });
    let _ = state.reduce_tracked(Action::StreamCompleted {
        draft_id: "d-proc".to_owned(),
        final_text: "Everything compiles.".to_owned(),
        reasoning: "Checked Cargo.toml and ran cargo check.".to_owned(),
    });

    // Settled and collapsed by default: one summary line above the assistant response.
    let snap = state.build_ui_snapshot(2);
    let scroll = FullscreenTranscriptScroll::default();
    let rows = transcript_plain_rows(&snap, 100);
    let text = rows.join("\n");
    assert!(
        text.contains("\u{25B8} Thought · 2 tools (read, shell) · 200ms"),
        "collapsed settled summary matches Web Console parity: {rows:?}"
    );
    assert!(
        text.contains("Everything compiles."),
        "assistant answer stays visible below process block: {rows:?}"
    );
    assert!(
        !text.contains("Checked Cargo.toml"),
        "reasoning body hidden when collapsed: {rows:?}"
    );
    assert!(
        !text.contains("Finished dev"),
        "tool output hidden when collapsed: {rows:?}"
    );

    // Find the exact row of the collapsed Turn Process header and click it via hit-test -> reducer Action.
    let header_row = rows
        .iter()
        .position(|r| r.contains("\u{25B8} Thought · 2 tools"))
        .expect("test: process header row present");
    let hit = hit_test_foldable_at_fullscreen_point(
        &snap,
        &scroll,
        100,
        24,
        2,
        u16::try_from(header_row).expect("test: u16"),
    );
    assert_eq!(
        hit,
        Some(FoldableHit::ProcessBlock { anchor_idx: 1 }),
        "clicking header hits ProcessBlock anchored at first step index 1"
    );

    // Dispatch Action::ToggleProcessBlock -> expands block, nested cards still folded by default.
    let _ = state.reduce_tracked(Action::ToggleProcessBlock { anchor_idx: 1 });
    let expanded_snap = state.build_ui_snapshot(3);
    let expanded_rows = transcript_plain_rows(&expanded_snap, 100);
    let expanded_text = expanded_rows.join("\n");
    assert!(
        expanded_text.contains("\u{25BE} Thought · 2 tools (read, shell) · 200ms"),
        "expanded header switches to down chevron: {expanded_rows:?}"
    );
    assert!(
        expanded_text.contains("\u{2502} \u{25B8}")
            && expanded_text.contains("file_read")
            && expanded_text.contains("shell"),
        "expanded block reveals nested tool rows in gutter: {expanded_rows:?}"
    );
    assert!(
        expanded_text.contains("Thought (~"),
        "expanded block reveals nested reasoning row: {expanded_rows:?}"
    );
    assert!(
        !expanded_text.contains("Finished dev"),
        "nested tool body remains collapsed until clicked: {expanded_rows:?}"
    );
    assert!(
        !expanded_text.contains("Checked Cargo.toml"),
        "nested reasoning body remains collapsed until clicked: {expanded_rows:?}"
    );

    // Click nested shell tool row -> hit-tests ToolCard { line_idx: 2 } -> Action::ToggleToolCard expands its body.
    let shell_row = expanded_rows
        .iter()
        .position(|r| r.contains("shell") && r.contains("cargo check"))
        .expect("test: nested shell row present");
    let tool_hit = hit_test_foldable_at_fullscreen_point(
        &expanded_snap,
        &scroll,
        100,
        24,
        6,
        u16::try_from(shell_row).expect("test: u16"),
    );
    assert_eq!(tool_hit, Some(FoldableHit::ToolCard { line_idx: 2 }));
    let _ = state.reduce_tracked(Action::ToggleToolCard { line_idx: 2 });
    let tool_expanded_snap = state.build_ui_snapshot(4);
    let tool_expanded_rows = transcript_plain_rows(&tool_expanded_snap, 100);
    assert!(
        tool_expanded_rows.iter().any(|r| r.contains("Finished dev")),
        "clicking nested tool card reveals tool output: {tool_expanded_rows:?}"
    );

    // Click nested reasoning row -> hit-tests ReasoningCard { line_idx: 3 } -> Action::ToggleReasoningCard expands body.
    let reasoning_row = tool_expanded_rows
        .iter()
        .position(|r| r.contains("\u{25B8} Thought (~"))
        .expect("test: nested reasoning row present");
    let reasoning_hit = hit_test_foldable_at_fullscreen_point(
        &tool_expanded_snap,
        &scroll,
        100,
        24,
        6,
        u16::try_from(reasoning_row).expect("test: u16"),
    );
    assert_eq!(reasoning_hit, Some(FoldableHit::ReasoningCard { line_idx: 3 }));
    let _ = state.reduce_tracked(Action::ToggleReasoningCard { line_idx: 3 });
    let reasoning_expanded_snap = state.build_ui_snapshot(5);
    let reasoning_expanded_rows = transcript_plain_rows(&reasoning_expanded_snap, 100);
    assert!(
        reasoning_expanded_rows
            .iter()
            .any(|r| r.contains("Checked Cargo.toml and ran cargo check.")),
        "clicking nested reasoning row reveals reasoning body: {reasoning_expanded_rows:?}"
    );

    // Ctrl+T via Action::ToggleAllProcessExpanded syncs status bar cleanly.
    let _ = state.reduce_tracked(Action::ToggleAllProcessExpanded);
    let all_snap = state.build_ui_snapshot(6);
    assert!(all_snap.all_process_expanded);
    let status = render_status_bar_text(&all_snap, 140);
    assert!(
        status.contains("tools expanded (Ctrl+T)"),
        "Ctrl+T status bar reflects expanded state: {status}"
    );
}

// ── 4. Provider retry folded as ConversationLine::Retry ─────────────────────

#[test]
fn stream_retry_attempt_stores_typed_retry_line_and_folds_in_process_block() {
    let mut state = chat_state();
    let _ = state.reduce(Action::UserMessageEchoed("run check".to_owned()));
    let _ = state.reduce(Action::TurnStarted {
        draft_id: "d-retry".to_owned(),
        cancel: CancellationToken::new(),
    });
    let retry_at = chrono::Utc::now() + chrono::TimeDelta::seconds(6);
    let effects = state.reduce(Action::StreamRetryAttempt {
        attempt: 1,
        class: ProviderRetryClass::RateLimit,
        wait_ms: Some(6_000),
        retry_at: Some(retry_at),
    });

    // SurfaceNotice is preserved for `--plain` mode.
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::SurfaceNotice { text } if text.contains("Provider retry 1"))),
        "plain-mode SurfaceNotice preserved"
    );
    // No verbose raw ConversationLine::System retry prose in transcript!
    assert!(
        !state
            .ui
            .conversation_lines
            .iter()
            .any(|line| matches!(line, ConversationLine::System { content } if content.contains("Provider retry"))),
        "raw multi-line System retry spam must not be pushed to conversation_lines"
    );
    // Typed ConversationLine::Retry recorded instead.
    assert!(
        state.ui.conversation_lines.iter().any(|line| matches!(
            line,
            ConversationLine::Retry {
                attempt: 1,
                label,
                wait_ms: 6_000,
                ..
            } if label == "rate limit"
        )),
        "Retry step must be stored as ConversationLine::Retry"
    );
    // ProviderWaitCountdown carries attempt=1.
    assert_eq!(state.ui.provider_wait.map(|w| w.attempt), Some(1));

    // Finish a tool and settle the turn.
    let _ = state.reduce(Action::ToolStarted {
        task_id: None,
        sequence: None,
        tool_call_id: Some("r1".to_owned()),
        name: "shell".to_owned(),
        args: r#"{"command":"echo ok"}"#.to_owned(),
    });
    let _ = state.reduce(Action::ToolFinished {
        task_id: None,
        sequence: None,
        tool_call_id: Some("r1".to_owned()),
        name: "shell".to_owned(),
        success: true,
        duration_ms: 120,
        result: Some("ok".to_owned()),
    });
    let _ = state.reduce(Action::StreamCompleted {
        draft_id: "d-retry".to_owned(),
        final_text: "Done.".to_owned(),
        reasoning: String::new(),
    });

    // Collapsed summary folds retry + tool together cleanly.
    let collapsed = transcript_plain_rows(&state.build_ui_snapshot(1), 100).join("\n");
    assert!(
        collapsed.contains("\u{25B8} 1 retry · Ran 1 tool (shell) · 120ms"),
        "retry folds cleanly into Turn Process summary: {collapsed}"
    );
    assert!(
        !collapsed.contains("until "),
        "verbose UTC/local retry prose must never appear in transcript: {collapsed}"
    );

    // Expanding shows the compact single-line Retry step in the gutter.
    let _ = state.reduce_tracked(Action::ToggleProcessBlock { anchor_idx: 1 });
    let expanded = transcript_plain_rows(&state.build_ui_snapshot(2), 100).join("\n");
    assert!(
        expanded.contains("\u{21BB} Retry #1 (rate limit, waited 6.0s)"),
        "expanded process block shows compact Retry step: {expanded}"
    );

    // Ctrl+O full transcript (`build_transcript_view`) renders ConversationLine::Retry cleanly too.
    let verbose = build_transcript_view("demo", &state.ui.conversation_lines, 0);
    assert!(
        verbose
            .lines
            .iter()
            .any(|line| line.contains("\u{21BB} Retry #1 (rate limit, waited 6.0s)")),
        "Ctrl+O full transcript renders Retry cleanly: {:?}",
        verbose.lines
    );
}
