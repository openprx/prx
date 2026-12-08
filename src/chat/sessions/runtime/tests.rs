#![allow(clippy::indexing_slicing)]

use super::*;
use crate::tools::sessions_spawn::{HistoryEntry, ProcessFinalization, ProcessRunControl, SubAgentRun, SubAgentStatus};
use chrono::Utc;

fn make_run(id: &str, task: &str, status: SubAgentStatus) -> SubAgentRun {
    SubAgentRun {
        agent_partition: None,
        progress: crate::agent::idle::child_beat(),
        batch_id: None,
        id: id.to_string(),
        task: task.to_string(),
        owner_id: None,
        topic_id: None,
        source_message_event_id: None,
        started_at: Utc::now(),
        finished_at: None,
        status,
        recipient: None,
        channel_name: None,
        abort_handle: None,
        process_control: None,
        task_control: None,
        history: Arc::new(RwLock::new(Vec::<HistoryEntry>::new())),
        steer_tx: None,
        parent_run_id: None,
        parent_session_key: None,
        recovered_from_restart: false,
        session_scope_key: String::new(),
        spawn_depth: 0,
        delegation: None,
        token_usage_records: Vec::new(),
    }
}

fn finished_run(id: &str, finished_at: chrono::DateTime<Utc>) -> SubAgentRun {
    let mut run = make_run(
        id,
        &format!("task {id}"),
        SubAgentStatus::Completed(format!("done {id}")),
    );
    run.started_at = finished_at - chrono::Duration::minutes(1);
    run.finished_at = Some(finished_at);
    run
}

fn usage_record(
    source: crate::llm::route_decision::TokenUsageSource,
) -> crate::llm::route_decision::MeteredTokenUsageRecord {
    crate::llm::route_decision::MeteredTokenUsageRecord {
        root_agent: None,
        settlement_id: None,
        provider: "openai".to_string(),
        model: "gpt-4o-mini".to_string(),
        prompt_tokens: 8_000,
        completion_tokens: 4_300,
        total_tokens: 12_300,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        source,
        cost_usd: Some(0.0042),
        settlement_class: None,
    }
}

// ── Unified agent + shell session list (v2) ─────────────────────────────

fn permissive_security() -> Arc<crate::security::SecurityPolicy> {
    Arc::new(crate::security::SecurityPolicy {
        autonomy: crate::security::AutonomyLevel::Full,
        workspace_dir: std::env::temp_dir(),
        ..crate::security::SecurityPolicy::default()
    })
}

#[tokio::test]
async fn reap_keeps_ten_minute_window_and_last_five_terminal_sessions() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-07-05T12:00:00Z")
        .expect("test timestamp")
        .with_timezone(&Utc);
    let mut runs = Vec::new();
    runs.push(finished_run("recent", now - chrono::Duration::minutes(9)));
    for idx in 1..=6 {
        runs.push(finished_run(
            &format!("old-{idx}"),
            now - chrono::Duration::minutes(30) + chrono::Duration::seconds(idx),
        ));
    }
    let runs = Arc::new(RwLock::new(runs));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    let _ = handle.snapshot().await;

    let outcome = handle.reap(&ReapPolicy::default(), now).await;

    assert_eq!(
        outcome.reaped.len(),
        2,
        "entries outside both the TTL window and last-5 terminal set are reaped"
    );
    let reaped_ids = outcome
        .reaped
        .iter()
        .map(|session| session.summary.id.as_str())
        .collect::<Vec<_>>();
    assert!(reaped_ids.contains(&"old-1"));
    assert!(reaped_ids.contains(&"old-2"));
    assert!(
        handle.reaped_session(outcome.reaped[0].seq).is_some(),
        "compact reaped metadata is retained for /logs fallback"
    );
    let remaining = runs.read().await.iter().map(|run| run.id.clone()).collect::<Vec<_>>();
    assert!(
        remaining.contains(&"recent".to_string()),
        "10-minute window keeps recent terminal runs"
    );
    assert_eq!(
        remaining.len(),
        5,
        "recent plus the four newest old terminal runs remain visible"
    );
    assert!(!remaining.contains(&"old-1".to_string()));
    assert!(!remaining.contains(&"old-2".to_string()));
}

