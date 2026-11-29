//! Real ramflux turns: `process_channel_message` against a fake agent-host
//! on the Unix socket.

#![cfg(test)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use super::super::ramflux::RamfluxChannel;
use super::super::rich::RichChannel;
use super::*;
use crate::config::RamfluxConfig;
use crate::providers::ChatMessage;
use crate::tools::traits::{Tool, ToolResult};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

mod task_mode;
mod turnid;

struct WordsProvider;

#[async_trait::async_trait]
impl Provider for WordsProvider {
    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        Ok("alpha beta gamma delta".to_string())
    }

    async fn chat_with_history(
        &self,
        _messages: &[ChatMessage],
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        let _ = model;
        Ok("alpha beta gamma delta".to_string())
    }
}

struct ToolThenText;

#[async_trait::async_trait]
impl Provider for ToolThenText {
    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        Ok(super::tool_call_payload())
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        let answered = messages
            .iter()
            .any(|message| message.role == "user" && message.content.contains("[Tool results]"));
        if answered {
            Ok("tool outcome delivered".to_string())
        } else {
            Ok(super::tool_call_payload())
        }
    }
}

struct CountingTool {
    executions: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Tool for CountingTool {
    fn name(&self) -> &str {
        "mock_price"
    }

    fn description(&self) -> &str {
        "price"
    }

    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {"symbol": {"type": "string"}}, "required": ["symbol"]})
    }

    async fn execute(&self, _args: Value) -> anyhow::Result<ToolResult> {
        self.executions.fetch_add(1, Ordering::SeqCst);
        Ok(ToolResult {
            success: true,
            output: "65000".into(),
            error: None,
        })
    }
}

struct Host {
    read: BufReader<tokio::net::unix::OwnedReadHalf>,
    write: tokio::net::unix::OwnedWriteHalf,
    // Bytes of a partly read frame. `recv` races a sleep in `select!`, so a
    // cancelled read must keep what it consumed for the next call.
    pending: Vec<u8>,
}

