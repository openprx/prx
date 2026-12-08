#![cfg(test)]

use super::*;
use crate::chat::sessions::focus::SwitcherTab;
use crate::chat::sessions::model::{ManagedSessionView, project_run};
use crate::tools::sessions_spawn::{HistoryEntry, SubAgentRun, SubAgentStatus};
use std::sync::Arc;
use tokio::sync::RwLock;

fn make_agent_run(
    id: &str,
    task: &str,
    status: SubAgentStatus,
    parent_session_key: &str,
    announce_result: bool,
) -> SubAgentRun {
    let started_at = chrono::DateTime::parse_from_rfc3339("2026-07-04T14:00:00Z")
        .expect("test timestamp")
        .with_timezone(&chrono::Utc);
    let finished_at = match &status {
        SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. } => None,
        _ => Some(started_at + chrono::Duration::seconds(18)),
    };
    let run = SubAgentRun {
        agent_partition: None,
        progress: crate::agent::idle::child_beat(),
        batch_id: None,
        id: id.to_string(),
        task: task.to_string(),
        owner_id: None,
        topic_id: None,
        source_message_event_id: None,
        started_at,
        finished_at,
        status,
        recipient: None,
        channel_name: Some("terminal".to_string()),
        abort_handle: None,
        process_control: None,
        task_control: None,
        history: Arc::new(RwLock::new(Vec::<HistoryEntry>::new())),
        steer_tx: None,
        parent_run_id: Some("turn-parent-1".to_string()),
        parent_session_key: Some(parent_session_key.to_string()),
        recovered_from_restart: false,
        session_scope_key: format!("scope:{id}"),
        spawn_depth: 1,
        delegation: None,
        token_usage_records: Vec::new(),
    };
    run.set_announce_result(announce_result);
    run.set_agent_id(Some("worker_bot".to_string()));
    run
}

fn entry_from_run(run: &SubAgentRun, seq: u64) -> crate::chat::sessions::SwitcherEntry {
    let view: ManagedSessionView = project_run(run, seq);
    crate::chat::sessions::SwitcherEntry::from_view(&view)
}

#[test]
fn passive_panel_shows_active_workers_for_both_announce_modes_and_never_repopulates_completed() {
    let mut state = TuiState::new("provider", "model");
    let run_loud = make_agent_run(
        "a1111111-0000-4000-8000-000000000001",
        "loud worker alpha",
        SubAgentStatus::Running,
        "chat:7f3a91c2",
        true,
    );
    let run_silent = make_agent_run(
        "b2222222-0000-4000-8000-000000000002",
        "silent worker beta",
        SubAgentStatus::Running,
        "chat:7f3a91c2",
        false,
    );
    assert!(run_loud.announce_result());
    assert!(!run_silent.announce_result());

    // 1) Both announce=true and announce=false appear live in the passive panel without Ctrl+G.
    state.sessions_cache = vec![entry_from_run(&run_loud, 1), entry_from_run(&run_silent, 2)];
    let mut scroll = FullscreenTranscriptScroll::default();
    let rows = fullscreen_rows(&state, 120, 24, &mut scroll).join("\n");
    assert!(rows.contains("Background tasks \u{00B7} 2 running"), "{rows}");
    assert!(rows.contains("loud worker alpha"), "{rows}");
    assert!(rows.contains("silent worker beta"), "{rows}");

    // 2) Both complete -> passive panel closes promptly (0 active rows on main screen)
    //    and status bar exposes compact `history: 2 (Ctrl+G)` entry point.
    let mut done_1 = run_loud;
    done_1.status = SubAgentStatus::Completed("alpha output".to_string());
    done_1.finished_at = Some(done_1.started_at + chrono::Duration::seconds(12));
    let mut done_2 = run_silent;
    done_2.status = SubAgentStatus::Completed("beta output".to_string());
    done_2.finished_at = Some(done_2.started_at + chrono::Duration::seconds(15));
    state.sessions_cache = vec![entry_from_run(&done_1, 1), entry_from_run(&done_2, 2)];

    let idle_rows = fullscreen_rows(&state, 120, 24, &mut scroll).join("\n");
    assert!(
        !idle_rows.contains("Background tasks"),
        "completed workers must promptly leave default passive panel: {idle_rows}"
    );
    assert!(!idle_rows.contains("loud worker alpha"), "{idle_rows}");
    assert!(!idle_rows.contains("silent worker beta"), "{idle_rows}");
    assert!(
        idle_rows.contains("history: 2 (Ctrl+G)"),
        "0-running state must expose discoverable Ctrl+G history hint: {idle_rows}"
    );

    // 3) Starting worker #3 in the same chat shows ONLY running worker #3 in passive panel
    //    and NEVER repopulates completed workers #1 or #2!
    let run_3 = make_agent_run(
        "c3333333-0000-4000-8000-000000000003",
        "fresh worker gamma",
        SubAgentStatus::Running,
        "chat:7f3a91c2",
        true,
    );
    state.sessions_cache.push(entry_from_run(&run_3, 3));
    let active_only_rows = fullscreen_rows(&state, 120, 24, &mut scroll).join("\n");
    assert!(
        active_only_rows.contains("Background tasks \u{00B7} 1 running"),
        "passive header counts strictly active tasks: {active_only_rows}"
    );
    assert!(
        active_only_rows.contains("Ctrl+G history (2)"),
        "passive hint points to separate history count: {active_only_rows}"
    );
    assert!(active_only_rows.contains("fresh worker gamma"), "{active_only_rows}");
    assert!(
        !active_only_rows.contains("loud worker alpha") && !active_only_rows.contains("silent worker beta"),
        "starting a new worker must never repopulate completed workers in passive list: {active_only_rows}"
    );
}

