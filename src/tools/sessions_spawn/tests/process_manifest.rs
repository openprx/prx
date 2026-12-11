#![cfg(test)]

use super::*;

#[tokio::test]
async fn spawn_rejects_unknown_agent() -> anyhow::Result<()> {
    let workspace = tempfile::tempdir()?;
    let cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, CancellationToken::new())?;
    cleanup
        .run(Box::pin(async {
            let (ch, _) = RecordingChannel::new();
            let mut agents = HashMap::new();
            agents.insert("alpha".to_string(), make_agent_config(None));
            let provider: Arc<dyn Provider> = Arc::new(EchoProvider { response: "ok".into() });
            let mut config = crate::config::Config::default();
            config.tool_tiering.always_include.push("sessions_spawn".to_owned());
            config.workspace_dir = workspace.path().to_path_buf();
            config.config_path = workspace.path().join("config.toml");
            config.default_provider = Some("ollama".to_owned());
            config.default_model = Some("prx-local-model".to_owned());
            config.agents = agents.clone();
            config.providers.models.push(serde_json::from_value(json!({
                "provider": "ollama", "model": "prx-local-model", "operations": ["chat"],
                "native_tools": true
            }))?);
            config.cost.prices.insert(
                "ollama/prx-local-model".to_owned(),
                crate::config::schema::ModelPricing {
                    input: 1.0,
                    output: 1.0,
                    cache_write: 1.0,
                    cache_read: 1.0,
                },
            );
            config.save().await?;
            let generation = crate::config::new_shared(config).pin();
            let security = test_security();
            let memory: Arc<dyn Memory> = Arc::new(crate::memory::SqliteMemory::new(workspace.path())?);
            let tool = SessionsSpawnTool::new(
                Arc::new(ch),
                "ollama",
                "prx-local-model",
                0.7,
                Arc::clone(&security),
                std::path::PathBuf::from("/tmp"),
                crate::config::MultimodalConfig::default(),
                agents,
                None,
                crate::providers::ProviderRuntimeOptions::default(),
                crate::config::SessionsSpawnConfig::default(),
            )
            .with_test_parent_provider(Arc::clone(&provider));
            let tools_handle = tool.tools_handle();
            let registry: Arc<Vec<Box<dyn Tool>>> = Arc::new(vec![Box::new(tool)]);
            assert!(tools_handle.set(&registry));
            assert_eq!(generation.effective.agents.len(), 1);
            assert!(generation.effective.agents.contains_key("alpha"));
            assert!(!generation.effective.agents.contains_key("missing"));
            let result = crate::chat::binding::tests::dispatch_unknown_agent_fixture(
                crate::runtime::turn_publication::TurnPublication {
                    generation,
                    registry,
                    mcp_tool: None,
                    security,
                    observer: Arc::new(NoopObserver),
                    hooks: Arc::new(HookManager::new(workspace.path().to_path_buf())),
                    memory,
                    plugin_generation: 0,
                },
                provider,
                with_spawn_grant(json!({"task": "hello", "agent": "missing"})),
            )
            .await?;
            assert!(!result.success);
            assert!(result.error.unwrap_or_default().contains("Unknown agent"));
            Ok(())
        }))
        .await
}