impl Host {
    async fn connect(path: &std::path::Path) -> Self {
        let mut stream = None;
        let mut last_error = String::from("no attempt");
        for _ in 0..100 {
            match UnixStream::connect(path).await {
                Ok(connected) => {
                    stream = Some(connected);
                    break;
                }
                Err(error) => last_error = error.to_string(),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (read, write) = stream
            .unwrap_or_else(|| panic!("test: socket {} ({last_error})", path.display()))
            .into_split();
        Self {
            read: BufReader::new(read),
            write,
            pending: Vec::new(),
        }
    }

    async fn send(&mut self, value: &Value) {
        let bytes = serde_json::to_vec(value).expect("test: encode");
        self.write.write_all(&bytes).await.expect("test: write");
        self.write.write_all(b"\n").await.expect("test: nl");
        self.write.flush().await.expect("test: flush");
    }

    async fn recv(&mut self) -> Value {
        tokio::time::timeout(Duration::from_secs(30), self.read.read_until(b'\n', &mut self.pending))
            .await
            .expect("test: frame timeout")
            .expect("test: read");
        let frame = std::mem::take(&mut self.pending);
        serde_json::from_slice(&frame).expect("test: json")
    }
}

fn runtime(
    dir: &std::path::Path,
    channel: Arc<dyn Channel>,
    provider: Arc<dyn Provider>,
    tools: Vec<Box<dyn Tool>>,
    memory: Arc<dyn Memory>,
    tiering: crate::config::ToolTieringConfig,
) -> Arc<ChannelRuntimeContext> {
    runtime_autonomy(
        dir,
        channel,
        provider,
        tools,
        memory,
        tiering,
        crate::security::AutonomyLevel::Full,
    )
}

fn runtime_autonomy(
    dir: &std::path::Path,
    channel: Arc<dyn Channel>,
    provider: Arc<dyn Provider>,
    tools: Vec<Box<dyn Tool>>,
    memory: Arc<dyn Memory>,
    tiering: crate::config::ToolTieringConfig,
    autonomy: crate::security::AutonomyLevel,
) -> Arc<ChannelRuntimeContext> {
    let mut channels_by_name = HashMap::new();
    channels_by_name.insert(channel.name().to_string(), channel);
    let mut config = crate::config::Config {
        workspace_dir: dir.to_path_buf(),
        ..crate::config::Config::default()
    };
    config.autonomy.level = autonomy;
    let runtime = Arc::new(ChannelRuntimeContext {
        publication_slot: Arc::new(turn_source::publication_slot::ChannelPublicationSlot::default()),
        config: crate::config::new_shared(config.clone()),
        config_generation: crate::config::new_shared(config).pin(),
        channels_by_name: Arc::new(channels_by_name),
        provider,
        default_provider: Arc::new("test-provider".to_string()),
        memory,
        tools_registry: Arc::new(tools),
        observer: Arc::new(crate::observability::NoopObserver),
        hooks: Arc::new(crate::hooks::HookManager::new(dir.to_path_buf())),
        model: Arc::new("test-model".to_string()),
        temperature: 0.0,
        auto_save_memory: true,
        memory_event_recording: crate::memory::MemoryEventRecording::default(),
        read_only_tool_concurrency_window: 2,
        priority_scheduling_enabled: false,
        low_priority_tools: Vec::new(),
        conversation_histories: Arc::new(Mutex::new(HashMap::new())),
        provider_cache: Arc::new(Mutex::new(HashMap::new())),
        route_overrides: Arc::new(Mutex::new(HashMap::new())),
        api_key: None,
        api_url: None,
        reliability: Arc::new(crate::config::ReliabilityConfig::default()),
        provider_runtime_options: providers::ProviderRuntimeOptions::default(),
        workspace_dir: Arc::new(dir.to_path_buf()),
        interrupt_on_new_message: false,
        multimodal: crate::config::MultimodalConfig::default(),
        security: Arc::new(arc_swap::ArcSwap::from_pointee(SecurityGen {
            security: Arc::new({
                let mut policy = crate::security::SecurityPolicy::default();
                policy.autonomy = autonomy;
                policy
            }),
        })),
        tool_tiering: tiering,
        signal_inbound_policy: None,
        whatsapp_inbound_policy: None,
        bot_names: vec!["prx".to_string()],
        bot_uuids: vec![],
        mention_only_by_channel: HashMap::new(),
        group_reply_mode_by_channel: HashMap::new(),
        smart_reply_cooldown: Arc::new(parking_lot::Mutex::new(HashMap::new())),
        test_inbound_authorizer: None,
    });
    for channel in runtime.channels_by_name.values() {
        if let Some(rich) = channel.as_rich() {
            rich.attach_stores(Arc::clone(&runtime.memory), Arc::clone(&runtime.conversation_histories));
        }
    }
    runtime
}

fn spawn_turns(channel: Arc<RamfluxChannel>, ctx: Arc<ChannelRuntimeContext>) {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let listening = Arc::clone(&channel);
    tokio::spawn(async move {
        let _ = Channel::listen(listening.as_ref(), tx).await;
    });
    tokio::spawn(async move {
        super::super::dispatch::run_message_dispatch_loop(rx, ctx, CancellationToken::new()).await;
    });
}

async fn hello(host: &mut Host, authorization: &str) -> Value {
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "bridge.hello",
        "params": {
            "protocol_version": "1",
            "agent_account_id": "agent-a",
            "capabilities": ["bridge"],
            "authorization": authorization
        }
    }))
    .await;
    host.recv().await
}

async fn ack(host: &mut Host, frame: &Value) {
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": frame["id"],
        "result": {"ok": true}
    }))
    .await;
}

fn find_hit(root: &std::path::Path, needle: &[u8]) -> Option<std::path::PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            if child.is_dir() {
                stack.push(child);
                continue;
            }
            if std::fs::read(&child).is_ok_and(|bytes| bytes.windows(needle.len()).any(|window| window == needle)) {
                return Some(child);
            }
        }
    }
    None
}