#[test]
fn ctrl_g_separates_active_and_history_tabs_and_opens_history_when_zero_running() {
    let mut state = TuiState::new("provider", "model");
    let done_ok = make_agent_run(
        "d4444444-0000-4000-8000-000000000004",
        "completed audit job",
        SubAgentStatus::Completed("ok".to_string()),
        "chat:7f3a91c2",
        true,
    );
    let done_fail = make_agent_run(
        "e5555555-0000-4000-8000-000000000005",
        "failed migration job",
        SubAgentStatus::Failed("boom".to_string()),
        "chat:7f3a91c2",
        false,
    );
    state.sessions_cache = vec![entry_from_run(&done_ok, 4), entry_from_run(&done_fail, 5)];

    // With 0 running tasks and 2 history rows, Ctrl+G opens directly on History tab.
    let opened = dispatch_global_key(key_mod(KeyCode::Char('g'), KeyModifiers::CONTROL), &mut state);
    assert!(matches!(opened, KeyDispatch::SwitcherOpened { .. }));
    assert_eq!(
        state.switcher.as_ref().map(|s| s.tab),
        Some(SwitcherTab::History),
        "0 active + non-empty history opens straight to History tab"
    );

    let mut scroll = FullscreenTranscriptScroll::default();
    let history_rows = fullscreen_rows(&state, 120, 24, &mut scroll).join("\n");
    assert!(
        history_rows.contains("Task history (current chat: 2)") && history_rows.contains("Active (0)"),
        "History tab explicitly labels current chat scope and counts: {history_rows}"
    );
    assert!(history_rows.contains("completed audit job"), "{history_rows}");
    assert!(history_rows.contains("failed migration job"), "{history_rows}");
    assert!(
        history_rows.contains("done 18s \u{00B7} 14:00:18 \u{00B7} chat:7f3a91c2"),
        "History row shows final status, duration, timestamp, and parent chat ownership: {history_rows}"
    );
    assert!(
        history_rows.contains("failed 18s \u{00B7} 14:00:18 \u{00B7} chat:7f3a91c2"),
        "Failed history row shows failed status, timestamp, and parent chat ownership: {history_rows}"
    );

    // Tab switches to empty Active tab; Enter on empty Active tab closes cleanly without attaching History.
    let tab_move = dispatch_global_key(key(KeyCode::Tab), &mut state);
    assert_eq!(
        tab_move,
        KeyDispatch::SwitcherMoved {
            selected: crate::chat::sessions::focus::SWITCHER_SELECT_EMPTY_ACTIVE_TAB
        }
    );
    assert_eq!(state.switcher.as_ref().map(|s| s.tab), Some(SwitcherTab::Active));
    let empty_active_rows = fullscreen_rows(&state, 120, 24, &mut scroll).join("\n");
    assert!(
        empty_active_rows.contains("Active tasks (current chat: 0)")
            && empty_active_rows.contains("No active tasks in this chat. Press Tab to view task history."),
        "{empty_active_rows}"
    );
    assert!(
        !empty_active_rows.contains("completed audit job"),
        "Active tab must never display completed rows: {empty_active_rows}"
    );

    // Tab back to History, then Enter attaches the highlighted history task for read-only inspection.
    let _ = dispatch_global_key(key(KeyCode::Tab), &mut state);
    assert_eq!(state.switcher.as_ref().map(|s| s.tab), Some(SwitcherTab::History));
    let enter = dispatch_global_key(key(KeyCode::Enter), &mut state);
    assert!(
        matches!(enter, KeyDispatch::AttachSession { seq: 4 | 5 }),
        "Enter on History row opens its child output view: {enter:?}"
    );
}

