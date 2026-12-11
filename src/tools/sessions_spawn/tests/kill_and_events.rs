#![cfg(test)]

use super::*;

/// P0 concurrency race (kill variant): killing a run must notify on the run's
/// per-turn channel + recipient bound at spawn time — never the shared active
/// channel that a later, concurrently-processed message may have overwritten.
#[tokio::test]
async fn kill_uses_per_turn_channel_not_shared_state() {
    let (signal_ch, signal_sent) = NamedRecordingChannel::new("signal");
    let (wacli_ch, wacli_sent) = NamedRecordingChannel::new("wacli");
    let tool = make_tool_with_channels(
        signal_ch.clone(),
        // A long-lived run so it is still Running when we kill it.
        Arc::new(SleepyProvider {
            delay_ms: 5_000,
            response: "never reached".into(),
        }),
        vec![signal_ch, wacli_ch],
    );

    // Spawn A on wacli (its scope), in task mode so the abort handle exists.
    let result = execute_admitted_spawn(
        &tool,
        with_spawn_grant(with_scope(
            json!({"task": "long A work", "mode": "task"}),
            "wacli",
            "A-wacli-recipient",
        )),
    )
    .await
    .unwrap();
    assert!(result.success, "spawn should succeed: {:?}", result.error);
    let run_id = {
        let runs = tool.active_runs_snapshot().await;
        runs.first().expect("one run registered").id.clone()
    };

    // A concurrent message B (signal) overwrites the shared active channel
    // *before* the kill — exactly the race the fix must defeat.
    tool.set_active_channel({
        let (b_ch, _) = NamedRecordingChannel::new("signal");
        b_ch as Arc<dyn Channel>
    })
    .await;
    tool.set_active_recipient("B-signal-recipient").await;

    let kill_grant = serde_json::to_value(ApprovalGrant::for_resource_operation(
        "sessions_spawn",
        &format!("sessions_spawn:kill:{run_id}"),
        "test",
        None,
    ))
    .unwrap();
    let kill = tool
        .execute(json!({
            "action": "kill",
            "run_id": run_id,
            crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG: kill_grant,
        }))
        .await
        .unwrap();
    assert!(kill.success, "kill should succeed: {:?}", kill.error);

    // The awaited kill has completed notice delivery or refusal before returning.

    let on_wacli = wacli_sent.lock().await;
    let on_signal = signal_sent.lock().await;
    assert_eq!(on_wacli.len(), 1, "kill notice must route to A's own (wacli) channel");
    assert!(on_wacli[0].contains("killed"));
    assert!(
        on_signal.is_empty(),
        "kill notice must NOT leak onto signal (the racing message B's channel)"
    );
}