fn file_contains(path: &std::path::Path, needle: &[u8]) -> bool {
    if needle.is_empty() {
        return false;
    }
    std::fs::read(path).is_ok_and(|bytes| bytes.windows(needle.len()).any(|window| window == needle))
}

fn dir_has(root: &std::path::Path, needle: &[u8]) -> bool {
    if needle.is_empty() || !root.exists() {
        return false;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            if child.is_dir() {
                stack.push(child);
                continue;
            }
            if let Ok(bytes) = std::fs::read(&child) {
                if bytes.windows(needle.len()).any(|window| window == needle) {
                    return true;
                }
            }
        }
    }
    false
}

fn trace_warns() {
    install_log_capture();
}

fn captured_logs() -> Arc<std::sync::Mutex<Vec<u8>>> {
    static LOGS: std::sync::OnceLock<Arc<std::sync::Mutex<Vec<u8>>>> = std::sync::OnceLock::new();
    Arc::clone(LOGS.get_or_init(|| Arc::new(std::sync::Mutex::new(Vec::new()))))
}

struct LogWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut slot) = self.0.lock() {
            slot.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn install_log_capture() {
    let buffer = captured_logs();
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || LogWriter(Arc::clone(&buffer)))
        .try_init();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_turn_streams_text_then_erase_scans_the_store() {
    trace_warns();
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
    channel.start().await.expect("test: start socket");
    let ctx = runtime(
        dir.path(),
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(WordsProvider),
        Vec::new(),
        Arc::clone(&memory) as Arc<dyn Memory>,
        crate::config::ToolTieringConfig::default(),
    );
    let histories = Arc::clone(&ctx.conversation_histories);
    spawn_turns(channel.clone(), ctx);
    let mut host = Host::connect(channel.socket_path()).await;
    let greeted = hello(&mut host, "full").await;
    assert_eq!(greeted["result"]["effective_autonomy"], "full");
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "bridge.ping",
        "params": {}
    }))
    .await;
    let _ = host.recv().await;
    let marker = "ramflux-plaintext-marker-with-autosave-length";
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "inbound.message",
        "params": {
            "conversation_id": "conv-1",
            "message_id": "m1",
            "sender": {
                "principal_id": "alice",
                "device_id": "d",
                "kind": "human",
                "trust": "verified",
                "is_self": false
            },
            "chat": {"conversation_id": "conv-1", "kind": "dm", "member_count": 2, "mentioned": false},
            "text": marker,
            "attachments": [],
            "timestamp_ms": 1
        }
    }))
    .await;

    let mut versions = Vec::new();
    let mut close_version = None;
    let mut saw_text = false;
    let mut saw_done = false;
    let mut saw_typing = false;
    let mut idempotency = None;
    for _ in 0..40 {
        let frame = host.recv().await;
        if frame.get("result").is_some() || frame.get("error").is_some() {
            continue;
        }
        let method = frame["method"].as_str().unwrap_or("");
        if method == "reply.typing" {
            saw_typing = true;
        }
        if method == "reply.surface" {
            let op = frame["params"]["op"].as_str().unwrap_or("");
            let version = frame["params"]["version"].as_u64().unwrap_or(0);
            if op == "stream_append" {
                versions.push(version);
            }
            if op == "close" {
                close_version = Some(version);
            }
        }
        if method == "reply.text" && frame["params"]["text"].as_str().unwrap_or("").contains("alpha") {
            saw_text = true;
            idempotency = frame["params"]["idempotency_key"].as_str().map(str::to_string);
        }
        if method == "turn.status" {
            saw_done = frame["params"]["state"].as_str() == Some("done");
            assert_ne!(frame["params"]["state"].as_str(), Some("failed"), "{frame}");
        }
        ack(&mut host, &frame).await;
        if saw_text && saw_done {
            break;
        }
    }
    assert!(saw_typing, "typing was not sent");
    assert!(saw_text, "final text was not sent");
    assert!(saw_done, "turn.status done was not sent");
    assert!(!versions.is_empty(), "no stream frames");
    assert_eq!(versions, (1..=versions.len() as u64).collect::<Vec<_>>());
    assert_eq!(close_version, Some(versions.len() as u64 + 1));
    assert!(idempotency.is_some(), "reply.text has no idempotency_key");
    let scoped = RichChannel::memory_for_turn(channel.as_ref(), Arc::clone(&memory) as Arc<dyn Memory>, "conv-1");
    let stored = scoped.list(None, None).await.expect("test: stored turns");
    assert!(
        stored
            .iter()
            .any(|entry| entry.key == "ramflux_alice_m1" && entry.content == marker),
        "the fixture must create the autosave row"
    );
    let stored_blob = stored.iter().map(|entry| entry.content.clone()).collect::<String>();
    assert!(
        histories
            .lock()
            .values()
            .flatten()
            .any(|turn| turn.content.contains(marker)),
        "the channel and turn must share populated history"
    );
    assert!(
        stored_blob.contains(marker),
        "message text was not stored before delete"
    );
    assert!(
        stored_blob.contains("alpha beta gamma delta"),
        "reply text was not stored before delete"
    );
    assert!(
        !dir_has(dir.path(), marker.as_bytes()),
        "plaintext marker is on disk in {}",
        find_hit(dir.path(), marker.as_bytes()).unwrap_or_default().display()
    );
    assert!(
        !dir_has(dir.path(), b"alpha beta gamma delta"),
        "model text is on disk in {}",
        find_hit(dir.path(), b"alpha beta gamma delta")
            .unwrap_or_default()
            .display()
    );
    drain_late_frames(&mut host).await;

    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "inbound.message_deleted",
        "params": {
            "conversation_id": "conv-1",
            "message_id": "m1",
            "deleted_by": {
                "principal_id": "alice",
                "device_id": "d",
                "kind": "human",
                "trust": "verified",
                "is_self": false
            },
            "timestamp_ms": 2
        }
    }))
    .await;
    let mut erased = serde_json::Value::Null;
    for _ in 0..8 {
        let frame = tokio::time::timeout(Duration::from_secs(15), host.recv())
            .await
            .unwrap_or(Value::Null);
        if frame.is_null() {
            break;
        }
        if frame.get("result").is_some() {
            erased = frame;
            break;
        }
        if frame.get("method").is_some() {
            ack(&mut host, &frame).await;
        }
    }
    assert_eq!(erased["result"]["erased"], true);
    let after = scoped.list(None, None).await.expect("test: list after delete");
    let after_blob = after.iter().map(|entry| entry.content.clone()).collect::<String>();
    assert!(!after_blob.contains(marker), "message text survived delete");
    assert!(
        !after_blob.contains("alpha beta gamma delta"),
        "reply text survived delete"
    );
    assert!(
        !histories
            .lock()
            .values()
            .flatten()
            .any(|turn| turn.content.contains(marker) || turn.content.contains("alpha beta gamma delta")),
        "deleted history survived in the actual turn cache"
    );
    assert!(!dir_has(dir.path(), marker.as_bytes()));
    assert!(!dir_has(dir.path(), b"alpha beta gamma delta"));
}