#[tokio::test]
async fn shutdown_all_aborts_agent_and_kills_shell() {
    let task = tokio::spawn(async {
        std::future::pending::<()>().await;
    });
    let task = crate::tools::sessions_spawn::TaskRunControl::observe_fixture_task(task);
    let outcome = super::catch_fixture_unwind(async {
        let abort_handle = task.abort_handle();
        let mut run = make_run("live-agent", "agent", SubAgentStatus::Running);
        run.abort_handle = Some(abort_handle);
        run.task_control = Some(task.control());
        let runs = Arc::new(RwLock::new(vec![run]));
        let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));

        let (sink, _rx) = super::super::event::SessionEventSink::channel();
        let sec = permissive_security();
        let shell = super::super::shell::spawn_shell("sleep 30", &sec.workspace_dir, &sink).expect("test: spawn shell");
        handle.add_shell(shell.clone());

        let report = handle.shutdown_all("test-shutdown").await;

        assert_eq!(report.aborted_agents, 1);
        assert_eq!(report.killed_shells, 1);
        assert!(task.is_finished(), "agent task was aborted");
        assert!(runs.read().await.is_empty(), "agent registry cleared");
        assert!(handle.shell_registry().lock().is_empty(), "shell registry cleared");
        assert!(shell.is_terminal(), "shell process group was killed");
    })
    .await;
    task.finish(outcome).await;
}

