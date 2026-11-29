use super::*;

struct ScriptProvider {
    model: Arc<Mutex<Option<String>>>,
    system: Arc<Mutex<Option<String>>>,
    users: Arc<Mutex<Vec<String>>>,
    history: Mutex<Vec<ChatMessage>>,
}

impl ScriptProvider {
    fn new() -> (
        Arc<Self>,
        Arc<Mutex<Option<String>>>,
        Arc<Mutex<Option<String>>>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let model = Arc::new(Mutex::new(None));
        let system = Arc::new(Mutex::new(None));
        let users = Arc::new(Mutex::new(Vec::new()));
        let provider = Arc::new(Self {
            model: Arc::clone(&model),
            system: Arc::clone(&system),
            users: Arc::clone(&users),
            history: Mutex::new(Vec::new()),
        });
        (provider, model, system, users)
    }

    fn remember(&self, messages: &[ChatMessage], model: &str) {
        *self.history.lock() = messages.to_vec();
        *self.model.lock() = Some(model.to_string());
        *self.system.lock() = messages
            .iter()
            .find(|message| message.role == "system")
            .map(|message| message.content.clone());
        if let Some(user) = messages.iter().rev().find(|message| message.role == "user") {
            self.users.lock().push(user.content.clone());
        }
    }
}

#[async_trait::async_trait]
impl Provider for ScriptProvider {
    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        *self.model.lock() = Some(model.to_string());
        *self.system.lock() = system_prompt.map(str::to_string);
        self.users.lock().push(message.to_string());
        Ok(scripted_reply(message))
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        self.remember(messages, model);
        let user = messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.content.as_str())
            .unwrap_or("");
        Ok(scripted_reply(user))
    }

    fn capabilities(&self) -> crate::providers::ProviderCapabilities {
        crate::providers::ProviderCapabilities {
            vision: true,
            ..crate::providers::ProviderCapabilities::default()
        }
    }
}

fn scripted_reply(user: &str) -> String {
    // Recall prepends quoted history and the runtime appends the date and
    // time line (018613e10); this fixture answers the live turn between them.
    let input = user
        .rfind("\n\n[Current date and time: ")
        .map_or(user, |start| &user[..start]);
    let live_turn = input.lines().last().unwrap_or(input).trim();
    if live_turn == "turn-one" {
        "reply-one".to_string()
    } else if live_turn == "turn-two" {
        "reply-two".to_string()
    } else if live_turn == "turn-three" {
        "reply-three".to_string()
    } else if user.contains("CANARY-7f3a") {
        "reply-canary-9c2e".to_string()
    } else {
        "alpha beta gamma delta".to_string()
    }
}

async fn drive_until(host: &mut Host, needle: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut saw_text = false;
    let mut saw_done = false;
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline && !(saw_text && saw_done) {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(frame) = tokio::time::timeout(remain, host.recv()).await else {
            break;
        };
        seen.push(frame.clone());
        let method = frame["method"].as_str().unwrap_or("");
        if method == "reply.text" && frame["params"]["text"].as_str().unwrap_or("").contains(needle) {
            saw_text = true;
        }
        if method == "reply.surface" && frame["params"]["fallback_text"].as_str().unwrap_or("").contains(needle) {
            saw_text = true;
        }
        if method == "turn.status" && frame["params"]["state"].as_str() == Some("done") {
            saw_done = true;
        }
        if !method.is_empty() {
            ack(host, &frame).await;
        }
    }
    assert!(
        saw_text && saw_done,
        "turn did not finish with {needle}: {seen:?}; logs: {}",
        recent_logs()
    );
}