/// FIX-P0-37: spawning is a Medium-risk side effect. Under explicit
/// Supervised autonomy and with NO approval grant supplied, the gate must
/// deny the spawn outright — no run is registered and no announcement fires.
#[tokio::test]
async fn spawn_denied_without_grant_under_supervised() {
    let workspace = tempfile::tempdir().expect("test: isolated gate workspace");
    let probe = crate::providers::credential_probe::CredentialProbe::start().await;
    let task = json!({"task": "sessions_spawn: tell a joke in a child task"});
    let (control_channel, _) = RecordingChannel::new();
    let mut control = make_tool_with_security_and_spawn_config(
        Arc::new(control_channel),
        Arc::new(EchoProvider {
            response: "control completed".into(),
        }),
        Arc::new(SecurityPolicy {
            autonomy: crate::security::AutonomyLevel::Full,
            workspace_dir: workspace.path().to_path_buf(),
            ..SecurityPolicy::default()
        }),
        crate::config::SessionsSpawnConfig::default(),
    );
    control.workspace_dir = workspace.path().to_path_buf();
    control.provider_name = probe.custom_provider();
    control.model = crate::providers::credential_probe::PROBE_MODEL.to_owned();
    control.configured_providers =
        providers::ConfiguredProviders::default().with_providers([control.provider_name.as_str()]);
    let allowed = execute_enabled_admitted_spawn(&control, task.clone())
        .await
        .expect("the same task must reach the enabled spawn path without the supervised gate");
    assert!(allowed.success, "ungated control did not execute: {:?}", allowed.error);
    let runs = control.active_runs_arc();
    let run_id = runs
        .read()
        .await
        .first()
        .expect("test: control registered a child")
        .id
        .clone();
    assert_eq!(
        await_terminal_reason(&runs, &run_id).await,
        crate::providers::credential_probe::PROBE_REPLY
    );
    assert_eq!(probe.requests().len(), 1, "test: control reached the child provider");

    let (ch, sent) = RecordingChannel::new();
    let mut tool = make_tool_with_security_and_spawn_config(
        Arc::new(ch),
        Arc::new(EchoProvider {
            response: "should never run".into(),
        }),
        Arc::new(SecurityPolicy {
            autonomy: crate::security::AutonomyLevel::Supervised,
            workspace_dir: workspace.path().to_path_buf(),
            ..SecurityPolicy::default()
        }),
        crate::config::SessionsSpawnConfig::default(),
    );
    tool.workspace_dir = workspace.path().to_path_buf();
    tool.provider_name = probe.custom_provider();
    tool.model = crate::providers::credential_probe::PROBE_MODEL.to_owned();
    tool.configured_providers = providers::ConfiguredProviders::default().with_providers([tool.provider_name.as_str()]);
    tool.set_default_recipient(Some("test-recipient".to_string())).await;

    // No grant injected → the Medium-risk approval gate refuses the
    // dispatch under supervised autonomy (the prediction-free surface
    // publishes the tool; execution owns the approval, R28).
    let denied = execute_enabled_admitted_spawn(&tool, task)
        .await
        .expect_err("an unapproved side-effect tool must not execute");
    assert_eq!(
        denied.to_string(),
        "approval required but no approval resolver is available",
        "the unapproved spawn is refused at its approval gate"
    );

    // No run should have been registered.
    assert!(tool.active_runs_snapshot().await.is_empty());

    // Admission denial returns before spawning any child or notice work.
    assert_eq!(sent.lock().await.len(), 0);
    assert_eq!(
        probe.requests().len(),
        1,
        "gated turn must not contact the child provider"
    );
}

