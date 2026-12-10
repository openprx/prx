#![cfg(test)]

use crate::config::Config;
use crate::memory::{Memory, MemoryFabric, MessageEventScope};
use crate::security::SecurityPolicy;
use crate::session_worker::protocol::{WorkerManifest, WorkerResult};
use crate::session_worker::runner::context::record_hybrid_worker_draft_if_needed;
use std::sync::Arc;

#[tokio::test]
async fn hybrid_worker_result_creates_private_draft_and_parent_merge_request() {
    let parent = tempfile::TempDir::new().unwrap();
    let worker = tempfile::TempDir::new().unwrap();
    let shared_db = parent.path().join("memory").join("brain.db");
    let worker_db = worker.path().join("brain.db");
    std::fs::create_dir_all(shared_db.parent().unwrap()).unwrap();

    let worker_memory: Arc<dyn Memory> =
        Arc::new(crate::memory::SqliteMemory::new_with_path_and_acl(worker_db.clone(), false).unwrap());
    let worker_fabric = MemoryFabric::new(worker_memory.clone(), worker.path().to_string_lossy().to_string());
    let scope = MessageEventScope::new("session_worker", crate::memory::MemoryVisibility::Workspace)
        .with_owner_id("owner-a")
        .with_session_key("telegram:chat-1:alice")
        .with_run_id("run-hybrid")
        .with_parent_run_id("run-parent")
        .with_agent_id("agent-a")
        .with_persona_id("persona-a");
    let result = WorkerResult {
        denials: Vec::new(),
        ordinary_completion: None,
        operator_completion: None,
        success: true,
        output: "worker draft content".to_string(),
        error: None,
        tokens_used: None,
        cancelled: false,
    };
    let result_event = worker_fabric
        .record_worker_result(scope.clone(), result.output.clone(), None)
        .await
        .unwrap();
    let manifest = WorkerManifest {
        seed_history: Vec::new(),
        parent_capability: Some("capability".to_string()),
        ordinary_source: None,
        operator_source: None,
        run_id: "run-hybrid".to_string(),
        task: "produce draft".to_string(),
        provider_name: "provider".to_string(),
        model: "model".to_string(),
        route_hint: None,
        route_source_provider: None,
        route_credential: None,
        route_uses_root_connection: false,
        direct_uses_root_connection: false,
        temperature: 0.7,
        temperature_override: None,
        config_dir: parent.path().join("config"),
        config_generation: "0".repeat(64),
        runtime_config_generation_id: None,
        runtime_config_source_revision: None,
        workspace_dir: worker.path().to_path_buf(),
        workspace_id: None,
        memory_db_path: worker_db,
        memory_workspace_id: Some(worker.path().to_string_lossy().to_string()),
        memory_strategy: Some("hybrid".to_string()),
        memory_backend: "sqlite".to_string(),
        shared_memory_db_path: Some(shared_db.clone()),
        worker_memory_db_path: Some(worker.path().join("brain.db")),
        agent_id: Some("agent-a".to_string()),
        persona_id: Some("persona-a".to_string()),
        memory_event_recording: crate::memory::MemoryEventRecording::default(),
        allowed_tools: Vec::new(),
        channel_excluded_tools: Vec::new(),
        direct_tools: None,
        system_prompt: None,
        skills_selection: None,
        identity_dir: None,
        scope_sender: Some("alice".to_string()),
        scope_channel: Some("telegram".to_string()),
        scope_chat_type: Some("direct".to_string()),
        scope_chat_id: Some("chat-1".to_string()),
        owner_id: Some("owner-a".to_string()),
        owner_isolated: false,
        topic_id: Some("topic-a".to_string()),
        parent_task_id: Some("run-parent".to_string()),
        source_message_event_id: Some("msg-a".to_string()),
        workflow_id: None,
        workflow_step_id: None,
        serving_agent: None,
        spawn_depth: 1,
        session_scope_key: "telegram:chat-1:alice".to_string(),
        parent_run_id: Some("run-parent".to_string()),
        root_run_id: None,
        inherited_provenance: None,
        session_addr: None,
        compaction_config: None,
        approval_relay: false,
        call_context: None,
    };

    record_hybrid_worker_draft_if_needed(
        &manifest,
        &Config::default(),
        &worker_fabric,
        &scope,
        &result,
        Some(&result_event),
        &result.output,
        &SecurityPolicy::default(),
    )
    .await;

    let drafts = worker_memory
        .list_memory_drafts_for_run(
            &crate::memory::traits::MemoryPrincipal {
                require_owner_match: false,
                workspace_id: "workspace".to_string(),
                agent_id: Some("system".to_string()),
                persona_id: None,
                session_key: None,
                channel: None,
                sender: None,
                owner_id: None,
                legacy_session_key: None,
                agent_partition: None,
            },
            "run-hybrid",
        )
        .await
        .unwrap();
    assert_eq!(drafts.len(), 1);
    let draft = drafts.first();
    assert_eq!(draft.map(|draft| draft.status.as_str()), Some("pending"));
    assert_eq!(draft.and_then(|draft| draft.owner_id.as_deref()), Some("owner-a"));
    assert_eq!(draft.map(|draft| draft.content.as_str()), Some("worker draft content"));
    assert_eq!(
        draft.and_then(|draft| draft.source_event_id.as_deref()),
        Some(result_event.event_id.as_str())
    );

    let parent_memory = crate::memory::SqliteMemory::new_with_path_and_acl(shared_db, false).unwrap();
    let parent_events = parent_memory
        .list_memory_events_since(
            &crate::memory::MemoryPrincipal {
                require_owner_match: false,
                workspace_id: parent.path().to_string_lossy().to_string(),
                agent_id: Some("agent-a".to_string()),
                persona_id: Some("persona-a".to_string()),
                session_key: Some("telegram:chat-1:alice".to_string()),
                channel: None,
                sender: None,
                owner_id: None,
                legacy_session_key: None,
                agent_partition: None,
            },
            0,
            10,
        )
        .await
        .unwrap();
    assert_eq!(parent_events.len(), 1);
    let parent_event = parent_events.first();
    assert_eq!(
        parent_event.map(|event| event.event_type.as_str()),
        Some("memory.draft.merge_requested")
    );
    assert_eq!(
        parent_event.map(|event| event.subject_id.as_str()),
        draft.map(|draft| draft.draft_id.as_str())
    );
    let draft_key = draft.map(|draft| draft.key.as_str()).unwrap_or_default();
    assert!(parent_memory.get(draft_key).await.unwrap().is_none());
}