/// Read until the socket is quiet so the turn guard can drop before the next message.
async fn settle(host: &mut Host) {
    loop {
        let Ok(frame) = tokio::time::timeout(Duration::from_millis(400), host.recv()).await else {
            return;
        };
        if frame.get("method").is_some() {
            ack(host, &frame).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_slots_run_together_and_both_are_freed() {
    let (provider, hits, _texts, release, mut entered) = HoldProvider::new();
    let (_dir, _channel, _memory, mut host) = boot(
        |_| RamfluxConfig {
            max_in_flight_per_conversation: 2,
            ..RamfluxConfig::default()
        },
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(3, "conv-1", "m1", "first", 1)).await;
    host.send(&inbound_message(4, "conv-1", "m2", "second", 2)).await;
    wait_hits(&mut host, &hits, 2, &mut entered).await;
    release.send(true).expect("test: release");
    let mut done = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while done < 2 && tokio::time::Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(frame) = tokio::time::timeout(remain, host.recv()).await else {
            break;
        };
        if frame["method"].as_str() == Some("turn.status") && frame["params"]["state"].as_str() == Some("done") {
            done += 1;
        }
        if frame.get("method").is_some() {
            ack(&mut host, &frame).await;
        }
    }
    assert_eq!(done, 2, "both slots did not finish");
    host.send(&inbound_message(5, "conv-1", "m3", "third", 3)).await;
    drive_until(&mut host, "held-reply").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_33rd_message_is_queue_full() {
    let (_dir, _channel, _memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        Arc::new(WordsProvider),
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    for n in 1_u64..=32 {
        let id = 10 + i64::try_from(n).unwrap_or(0);
        host.send(&inbound_message(id, "conv-1", &format!("m{n}"), "queued", n))
            .await;
        let response = recv_id(&mut host, id, false).await;
        assert_eq!(response["result"]["ok"], true, "message {n} was refused: {response}");
    }
    host.send(&inbound_message(43, "conv-1", "m33", "overflow", 33)).await;
    let refused = recv_id(&mut host, 43, false).await;
    assert_eq!(refused["error"]["code"], -32005, "{refused}");
    let message = refused["error"]["message"].as_str().unwrap_or("");
    assert!(message.contains("queue_full depth="), "{refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn surface_actions_queue_preserve_values_and_erase_by_the_host_message_id() {
    let (provider, hits, texts, release, mut entered) = HoldProvider::new();
    let (_dir, channel, memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(3, "conv-1", "m-open", "hold-open", 1)).await;
    wait_hits(&mut host, &hits, 1, &mut entered).await;
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "inbound.surface_action",
        "params": {
            "conversation_id": "conv-1",
            "sender": sender(),
            "surface_id": "surface-1",
            "version": 1,
            "surface_hash": "abc",
            "action_id": "act",
            "values": {"choice":"open-action-independent-value-over-thirty-bytes"},
            "args_hash": "def",
            "message_id": "m-open"
        }
    }))
    .await;
    let accepted = recv_id(&mut host, 4, true).await;
    assert_eq!(accepted["result"]["ok"], true);
    assert_eq!(hits.load(Ordering::SeqCst), 1, "open action started a turn");
    release.send(true).expect("test: release");
    drive_until(&mut host, "held-reply").await;
    settle(&mut host).await;
    for rpc_id in [5_i64, 6] {
        host.send(&json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "method": "inbound.surface_action",
            "params": {
                "conversation_id": "conv-1",
                "sender": sender(),
                "surface_id": "surface-1",
                "version": 1,
                "surface_hash": "abc",
                "action_id": "act",
                "values": {"choice":"closed-action-secret-value-over-thirty-bytes"},
                "args_hash": "def",
                "message_id": "m-closed"
            }
        }))
        .await;
        result_and_reply(&mut host, rpc_id, "held-reply").await;
        settle(&mut host).await;
    }
    let scoped = RichChannel::memory_for_turn(channel.as_ref(), Arc::clone(&memory) as Arc<dyn Memory>, "conv-1");
    let stored = scoped.list(None, None).await.expect("test: stored");
    let action_keys: Vec<&str> = stored
        .iter()
        .filter(|entry| entry.key.starts_with("ramflux_alice_m-closed:act:"))
        .map(|entry| entry.key.as_str())
        .collect();
    assert_eq!(
        action_keys.len(),
        2,
        "keys: {:?}",
        stored.iter().map(|entry| &entry.key).collect::<Vec<_>>()
    );
    assert_ne!(action_keys[0], action_keys[1]);
    assert!(
        texts
            .lock()
            .iter()
            .any(|text| text.contains("m-open") && text.contains("surface_action")),
        "queued action was lost: {:?}",
        texts.lock()
    );
    assert!(
        texts
            .lock()
            .iter()
            .any(|text| text.contains("m-closed") && text.contains("closed-action-secret-value-over-thirty-bytes"))
    );
    let before = hits.load(Ordering::SeqCst);
    host.send(&json!({"jsonrpc":"2.0","id":7,"method":"inbound.message_deleted","params":{"conversation_id":"conv-1","message_id":"m-closed","deleted_by":sender(),"timestamp_ms":3}})).await;
    assert_eq!(recv_id(&mut host, 7, true).await["result"]["erased"], true);
    assert!(
        !scoped
            .list(None, None)
            .await
            .expect("test: erased")
            .iter()
            .any(|entry| entry.key.contains("m-closed:act:")
                || entry.content.contains("closed-action-secret-value-over-thirty-bytes"))
    );
    host.send(&json!({"jsonrpc":"2.0","id":8,"method":"inbound.surface_action","params":{"conversation_id":"conv-1","sender":sender(),"surface_id":"surface-1","version":1,"surface_hash":"abc","action_id":"act","values":{"choice":"closed-action-secret-value-over-thirty-bytes"},"args_hash":"def","message_id":"m-closed"}})).await;
    assert_eq!(recv_id(&mut host, 8, true).await["result"]["ok"], true);
    settle(&mut host).await;
    assert_eq!(hits.load(Ordering::SeqCst), before, "deleted action replay executed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_events_emit_monotonic_versions_and_turn_status() {
    let (provider, hits, _texts, release, mut entered) = HoldProvider::new();
    let (_dir, _channel, _memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(3, "conv-1", "m-task", "hold-task", 1)).await;
    wait_hits(&mut host, &hits, 1, &mut entered).await;
    let mut versions = Vec::new();
    let mut states = Vec::new();
    let mut task_states = Vec::new();
    for (rpc_id, kind) in [(4_i64, "start"), (5, "accept"), (6, "resolve")] {
        host.send(&json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "method": "inbound.task_event",
            "params": {
                "conversation_id": "conv-1",
                "sender": sender(),
                "task_id": "task-1",
                "version": 1,
                "kind": kind,
                "body": {}
            }
        }))
        .await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut saw_result = false;
        while tokio::time::Instant::now() < deadline && !saw_result {
            let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
            let Ok(frame) = tokio::time::timeout(remain, host.recv()).await else {
                break;
            };
            if frame["method"] == "reply.task_update" && frame["params"]["task_id"] == "task-1" {
                task_states.push(frame["params"]["state"].clone());
            }
            note_task(&frame, &mut versions, &mut states);
            if frame.get("id").and_then(Value::as_i64) == Some(rpc_id) {
                saw_result = true;
            }
            if frame.get("method").is_some() {
                ack(&mut host, &frame).await;
            }
        }
        assert!(saw_result, "task event {kind} was not accepted");
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && versions.len() < 3 {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(frame) = tokio::time::timeout(remain, host.recv()).await else {
            break;
        };
        if frame["method"] == "reply.task_update" && frame["params"]["task_id"] == "task-1" {
            task_states.push(frame["params"]["state"].clone());
        }
        note_task(&frame, &mut versions, &mut states);
        if frame.get("method").is_some() {
            ack(&mut host, &frame).await;
        }
    }
    assert_eq!(versions, vec![1, 2, 3], "versions {versions:?} states {states:?}");
    assert_eq!(task_states, vec![json!("running"), json!("running"), json!("done")]);
    // The runtime emitted these before the provider entered its wait. Host
    // intent must not fabricate a tool transition for this tool-free turn.
    assert!(!states.contains(&"tool_running".to_string()), "{states:?}");
    release.send(true).expect("test: release");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_and_text_attachments_reach_the_provider() {
    let (provider, _model, _system, users) = ScriptProvider::new();
    let image = b"\x89PNG-canary";
    let text = b"attachment-body-text";
    let image_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, image);
    let text_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, text);
    let (_dir, _channel, _memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "inbound.message",
        "params": {
            "conversation_id": "conv-1",
            "message_id": "m-file",
            "sender": sender(),
            "chat": {"conversation_id": "conv-1", "kind": "dm", "member_count": 2, "mentioned": false},
            "text": "see the files",
            "attachments": [
                {"object_id": "obj-img", "mime": "image/png", "size": image.len(), "name": "pic.png", "sha256": "abc"},
                {"object_id": "obj-txt", "mime": "text/plain", "size": text.len(), "name": "notes.txt", "sha256": "def"}
            ],
            "timestamp_ms": 1
        }
    }))
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut saw_text = false;
    let mut saw_done = false;
    while tokio::time::Instant::now() < deadline && !(saw_text && saw_done) {
        let frame = host.recv().await;
        let method = frame["method"].as_str().unwrap_or("");
        if method == "attachment.fetch" {
            let object = frame["params"]["object_id"].as_str().unwrap_or("");
            let (bytes_b64, mime) = match object {
                "obj-img" => (image_b64.as_str(), "image/png"),
                "obj-txt" => (text_b64.as_str(), "text/plain"),
                other => panic!("unexpected attachment {other}"),
            };
            host.send(&json!({
                "jsonrpc": "2.0",
                "id": frame["id"],
                "result": {"bytes_b64": bytes_b64, "mime": mime}
            }))
            .await;
            continue;
        }
        if method == "reply.text" && frame["params"]["text"].as_str().unwrap_or("").contains("alpha") {
            saw_text = true;
        }
        if method == "turn.status" && frame["params"]["state"].as_str() == Some("done") {
            saw_done = true;
        }
        if !method.is_empty() {
            ack(&mut host, &frame).await;
        }
    }
    assert!(saw_text && saw_done, "attachment turn did not finish");
    let seen = users.lock().join("\n");
    assert!(seen.contains("[IMAGE:data:image/png;base64,"), "{seen}");
    assert!(seen.contains(&image_b64), "{seen}");
    assert!(seen.contains("attachment-body-text"), "{seen}");
    assert!(seen.contains("notes.txt"), "{seen}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persona_system_prompt_and_model_reach_the_provider() {
    let (provider, model, system, _users) = ScriptProvider::new();
    let (_dir, _channel, _memory, mut host) = boot(
        |dir| {
            std::fs::write(dir.join("persona.txt"), "PERSONA-CANARY-PROMPT").expect("test: persona");
            RamfluxConfig {
                accounts: std::collections::BTreeMap::from([(
                    "agent-a".to_string(),
                    crate::config::RamfluxAccountConfig {
                        system_prompt_file: Some(std::path::PathBuf::from("persona.txt")),
                        model: Some("persona-distinct-model".to_string()),
                        ..crate::config::RamfluxAccountConfig::default()
                    },
                )]),
                ..RamfluxConfig::default()
            }
        },
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(3, "conv-1", "m-persona", "hello persona", 1))
        .await;
    drive_until(&mut host, "alpha").await;
    assert_eq!(model.lock().clone().as_deref(), Some("persona-distinct-model"));
    let prompt = system.lock().clone().unwrap_or_default();
    assert!(prompt.contains("PERSONA-CANARY-PROMPT"), "{prompt}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_reloads_three_assistant_replies_in_order() {
    let (provider, _model, _system, _users) = ScriptProvider::new();
    let (dir, channel, memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    for (id, message_id, text, needle) in [
        (3_i64, "m-a", "turn-one", "reply-one"),
        (4, "m-b", "turn-two", "reply-two"),
        (5, "m-c", "turn-three", "reply-three"),
    ] {
        host.send(&inbound_message(
            id,
            "conv-1",
            message_id,
            text,
            u64::try_from(chrono::Utc::now().timestamp_millis()).expect("test: timestamp"),
        ))
        .await;
        drive_until(&mut host, needle).await;
        settle(&mut host).await;
    }
    channel.shutdown();
    drop(host);
    drop(channel);
    let restarted = Arc::new(
        RamfluxChannel::new(
            RamfluxConfig {
                socket_path: Some(dir.path().join("restart.sock")),
                ..RamfluxConfig::default()
            },
            dir.path(),
        )
        .expect("test: restart channel"),
    );
    let (restart_provider, _, _, _) = ScriptProvider::new();
    let ctx = runtime(
        dir.path(),
        restarted.clone() as Arc<dyn Channel>,
        restart_provider.clone(),
        Vec::new(),
        memory.clone() as Arc<dyn Memory>,
        crate::config::ToolTieringConfig::default(),
    );
    spawn_turns(restarted.clone(), ctx);
    restarted.start().await.expect("test: restart socket");
    let mut host = Host::connect(restarted.socket_path()).await;
    let _ = hello(&mut host, "full").await;
    let scoped = RichChannel::memory_for_turn(restarted.as_ref(), Arc::clone(&memory) as Arc<dyn Memory>, "conv-1");
    let histories = scoped
        .load_recent_conversation_histories(&memory_principal(), 20, 10)
        .await
        .expect("test: history");
    assert_eq!(histories.len(), 1, "{histories:?}");
    let turns = histories.values().next().expect("test: hydrated session");
    let expected = [
        ("user", "turn-one"),
        ("assistant", "reply-one"),
        ("user", "turn-two"),
        ("assistant", "reply-two"),
        ("user", "turn-three"),
        ("assistant", "reply-three"),
    ];
    assert_eq!(turns.len(), expected.len(), "{turns:?}");
    for (turn, (role, text)) in turns.iter().zip(expected) {
        assert_eq!(turn.role, role);
        assert_eq!(turn.content, text);
        assert_ne!(turn.timestamp, "");
    }
    host.send(&inbound_message(
        90,
        "conv-1",
        "after-restart",
        "new input after restart",
        4,
    ))
    .await;
    drive_until(&mut host, "alpha").await;
    let presented = restart_provider.history.lock().clone();
    let mut previous = None;
    for (role, text) in expected {
        let index = presented
            .iter()
            .position(|turn| turn.role == role && turn.content.contains(text))
            .expect("test: interleaved transcript reaches model after restart");
        if let Some(previous) = previous {
            assert!(previous < index, "{presented:?}");
        }
        previous = Some(index);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoke_erases_the_conversation_and_remove_refuses_with_32003() {
    let (provider, _model, _system, _users) = ScriptProvider::new();
    let (dir, channel, memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(
        3,
        "conv-1",
        "m-revoke",
        "revoke-canary-text-with-real-autosave-over-thirty-bytes",
        1,
    ))
    .await;
    drive_until(&mut host, "alpha").await;
    settle(&mut host).await;
    let scoped_before =
        RichChannel::memory_for_turn(channel.as_ref(), Arc::clone(&memory) as Arc<dyn Memory>, "conv-1");
    let before = scoped_before.list(None, None).await.expect("test: before revoke");
    assert!(
        before.iter().any(|entry| entry.content.contains("revoke-canary-text")),
        "revoke fixture must contain data"
    );
    host.send(&inbound_message(
        7,
        "conv-2",
        "m-keep",
        "second-session-must-survive-revoke",
        2,
    ))
    .await;
    drive_until(&mut host, "alpha").await;
    settle(&mut host).await;
    let other = RichChannel::memory_for_turn(channel.as_ref(), Arc::clone(&memory) as Arc<dyn Memory>, "conv-2");
    assert!(
        other
            .list(None, None)
            .await
            .expect("test: other before")
            .iter()
            .any(|entry| entry.content.contains("second-session-must-survive-revoke"))
    );
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "inbound.control",
        "params": {"conversation_id": "conv-1", "kind": "agent_revoked", "timestamp_ms": 2}
    }))
    .await;
    let _ = recv_id(&mut host, 8, true).await;
    let scoped = RichChannel::memory_for_turn(channel.as_ref(), Arc::clone(&memory) as Arc<dyn Memory>, "conv-1");
    let after = scoped.list(None, None).await.expect("test: list after revoke");
    let blob = after.iter().map(|entry| entry.content.clone()).collect::<String>();
    assert!(!blob.contains("revoke-canary-text"), "{blob}");
    assert!(!dir_has(dir.path(), b"revoke-canary-text"));
    assert!(
        other
            .list(None, None)
            .await
            .expect("test: other after")
            .iter()
            .any(|entry| entry.content.contains("second-session-must-survive-revoke"))
    );
    host.send(&inbound_message(9, "conv-1", "m-after", "again", 3)).await;
    let refused = recv_id(&mut host, 9, true).await;
    assert_eq!(refused["error"]["code"], -32003, "{refused}");

    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "inbound.control",
        "params": {"conversation_id": "conv-1", "kind": "agent_removed", "timestamp_ms": 4}
    }))
    .await;
    let _ = recv_id(&mut host, 10, true).await;
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "bridge.hello",
        "params": {
            "protocol_version": "1",
            "agent_account_id": "agent-a",
            "capabilities": ["bridge"],
            "authorization": "full"
        }
    }))
    .await;
    let hello_again = recv_id(&mut host, 11, true).await;
    assert_eq!(hello_again["error"]["code"], -32003, "{hello_again}");
    assert_ne!(hello_again["error"]["code"], -32603);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn canary_text_is_absent_from_captured_logs() {
    if std::env::var_os("PRX_ALIGN_CANARY_CHILD").is_none() {
        let module = module_path!().split_once("::").expect("test: module").1;
        let output = tokio::process::Command::new(std::env::current_exe().expect("test: executable"))
            .args([
                "--exact",
                &format!("{module}::canary_text_is_absent_from_captured_logs"),
                "--nocapture",
            ])
            .env("PRX_ALIGN_CANARY_CHILD", "1")
            .output()
            .await
            .expect("test: child capture");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout} {stderr}");
        assert!(
            stdout.contains("STDOUT-CONTROL-r4"),
            "capture did not run child: {stdout}"
        );
        for canary in ["CANARY-7f3a-plaintext-with-autosave-length", "reply-canary-9c2e"] {
            assert!(!stdout.contains(canary), "stdout leaked {canary}: {stdout}");
            assert!(!stderr.contains(canary), "stderr leaked {canary}: {stderr}");
        }
        return;
    }
    use std::io::Write as _;
    std::io::stdout()
        .write_all(b"STDOUT-CONTROL-r4\n")
        .expect("test: stdout control");

    install_log_capture();
    captured_logs().lock().expect("test: logs").clear();
    tracing::info!("LOG-CONTROL-r4");
    let (provider, _model, _system, _users) = ScriptProvider::new();
    let (_dir, _channel, _memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(
        3,
        "conv-1",
        "m-canary",
        "CANARY-7f3a-plaintext-with-autosave-length",
        1,
    ))
    .await;
    drive_until(&mut host, "reply-canary-9c2e").await;
    let logs = captured_logs().lock().expect("test: logs").clone();
    let text = String::from_utf8_lossy(&logs);
    assert!(
        text.contains("LOG-CONTROL-r4"),
        "log capture did not receive its positive control"
    );
    assert!(!text.contains("CANARY-7f3a-plaintext-with-autosave-length"), "{text}");
    assert!(!text.contains("reply-canary-9c2e"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prx_ask_emits_awaiting_approval_with_the_decision_id() {
    struct StoreProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for StoreProvider {
        async fn chat_with_system(
            &self,
            _system: Option<&str>,
            message: &str,
            _model: &str,
            _temperature: f64,
        ) -> anyhow::Result<String> {
            anyhow::ensure!(
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0,
                "test: durable approval did not stop the loop; observed response: {}",
                message
                    .chars()
                    .rev()
                    .take(2048)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<String>()
            );
            Ok("<tool_call>\n{\"name\":\"memory_store\",\"arguments\":{\"key\":\"approval-probe\",\"content\":\"durable approval must precede this write\"}}\n</tool_call>".to_owned())
        }
    }
    let dir = tempfile::tempdir().expect("test: temp");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("test: mode");
    let channel = Arc::new(
        RamfluxChannel::new(
            RamfluxConfig {
                socket_path: Some(dir.path().join("ramflux.sock")),
                ..RamfluxConfig::default()
            },
            dir.path(),
        )
        .expect("test: channel"),
    );
    let memory = Arc::new(crate::memory::SqliteMemory::new(dir.path()).expect("test: memory"));
    let security = Arc::new(crate::security::SecurityPolicy {
        workspace_dir: dir.path().to_path_buf(),
        autonomy: crate::security::AutonomyLevel::Supervised,
        ..crate::security::SecurityPolicy::default()
    });
    let ctx = runtime_autonomy(
        dir.path(),
        channel.clone() as Arc<dyn Channel>,
        Arc::new(StoreProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        }),
        vec![Box::new(crate::tools::MemoryStoreTool::new(memory.clone(), security))],
        memory.clone(),
        crate::config::ToolTieringConfig {
            always_include: vec!["memory_store".to_owned()],
            ..crate::config::ToolTieringConfig::default()
        },
        crate::security::AutonomyLevel::Supervised,
    );
    channel.start().await.expect("test: start");
    spawn_turns(channel.clone(), ctx);
    let mut host = Host::connect(channel.socket_path()).await;
    assert_eq!(hello(&mut host, "full").await["result"]["effective_autonomy"], "full");
    host.send(&inbound_message(3, "conv-1", "m-ask", "what is the price", 1))
        .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut approval_id = None;
    let mut saw_request = false;
    let mut terminal = false;
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline && !terminal {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(frame) = tokio::time::timeout(remain, host.recv()).await else {
            break;
        };
        seen.push(frame.clone());
        let method = frame["method"].as_str().unwrap_or("");
        if method == "approval.request" {
            saw_request = true;
        }
        if method == "turn.status" {
            let state = frame["params"]["state"].as_str().unwrap_or("");
            if state == "awaiting_approval" {
                approval_id = frame["params"]["approval_id"].as_str().map(str::to_string);
                terminal = true;
            }
            if state == "done" || state == "failed" {
                terminal = true;
            }
        }
        if !method.is_empty() {
            ack(&mut host, &frame).await;
        }
    }
    assert!(terminal, "prx ask did not finish: {seen:?}");
    assert!(!saw_request, "durable ask used the bridge grant path: {seen:?}");
    let approval_id = approval_id.unwrap_or_else(|| {
        panic!(
            "test: awaiting_approval must actually occur: {seen:?}; logs: {}",
            recent_logs()
        )
    });
    assert!(!approval_id.is_empty(), "{seen:?}");
    let scoped = RichChannel::memory_for_turn(channel.as_ref(), memory as Arc<dyn Memory>, "conv-1");
    assert!(
        scoped
            .get("approval-probe")
            .await
            .expect("test: no unapproved write")
            .is_none()
    );
}

fn note_task(frame: &Value, versions: &mut Vec<u64>, states: &mut Vec<String>) {
    let method = frame["method"].as_str().unwrap_or("");
    if method == "reply.task_update" && frame["params"]["task_id"].as_str() == Some("task-1") {
        versions.push(frame["params"]["version"].as_u64().unwrap_or(0));
    }
    if method == "turn.status" {
        if let Some(state) = frame["params"]["state"].as_str() {
            states.push(state.to_string());
        }
    }
}

async fn result_and_reply(host: &mut Host, id: i64, needle: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut saw_result = false;
    let mut saw_text = false;
    let mut saw_done = false;
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline && !(saw_result && saw_text && saw_done) {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(frame) = tokio::time::timeout(remain, host.recv()).await else {
            break;
        };
        seen.push(frame.clone());
        if frame.get("id").and_then(Value::as_i64) == Some(id) {
            saw_result = true;
        }
        let method = frame["method"].as_str().unwrap_or("");
        if method == "reply.text" && frame["params"]["text"].as_str().unwrap_or("").contains(needle) {
            saw_text = true;
        }
        if method == "reply.surface" && frame["params"]["fallback_text"].as_str().unwrap_or("").contains(needle) {
            saw_text = true;
        }
        if method == "turn.status" && frame["params"]["state"].as_str() == Some("done") {
            saw_done = true;
        }
        if !method.is_empty() {
            ack(host, &frame).await;
        }
    }
    assert!(
        saw_result && saw_text && saw_done,
        "action {id} did not finish: {seen:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_pumps_four_turns_and_deleted_queued_input_never_executes() {
    let (provider, hits, texts, release, mut entered) = HoldProvider::new();
    let (_dir, channel, memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(40, "conv-1", "live", "first", 1)).await;
    wait_hits(&mut host, &hits, 1, &mut entered).await;
    for (rpc, id, text) in [
        (41, "q1", "next-one"),
        (42, "q2", "deleted-queued-input"),
        (43, "q3", "next-three"),
        (44, "q4", "next-four"),
    ] {
        host.send(&inbound_message(rpc, "conv-1", id, text, 2)).await;
        assert_eq!(recv_id(&mut host, rpc, true).await["result"]["ok"], true);
    }
    host.send(&json!({"jsonrpc":"2.0","id":45,"method":"inbound.message_deleted","params":{"conversation_id":"conv-1","message_id":"q2","deleted_by":sender(),"timestamp_ms":3}})).await;
    assert_eq!(recv_id(&mut host, 45, true).await["result"]["erased"], true);
    release.send(true).expect("test: release");
    wait_hits(&mut host, &hits, 4, &mut entered).await;
    settle(&mut host).await;
    let seen = texts.lock().clone();
    assert_eq!(seen.len(), 4, "{seen:?}");
    assert!(
        !seen.iter().any(|text| text.contains("deleted-queued-input")),
        "{seen:?}"
    );
    // Replay has no idempotency key: the durable tombstone must stop it.
    host.send(&inbound_message(46, "conv-1", "q2", "deleted-queued-input", 4))
        .await;
    assert_eq!(recv_id(&mut host, 46, true).await["result"]["deleted"], true);
    settle(&mut host).await;
    assert_eq!(hits.load(Ordering::SeqCst), 4);
    let scoped = RichChannel::memory_for_turn(channel.as_ref(), memory as Arc<dyn Memory>, "conv-1");
    assert!(
        !scoped
            .list(None, None)
            .await
            .expect("test: remaining")
            .iter()
            .any(|entry| entry.content.contains("deleted-queued-input"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_flight_delete_waits_for_writes_and_prevents_replay() {
    let (provider, hits, _texts, _release, mut entered) = HoldProvider::new();
    let (_dir, channel, memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(
        50,
        "conv-1",
        "slow",
        "inflight-autosave-positive-control-over-thirty-bytes",
        1,
    ))
    .await;
    wait_hits(&mut host, &hits, 1, &mut entered).await;
    let scoped = RichChannel::memory_for_turn(channel.as_ref(), Arc::clone(&memory) as Arc<dyn Memory>, "conv-1");
    assert!(
        scoped
            .list(None, None)
            .await
            .expect("test: before")
            .iter()
            .any(|entry| entry.content.contains("inflight-autosave-positive-control"))
    );
    host.send(&json!({"jsonrpc":"2.0","id":51,"method":"inbound.message_deleted","params":{"conversation_id":"conv-1","message_id":"slow","deleted_by":sender(),"timestamp_ms":2}})).await;
    assert_eq!(recv_id(&mut host, 51, true).await["result"]["erased"], true);
    assert!(scoped.list(None, None).await.expect("test: after").is_empty());
    host.send(&inbound_message(
        52,
        "conv-1",
        "slow",
        "inflight-autosave-positive-control-over-thirty-bytes",
        3,
    ))
    .await;
    assert_eq!(recv_id(&mut host, 52, true).await["result"]["deleted"], true);
    settle(&mut host).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_a_turn_releases_one_slot_after_queued_messages() {
    let (provider, hits, _texts, release, mut entered) = HoldProvider::new();
    let (_dir, _channel, _memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(60, "conv-1", "cancel-first", "cancel first", 1))
        .await;
    let turn_id = loop {
        let frame = host.recv().await;
        let started = frame["method"] == "turn.status" && frame["params"]["state"] == "started";
        if frame.get("method").is_some() {
            ack(&mut host, &frame).await;
        }
        if started {
            break frame["params"]["turn_id"].as_str().expect("test: turn id").to_owned();
        }
    };
    wait_hits(&mut host, &hits, 1, &mut entered).await;
    for (rpc, id) in [(61, "after-cancel-1"), (62, "after-cancel-2"), (63, "after-cancel-3")] {
        host.send(&inbound_message(rpc, "conv-1", id, id, 2)).await;
        assert_eq!(recv_id(&mut host, rpc, true).await["result"]["ok"], true);
    }
    host.send(&json!({"jsonrpc":"2.0","id":64,"method":"turn.cancel","params":{"conversation_id":"conv-1","turn_id":turn_id,"reason":"user cancel"}})).await;
    assert_eq!(recv_id(&mut host, 64, true).await["result"]["ok"], true);
    wait_hits(&mut host, &hits, 2, &mut entered).await;
    settle(&mut host).await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "cancel released more than its owned slot"
    );
    release.send(true).expect("test: release");
    wait_hits(&mut host, &hits, 4, &mut entered).await;
    settle(&mut host).await;
    assert_eq!(hits.load(Ordering::SeqCst), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_emits_tool_lifecycle_and_final_surface_before_done() {
    let executions = Arc::new(AtomicUsize::new(0));
    let (_dir, _channel, _memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        Arc::new(ToolThenText),
        vec![Box::new(CountingTool {
            executions: Arc::clone(&executions),
        })],
        crate::config::ToolTieringConfig {
            always_include: vec!["mock_price".to_owned()],
            ..crate::config::ToolTieringConfig::default()
        },
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(70, "conv-1", "lifecycle", "what is the price", 1))
        .await;
    let mut states = Vec::new();
    let mut final_surface = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut done = false;
    while tokio::time::Instant::now() < deadline && !done {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = tokio::time::timeout(remaining, host.recv())
            .await
            .expect("test: lifecycle frame");
        if frame["method"] == "reply.surface" && frame["params"]["op"] == "create" && frame["params"]["final"] == true {
            final_surface = true;
        }
        if frame["method"] == "turn.status" {
            let state = frame["params"]["state"].as_str().expect("test: state").to_owned();
            done = state == "done";
            if done {
                assert!(final_surface, "done preceded final surface: {frame}");
            }
            states.push(state);
        }
        if frame.get("method").is_some() {
            ack(&mut host, &frame).await;
        }
    }
    assert!(done, "{states:?}");
    for state in ["started", "thinking", "tool_running", "done"] {
        assert!(
            states.iter().any(|seen| seen == state),
            "missing runtime state {state}: {states:?}"
        );
    }
    assert_eq!(executions.load(Ordering::SeqCst), 1);
}

struct DecisionReadProbe {
    seen: Mutex<Vec<crate::memory::traits::DecisionMemoryHit>>,
}

impl DecisionReadProbe {
    async fn probe(&self) -> anyhow::Result<String> {
        let memory =
            crate::memory::active_view::current().ok_or_else(|| anyhow::anyhow!("turn memory capability missing"))?;
        let hits = memory
            .retrieve_decision_memory(
                "retrievalneedle",
                5,
                &crate::memory::MemoryWriteContext::default(),
                None,
                std::time::Instant::now() + Duration::from_secs(5),
            )
            .await?;
        *self.seen.lock() = hits;
        Ok("probe-complete".to_owned())
    }
}

#[async_trait::async_trait]
impl Provider for DecisionReadProbe {
    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        self.probe().await
    }
    async fn chat_with_history(
        &self,
        _messages: &[ChatMessage],
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        self.probe().await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_turn_memory_reads_own_plaintext_and_excludes_foreign_workspace_memory() {
    let provider = Arc::new(DecisionReadProbe {
        seen: Mutex::new(Vec::new()),
    });
    let (dir, channel, memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider.clone(),
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    let view = RichChannel::memory_for_message(channel.as_ref(), memory.clone() as Arc<dyn Memory>, "conv-1", "seed")
        .expect("test: scoped memory");
    view.store(
        "own-note",
        "retrievalneedle OWN-SCOPE-PLAINTEXT",
        crate::memory::MemoryCategory::Core,
        None,
    )
    .await
    .expect("test: own seed");
    let context = crate::memory::MemoryWriteContext {
        agent_partition: None,
        session_key: None,
        workspace_id: Some(dir.path().to_string_lossy().into_owned()),
        channel: Some("ramflux".to_owned()),
        chat_id: Some("conv-1".to_owned()),
        chat_type: Some("dm".to_owned()),
        raw_sender: Some("alice".to_owned()),
        ..crate::memory::MemoryWriteContext::default()
    };
    memory
        .store_with_context_and_metadata(
            "foreign-note",
            "retrievalneedle FOREIGN-WORKSPACE-PLAINTEXT",
            crate::memory::MemoryCategory::Core,
            None,
            Some(&context),
            crate::memory::MemoryStoreMetadata {
                workspace_id: Some(dir.path().to_string_lossy().into_owned()),
                ..crate::memory::MemoryStoreMetadata::default()
            },
        )
        .await
        .expect("test: foreign seed");
    let visible = memory
        .retrieve_decision_memory(
            "retrievalneedle",
            5,
            &context,
            None,
            std::time::Instant::now() + Duration::from_secs(5),
        )
        .await
        .expect("test: foreign positive control");
    assert!(
        visible.iter().any(|hit| hit.key == "foreign-note"),
        "foreign fixture must be visible to the unscoped backend"
    );
    host.send(&inbound_message(80, "conv-1", "probe", "inspect scoped recall", 1))
        .await;
    drive_until(&mut host, "probe-complete").await;
    let hits = provider.seen.lock();
    assert!(
        hits.iter()
            .any(|hit| hit.key == "own-note" && hit.content.contains("OWN-SCOPE-PLAINTEXT"))
    );
    assert!(
        hits.iter()
            .all(|hit| hit.key != "foreign-note" && !hit.content.contains("FOREIGN-WORKSPACE-PLAINTEXT"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identical_message_ids_in_two_conversations_erase_independently() {
    let (provider, hits, _texts, release, mut entered) = HoldProvider::new();
    let (_dir, channel, memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        provider,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    host.send(&inbound_message(
        120,
        "conv-1",
        "same-id",
        "first conversation private content over thirty bytes",
        1,
    ))
    .await;
    wait_hits(&mut host, &hits, 1, &mut entered).await;
    host.send(&inbound_message(
        121,
        "conv-2",
        "same-id",
        "second conversation private content over thirty bytes",
        2,
    ))
    .await;
    wait_hits(&mut host, &hits, 2, &mut entered).await;
    let first = RichChannel::memory_for_turn(channel.as_ref(), memory.clone() as Arc<dyn Memory>, "conv-1");
    let second = RichChannel::memory_for_turn(channel.as_ref(), memory.clone() as Arc<dyn Memory>, "conv-2");
    assert!(
        first
            .list(None, None)
            .await
            .expect("test: first before")
            .iter()
            .any(|row| row.content.contains("first conversation private"))
    );
    assert!(
        second
            .list(None, None)
            .await
            .expect("test: second before")
            .iter()
            .any(|row| row.content.contains("second conversation private"))
    );
    let backend = memory.erasure_store().expect("test: erasure store");
    let first_runs = backend
        .run_ids(&crate::memory::erasure::ErasureOrigin::new(
            "agent-a", "conv-1", "same-id",
        ))
        .expect("test: first runs");
    let second_runs = backend
        .run_ids(&crate::memory::erasure::ErasureOrigin::new(
            "agent-a", "conv-2", "same-id",
        ))
        .expect("test: second runs");
    assert_ne!(first_runs, Vec::<String>::new());
    assert_ne!(second_runs, Vec::<String>::new());
    assert!(
        first_runs.iter().all(|run| !second_runs.contains(run)),
        "cross-conversation ownership: {first_runs:?} {second_runs:?}"
    );
    host.send(&json!({"jsonrpc":"2.0","id":122,"method":"inbound.message_deleted","params":{"conversation_id":"conv-1","message_id":"same-id","deleted_by":sender(),"timestamp_ms":3}})).await;
    assert_eq!(recv_id(&mut host, 122, true).await["result"]["erased"], true);
    assert!(first.list(None, None).await.expect("test: first after").is_empty());
    assert!(
        second
            .list(None, None)
            .await
            .expect("test: second after")
            .iter()
            .any(|row| row.content.contains("second conversation private"))
    );
    release.send(true).expect("test: release surviving turn");
    drive_until(&mut host, "held-reply").await;
    assert!(
        second
            .list(None, None)
            .await
            .expect("test: surviving reply")
            .iter()
            .any(|row| row.content.contains("held-reply"))
    );
}