#[tokio::test]
async fn spawn_records_request_and_result_message_events() {
    const MAX_EVENT_PAGES: usize = 32;
    let tmp = tempfile::TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
    let (ch, _) = RecordingChannel::new();
    let tool = make_tool(
        Arc::new(ch),
        Arc::new(EchoProvider {
            response: "fabric result".into(),
        }),
    )
    .with_shared_memory(memory.clone());

    let result = execute_admitted_spawn(
        &tool,
        with_spawn_grant(json!({
            "task": "write through fabric",
            "_prx_scope_vouched": true,
            "_prx_scope": {
                "sender": "alice",
                "channel": "telegram",
                "chat_type": "direct",
                "chat_id": "chat-1",
                "topic_id": "topic-1",
                "source_message_event_id": "msg-1"
            }
        })),
    )
    .await
    .unwrap();
    assert!(result.success);

    let runs = tool.active_runs_snapshot().await;
    let run_id = &runs.first().expect("test: event fixture registered a run").id;
    wait_for_run_finished(&tool, run_id).await;

    let principal = |session_key: &str| MemoryPrincipal {
        require_owner_match: false,
        workspace_id: "/tmp".to_string(),
        agent_id: None,
        persona_id: None,
        session_key: Some(session_key.to_string()),
        channel: Some("telegram".to_string()),
        sender: Some("alice".to_string()),
        owner_id: None,
        legacy_session_key: None,
        agent_partition: None,
    };
    // Claims and provider audit events share the cursor stream. Read every
    // page before checking the turn's durable conversation projections.
    let read_all = |principal: MemoryPrincipal| {
        let memory = Arc::clone(&memory);
        async move {
            let mut events = Vec::new();
            let mut after_id = 0;
            for page_index in 0..MAX_EVENT_PAGES {
                let page = memory
                    .list_message_events_since(&principal, after_id, 10)
                    .await
                    .expect("test: read conversation event page");
                let Some(last) = page.last() else { break };
                assert!(last.id > after_id, "message-event cursor must advance");
                after_id = last.id;
                events.extend(page);
                assert!(
                    page_index + 1 < MAX_EVENT_PAGES,
                    "test: event stream exceeded fixture budget"
                );
            }
            events
        }
    };
    // The parent conversation keeps its own key; the spawned run records
    // under `spawn:<run_id>` and holds no row of the parent.
    let parent_events = read_all(principal("telegram:chat-1:alice")).await;
    let child_key = format!("spawn:{run_id}");
    let events = read_all(principal(&child_key)).await;
    // A parent reader also sees every workspace-visible row, the spawned
    // run's included, so the check is on the stored key itself.
    let misplaced: Vec<_> = parent_events
        .iter()
        .filter(|event| {
            event.source == "sessions_spawn" && event.session_key.as_deref() == Some("telegram:chat-1:alice")
        })
        .map(|event| (&event.event_type, &event.role))
        .collect();
    assert!(
        misplaced.is_empty(),
        "no spawned-run row lands under the parent key: {misplaced:?}"
    );
    assert!(
        parent_events
            .iter()
            .any(|event| event.source == "sessions_spawn" && event.session_key.as_deref() == Some(child_key.as_str())),
        "the parent reader sees the run's workspace rows under their own key"
    );

    let parent_event = parent_events
        .iter()
        .find(|event| event.role == "user" && event.source == "channel")
        .expect("admitted parent message event");
    let request_event = events
        .iter()
        .find(|event| event.role == "user" && event.source == "sessions_spawn")
        .expect("spawn request event");
    let result_event = events
        .iter()
        .find(|event| event.role == "event" && event.content.contains("fabric result"))
        .expect("spawn domain result event");
    assert_eq!(request_event.source, "sessions_spawn");
    assert_eq!(request_event.owner_id.as_deref(), Some("owner:/tmp:telegram:alice"));
    assert_eq!(request_event.content, "write through fabric");
    assert_eq!(result_event.source, "sessions_spawn");
    assert_eq!(result_event.owner_id.as_deref(), Some("owner:/tmp:telegram:alice"));
    assert_eq!(events.iter().filter(|event| event.role == "assistant").count(), 1);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "provider.final_outcome")
            .count(),
        1
    );
    let logical_terminal_key = format!(
        "turn:{}:final",
        request_event.run_id.as_deref().expect("spawn request run id")
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                event.event_type == "turn.finalized"
                    && event.idempotency_key.as_deref() == Some(logical_terminal_key.as_str())
            })
            .count(),
        1
    );
    let request_payload: serde_json::Value = serde_json::from_str(request_event.raw_payload_json.as_deref().unwrap())
        .expect("request payload should be json");
    assert_eq!(request_payload["topic_id"].as_str(), Some("topic-1"));
    assert_eq!(
        request_payload["source_message_event_id"].as_str(),
        Some(parent_event.event_id.as_str())
    );

    let memory_events = memory
        .list_memory_events_since(&principal(&child_key), 0, 20)
        .await
        .unwrap();
    let task_events = memory_events
        .iter()
        .filter(|event| event.subject_table == "tasks")
        .collect::<Vec<_>>();
    assert_eq!(
        task_events
            .iter()
            .map(|event| event.event_type.as_str())
            .collect::<Vec<_>>(),
        vec!["task.spawned", "task.completed"]
    );
    assert!(
        task_events
            .iter()
            .all(|event| event.subject_id == request_event.run_id.as_deref().unwrap())
    );
    let task_payload: serde_json::Value =
        serde_json::from_str(task_events[0].payload_json.as_deref().unwrap()).unwrap();
    assert_eq!(task_payload["topic_id"].as_str(), Some("topic-1"));
    assert_eq!(
        task_payload["source_message_event_id"].as_str(),
        Some(parent_event.event_id.as_str())
    );
}

/// A provider whose every call fails with an error carrying the D-053 probe
/// secret.
struct SecretFailingProvider;