#[tokio::test]
async fn shutdown_all_waits_for_process_owner_before_clearing_registry() {
    let control = ProcessRunControl::new_for_test();
    let mut run = make_run("process-agent", "agent", SubAgentStatus::Running);
    run.process_control = Some(control.clone());
    let runs = Arc::new(RwLock::new(vec![run]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    let owner = {
        let control = control.clone();
        let runs = runs.clone();
        tokio::spawn(async move {
            let reason = control.wait_for_termination_for_test().await;
            assert_eq!(reason, "test-shutdown");
            assert_eq!(runs.read().await.len(), 1, "slot remains live before finalization");
            runs.write().await[0].status = SubAgentStatus::Failed(reason);
            control.finalize_for_test(ProcessFinalization::Terminated);
        })
    };

    let report = handle.shutdown_all("test-shutdown").await;
    owner.await.unwrap();

    assert_eq!(report.aborted_agents, 1);
    assert!(runs.read().await.is_empty());
    assert_eq!(control.finalization(), Some(ProcessFinalization::Terminated));
}

#[tokio::test]
async fn shutdown_all_retains_unfinalized_process_run() {
    let control = ProcessRunControl::new_for_test();
    let mut run = make_run("stuck-process", "agent", SubAgentStatus::Running);
    run.process_control = Some(control.clone());
    let runs = Arc::new(RwLock::new(vec![run]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));

    let report = handle.shutdown_all("test-shutdown").await;

    assert_eq!(report.aborted_agents, 0);
    assert_eq!(control.finalization(), None);
    let runs = runs.read().await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, "stuck-process");
    assert!(matches!(runs[0].status, SubAgentStatus::Running));
}

#[tokio::test]
async fn shutdown_all_clears_terminal_snapshot_but_preserves_new_run() {
    let control = ProcessRunControl::new_for_test();
    let terminal = make_run("terminal-snapshot", "agent", SubAgentStatus::Completed("done".into()));
    let mut process = make_run("process-snapshot", "agent", SubAgentStatus::Running);
    process.process_control = Some(control.clone());
    let runs = Arc::new(RwLock::new(vec![terminal, process]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    let owner = {
        let control = control.clone();
        let runs = runs.clone();
        tokio::spawn(async move {
            control.wait_for_termination_for_test().await;
            runs.write()
                .await
                .push(make_run("new-window-run", "agent", SubAgentStatus::Running));
            control.finalize_for_test(ProcessFinalization::Terminated);
        })
    };

    let report = handle.shutdown_all("test-shutdown").await;
    owner.await.unwrap();

    assert_eq!(report.aborted_agents, 1);
    let runs = runs.read().await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, "new-window-run");
    assert!(matches!(runs[0].status, SubAgentStatus::Running));
}

#[tokio::test]
async fn shutdown_all_preserves_shell_inserted_after_snapshot() {
    let control = ProcessRunControl::new_for_test();
    let mut process = make_run("process-snapshot", "agent", SubAgentStatus::Running);
    process.process_control = Some(control.clone());
    let runs = Arc::new(RwLock::new(vec![process]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    let (sink, _rx) = super::super::event::SessionEventSink::channel();
    let sec = permissive_security();
    let initial_shell = super::super::shell::spawn_shell("sleep 30", &sec.workspace_dir, &sink).expect("initial shell");
    let new_shell = super::super::shell::spawn_shell("sleep 30", &sec.workspace_dir, &sink).expect("new shell");
    handle.add_shell(initial_shell.clone());
    let shell_registry = handle.shell_registry();
    let owner = {
        let control = control.clone();
        let shell_registry = shell_registry.clone();
        let new_shell = new_shell.clone();
        tokio::spawn(async move {
            control.wait_for_termination_for_test().await;
            shell_registry.lock().push(new_shell);
            control.finalize_for_test(ProcessFinalization::Terminated);
        })
    };

    let report = handle.shutdown_all("test-shutdown").await;
    owner.await.unwrap();

    assert_eq!(report.killed_shells, 1);
    assert!(initial_shell.is_terminal());
    assert!(!new_shell.is_terminal());
    {
        let remaining = shell_registry.lock();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, new_shell.id);
    }
    assert!(!report.ignored_ids.contains(&new_shell.id));
    assert!(
        !report
            .summaries
            .iter()
            .any(|summary| summary.id == new_shell.id.as_str())
    );

    new_shell.kill().await.unwrap();
}

#[tokio::test]
async fn idle_warning_marks_shell_without_killing_it() {
    let runs = Arc::new(RwLock::new(Vec::<SubAgentRun>::new()));
    let mut handle = ChatSessionsHandle::new(runs);
    let (sink, _rx) = super::super::event::SessionEventSink::channel();
    let sec = permissive_security();
    let shell = super::super::shell::spawn_shell("sleep 30", &sec.workspace_dir, &sink).expect("test: spawn shell");
    let seq = handle.add_shell(shell.clone());

    let warnings = handle
        .idle_warning_seqs(
            &ReapPolicy::default(),
            shell.started_at + chrono::Duration::minutes(11),
            &HashMap::new(),
        )
        .await;

    assert!(warnings.contains(&seq), "long-running detached shell is warning-marked");
    assert!(
        !shell.is_terminal(),
        "idle warning must not auto-kill during active chat"
    );
    shell.kill().await.expect("test: cleanup shell");
}

#[tokio::test]
async fn idle_warning_uses_ring_last_activity_for_running_agent() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-07-06T12:00:00Z")
        .expect("test timestamp")
        .with_timezone(&Utc);
    let mut run = make_run("agent-active", "long task", SubAgentStatus::Running);
    run.started_at = now - chrono::Duration::minutes(20);
    let id = SessionId::from_run_id(&run.id);
    let runs = Arc::new(RwLock::new(vec![run]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    let seq = handle.seq_for(&id);
    let mut rings = HashMap::new();
    let mut ring = super::super::event::SessionRing::with_capacity(16);
    ring.push_at("still working".to_string(), now - chrono::Duration::minutes(1));
    rings.insert(id.clone(), ring);

    let warnings = handle.idle_warning_seqs(&ReapPolicy::default(), now, &rings).await;
    assert!(
        !warnings.contains(&seq),
        "recent output should prevent idle warning even when started_at is old"
    );

    rings
        .get_mut(&id)
        .expect("ring")
        .push_at("old output".to_string(), now - chrono::Duration::minutes(10));
    let warnings = handle.idle_warning_seqs(&ReapPolicy::default(), now, &rings).await;
    assert!(
        warnings.contains(&seq),
        "no output for idle_warn_after should mark the session idle"
    );
}

#[cfg(all(unix, feature = "terminal-tui"))]
#[tokio::test]
async fn shutdown_all_kills_pty_fixture() {
    use super::super::pty::PtyShellSession;
    use portable_pty::PtySize;

    let runs = Arc::new(RwLock::new(Vec::<SubAgentRun>::new()));
    let mut handle = ChatSessionsHandle::new(runs);
    let sec = permissive_security();
    let pty = PtyShellSession::spawn("sleep 30", &sec.workspace_dir, PtySize::default()).expect("test: spawn PTY");
    handle.add_pty(pty.clone());

    let report = handle.shutdown_all("test-pty-shutdown").await;

    assert_eq!(report.killed_ptys, 1);
    assert!(handle.pty_registry().lock().is_empty(), "PTY registry cleared");
    for _ in 0..50 {
        if pty.has_exited() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(pty.has_exited(), "PTY child terminated during shutdown_all");
}

#[tokio::test]
async fn snapshot_merges_agents_and_shells_in_one_seq_space() {
    let runs = Arc::new(RwLock::new(vec![make_run("a", "agent a", SubAgentStatus::Running)]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));

    // Agent gets #1.
    let first = handle.snapshot().await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].seq, 1);
    assert_eq!(first[0].kind, ManagedKind::Agent);

    // Add a shell — it must appear in the *same* list with #2.
    let (sink, _rx) = super::super::event::SessionEventSink::channel();
    let sec = permissive_security();
    let shell = super::super::shell::spawn_shell("sleep 30", &sec.workspace_dir, &sink).expect("test: spawn shell");
    let shell_seq = handle.add_shell(shell.clone());
    assert_eq!(shell_seq, 2, "shells are numbered after agents");

    let merged = handle.snapshot().await;
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].kind, ManagedKind::Agent);
    assert_eq!(merged[1].kind, ManagedKind::Shell);
    assert_eq!(merged[1].seq, 2);
    assert!(merged[1].title.contains("sleep 30"));

    // kind_for_seq routes correctly.
    assert_eq!(handle.kind_for_seq(1).await.expect("test: #1 kind"), ManagedKind::Agent);
    assert_eq!(handle.kind_for_seq(2).await.expect("test: #2 kind"), ManagedKind::Shell);

    // kill_shell(#2) terminates the shell; kill_shell on the agent #1 errors.
    handle.kill_shell(2).await.expect("test: kill shell #2");
    assert!(shell.is_terminal());
    assert!(handle.kill_shell(1).await.is_err(), "agent seq is not a shell");
}

#[tokio::test]
async fn detach_for_chat_session_switch_clears_registry_and_returns_ignored_ids() {
    let task = crate::tools::sessions_spawn::TaskRunControl::observe_fixture_task(tokio::spawn(async {
        std::future::pending::<()>().await;
    }));
    let outcome = super::catch_fixture_unwind(async {
        let mut run = make_run("old-agent", "agent a", SubAgentStatus::Running);
        run.abort_handle = Some(task.abort_handle());
        run.task_control = Some(task.control());
        let runs = Arc::new(RwLock::new(vec![run]));
        let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
        assert_eq!(handle.snapshot().await.len(), 1);

        let (summaries, ignored_ids) = handle.detach_for_chat_session_switch().await;

        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, "old-agent");
        assert_eq!(summaries[0].status, super::super::model::STATUS_INTERRUPTED);
        assert_eq!(ignored_ids.len(), 1);
        assert_eq!(ignored_ids[0].as_str(), "old-agent");
        assert!(runs.read().await.is_empty(), "agent registry must be cleared");
        assert!(
            handle.snapshot().await.is_empty(),
            "new chat session must start with an empty child-session registry"
        );
    })
    .await;
    task.finish(outcome).await;
}