async fn drain_late_frames(host: &mut Host) {
    let until = tokio::time::Instant::now() + Duration::from_millis(400);
    while tokio::time::Instant::now() < until {
        let frame = tokio::time::timeout(Duration::from_millis(80), host.recv()).await;
        let Ok(frame) = frame else {
            continue;
        };
        if frame.get("method").is_some() {
            ack(host, &frame).await;
        }
    }
}

fn sender() -> Value {
    json!({
        "principal_id": "alice",
        "device_id": "d",
        "kind": "human",
        "trust": "verified",
        "is_self": false
    })
}

async fn approval_decision_round(decision: &str, executions_expected: usize) {
    let dir = tempfile::tempdir().expect("test: temp");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("test: mode");
    let channel = Arc::new(
        RamfluxChannel::new(
            RamfluxConfig {
                socket_path: Some(dir.path().join("ramflux.sock")),
                turn_wall_clock_secs: Some(30),
                ..RamfluxConfig::default()
            },
            dir.path(),
        )
        .expect("test: channel"),
    );
    channel.start().await.expect("test: start socket");
    let executions = Arc::new(AtomicUsize::new(0));
    let memory = Arc::new(crate::memory::SqliteMemory::new(dir.path()).expect("test: memory"));
    channel.attach_stores(
        Arc::clone(&memory) as Arc<dyn Memory>,
        Arc::new(Mutex::new(HashMap::new())),
    );
    let ctx = runtime_autonomy(
        dir.path(),
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(ToolThenText),
        vec![Box::new(CountingTool {
            executions: Arc::clone(&executions),
        })],
        Arc::clone(&memory) as Arc<dyn Memory>,
        crate::config::ToolTieringConfig {
            always_include: vec!["mock_price".to_string()],
            ..crate::config::ToolTieringConfig::default()
        },
        crate::security::AutonomyLevel::Supervised,
    );
    spawn_turns(channel.clone(), ctx);
    let mut host = Host::connect(channel.socket_path()).await;
    let greeted = hello(&mut host, "supervised").await;
    assert_eq!(greeted["result"]["effective_autonomy"], "supervised");
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "inbound.message",
        "params": {
            "conversation_id": "conv-1",
            "message_id": "m2",
            "sender": sender(),
            "chat": {"conversation_id": "conv-1", "kind": "dm", "member_count": 2, "mentioned": false},
            "text": "what is the price",
            "attachments": [],
            "timestamp_ms": 1
        }
    }))
    .await;
    let mut saw_approval = false;
    let mut saw_text = false;
    for _ in 0..40 {
        let frame = host.recv().await;
        if frame.get("result").is_some() || frame.get("error").is_some() {
            continue;
        }
        let method = frame["method"].as_str().unwrap_or("");
        if method == "approval.request" {
            saw_approval = true;
            let approval_id = frame["params"]["approval_id"].as_str().unwrap_or("").to_string();
            ack(&mut host, &frame).await;
            host.send(&json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "approval.decision",
                "params": {
                    "conversation_id": "conv-1",
                    "approval_id": approval_id,
                    "decision": decision,
                    "decided_by": sender(),
                    "decided_at_ms": 3
                }
            }))
            .await;
            continue;
        }
        if method == "reply.text" && frame["params"]["text"].as_str().unwrap_or("").contains("tool outcome") {
            saw_text = true;
        }
        if !method.is_empty() {
            ack(&mut host, &frame).await;
        }
        if saw_approval && saw_text {
            break;
        }
    }
    assert!(saw_approval, "approval.request was not sent for {decision}");
    assert!(saw_text, "{decision} tool turn did not finish");
    assert_eq!(executions.load(Ordering::SeqCst), executions_expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_turn_approval_is_honoured_on_the_socket() {
    approval_decision_round("approved", 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_turn_approval_denied_does_not_run_the_tool() {
    approval_decision_round("denied", 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_turn_approval_expired_does_not_run_the_tool() {
    approval_decision_round("expired", 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_turn_socket_loss_replays_the_unacked_reply() {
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
    channel.attach_stores(
        Arc::clone(&memory) as Arc<dyn Memory>,
        Arc::new(Mutex::new(HashMap::new())),
    );
    channel.start().await.expect("test: start socket");
    let ctx = runtime(
        dir.path(),
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(WordsProvider),
        Vec::new(),
        Arc::clone(&memory) as Arc<dyn Memory>,
        crate::config::ToolTieringConfig::default(),
    );
    spawn_turns(channel.clone(), ctx);
    let mut host = Host::connect(channel.socket_path()).await;
    let _ = hello(&mut host, "full").await;
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "inbound.message",
        "params": {
            "conversation_id": "conv-1",
            "message_id": "m-loss",
            "sender": sender(),
            "chat": {"conversation_id": "conv-1", "kind": "dm", "member_count": 2, "mentioned": false},
            "text": "say something",
            "attachments": [],
            "timestamp_ms": 1
        }
    }))
    .await;
    let mut idempotency = None;
    for _ in 0..20 {
        let frame = host.recv().await;
        if frame.get("result").is_some() {
            continue;
        }
        let method = frame["method"].as_str().unwrap_or("");
        if method.starts_with("reply.") {
            idempotency = frame["params"]["idempotency_key"].as_str().map(str::to_string);
            break;
        }
        if !method.is_empty() {
            ack(&mut host, &frame).await;
        }
    }
    let idempotency = idempotency.expect("reply had no idempotency_key");
    drop(host);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut host = Host::connect(channel.socket_path()).await;
    let _ = hello(&mut host, "full").await;
    let mut replayed = false;
    let mut bridge_lost = false;
    for _ in 0..20 {
        let frame = tokio::time::timeout(Duration::from_secs(5), host.recv())
            .await
            .unwrap_or(Value::Null);
        if frame.is_null() {
            break;
        }
        if frame["params"]["idempotency_key"].as_str() == Some(idempotency.as_str()) {
            replayed = true;
        }
        if frame["method"] == "turn.status" && frame["params"]["error"]["code"] == "bridge_lost" {
            bridge_lost = true;
        }
        if frame.get("method").is_some() {
            ack(&mut host, &frame).await;
        }
        if replayed && bridge_lost {
            break;
        }
    }
    assert!(replayed, "unacked reply was not replayed");
    assert!(bridge_lost, "bridge_lost status was not flushed");
}

/// Delete while a turn holds the sqlite writer until the host acks.
/// The reader must stay free to read that ack. A delete on the reader task
/// misses the ack and this 5s bound fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_while_the_writer_is_held_finishes_off_the_reader() {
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
    channel.attach_stores(
        Arc::clone(&memory) as Arc<dyn Memory>,
        Arc::new(Mutex::new(HashMap::new())),
    );
    channel.start().await.expect("test: start socket");
    let (provider, hits, _texts, release, mut provider_entered) = HoldProvider::new();
    let ctx = runtime(
        dir.path(),
        Arc::clone(&channel) as Arc<dyn Channel>,
        provider,
        Vec::new(),
        Arc::clone(&memory) as Arc<dyn Memory>,
        crate::config::ToolTieringConfig::default(),
    );
    spawn_turns(channel.clone(), ctx);
    let mut host = Host::connect(channel.socket_path()).await;
    let _ = hello(&mut host, "full").await;
    host.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "bridge.ping", "params": {}}))
        .await;
    let _ = host.recv().await;
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "inbound.message",
        "params": {
            "conversation_id": "conv-1",
            "message_id": "m-hold",
            "sender": sender(),
            "chat": {"conversation_id": "conv-1", "kind": "dm", "member_count": 2, "mentioned": false},
            "text": "ramflux-plaintext-marker",
            "attachments": [],
            "timestamp_ms": 1
        }
    }))
    .await;
    wait_hits(&mut host, &hits, 1, &mut provider_entered).await;
    let input_key =
        RichChannel::inbound_idempotency_key(channel.as_ref(), "conv-1", "m-hold").expect("test: input key");
    assert!(
        file_contains(&dir.path().join("memory/brain.db"), input_key.as_bytes())
            || file_contains(&dir.path().join("memory/brain.db-wal"), input_key.as_bytes()),
        "input key must be physically present before deletion"
    );
    let entered = channel.arm_writer_hold(memory.as_ref());
    release.send(true).expect("test: release provider");
    let held = tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("test: writer hold did not start");
    assert!(held.is_ok(), "writer hold dropped");
    let mut frame = Value::Null;
    let look = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < look {
        let remain = look.saturating_duration_since(tokio::time::Instant::now());
        let Ok(next) = tokio::time::timeout(remain, host.recv()).await else {
            break;
        };
        if next.get("method").is_some() {
            frame = next;
            break;
        }
    }
    assert!(frame.get("method").is_some(), "held frame was not a request");
    host.send(&json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "inbound.message_deleted",
        "params": {
            "conversation_id": "conv-1",
            "message_id": "m-hold",
            "deleted_by": sender(),
            "timestamp_ms": 2
        }
    }))
    .await;
    ack(&mut host, &frame).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut erased = false;
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remain.is_zero() {
            break;
        }
        let Ok(frame) = tokio::time::timeout(remain, host.recv()).await else {
            break;
        };
        seen.push(frame.clone());
        if frame
            .get("result")
            .and_then(|item| item.get("erased"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            erased = true;
            break;
        }
        if frame.get("method").is_some() {
            ack(&mut host, &frame).await;
        }
    }
    assert!(erased, "delete did not finish within 5s: {seen:?}");
    let db = dir.path().join("memory").join("brain.db");
    let wal = dir.path().join("memory").join("brain.db-wal");
    assert!(
        !file_contains(
            &db,
            RichChannel::inbound_idempotency_key(channel.as_ref(), "conv-1", "m-hold")
                .expect("test: input key")
                .as_bytes()
        ),
        "message id is still in {}",
        db.display()
    );
    assert!(
        !file_contains(
            &wal,
            RichChannel::inbound_idempotency_key(channel.as_ref(), "conv-1", "m-hold")
                .expect("test: input key")
                .as_bytes()
        ),
        "message id is still in {}",
        wal.display()
    );
    assert!(!dir_has(dir.path(), b"ramflux-plaintext-marker"));
}