#[tokio::test]
async fn hybrid_worker_draft_obeys_readonly_resource_gate() {
    let parent = tempfile::TempDir::new().unwrap();
    let worker = tempfile::TempDir::new().unwrap();
    let shared_db = parent.path().join("memory").join("brain.db");
    let worker_db = worker.path().join("brain.db");
    std::fs::create_dir_all(shared_db.parent().unwrap()).unwrap();

    let worker_memory: Arc<dyn Memory> =
        Arc::new(crate::memory::SqliteMemory::new_with_path_and_acl(worker_db.clone(), false).unwrap());
    let worker_fabric = MemoryFabric::new(worker_memory.clone(), worker.path().to_string_lossy().to_string());
    let scope = MessageEventScope::new("session_worker", crate::memory::MemoryVisibility::Workspace)
        .with_owner_id("owner-a")
        .with_session_key("telegram:chat-1:alice")
        .with_run_id("run-hybrid");
    let result = WorkerResult {
        denials: Vec::new(),
        ordinary_completion: None,
        operator_completion: None,
        success: true,
        output: "worker draft content".to_string(),
        error: None,
        tokens_used: None,
        cancelled: false,
    };
    let manifest = WorkerManifest {
        seed_history: Vec::new(),
        parent_capability: Some("capability".to_string()),
        ordinary_source: None,
        operator_source: None,
        run_id: "run-hybrid".to_string(),
        task: "produce draft".to_string(),
        provider_name: "provider".to_string(),
        model: "model".to_string(),
        route_hint: None,
        route_source_provider: None,
        route_credential: None,
        route_uses_root_connection: false,
        direct_uses_root_connection: false,
        temperature: 0.7,
        temperature_override: None,
        config_dir: parent.path().join("config"),
        config_generation: "0".repeat(64),
        runtime_config_generation_id: None,
        runtime_config_source_revision: None,
        workspace_dir: worker.path().to_path_buf(),
        workspace_id: None,
        memory_db_path: worker_db,
        memory_workspace_id: Some(worker.path().to_string_lossy().to_string()),
        memory_strategy: Some("hybrid".to_string()),
        memory_backend: "sqlite".to_string(),
        shared_memory_db_path: Some(shared_db),
        worker_memory_db_path: Some(worker.path().join("brain.db")),
        agent_id: None,
        persona_id: None,
        memory_event_recording: crate::memory::MemoryEventRecording::default(),
        allowed_tools: Vec::new(),
        channel_excluded_tools: Vec::new(),
        direct_tools: None,
        system_prompt: None,
        skills_selection: None,
        identity_dir: None,
        scope_sender: Some("alice".to_string()),
        scope_channel: Some("telegram".to_string()),
        scope_chat_type: Some("direct".to_string()),
        scope_chat_id: Some("chat-1".to_string()),
        owner_id: Some("owner-a".to_string()),
        owner_isolated: false,
        topic_id: None,
        parent_task_id: None,
        source_message_event_id: None,
        workflow_id: None,
        workflow_step_id: None,
        serving_agent: None,
        spawn_depth: 1,
        session_scope_key: "telegram:chat-1:alice".to_string(),
        parent_run_id: None,
        root_run_id: None,
        inherited_provenance: None,
        session_addr: None,
        compaction_config: None,
        approval_relay: false,
        call_context: None,
    };
    let readonly = SecurityPolicy {
        autonomy: crate::security::policy::AutonomyLevel::ReadOnly,
        ..SecurityPolicy::default()
    };

    record_hybrid_worker_draft_if_needed(
        &manifest,
        &Config::default(),
        &worker_fabric,
        &scope,
        &result,
        None,
        &result.output,
        &readonly,
    )
    .await;

    let drafts = worker_memory
        .list_memory_drafts_for_run(
            &crate::memory::traits::MemoryPrincipal {
                require_owner_match: false,
                workspace_id: "workspace".to_string(),
                agent_id: Some("system".to_string()),
                persona_id: None,
                session_key: None,
                channel: None,
                sender: None,
                owner_id: None,
                legacy_session_key: None,
                agent_partition: None,
            },
            "run-hybrid",
        )
        .await
        .unwrap();
    assert!(drafts.is_empty());
}