// ── Interactive PTY sessions in the unified list (v3a) ───────────────────

#[cfg(all(unix, feature = "terminal-tui"))]
#[tokio::test]
async fn snapshot_includes_pty_and_kill_routes_to_it() {
    use super::super::pty::PtyShellSession;
    use portable_pty::PtySize;

    let runs = Arc::new(RwLock::new(vec![make_run("a", "agent a", SubAgentStatus::Running)]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));

    // Agent gets #1.
    assert_eq!(handle.snapshot().await.len(), 1);

    // Add an interactive PTY session — it must appear in the *same* list,
    // numbered after agents and shells, with kind `pty`.
    let sec = permissive_security();
    let pty = PtyShellSession::spawn("sleep 30", &sec.workspace_dir, PtySize::default()).expect("test: spawn PTY");
    let pty_seq = handle.add_pty(pty.clone());
    assert_eq!(pty_seq, 2, "PTY numbered after the single agent");

    let merged = handle.snapshot().await;
    assert_eq!(merged.len(), 2);
    let pty_view = merged.iter().find(|v| v.seq == 2).expect("test: PTY view present");
    assert_eq!(pty_view.kind, ManagedKind::Pty);
    assert!(pty_view.title.contains("sleep 30"));

    // kind_for_seq routes #2 to the PTY backend, #1 to the agent.
    assert_eq!(handle.kind_for_seq(2).await.expect("test: #2 kind"), ManagedKind::Pty);
    assert_eq!(handle.kind_for_seq(1).await.expect("test: #1 kind"), ManagedKind::Agent);

    // kill_pty(#2) terminates the PTY group; kill_pty on the agent #1 errors.
    handle.kill_pty(2).await.expect("test: kill PTY #2");
    for _ in 0..50 {
        if pty.has_exited() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(pty.has_exited(), "PTY child terminated after kill_pty");
    assert!(handle.kill_pty(1).await.is_err(), "agent seq is not a PTY session");
}

#[cfg(all(unix, feature = "terminal-tui"))]
#[tokio::test]
async fn live_pty_count_caps_and_reaps_dead() {
    // v3b: `live_pty_count` counts only not-yet-exited PTYs (so the `/pty`
    // spawn cap is enforced) and reaps the drain readers of exited ones.
    use super::super::pty::PtyShellSession;
    use portable_pty::PtySize;

    let runs = Arc::new(RwLock::new(Vec::<SubAgentRun>::new()));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    let sec = permissive_security();

    // Two live PTYs → count is 2.
    let a = PtyShellSession::spawn("sleep 30", &sec.workspace_dir, PtySize::default()).expect("test: spawn live a");
    let b = PtyShellSession::spawn("sleep 30", &sec.workspace_dir, PtySize::default()).expect("test: spawn live b");
    handle.add_pty(a.clone());
    handle.add_pty(b.clone());
    assert_eq!(handle.live_pty_count(), 2, "two live PTYs counted");

    // A third that exits on its own must NOT count once dead, and reaping must
    // tear its drain reader down.
    let dead = PtyShellSession::spawn("exit 0", &sec.workspace_dir, PtySize::default()).expect("test: spawn fast-exit");
    handle.add_pty(dead.clone());
    for _ in 0..100 {
        if dead.has_exited() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(dead.has_exited(), "fast-exit PTY reached terminal state");

    // live_pty_count reaps the dead one and counts only the two live PTYs.
    assert_eq!(handle.live_pty_count(), 2, "dead PTY is not counted, only the 2 live");

    a.kill().await.expect("test: cleanup a");
    b.kill().await.expect("test: cleanup b");
}

#[tokio::test]
async fn poll_finished_reports_shell_once_with_kind() {
    let runs = Arc::new(RwLock::new(Vec::<SubAgentRun>::new()));
    let mut handle = ChatSessionsHandle::new(runs);
    let (sink, _rx) = super::super::event::SessionEventSink::channel();
    let sec = permissive_security();
    let shell = super::super::shell::spawn_shell("exit 0", &sec.workspace_dir, &sink).expect("test: spawn shell");
    handle.add_shell(shell.clone());

    // Wait for the shell to finish.
    for _ in 0..50 {
        if shell.is_terminal() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let mut reported = std::collections::HashSet::new();
    let finished = handle.poll_finished(&mut reported).await;
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].kind, ManagedKind::Shell);
    assert_eq!(finished[0].status, ManagedStatus::Completed);
    // Reported exactly once.
    assert!(
        handle.poll_finished(&mut reported).await.is_empty(),
        "expected an empty value"
    );
}

#[tokio::test]
async fn poll_finished_carries_agent_usage_and_never_fabricates_shell_usage() {
    let mut agent = make_run(
        "metered-agent",
        "metered task",
        SubAgentStatus::Completed("done".into()),
    );
    agent.token_usage_records = vec![usage_record(crate::llm::route_decision::TokenUsageSource::Reported)];
    let runs = Arc::new(RwLock::new(vec![agent]));
    let mut handle = ChatSessionsHandle::new(runs);

    let (sink, _rx) = super::super::event::SessionEventSink::channel();
    let sec = permissive_security();
    let shell = super::super::shell::spawn_shell("exit 0", &sec.workspace_dir, &sink).expect("test: spawn shell");
    handle.add_shell(shell.clone());
    for _ in 0..50 {
        if shell.is_terminal() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let mut reported = std::collections::HashSet::new();
    let finished = handle.poll_finished(&mut reported).await;
    let agent = finished
        .iter()
        .find(|fin| fin.kind == ManagedKind::Agent)
        .expect("test: agent completion present");
    let shell = finished
        .iter()
        .find(|fin| fin.kind == ManagedKind::Shell)
        .expect("test: shell completion present");

    assert_eq!(agent.token_usage_records.len(), 1);
    assert_eq!(agent.token_usage_records[0].total_tokens, 12_300);
    assert!(
        shell.token_usage_records.is_empty(),
        "shell sessions have no LLM provider usage and must not fabricate tokens"
    );
}

#[tokio::test]
async fn tail_returns_empty_for_shell_without_error() {
    let runs = Arc::new(RwLock::new(Vec::<SubAgentRun>::new()));
    let mut handle = ChatSessionsHandle::new(runs);
    let (sink, _rx) = super::super::event::SessionEventSink::channel();
    let sec = permissive_security();
    let shell = super::super::shell::spawn_shell("sleep 30", &sec.workspace_dir, &sink).expect("test: spawn shell");
    let seq = handle.add_shell(shell.clone());
    // Shells have no registry history; tail is empty, not an error.
    let lines = handle.tail(seq, 10).await.expect("test: shell tail empty ok");
    assert!(lines.is_empty(), "expected an empty value");
    // is_terminal_for_seq works for shells too.
    assert!(!handle.is_terminal_for_seq(seq).await.expect("test: shell not terminal"));
    shell.kill().await.expect("test: cleanup kill");
}

#[tokio::test]
async fn snapshot_assigns_stable_seqs() {
    let runs = Arc::new(RwLock::new(vec![
        make_run("a", "task a", SubAgentStatus::Running),
        make_run("b", "task b", SubAgentStatus::Completed("ok".into())),
    ]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));

    let first = handle.snapshot().await;
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].seq, 1);
    assert_eq!(first[1].seq, 2);

    // A second snapshot must keep the same seqs for the same ids.
    let second = handle.snapshot().await;
    assert_eq!(second[0].seq, 1);
    assert_eq!(second[1].seq, 2);
}