struct HoldProvider {
    hits: Arc<AtomicUsize>,
    texts: Arc<Mutex<Vec<String>>>,
    release: tokio::sync::watch::Receiver<bool>,
    entered: tokio::sync::watch::Sender<usize>,
}

impl HoldProvider {
    fn new() -> (
        Arc<Self>,
        Arc<AtomicUsize>,
        Arc<Mutex<Vec<String>>>,
        tokio::sync::watch::Sender<bool>,
        tokio::sync::watch::Receiver<usize>,
    ) {
        let hits = Arc::new(AtomicUsize::new(0));
        let texts = Arc::new(Mutex::new(Vec::new()));
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);
        let (entered_tx, entered_rx) = tokio::sync::watch::channel(0usize);
        let provider = Arc::new(Self {
            hits: Arc::clone(&hits),
            texts: Arc::clone(&texts),
            release: release_rx,
            entered: entered_tx,
        });
        (provider, hits, texts, release_tx, entered_rx)
    }

    async fn wait_for_release(&self) {
        let mut release = self.release.clone();
        while !*release.borrow() {
            if release.changed().await.is_err() {
                break;
            }
        }
    }
}

#[async_trait::async_trait]
impl Provider for HoldProvider {
    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        self.texts.lock().push(message.to_string());
        let hits = self.hits.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        let _ = self.entered.send(hits);
        self.wait_for_release().await;
        Ok("held-reply".to_string())
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        let user = messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.content.clone())
            .unwrap_or_default();
        self.texts.lock().push(user);
        let hits = self.hits.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        let _ = self.entered.send(hits);
        self.wait_for_release().await;
        Ok("held-reply".to_string())
    }
}

