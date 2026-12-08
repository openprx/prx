use super::*;
use crate::tools::sessions_spawn::{HistoryEntry, SubAgentRun, SubAgentStatus};
use chrono::Utc;

fn make_finished_run(id: &str) -> SubAgentRun {
    let now = Utc::now();
    SubAgentRun {
        agent_partition: None,
        progress: crate::agent::idle::child_beat(),
        batch_id: None,
        id: id.to_string(),
        task: format!("task {id}"),
        owner_id: None,
        topic_id: None,
        source_message_event_id: None,
        started_at: now - chrono::Duration::minutes(1),
        finished_at: Some(now),
        status: SubAgentStatus::Completed(format!("done {id}")),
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

#[tokio::test]
#[allow(clippy::indexing_slicing)]
async fn parent_session_scope_hides_foreign_recovered_runs_while_keeping_live_and_resumed_runs() {
    let old_key = crate::runtime::envelope::RuntimeEnvelope::chat_canonical_session_key("old-sess");
    let new_key = crate::runtime::envelope::RuntimeEnvelope::chat_canonical_session_key("new-sess");

    let mut foreign_recovered = make_finished_run("recovered-old-1");
    foreign_recovered.recovered_from_restart = true;
    foreign_recovered.parent_session_key = Some(old_key.clone());

    let mut orphan_unattributed = make_finished_run("recovered-none");
    orphan_unattributed.recovered_from_restart = true;
    orphan_unattributed.parent_session_key = None;

    let mut already_persisted_old = make_finished_run("recovered-old-persisted");
    already_persisted_old.recovered_from_restart = true;
    already_persisted_old.parent_session_key = Some(old_key.clone());

    let runs = Arc::new(RwLock::new(vec![
        foreign_recovered,
        orphan_unattributed,
        already_persisted_old,
    ]));

    // 1) Brand-new chat session sees zero foreign/unattributed recovered runs,
    //    while active_runs still retains them for model tool lookups.
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    handle.set_parent_session_scope("new-sess", &new_key);
    let mut reported = HashSet::new();
    assert_eq!(handle.poll_finished(&mut reported).await.len(), 0);
    assert_eq!(handle.snapshot().await.len(), 0);
    assert_eq!(runs.read().await.len(), 3);

    // Live run spawned inside "new-sess" appears immediately at seq #1 and announces normally.
    let mut live_new = make_finished_run("live-new-1");
    live_new.recovered_from_restart = false;
    live_new.parent_session_key = Some(new_key);
    runs.write().await.push(live_new);

    let live_finished = handle.poll_finished(&mut reported).await;
    assert_eq!(live_finished.len(), 1);
    assert_eq!(live_finished[0].run_id, "live-new-1");
    assert_eq!(live_finished[0].seq, 1);
    assert!(!live_finished[0].recovered_from_restart);
    let new_views = handle.snapshot().await;
    assert_eq!(new_views.len(), 1);
    assert_eq!(new_views[0].id.as_str(), "live-new-1");
    assert_eq!(new_views[0].seq, 1);

    // 2) Resuming "old-sess" (with "recovered-old-persisted" already in background_sessions)
    //    surfaces only the unpersisted recovered child of "old-sess" once (flagged recovered_from_restart),
    //    without re-announcing already-persisted entries or leaking unattributed runs.
    let _ = handle.detach_for_chat_session_switch().await;
    handle.set_parent_session_scope("old-sess", &old_key);
    let mut resumed_reported = HashSet::from(["recovered-old-persisted".to_string()]);
    let mut resumed_announced = HashSet::from(["recovered-old-persisted".to_string()]);

    let resumed_finished = handle.poll_finished(&mut resumed_reported).await;
    assert_eq!(resumed_finished.len(), 1);
    assert_eq!(resumed_finished[0].run_id, "recovered-old-1");
    assert!(
        resumed_finished[0].recovered_from_restart,
        "recovered run must carry recovered_from_restart so event_pump skips duplicate done reflow"
    );

    let old_views = handle.snapshot().await;
    let old_ids: Vec<&str> = old_views.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(old_ids, vec!["recovered-old-1", "recovered-old-persisted"]);
    let newly_observed: Vec<&str> = old_views
        .iter()
        .filter(|v| {
            !handle.is_non_live_history_id(v.id.as_str()) && resumed_announced.insert(v.id.as_str().to_string())
        })
        .map(|v| v.id.as_str())
        .collect();
    assert!(
        newly_observed.is_empty(),
        "resumed session must never replay historic `observed` spawn announcements for recovered runs"
    );
}

#[tokio::test]
#[allow(clippy::indexing_slicing)]
async fn cross_chat_switch_isolates_chat_a_history_from_chat_b_and_restores_chat_a_on_resume() {
    let chat_a_key = crate::runtime::envelope::RuntimeEnvelope::chat_canonical_session_key("chat-a-id");
    let chat_b_key = crate::runtime::envelope::RuntimeEnvelope::chat_canonical_session_key("chat-b-id");

    // Chat A spawns two live runs (one announce=true, one announce=false) and both complete.
    let mut run_a1 = make_finished_run("run-a1-loud");
    run_a1.parent_session_key = Some(chat_a_key.clone());
    run_a1.set_announce_result(true);

    let mut run_a2 = make_finished_run("run-a2-silent");
    run_a2.parent_session_key = Some(chat_a_key.clone());
    run_a2.set_announce_result(false);

    // Also include a live unfinalized process run owned by Chat A so we verify live runs
    // with parent_session_key = Chat A never leak into Chat B either.
    let control = crate::tools::sessions_spawn::ProcessRunControl::new_for_test();
    let mut run_a3_unfinalized = make_finished_run("run-a3-stuck");
    run_a3_unfinalized.status = SubAgentStatus::Running;
    run_a3_unfinalized.finished_at = None;
    run_a3_unfinalized.process_control = Some(control);
    run_a3_unfinalized.parent_session_key = Some(chat_a_key.clone());

    let runs = Arc::new(RwLock::new(vec![run_a1, run_a2, run_a3_unfinalized]));
    let mut handle = ChatSessionsHandle::new(Arc::clone(&runs));
    handle.set_parent_session_scope("chat-a-id", &chat_a_key);

    let mut reported_a = HashSet::new();
    let finished_a = handle.poll_finished(&mut reported_a).await;
    assert_eq!(finished_a.len(), 2);
    let fin_loud = finished_a.iter().find(|f| f.run_id == "run-a1-loud").expect("loud");
    let fin_silent = finished_a.iter().find(|f| f.run_id == "run-a2-silent").expect("silent");
    assert!(fin_loud.announce_result(), "announce=true emits transcript summary");
    assert!(
        !fin_silent.announce_result(),
        "announce=false suppresses only transcript summary while keeping lifecycle visibility"
    );

    // Save Chat A's persisted summaries before `/new` switch to Chat B.
    let chat_a_saved_summaries = handle
        .persisted_summaries_snapshot()
        .await
        .into_iter()
        .filter(|s| s.id == "run-a1-loud" || s.id == "run-a2-silent")
        .collect::<Vec<_>>();
    assert_eq!(chat_a_saved_summaries.len(), 2);
    assert!(
        chat_a_saved_summaries.iter().all(|s| !s.summary.is_empty()),
        "persisted summaries preserve completion body across chat switch"
    );

    // Switch to brand-new Chat B (`/new`): Chat A's completed and unfinalized runs
    // MUST NOT appear in Chat B's Active or History snapshot.
    let _ = handle.detach_for_chat_session_switch().await;
    handle.set_parent_session_scope("chat-b-id", &chat_b_key);
    handle.set_persisted_history(Vec::new());
    assert!(
        handle.snapshot().await.is_empty(),
        "Chat B starts completely clean with zero leaked rows from Chat A"
    );

    // Switch back to Chat A (`/resume chat-a-id`): Chat A's persisted history is restored
    // and marked non-live so zero historic announcements replay.
    let _ = handle.detach_for_chat_session_switch().await;
    handle.set_parent_session_scope("chat-a-id", &chat_a_key);
    handle.set_persisted_history(chat_a_saved_summaries);

    let restored_a_views = handle
        .snapshot()
        .await
        .into_iter()
        .filter(|v| v.status == ManagedStatus::Completed)
        .collect::<Vec<_>>();
    let restored_ids: Vec<&str> = restored_a_views.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(restored_ids, vec!["run-a1-loud", "run-a2-silent"]);
    assert!(handle.is_non_live_history_id("run-a1-loud"));
    assert!(handle.is_non_live_history_id("run-a2-silent"));
}
