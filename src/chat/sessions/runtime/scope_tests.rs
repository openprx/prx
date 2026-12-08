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
        .filter(|v| resumed_announced.insert(v.id.as_str().to_string()))
        .map(|v| v.id.as_str())
        .collect();
    assert_eq!(
        newly_observed,
        vec!["recovered-old-1"],
        "resumed session must announce only unpersisted recovered child once via observed"
    );
}