#[test]
fn scoped_logical_run_id_deduplicates_duplicate_rows_and_keeps_selection_stable() {
    let mut state = TuiState::new("provider", "model");
    let mut a_first = elapsed_entry(10, "running", 3);
    a_first.title = "worker logical A".to_string();
    a_first.bind_scoped_identity(Some("chat:sess-a"), "run-logical-alpha");

    // Duplicate projection of the same logical run under a different display seq (#11)
    // and fresher elapsed time (9s): must deduplicate into one row!
    let mut a_dup = elapsed_entry(11, "running", 9);
    a_dup.title = "worker logical A".to_string();
    a_dup.bind_scoped_identity(Some("chat:sess-a"), "run-logical-alpha");

    let mut b_live = elapsed_entry(12, "running", 4);
    b_live.title = "worker logical B".to_string();
    b_live.bind_scoped_identity(Some("chat:sess-a"), "run-logical-beta");

    state.sessions_cache = vec![a_first, a_dup, b_live.clone()];
    assert_eq!(
        super::task_panel::active_task_entries(&state.sessions_cache).len(),
        2,
        "active_task_entries deduplicates by scoped logical identity"
    );
    let passive = super::task_panel::passive_task_entries(&state.sessions_cache);
    assert_eq!(
        passive.len(),
        2,
        "duplicate rows sharing (parent_session_key, logical_id) must collapse to one row"
    );

    // Focus panel, move selection down to logical B, then update logical A -> completed
    // and logical B's elapsed time in live cache: selection must stay on logical B!
    let _ = dispatch_global_key(key_mod(KeyCode::Char('g'), KeyModifiers::CONTROL), &mut state);
    let _ = dispatch_global_key(key(KeyCode::Down), &mut state);
    let selected_before =
        super::task_panel::selected_panel_entry(state.switcher.as_ref().expect("switcher open"), &state.sessions_cache)
            .expect("selected entry");
    assert_eq!(selected_before.scoped_key().1, "run-logical-beta");

    let mut a_done = elapsed_entry(11, "completed", 14);
    a_done.title = "worker logical A".to_string();
    a_done.bind_scoped_identity(Some("chat:sess-a"), "run-logical-alpha");
    let mut b_updated = b_live;
    b_updated.updated_at += chrono::Duration::seconds(5);
    state.sessions_cache = vec![a_done, b_updated];

    let active_now = super::task_panel::focused_display_for_tab(
        SwitcherTab::Active,
        &state.switcher.as_ref().expect("switcher").entries,
        &state.sessions_cache,
    );
    assert_eq!(active_now.len(), 1, "completed logical A moved out of Active tab");
    assert_eq!(
        active_now.first().map(|e| e.scoped_key().1),
        Some("run-logical-beta".to_string())
    );
    let selected_after =
        super::task_panel::selected_panel_entry(state.switcher.as_ref().expect("switcher open"), &state.sessions_cache)
            .expect("selected entry stays valid");
    assert_eq!(selected_after.scoped_key().1, "run-logical-beta");
}

#[test]
fn viewing_header_displays_explicit_child_and_parent_identity_and_esc_leaves_transcript_untouched() {
    let mut state = TuiState::new("provider", "model");
    state.conversation_lines.push(ConversationLine::User {
        content: "parent question".to_string(),
    });
    state.conversation_lines.push(ConversationLine::Assistant {
        content: "parent answer".to_string(),
    });
    let parent_before = format!("{:?}", state.conversation_lines);

    let run = make_agent_run(
        "a92913d8-7777-4000-8000-999999999999",
        "inspect worker logs",
        SubAgentStatus::Running,
        "chat:7f3a91c2-parent",
        false,
    );
    state.sessions_cache = vec![entry_from_run(&run, 5105)];
    state.focus = crate::chat::sessions::FocusTarget::Session { seq: 5105 };
    let view = crate::chat::sessions::ActiveSessionView {
        turns: vec![crate::memory::child_sessions::ChildTurn {
            role: "user".to_string(),
            content: "inspect worker logs".to_string(),
            timestamp: run.started_at,
            event_id: None,
        }],
        seq: 5105,
        kind: "agent".to_string(),
        title: "openrouter / model \u{00B7} Full".to_string(),
        lines: vec!["worker stdout line 1".to_string(), "worker stdout line 2".to_string()],
        truncated: false,
        scroll_offset: 0,
    };
    view.set_scoped_identity(crate::chat::sessions::focus::ScopedSessionIdentity {
        logical_id: run.id,
        parent_session_key: run.parent_session_key,
        agent_id: Some("worker_bot".to_string()),
        origin: Some("model".to_string()),
    });
    state.active_session_view = Some(view);

    let mut scroll = FullscreenTranscriptScroll::default();
    let rows = fullscreen_rows(&state, 120, 24, &mut scroll);
    let header = rows.first().expect("top header row");
    assert!(header.contains("Viewing #5105 agent"), "{header}");
    assert!(header.contains("a92913d8"), "explicit child run_id prefix: {header}");
    assert!(
        header.contains("parent:7f3a91c2"),
        "explicit parent chat identity: {header}"
    );
    assert!(header.contains("Esc back to main chat"), "{header}");
    let body = rows.join("\n");
    assert!(body.contains("worker stdout line 2"), "{body}");

    // Esc detaches back to parent chat without mutating parent transcript lines.
    let esc = dispatch_global_key(key(KeyCode::Esc), &mut state);
    assert_eq!(esc, KeyDispatch::RequestDetach);
    assert_eq!(
        format!("{:?}", state.conversation_lines),
        parent_before,
        "observing and leaving child view must never inject child output into parent transcript"
    );
}