#[async_trait::async_trait]
impl crate::providers::Provider for SecretFailingProvider {
    async fn chat_with_system(
        &self,
        _system: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        Err(anyhow!(
            "upstream rejected key {}",
            crate::agent::terminal::persistence_probe::PROBE_SECRET
        ))
    }

    async fn chat(
        &self,
        _request: crate::providers::ChatRequest<'_>,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<crate::providers::ChatResponse> {
        Err(anyhow!(
            "upstream rejected key {}",
            crate::agent::terminal::persistence_probe::PROBE_SECRET
        ))
    }
}

/// Spawn one task-mode run through the real `execute` path with the
/// memory in `tmp`, wait (bounded) until the run leaves `Running` — its
/// terminal commit and result events are written before the status flips —
/// and return the final status plus the recorded `turn.finalized` count.
async fn spawn_probe_run(
    tmp: &tempfile::TempDir,
    provider: Arc<dyn crate::providers::Provider>,
) -> (SubAgentStatus, usize) {
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).expect("test: open sqlite memory in tempdir"));
    let (ch, _) = RecordingChannel::new();
    let tool = make_tool(Arc::new(ch), provider).with_shared_memory(memory.clone());

    let result = execute_admitted_spawn(
        &tool,
        with_spawn_grant(json!({
            "task": "probe the persisted terminal",
            "_prx_scope_vouched": true,
            "_prx_scope": {
                "sender": "alice",
                "channel": "telegram",
                "chat_type": "direct",
                "chat_id": "chat-1",
                "topic_id": "topic-1",
                "source_message_event_id": "msg-1"
            }
        })),
    )
    .await
    .expect("test: spawn tool call");
    assert!(result.success, "{result:?}");
    let run_id = {
        let runs = tool.active_runs_snapshot().await;
        runs.first().expect("test: the spawned run is registered").id.clone()
    };
    let _ = await_terminal_reason(&tool.active_runs, &run_id).await;
    let status = tool
        .active_runs_snapshot()
        .await
        .into_iter()
        .find(|run| run.id == run_id)
        .expect("test: the finished run stays registered")
        .status;

    let events = memory
        .list_message_events_since(
            &MemoryPrincipal {
                require_owner_match: false,
                workspace_id: "/tmp".to_string(),
                agent_id: None,
                persona_id: None,
                session_key: Some(format!("spawn:{run_id}")),
                channel: Some("telegram".to_string()),
                sender: Some("alice".to_string()),
                owner_id: None,
                legacy_session_key: None,
                agent_partition: None,
            },
            0,
            50,
        )
        .await
        .expect("test: list message events");
    let logical_terminal_key = format!("turn:{run_id}:final");
    let finalized = events
        .iter()
        .filter(|event| {
            event.event_type == "turn.finalized"
                && event.idempotency_key.as_deref() == Some(logical_terminal_key.as_str())
        })
        .count();
    (status, finalized)
}

/// D-053 / REDACT-TURN probe: a task-mode `sessions_spawn` run whose provider
/// reply carries a secret goes through `finalize_turn` (Completed) and
/// `record_spawn_result_event`; this must fail before the REDACT-TURN commits.
#[tokio::test]
async fn spawn_persists_no_secret_from_a_reply() {
    use crate::agent::terminal::persistence_probe::{PROBE_SECRET, assert_nothing_under_persists_the_probe_secret};
    let tmp = tempfile::TempDir::new().expect("test: tempdir");
    let (status, finalized) = spawn_probe_run(
        &tmp,
        Arc::new(EchoProvider {
            response: format!("Here is the key {PROBE_SECRET} you asked for"),
        }),
    )
    .await;

    assert!(
        matches!(&status, SubAgentStatus::Completed(output) if output.contains(PROBE_SECRET)),
        "the run must complete with the provider's reply: {status:?}"
    );
    assert_eq!(finalized, 1, "the terminal commit must have been recorded");
    // `make_tool` hard-codes workspace_dir=/tmp (cost ledger lives there),
    // so only the tempdir holding the SQLite memory is scanned.
    assert_nothing_under_persists_the_probe_secret(tmp.path());
}