#[tokio::test]
async fn resolve_unknown_seq_errors() {
    let runs = Arc::new(RwLock::new(Vec::<SubAgentRun>::new()));
    let mut handle = ChatSessionsHandle::new(runs);
    let err = handle
        .resolve_run_id(99)
        .await
        .expect_err("test: unknown seq must error");
    assert!(err.to_string().contains("no session #99"));
}

#[tokio::test]
async fn resolve_returns_run_id_for_seq() {
    let runs = Arc::new(RwLock::new(vec![
        make_run("a", "task a", SubAgentStatus::Running),
        make_run("b", "task b", SubAgentStatus::Running),
    ]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    // Establish the seq mapping via /sessions.
    let _ = handle.snapshot().await;
    assert_eq!(handle.resolve_run_id(1).await.expect("test: #1"), "a");
    assert_eq!(handle.resolve_run_id(2).await.expect("test: #2"), "b");
}

#[tokio::test]
async fn resolve_assigns_seq_without_prior_snapshot() {
    // Regression: `/bg` then `/kill 1` must work even though `/sessions` was
    // never called — `resolve_run_id` refreshes the seq map itself.
    let runs = Arc::new(RwLock::new(vec![make_run(
        "fresh",
        "just spawned",
        SubAgentStatus::Running,
    )]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    assert_eq!(handle.resolve_run_id(1).await.expect("test: #1 after bg"), "fresh");
}

#[tokio::test]
async fn is_terminal_distinguishes_running_from_finished() {
    let runs = Arc::new(RwLock::new(vec![
        make_run("a", "task a", SubAgentStatus::Running),
        make_run("b", "task b", SubAgentStatus::Completed("done".into())),
        make_run("c", "task c", SubAgentStatus::Failed("boom".into())),
    ]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    let _ = handle.snapshot().await; // assign seqs #1..#3

    assert!(!handle.is_terminal_for_seq(1).await.expect("test: #1 running"));
    assert!(handle.is_terminal_for_seq(2).await.expect("test: #2 completed"));
    assert!(handle.is_terminal_for_seq(3).await.expect("test: #3 failed"));

    let err = handle
        .is_terminal_for_seq(99)
        .await
        .expect_err("test: unknown seq must error");
    assert!(err.to_string().contains("no session #99"));
}

fn entry(role: &str, content: &str) -> HistoryEntry {
    HistoryEntry {
        role: role.to_string(),
        content: content.to_string(),
        timestamp: Utc::now(),
    }
}

#[tokio::test]
async fn tail_returns_last_n_entries_in_order() {
    let run = make_run("a", "task a", SubAgentStatus::Running);
    {
        let mut h = run.history.write().await;
        h.push(entry("user", "1"));
        h.push(entry("assistant", "2"));
        h.push(entry("assistant", "3"));
    }
    let runs = Arc::new(RwLock::new(vec![run]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    let _ = handle.snapshot().await; // assign seq #1

    let last_two = handle.tail(1, 2).await.expect("test: tail #1");
    assert_eq!(last_two.len(), 2);
    assert_eq!(last_two[0].content, "2");
    assert_eq!(last_two[1].content, "3");
    assert_eq!(last_two[1].role, "assistant");
}

#[tokio::test]
async fn tail_clamps_to_available_and_errors_on_unknown_seq() {
    let run = make_run("a", "task a", SubAgentStatus::Running);
    {
        run.history.write().await.push(entry("user", "only"));
    }
    let runs = Arc::new(RwLock::new(vec![run]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    // last_n larger than available -> returns all without panicking.
    let all = handle.tail(1, 100).await.expect("test: tail clamp");
    assert_eq!(all.len(), 1);
    // Unknown seq -> error, never panic.
    let err = handle.tail(42, 5).await.expect_err("test: unknown seq");
    assert!(err.to_string().contains("no session #42"));
}

#[tokio::test]
async fn poll_finished_reports_each_terminal_run_once() {
    let runs = Arc::new(RwLock::new(vec![
        make_run("a", "task a", SubAgentStatus::Completed("done a".into())),
        make_run("b", "task b", SubAgentStatus::Running),
        make_run("c", "task c", SubAgentStatus::Failed("boom".into())),
        make_run("d", "task d", SubAgentStatus::Failed("killed by user".into())),
    ]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    let mut reported = std::collections::HashSet::new();

    let first = handle.poll_finished(&mut reported).await;
    // a (completed), c (failed), d (cancelled) — not b (running).
    assert_eq!(first.len(), 3);
    let statuses: Vec<ManagedStatus> = first.iter().map(|f| f.status).collect();
    assert!(statuses.contains(&ManagedStatus::Completed));
    assert!(statuses.contains(&ManagedStatus::Failed));
    assert!(statuses.contains(&ManagedStatus::Cancelled));
    // Summary carries the status payload.
    let a = first.iter().find(|f| f.run_id == "a").expect("test: run a");
    assert_eq!(a.summary, "done a");

    // A second poll with the same `reported` set surfaces nothing new.
    let second = handle.poll_finished(&mut reported).await;
    assert!(second.is_empty(), "each terminal run reports exactly once");
}

#[test]
fn status_summary_empty_when_no_sessions() {
    assert_eq!(status_summary(&[]), "");
}

#[test]
fn status_summary_counts_by_bucket() {
    let mk = |seq: u64, status: ManagedStatus| ManagedSessionView {
        id: SessionId::from_run_id(&format!("r{seq}")),
        seq,
        kind: super::super::model::ManagedKind::Agent,
        origin: super::super::model::SessionOrigin::User,
        title: "t".to_string(),
        status,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        token_usage_records: Vec::new(),
    };
    let views = vec![
        mk(1, ManagedStatus::Running),
        mk(2, ManagedStatus::Running),
        mk(3, ManagedStatus::Completed),
        mk(4, ManagedStatus::Failed),
        mk(5, ManagedStatus::Cancelled),
    ];
    let s = status_summary(&views);
    assert!(s.starts_with("sessions: "), "got {s}");
    assert!(s.contains("2 running"));
    assert!(s.contains("1 completed"));
    assert!(s.contains("1 failed"));
    assert!(s.contains("1 cancelled"));
}