#[tokio::test]
async fn spawn_agent_uses_identity_prompt() {
    let ws = tempfile::TempDir::new().unwrap();
    let identity_dir = ws.path().join("identities/alpha");
    std::fs::create_dir_all(&identity_dir).unwrap();
    std::fs::write(identity_dir.join("SOUL.md"), "Identity Soul").unwrap();

    let mut agents = HashMap::new();
    let mut agent = make_agent_config(Some("identities/alpha".to_string()));
    agent.system_prompt = Some("Explicit role instruction sentinel".to_string());
    agents.insert("alpha".to_string(), agent);

    let (ch, sent) = RecordingChannel::new();
    let tool = SessionsSpawnTool::new(
        Arc::new(ch),
        "ollama",
        "prx-local-model",
        0.7,
        test_security(),
        ws.path().to_path_buf(),
        crate::config::MultimodalConfig::default(),
        agents,
        None,
        crate::providers::ProviderRuntimeOptions::default(),
        crate::config::SessionsSpawnConfig::default(),
    )
    .with_test_parent_provider(Arc::new(EchoSystemProvider));
    tool.set_default_recipient(Some("test-recipient".to_string())).await;

    let result = execute_admitted_spawn(&tool, with_spawn_grant(json!({"task": "t", "agent": "alpha"})))
        .await
        .unwrap();
    assert!(result.success);

    // Admission, accounting and notification delivery need not finish within
    // one scheduler delay. Observe both terminal state and the announcement.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let announced = !sent.lock().await.is_empty();
            let terminal = tool
                .active_runs_snapshot()
                .await
                .iter()
                .any(|run| matches!(&run.status, SubAgentStatus::Completed(_) | SubAgentStatus::Failed(_)));
            if announced && terminal {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("admitted identity child should terminate and announce");
    let messages = sent.lock().await;
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("completed:"), "{}", messages[0]);
    assert!(!messages[0].contains("Identity Soul"), "{}", messages[0]);
    drop(messages);

    let runs = tool.active_runs_snapshot().await;
    let run = runs.first().expect("spawned run should be retained");
    let SubAgentStatus::Completed(full_output) = &run.status else {
        panic!("spawned run should be completed");
    };
    assert!(full_output.contains("### SOUL.md"));
    assert!(full_output.contains("Identity Soul"));
    assert!(full_output.contains("Explicit role instruction sentinel"));
}

#[test]
fn process_mode_task_arg_is_not_json_encoded() {
    let manifest = WorkerManifest {
        seed_history: Vec::new(),
        parent_capability: Some("capability".to_string()),
        ordinary_source: None,
        operator_source: None,
        run_id: "run".to_string(),
        task: "say \"hello\"".to_string(),
        provider_name: "provider".to_string(),
        model: "model".to_string(),
        route_hint: None,
        route_source_provider: None,
        route_credential: None,
        route_uses_root_connection: false,
        direct_uses_root_connection: false,
        temperature: 0.7,
        temperature_override: None,
        config_dir: std::path::PathBuf::from("/tmp/openprx"),
        config_generation: "0".repeat(64),
        runtime_config_generation_id: None,
        runtime_config_source_revision: None,
        workspace_dir: std::path::PathBuf::from("/tmp/ws"),
        workspace_id: None,
        memory_db_path: std::path::PathBuf::from("/tmp/ws/brain.db"),
        memory_workspace_id: Some("/tmp/ws".to_string()),
        memory_strategy: Some("shared_fabric".to_string()),
        memory_backend: "sqlite".to_string(),
        shared_memory_db_path: Some(std::path::PathBuf::from("/tmp/ws/memory/brain.db")),
        worker_memory_db_path: Some(std::path::PathBuf::from("/tmp/worker/brain.db")),
        agent_id: Some("agent-a".to_string()),
        persona_id: None,
        memory_event_recording: MemoryEventRecording::default(),
        allowed_tools: vec!["shell".to_string()],
        channel_excluded_tools: Vec::new(),
        direct_tools: None,
        system_prompt: None,
        skills_selection: None,
        identity_dir: None,
        scope_sender: None,
        scope_channel: None,
        scope_chat_type: None,
        scope_chat_id: None,
        owner_id: None,
        owner_isolated: false,
        topic_id: None,
        parent_task_id: None,
        source_message_event_id: None,
        workflow_id: None,
        workflow_step_id: None,
        serving_agent: None,
        spawn_depth: 0,
        session_scope_key: "sessions_spawn:global".to_string(),
        parent_run_id: None,
        root_run_id: None,
        inherited_provenance: None,
        session_addr: None,
        compaction_config: None,
        approval_relay: false,
        call_context: None,
    };

    let args = build_session_worker_cli_args(&manifest).unwrap();
    assert!(
        args.iter().any(|arg| arg == "--config-dir"),
        "process worker must receive the resolved parent config directory"
    );
    let task_index = args.iter().position(|arg| arg == "--task").unwrap();
    assert_eq!(args[task_index + 1], manifest.task);
}