/// D-053 / REDACT-TURN probe: a task-mode `sessions_spawn` run whose provider
/// fails with an error carrying a secret goes through `finalize_turn` (Failed)
/// and `record_spawn_result_event`; this must fail before the REDACT-TURN commits.
#[tokio::test]
async fn spawn_persists_no_secret_from_a_provider_error() {
    use crate::agent::terminal::persistence_probe::assert_nothing_under_persists_the_probe_secret;
    let tmp = tempfile::TempDir::new().expect("test: tempdir");
    let (status, finalized) = spawn_probe_run(&tmp, Arc::new(SecretFailingProvider)).await;

    assert!(
        matches!(&status, SubAgentStatus::Failed(_)),
        "the run must fail with the provider error: {status:?}"
    );
    assert_eq!(finalized, 1, "the terminal commit must have been recorded");
    // `make_tool` hard-codes workspace_dir=/tmp (cost ledger lives there),
    // so only the tempdir holding the SQLite memory is scanned.
    assert_nothing_under_persists_the_probe_secret(tmp.path());
}

/// Process-mode startup failure (worker refuses before writing `turn.finalized`)
/// must both:
/// 1. Emit `child_started` and `child_failed` lifecycle hooks under the parent
///    turn's `HookIdentity`, and
/// 2. Transition the durable `child_sessions` row in SQLite from `running` to
///    terminal `failed` with `ended_at` set.
#[cfg(unix)]
#[tokio::test]
async fn process_mode_startup_failure_emits_child_hooks_and_marks_child_session_failed() -> anyhow::Result<()> {
    use sha2::{Digest as _, Sha256};
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::TempDir::new()?;
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;

    // Install workspace hooks logging `child_started` and `child_failed` envelopes.
    let hooks_log = tmp.path().join("hooks.jsonl");
    let hook_cmd = format!(
        "cat \"$PRX_HOOK_PAYLOAD_FILE\" >> '{}'; echo >> '{}'",
        hooks_log.display(),
        hooks_log.display()
    );
    let hooks_json = json!({
        "timeout_ms": 10_000,
        "hooks": {
            "child_started": [{"command": "sh", "args": ["-c", hook_cmd], "stdin_json": false}],
            "child_failed": [{"command": "sh", "args": ["-c", hook_cmd], "stdin_json": false}],
            "child_finished": [{"command": "sh", "args": ["-c", hook_cmd], "stdin_json": false}]
        }
    });
    std::fs::write(workspace.join("hooks.json"), hooks_json.to_string())?;
    let hooks_dir = tmp.path().join("hooks");
    std::fs::create_dir_all(&hooks_dir)?;
    let hook_manager = HookManager::new(workspace.clone()).allowing_workspace_hooks(hooks_dir);

    // Fake worker executable that reads stdin (manifest) and exits with a startup refusal
    // before any `turn.finalized` event is written.
    let worker_script = tmp.path().join("fake-worker.sh");
    let script_body = "#!/bin/sh\nIFS= read -r _manifest\nprintf '%s\\n' '{\"success\":false,\"output\":\"\",\"error\":\"config_changed: worker config fingerprint changed before admission\",\"cancelled\":false}'\nexit 1\n";
    std::fs::write(&worker_script, script_body)?;
    std::fs::set_permissions(&worker_script, std::fs::Permissions::from_mode(0o700))?;
    let script_sha = hex::encode(Sha256::digest(script_body.as_bytes()));

    let mut config = crate::config::Config::default();
    config.workspace_dir = workspace.clone();
    config.config_path = workspace.join("config.toml");
    config.memory.backend = "sqlite".to_owned();
    config.default_provider = Some("ollama".to_owned());
    config.default_model = Some("prx-local-model".to_owned());
    config.sessions_spawn.default_mode = "process".to_owned();
    config.sessions_spawn.process_memory_strategy = "shared_fabric".to_owned();
    config.save().await?;

    let memory = Arc::new(SqliteMemory::new(&workspace)?);
    let memory_dyn: Arc<dyn Memory> = Arc::clone(&memory) as Arc<dyn Memory>;
    let security = Arc::new(SecurityPolicy {
        autonomy: crate::security::AutonomyLevel::Full,
        workspace_dir: workspace.clone(),
        ..SecurityPolicy::default()
    });
    let (ch, _) = RecordingChannel::new();
    let tool = SessionsSpawnTool::new(
        Arc::new(ch),
        "ollama",
        "prx-local-model",
        0.7,
        security,
        workspace.clone(),
        crate::config::MultimodalConfig::default(),
        HashMap::new(),
        None,
        crate::providers::provider_runtime_options_from_config(&config),
        config.sessions_spawn.clone(),
    )
    .with_test_parent_provider(Arc::new(EchoProvider {
        response: "unused".into(),
    }))
    .with_hint_config(&config)
    .with_shared_memory(Arc::clone(&memory_dyn))
    .with_event_recording(crate::memory::MemoryEventRecording::default())
    .with_parent_hooks(Arc::new(hook_manager.clone()))
    .with_test_worker_executable(worker_script, script_sha, tmp.path().to_path_buf())?;

    let parent_identity = crate::hooks::HookIdentity::for_session_key("parent-session-1".to_owned(), "terminal")
        .with_manager(hook_manager.clone());
    let mut spawn_args = with_spawn_grant(with_scope(
        json!({"task": "process startup test", "mode": "process"}),
        "wacli",
        "chat-1",
    ));
    if let Some(scope) = spawn_args
        .get_mut("_prx_scope")
        .and_then(serde_json::Value::as_object_mut)
    {
        scope.insert("workspace_id".to_owned(), json!(workspace.to_string_lossy().as_ref()));
    }
    let spawn_result = crate::hooks::identity_scope(parent_identity, execute_admitted_spawn(&tool, spawn_args)).await?;
    assert!(
        spawn_result.success,
        "process spawn should launch: {:?}",
        spawn_result.error
    );

    let runs = tool.active_runs_arc();
    let (run_id, owner_id) = {
        let guard = runs.read().await;
        let run = guard.first().expect("spawned process run registered");
        (run.id.clone(), run.owner_id.clone().expect("process run has owner_id"))
    };
    let terminal_reason = await_terminal_reason(&runs, &run_id).await;
    assert!(
        terminal_reason.contains("config_changed") || terminal_reason.contains("worker_unverified_failure"),
        "expected startup refusal reason, got: {terminal_reason}"
    );

    // Wait for monitor to persist `worker.result.created` and transition `child_sessions`.
    let workspace_id = config.workspace_id().into_owned();
    let child_record = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let store = memory_dyn.child_session_store().expect("sqlite child store");
            let records = store.sessions(&workspace_id, &owner_id).expect("query child_sessions");
            if let Some(record) = records.into_iter().find(|r| r.runs.iter().any(|id| id == &run_id))
                && record.status != "running"
                && record.ended_at.is_some()
            {
                return record;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("child_sessions row must transition out of running on startup failure");
    assert_eq!(child_record.status, "failed");
    assert!(child_record.ended_at.is_some());

    // Flush queued hook deliveries and inspect both `child_started` and `child_failed`.
    hook_manager.drain_for_shutdown().await;
    let logged: Vec<serde_json::Value> = std::fs::read_to_string(&hooks_log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let started = logged
        .iter()
        .find(|entry| entry.get("event").and_then(serde_json::Value::as_str) == Some("child_started"))
        .expect("process child must emit child_started hook");
    assert_eq!(
        started["data"]["child_run"].as_str(),
        Some(run_id.as_str()),
        "child_started must carry child_run: {started}"
    );
    assert_eq!(
        started["data"]["mode"].as_str(),
        Some("sessions_spawn"),
        "child_started must carry mode: {started}"
    );
    let failed = logged
        .iter()
        .find(|entry| entry.get("event").and_then(serde_json::Value::as_str) == Some("child_failed"))
        .expect("process child startup failure must emit child_failed hook");
    assert_eq!(
        failed["data"]["child_run"].as_str(),
        Some(run_id.as_str()),
        "child_failed must carry child_run: {failed}"
    );
    assert_eq!(
        failed["data"]["status"].as_str(),
        Some("failed"),
        "child_failed must report failed status: {failed}"
    );
    Ok(())
}
