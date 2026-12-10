//! The session copy of a child that replays no turn is the session that
//! issued it.

use super::*;
use crate::memory::{MemoryVisibility, MessageEventInput, SqliteMemory};

const WORKSPACE: &str = "workspace-p";
const OWNER: &str = "owner-p";
const PARENT: &str = "console-parent";
const CHILD: &str = "spawn:run-child";

fn event(session: &str, source: &str, task: Option<&str>, content: &str) -> MessageEventInput {
    MessageEventInput {
        agent_partition: None,
        event_id: None,
        idempotency_key: None,
        workspace_id: WORKSPACE.to_string(),
        owner_id: Some(OWNER.to_string()),
        source: source.into(),
        channel: Some("mcp".to_string()),
        session_key: Some(session.to_string()),
        parent_session_key: None,
        run_id: None,
        parent_run_id: None,
        agent_id: None,
        persona_id: None,
        sender: Some("shared-subject".to_string()),
        recipient: None,
        role: "user".to_string(),
        event_type: "message.created".to_string(),
        subject: task.map(|task| crate::memory::MessageEventSubject::Task(task.to_string())),
        goal_id: None,
        causation_event_id: None,
        correlation_id: None,
        attempt_id: None,
        lease_epoch: None,
        config_generation_id: Some(0),
        config_source_revision: None,
        content: content.to_string(),
        raw_payload_json: None,
        visibility: MemoryVisibility::Session,
    }
}

/// A fresh child (its own session empty) issued from a Console session: the
/// opening reads the parent's rows as `[Current session context]`, keeps a
/// sibling task's row in that session out, and a continued child (replayed
/// session) leaves the block out.
#[tokio::test]
async fn fresh_child_session_copy_quotes_the_parent_session() {
    let tmp = tempfile::TempDir::new().expect("test: temp dir");
    let mem = SqliteMemory::new(tmp.path()).expect("test: sqlite");
    for input in [
        event(PARENT, "channel", None, "PARENT-MARK remember the green kettle"),
        event(PARENT, "sessions_spawn", Some("task-sibling"), "SIBLING-TASK-SENTINEL"),
    ] {
        mem.append_message_event(input).await.expect("test: seed");
    }
    let mut envelope = crate::runtime::envelope::RuntimeEnvelope::sessions_spawn(WORKSPACE, CHILD, "run-child");
    envelope.owner_id = Some(OWNER.to_owned());
    envelope.owner_isolated = true;
    envelope.task_id = Some("task-own".to_owned());
    envelope.channel = Some("mcp".to_owned());
    envelope.sender = Some("shared-subject".to_owned());
    envelope.parent_session_key = Some(PARENT.to_owned());
    let config = crate::config::MemoryConfig {
        min_relevance_score: 0.0,
        ..Default::default()
    };
    let scope = RecallScope::from_envelope(&envelope, &config, "private");

    let fresh = scoped_recall(&mem, &scope, "what did the user say?", RECALL_CONTEXT_BUDGET).await;
    assert!(
        fresh.preamble.contains("[Current session context]") && fresh.preamble.contains("PARENT-MARK"),
        "{}",
        fresh.preamble
    );
    assert!(!fresh.preamble.contains("SIBLING-TASK-SENTINEL"), "{}", fresh.preamble);

    let continued = replayed_session_recall(&mem, &scope, "what did the user say?", RECALL_CONTEXT_BUDGET).await;
    assert!(!continued.preamble.contains("PARENT-MARK"), "{}", continued.preamble);
}