#[test]
fn process_mode_manifest_uses_parent_workspace_memory_db() {
    let workspace = std::path::Path::new("/tmp/openprx-workspace");
    assert_eq!(
        shared_worker_memory_db_path(workspace),
        workspace.join("memory").join("brain.db")
    );
    assert_eq!(
        private_worker_memory_db_path(std::path::Path::new("/tmp/openprx-worker")),
        std::path::Path::new("/tmp/openprx-worker").join("brain.db")
    );
}

#[test]
fn process_memory_strategy_is_explicitly_validated() {
    assert_eq!(normalize_process_memory_strategy("").unwrap(), "shared_fabric");
    assert_eq!(
        normalize_process_memory_strategy("shared_fabric").unwrap(),
        "shared_fabric"
    );
    assert_eq!(
        normalize_process_memory_strategy("isolated_private").unwrap(),
        "isolated_private"
    );
    let hybrid = normalize_process_memory_strategy("hybrid").unwrap_err().to_string();
    assert!(hybrid.contains("production merge consumer"));
    assert!(hybrid.contains("merge/reject/ack/cleanup protocol"));
    assert!(normalize_process_memory_strategy("worker-only").is_err());
}

#[tokio::test]
async fn hybrid_process_spawn_is_rejected_before_events_or_registry_side_effects() {
    let tmp = tempfile::TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
    let mut spawn_config = crate::config::SessionsSpawnConfig::default();
    spawn_config.process_memory_strategy = "hybrid".to_string();
    let (channel, _) = RecordingChannel::new();
    let tool = make_tool_with_spawn_config(
        Arc::new(channel),
        Arc::new(EchoProvider { response: "ok".into() }),
        spawn_config,
    )
    .with_shared_memory(memory.clone());

    let mut config = preconstruction_parent_config(&tool, tmp.path());
    config.sessions_spawn.process_memory_strategy = "hybrid".to_string();
    let runs = tool.active_runs_arc();
    let error = dispatch_preconstruction_parent(
        tool,
        config,
        Arc::clone(&memory),
        json!({"task": "must not start", "mode": "process"}),
    )
    .await
    .unwrap_err()
    .root_cause()
    .to_string();

    assert_eq!(error, crate::config::HYBRID_PROCESS_MEMORY_UNAVAILABLE);
    assert!(runs.read().await.is_empty());
    let events = memory
        .list_memory_events_since(
            &MemoryPrincipal {
                require_owner_match: false,
                workspace_id: "/tmp".to_string(),
                agent_id: None,
                persona_id: None,
                session_key: Some("sessions_spawn:global".to_string()),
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
    assert!(events.is_empty(), "hybrid rejection must not record spawn events");
}

#[test]
fn spawn_event_scope_is_derived_from_runtime_envelope() {
    let scope = SpawnScope {
        sender: "alice".to_string(),
        channel: "telegram".to_string(),
        chat_type: "direct".to_string(),
        chat_id: "chat-1".to_string(),
        owner_id: None,
        owner_isolated: false,
        topic_id: Some("topic-a".to_string()),
        parent_task_id: Some("parent-task".to_string()),
        source_message_event_id: Some("msg-a".to_string()),
        config_generation_id: Some(17),
        config_source_revision: Some("revision-17".to_string()),
    };
    let event_scope = spawn_event_scope(
        "/tmp/ws",
        "run-child",
        "telegram:chat-1:alice",
        Some("run-parent"),
        Some("agent-a"),
        Some(&scope),
    );

    assert_eq!(event_scope.source, "sessions_spawn");
    assert_eq!(event_scope.config_generation_id, Some(17));
    assert_eq!(event_scope.config_source_revision.as_deref(), Some("revision-17"));
    assert_eq!(event_scope.channel.as_deref(), Some("telegram"));
    assert_eq!(event_scope.session_key.as_deref(), Some("telegram:chat-1:alice"));
    assert_eq!(event_scope.run_id.as_deref(), Some("run-child"));
    assert_eq!(event_scope.parent_run_id.as_deref(), Some("run-parent"));
    assert_eq!(event_scope.agent_id.as_deref(), Some("agent-a"));
    assert_eq!(event_scope.sender.as_deref(), Some("alice"));
    assert_eq!(event_scope.recipient.as_deref(), Some("chat-1"));
    assert_eq!(event_scope.owner_id.as_deref(), Some("owner:/tmp/ws:telegram:alice"));
    let lineage = spawn_lineage(&event_scope, None, Some(&scope));
    assert_eq!(lineage.owner_id.as_deref(), Some("owner:/tmp/ws:telegram:alice"));
    assert_eq!(lineage.topic_id.as_deref(), Some("topic-a"));
    assert_eq!(lineage.parent_task_id.as_deref(), Some("parent-task"));
    assert_eq!(lineage.source_message_event_id.as_deref(), Some("msg-a"));
}

#[cfg(unix)]
#[tokio::test]
async fn process_mode_cross_provider_hint_route_seals_resolved_route_credential() -> anyhow::Result<()> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir()?;
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;

    let captured_manifest_path = tmp.path().join("captured-manifest.json");
    let worker_script = tmp.path().join("capture-manifest-worker.sh");
    let script_body = format!(
        "#!/bin/sh\nIFS= read -r line\ndir=$(printf '%s' \"$line\" | sed -n 's/.*\"directory\":\"\\([^\"]*\\)\".*/\\1/p')\nif [ -n \"$dir\" ] && [ -f \"$dir/manifest.json\" ]; then\n  cp \"$dir/manifest.json\" '{path}'\nelse\n  printf '%s' \"$line\" > '{path}'\nfi\nprintf '%s\\n' '{{\"success\":false,\"output\":\"\",\"error\":\"captured_manifest\",\"cancelled\":false}}'\nexit 1\n",
        path = captured_manifest_path.display()
    );
    std::fs::write(&worker_script, &script_body)?;
    std::fs::set_permissions(&worker_script, std::fs::Permissions::from_mode(0o700))?;
    let script_sha = hex::encode(Sha256::digest(script_body.as_bytes()));

    let route_provider = "custom:http://127.0.0.1:9/v1";
    let route_model = "remote-route-chat";
    let mut config = crate::config::Config::default();
    config.workspace_dir = workspace.clone();
    config.config_path = workspace.join("config.toml");
    config.secrets.encrypt = false;
    config.memory.backend = "sqlite".to_owned();
    config.default_provider = Some("ollama".to_owned());
    config.default_model = Some("prx-local-model".to_owned());
    config.sessions_spawn.default_mode = "process".to_owned();
    config.sessions_spawn.process_memory_strategy = "shared_fabric".to_owned();

    let profile = crate::config::manage::credentials::CredentialReferences::for_config(&config)?.set(
        route_provider,
        "d03-cross-provider",
        "PRX-D03-ROUTE-KEY",
    )?;
    config.model_routes.push(crate::config::ModelRouteConfig {
        settings: Default::default(),
        hint: "remote-d03".to_owned(),
        provider: route_provider.to_owned(),
        model: route_model.to_owned(),
        api_key: None,
        credential_ref: Some(profile.id.clone()),
    });
    config.providers.models.push(serde_json::from_value(json!({
        "provider": "ollama",
        "model": "prx-local-model",
        "operations": ["chat"],
        "native_tools": true
    }))?);
    config.providers.models.push(serde_json::from_value(json!({
        "provider": route_provider,
        "model": route_model,
        "operations": ["chat"],
        "native_tools": true
    }))?);
    config.cost.prices.insert(
        format!("{route_provider}/{route_model}"),
        crate::config::schema::ModelPricing {
            input: 1.0,
            output: 1.0,
            cache_write: 1.0,
            cache_read: 1.0,
        },
    );
    config.save().await?;

    let catalog = providers::selection::catalog_for(&config);
    let configured = providers::ConfiguredProviders::from_config(&config);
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
    .with_model_catalog(catalog.clone())
    .with_configured_providers(&configured)
    .with_shared_memory(Arc::clone(&memory_dyn))
    .with_event_recording(crate::memory::MemoryEventRecording::default())
    .with_test_worker_executable(worker_script, script_sha, tmp.path().to_path_buf())?;

    let mut spawn_args = with_spawn_grant(with_scope(
        json!({
            "task": "run cross-provider route in process mode",
            "mode": "process",
            "model": "hint:remote-d03"
        }),
        "wacli",
        "chat-d03",
    ));
    if let Some(scope) = spawn_args
        .get_mut("_prx_scope")
        .and_then(serde_json::Value::as_object_mut)
    {
        scope.insert("workspace_id".to_owned(), json!(workspace.to_string_lossy().as_ref()));
    }

    let spawn_result = execute_admitted_spawn(&tool, spawn_args).await?;
    assert!(
        spawn_result.success,
        "process spawn with cross-provider hint route should launch: {:?}",
        spawn_result.error
    );

    let runs = tool.active_runs_arc();
    let run_id = runs.read().await.first().expect("spawned process run").id.clone();
    let _ = await_terminal_reason(&runs, &run_id).await;

    let raw_manifest = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(content) = tokio::fs::read_to_string(&captured_manifest_path).await
                && !content.trim().is_empty()
            {
                return content;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("fake worker must receive signed manifest on stdin");

    let manifest: WorkerManifest = serde_json::from_str(&raw_manifest)?;
    let ordinary_source = manifest
        .ordinary_source
        .as_ref()
        .expect("ordinary process manifest must carry ordinary_source");
    let expected_cred = providers::credentials::CredentialRef::Profile { id: profile.id.clone() };
    assert_eq!(manifest.route_hint.as_deref(), Some("remote-d03"));
    assert_eq!(manifest.route_credential.as_ref(), Some(&expected_cred));
    assert_eq!(ordinary_source.provider_selection.credential, expected_cred);

    // Verify the exact worker-side invariant from `ordinary_source::restore`:
    let selection = &ordinary_source.provider_selection;
    let resolved = providers::selection::check_with(
        &config,
        &catalog,
        &selection.provider,
        &selection.model,
        selection.credential.clone(),
        &providers::catalog::Requirement::chat(),
        providers::catalog::UnknownPolicy::Invocation,
    )?;
    let route = providers::selection::route_target(&catalog, &selection.provider, &selection.model)?;
    assert_eq!(
        providers::ProviderId::of(resolved.provider_label()),
        providers::ProviderId::of(&manifest.provider_name)
    );
    assert_eq!(resolved.model(), manifest.model);
    assert_eq!(resolved.credential().reference(), &selection.credential);
    assert_eq!(route.map(|r| r.hint.as_str()), manifest.route_hint.as_deref());
    assert_eq!(
        manifest.route_credential.as_ref(),
        route.map(|_| resolved.credential().reference())
    );

    let _ = crate::config::manage::credentials::CredentialReferences::for_config(&config)?.remove(&profile.id);
    Ok(())
}

#[tokio::test]
async fn spawn_rejects_disabled_agent_and_omits_it_from_available_list() -> anyhow::Result<()> {
    let workspace = tempfile::tempdir()?;
    let cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, CancellationToken::new())?;
    cleanup
        .run(Box::pin(async {
            let (ch, _) = RecordingChannel::new();
            let mut agents = HashMap::new();
            agents.insert("alpha".to_string(), make_agent_config(None));
            let mut retired = make_agent_config(None);
            retired.enabled = false;
            agents.insert("retired".to_string(), retired);

            let provider: Arc<dyn Provider> = Arc::new(EchoProvider { response: "ok".into() });
            let mut config = crate::config::Config::default();
            config.tool_tiering.always_include.push("sessions_spawn".to_owned());
            config.workspace_dir = workspace.path().to_path_buf();
            config.config_path = workspace.path().join("config.toml");
            config.default_provider = Some("ollama".to_owned());
            config.default_model = Some("prx-local-model".to_owned());
            config.agents = agents.clone();
            config.providers.models.push(serde_json::from_value(json!({
                "provider": "ollama", "model": "prx-local-model", "operations": ["chat"],
                "native_tools": true
            }))?);
            config.cost.prices.insert(
                "ollama/prx-local-model".to_owned(),
                crate::config::schema::ModelPricing {
                    input: 1.0,
                    output: 1.0,
                    cache_write: 1.0,
                    cache_read: 1.0,
                },
            );
            config.save().await?;

            let generation = crate::config::new_shared(config).pin();
            let security = test_security();
            let memory: Arc<dyn Memory> = Arc::new(crate::memory::SqliteMemory::new(workspace.path())?);
            let tool = SessionsSpawnTool::new(
                Arc::new(ch),
                "ollama",
                "prx-local-model",
                0.7,
                Arc::clone(&security),
                workspace.path().to_path_buf(),
                crate::config::MultimodalConfig::default(),
                agents,
                None,
                crate::providers::ProviderRuntimeOptions::default(),
                crate::config::SessionsSpawnConfig::default(),
            )
            .with_test_parent_provider(Arc::clone(&provider));
            let runs = tool.active_runs_arc();
            let tools_handle = tool.tools_handle();
            let registry: Arc<Vec<Box<dyn Tool>>> = Arc::new(vec![Box::new(tool)]);
            assert!(tools_handle.set(&registry));

            let disabled_result = crate::chat::binding::tests::dispatch_unknown_agent_fixture(
                crate::runtime::turn_publication::TurnPublication {
                    generation: Arc::clone(&generation),
                    registry: Arc::clone(&registry),
                    mcp_tool: None,
                    security: Arc::clone(&security),
                    observer: Arc::new(NoopObserver),
                    hooks: Arc::new(HookManager::new(workspace.path().to_path_buf())),
                    memory: Arc::clone(&memory),
                    plugin_generation: 0,
                },
                Arc::clone(&provider),
                with_spawn_grant(json!({"task": "hello", "agent": "retired"})),
            )
            .await?;
            assert!(!disabled_result.success);
            let disabled_err = disabled_result.error.unwrap_or_default();
            assert!(
                disabled_err.contains("Agent 'retired' is disabled."),
                "unexpected disabled-agent error: {disabled_err}"
            );
            assert!(
                runs.read().await.is_empty(),
                "disabled agent rejection must happen before registering any run"
            );

            let unknown_result = crate::chat::binding::tests::dispatch_unknown_agent_fixture(
                crate::runtime::turn_publication::TurnPublication {
                    generation,
                    registry,
                    mcp_tool: None,
                    security,
                    observer: Arc::new(NoopObserver),
                    hooks: Arc::new(HookManager::new(workspace.path().to_path_buf())),
                    memory,
                    plugin_generation: 0,
                },
                provider,
                with_spawn_grant(json!({"task": "hello", "agent": "missing"})),
            )
            .await?;
            assert!(!unknown_result.success);
            let unknown_err = unknown_result.error.unwrap_or_default();
            assert!(unknown_err.contains("alpha"), "{unknown_err}");
            assert!(!unknown_err.contains("retired"), "{unknown_err}");
            Ok(())
        }))
        .await
}