fn inbound_message(id: i64, conversation: &str, message_id: &str, text: &str, timestamp_ms: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "inbound.message",
        "params": {
            "conversation_id": conversation,
            "message_id": message_id,
            "sender": sender(),
            "chat": {"conversation_id": conversation, "kind": "dm", "member_count": 2, "mentioned": false},
            "text": text,
            "attachments": [],
            "timestamp_ms": timestamp_ms
        }
    })
}

async fn boot(
    configure: impl FnOnce(&std::path::Path) -> RamfluxConfig,
    provider: Arc<dyn Provider>,
    tools: Vec<Box<dyn Tool>>,
    tiering: crate::config::ToolTieringConfig,
    autonomy: crate::security::AutonomyLevel,
    authorization: &str,
) -> (
    tempfile::TempDir,
    Arc<RamfluxChannel>,
    Arc<crate::memory::SqliteMemory>,
    Host,
) {
    install_log_capture();
    let dir = tempfile::tempdir().expect("test: temp");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("test: mode");
    let mut config = configure(dir.path());
    if config.socket_path.is_none() {
        config.socket_path = Some(dir.path().join("ramflux.sock"));
    }
    let channel = Arc::new(RamfluxChannel::new(config, dir.path()).expect("test: channel"));
    let memory = Arc::new(crate::memory::SqliteMemory::new(dir.path()).expect("test: memory"));
    channel.attach_stores(
        Arc::clone(&memory) as Arc<dyn Memory>,
        Arc::new(Mutex::new(HashMap::new())),
    );
    channel.start().await.expect("test: start socket");
    let mut ctx = runtime_autonomy(
        dir.path(),
        Arc::clone(&channel) as Arc<dyn Channel>,
        provider,
        tools,
        Arc::clone(&memory) as Arc<dyn Memory>,
        tiering,
        autonomy,
    );
    // Declare persona selections independently of the runtime default, so
    // the real model admission path resolves the fake transport's catalog.
    let mut config = ctx.config.load_full().as_ref().clone();
    let identity = Arc::as_ptr(&ctx.provider).cast::<()>() as usize;
    for account in channel.config().accounts.values() {
        if let Some(model) = &account.model {
            config.providers.models.push(
                toml::from_str(&format!(
                    "provider = \"test-provider\"\nmodel = {model:?}\noperations = [\"chat\"]\nvision_input = true\n"
                ))
                .expect("test: persona catalog"),
            );
            config.cost.prices.insert(
                format!("custom:http://127.0.0.1/prx-channel-fixture-{identity:x}/{model}"),
                crate::config::schema::ModelPricing {
                    input: 1.0,
                    output: 1.0,
                    cache_write: 1.0,
                    cache_read: 1.0,
                },
            );
        }
    }
    Arc::make_mut(&mut ctx).config = crate::config::new_shared(config);
    spawn_turns(channel.clone(), ctx);
    let mut host = Host::connect(channel.socket_path()).await;
    let _ = hello(&mut host, authorization).await;
    (dir, channel, memory, host)
}