#[test]
fn small_terminal_height_under_six_rows_degrades_gracefully_and_retains_active_count_in_status_bar() {
    let mut state = TuiState::new("p", "m");
    let run_1 = make_agent_run(
        "f1111111-0000-4000-8000-000000000001",
        "short-pane worker 1",
        SubAgentStatus::Running,
        "chat:short",
        true,
    );
    let run_2 = make_agent_run(
        "f2222222-0000-4000-8000-000000000002",
        "short-pane worker 2",
        SubAgentStatus::Running,
        "chat:short",
        false,
    );
    state.sessions_cache = vec![entry_from_run(&run_1, 1), entry_from_run(&run_2, 2)];

    for height in 1..=5u16 {
        let mut scroll = FullscreenTranscriptScroll::default();
        let rows = fullscreen_rows(&state, 100, height, &mut scroll);
        assert_eq!(rows.len(), usize::from(height));
    }
    // At height 5 (< 6), passive block is suppressed to preserve input/conversation,
    // while status line retains discoverable `tasks: 2 running (Ctrl+G)`.
    let mut scroll = FullscreenTranscriptScroll::default();
    let rows_h5 = fullscreen_rows(&state, 100, 5, &mut scroll).join("\n");
    assert!(
        rows_h5.contains("tasks: 2 running (Ctrl+G)"),
        "short terminal must retain discoverable active task count in status bar: {rows_h5}"
    );
}

#[test]
fn reducer_snapshot_and_mirror_keep_switcher_tab_synchronized_across_tab_toggles() {
    let mut mirror = TuiState::new("provider", "model");
    let done = make_agent_run(
        "99999999-0000-4000-8000-000000000009",
        "historical run nine",
        SubAgentStatus::Completed("ok".to_string()),
        "chat:sync-sess",
        true,
    );
    mirror.sessions_cache = vec![entry_from_run(&done, 9)];

    let mut chat_state = crate::chat::state::ChatState::new(
        Arc::from("provider"),
        Arc::from("model"),
        tokio_util::sync::CancellationToken::new(),
    );

    let opened = dispatch_global_key(key_mod(KeyCode::Char('g'), KeyModifiers::CONTROL), &mut mirror);
    let KeyDispatch::SwitcherOpened { entries } = opened else {
        panic!("expected SwitcherOpened");
    };
    let _ = chat_state.reduce(crate::chat::action::Action::SwitcherOpened { entries });
    assert_eq!(
        chat_state.ui.switcher.as_ref().map(|s| s.tab),
        Some(SwitcherTab::History),
        "reducer snapshot opens on History tab when 0 active tasks exist"
    );

    let toggled_to_empty_active = dispatch_global_key(key(KeyCode::Tab), &mut mirror);
    let KeyDispatch::SwitcherMoved { selected } = toggled_to_empty_active else {
        panic!("expected SwitcherMoved");
    };
    let _ = chat_state.reduce(crate::chat::action::Action::SwitcherMoved { selected });
    assert_eq!(
        chat_state.ui.switcher.as_ref().map(|s| s.tab),
        Some(SwitcherTab::Active),
        "reducer snapshot syncs empty Active tab transition"
    );

    let toggled_back_to_history = dispatch_global_key(key(KeyCode::Right), &mut mirror);
    let KeyDispatch::SwitcherMoved { selected } = toggled_back_to_history else {
        panic!("expected SwitcherMoved");
    };
    let _ = chat_state.reduce(crate::chat::action::Action::SwitcherMoved { selected });
    assert_eq!(
        chat_state.ui.switcher.as_ref().map(|s| s.tab),
        Some(SwitcherTab::History),
        "reducer snapshot syncs return to History tab"
    );
}