fn recent_logs() -> String {
    let logs = captured_logs().lock().expect("test: log capture").clone();
    String::from_utf8_lossy(logs.get(logs.len().saturating_sub(16_384)..).unwrap_or_default()).into_owned()
}

async fn wait_hits(
    host: &mut Host,
    hits: &AtomicUsize,
    want: usize,
    entered: &mut tokio::sync::watch::Receiver<usize>,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while hits.load(Ordering::SeqCst) < want && tokio::time::Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        tokio::select! {
            _ = entered.changed() => {}
            frame = tokio::time::timeout(remain, host.recv()) => {
                if let Ok(frame) = frame {
                    if frame.get("method").is_some() {
                        ack(host, &frame).await;
                    }
                }
            }
        }
    }
    assert!(
        hits.load(Ordering::SeqCst) >= want,
        "provider was called {} times",
        hits.load(Ordering::SeqCst)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_holds_the_second_message_until_the_first_finishes() {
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
    host.send(&inbound_message(3, "conv-1", "m1", "first", 1)).await;
    wait_hits(&mut host, &hits, 1, &mut entered).await;
    host.send(&inbound_message(4, "conv-1", "m2", "second", 2)).await;
    let queued = recv_id(&mut host, 4, false).await;
    assert_eq!(queued["result"]["ok"], true);
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the second message started a turn");
    release.send(true).expect("test: release");
    wait_hits(&mut host, &hits, 2, &mut entered).await;
}

async fn recv_id(host: &mut Host, id: i64, ack_methods: bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(frame) = tokio::time::timeout(remain, host.recv()).await else {
            break;
        };
        seen.push(frame.clone());
        if frame.get("id").and_then(Value::as_i64) == Some(id) {
            return frame;
        }
        if ack_methods && frame.get("method").is_some() {
            ack(host, &frame).await;
        }
    }
    panic!("response {id} did not arrive: {seen:?}");
}

fn memory_principal() -> crate::memory::MemoryPrincipal {
    crate::memory::MemoryPrincipal {
        workspace_id: "ws".to_string(),
        agent_id: None,
        persona_id: None,
        session_key: None,
        channel: None,
        sender: None,
        owner_id: None,
        require_owner_match: false,
        legacy_session_key: None,
        agent_partition: None,
    }
}

mod queue_slots;
