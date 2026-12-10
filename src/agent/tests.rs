//! End-to-end integration tests for the embedded `Agent` turn lifecycle, tool dispatchers, and sub-agent cleanup.

#![cfg(test)] // embedded-turn-integration-suite
#![allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::indexing_slicing,
    clippy::needless_collect,
    clippy::print_stderr,
    clippy::print_stdout,
    clippy::unreadable_literal,
    clippy::unwrap_used
)]

use crate::agent::agent::Agent;
use crate::agent::dispatcher::{NativeToolDispatcher, ToolDispatcher, XmlToolDispatcher};
use crate::channels::traits::{Channel, ChannelMessage, SendMessage};
use crate::config::{AgentConfig, MemoryConfig, TaskRoutingConfig, TaskRoutingIntentConfig, TaskRoutingRule};
use crate::memory::{self, Memory, MemoryCategory};
use crate::observability::{NoopObserver, Observer};
use crate::providers::{ChatMessage, ChatRequest, ChatResponse, ConversationMessage};
use crate::providers::{Provider, ProviderCapabilities, ToolCall, ToolResultMessage};
use crate::tools::{SessionsSpawnTool, Tool, ToolResult};
use anyhow::Result;
use async_trait::async_trait as prx_async_trait;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TURN_TEST_TIMEOUT: Duration = Duration::from_secs(30);
const PROVIDER_ERR_SENTINEL: &str = "provider error";

fn ok_tool_out(body: impl Into<String>) -> ToolResult {
    let mut res = ToolResult {
        success: false,
        output: body.into(),
        error: Option::None,
    };
    res.success = true;
    res
}

fn err_tool_out(reason: &str) -> ToolResult {
    let mut res = ToolResult {
        success: true,
        output: String::default(),
        error: Some(String::from(reason)),
    };
    res.success = false;
    res
}

fn make_tool_call(cid: &str, cname: &str, cargs: &str) -> ToolCall {
    ToolCall {
        id: String::from(cid),
        name: String::from(cname),
        arguments: String::from(cargs),
    }
}

fn make_tool_result_msg(cid: &str, body: &str) -> ToolResultMessage {
    ToolResultMessage {
        tool_call_id: String::from(cid),
        content: String::from(body),
    }
}

fn assistant_tool_calls_entry(prose: Option<&str>, calls: Vec<ToolCall>) -> ConversationMessage {
    let text_opt = prose.map(String::from);
    ConversationMessage::r#AssistantToolCalls {
        text: text_opt,
        tool_calls: calls,
    }
}

fn build_chat_response(prose: Option<String>, calls: Vec<ToolCall>) -> ChatResponse {
    let mut empty = ChatResponse {
        text: Option::None,
        tool_calls: Vec::new(),
        reasoning_content: Option::None,
    };
    empty.text = prose;
    empty.tool_calls = calls;
    empty
}

fn native_wire() -> Box<dyn ToolDispatcher> {
    Box::new(NativeToolDispatcher)
}

fn finalize_agent(builder: crate::agent::agent::AgentBuilder) -> Agent {
    builder.build().expect("test: build embedded Agent")
}

/// Deterministic queued provider stub returning scripted [`ChatResponse`] frames in FIFO order.
struct QueuedStubProvider {
    pending_replies: Mutex<VecDeque<ChatResponse>>,
    captured_wire: Mutex<Vec<Vec<ChatMessage>>>,
}

impl QueuedStubProvider {
    fn from_frames(frames: impl IntoIterator<Item = ChatResponse>) -> Self {
        Self {
            // FIFO scripted queue
            pending_replies: Mutex::new(frames.into_iter().collect()),
            captured_wire: Mutex::new(Vec::new()),
        }
    }
}

#[prx_async_trait]
impl Provider for QueuedStubProvider {
    async fn r#chat_with_system(
        &'_ self,
        _sys: Option<&'_ str>,
        _msg: &'_ str,
        _mdl: &'_ str,
        _temp: f64,
    ) -> anyhow::Result<String> {
        Ok(String::from("stub-system-reply"))
    }

    async fn chat(&'_ self, req: ChatRequest<'_>, _mdl: &'_ str, _temp: f64) -> anyhow::Result<ChatResponse> {
        self.captured_wire
            .lock()
            .expect("test: lock captured_wire")
            .push(req.messages.to_vec());
        let next_frame = self
            .pending_replies
            .lock()
            .expect("test: lock pending_replies")
            .pop_front()
            .unwrap_or_else(|| plain_reply("done"));
        Ok(next_frame)
    }
}

/// Native-tool provider stub that records wire requests across multi-turn causal entrypoint proofs.
struct NativeEntrypointProvider {
    queued: Mutex<VecDeque<ChatResponse>>,
    observed_requests: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
}

impl NativeEntrypointProvider {
    fn with_frames(frames: Vec<ChatResponse>) -> (Self, Arc<Mutex<Vec<Vec<ChatMessage>>>>) {
        let observed = Arc::new(Mutex::new(Vec::new()));
        let instance = Self {
            queued: Mutex::new(VecDeque::from(frames)),
            observed_requests: Arc::clone(&observed),
        };
        (instance, observed)
    }
}

#[prx_async_trait]
impl Provider for NativeEntrypointProvider {
    fn capabilities(&'_ self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: true,
            vision: false,
        }
    }

    async fn r#chat_with_system(
        &'_ self,
        _sys: Option<&'_ str>,
        _msg: &'_ str,
        _mdl: &'_ str,
        _temp: f64,
    ) -> anyhow::Result<String> {
        anyhow::bail!("entrypoint fixture must use the shared native tool loop")
    }

    async fn chat(&'_ self, req: ChatRequest<'_>, _mdl: &'_ str, _temp: f64) -> anyhow::Result<ChatResponse> {
        self.observed_requests
            .lock()
            .expect("test: lock observed_requests")
            .push(req.messages.to_vec());
        let reply = self
            .queued
            .lock()
            .expect("test: lock queued")
            .pop_front()
            .unwrap_or_else(|| plain_reply("follow-up complete"));
        Ok(reply)
    }
}

struct NullEntryChannel;

#[prx_async_trait]
impl Channel for NullEntryChannel {
    fn name(&'_ self) -> &'_ str {
        "agent-entry"
    }

    async fn send(&'_ self, _outbound: &'_ SendMessage) -> anyhow::Result<()> {
        Ok(())
    }

    async fn listen(&'_ self, _sink: tokio::sync::mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Provider stub that unconditionally fails with `"provider error"`.
struct AlwaysErrProvider;

#[prx_async_trait]
impl Provider for AlwaysErrProvider {
    async fn r#chat_with_system(
        &'_ self,
        _sys: Option<&'_ str>,
        _msg: &'_ str,
        _mdl: &'_ str,
        _temp: f64,
    ) -> anyhow::Result<String> {
        Err(anyhow::anyhow!("{PROVIDER_ERR_SENTINEL}"))
    }

    async fn chat(&'_ self, _req: ChatRequest<'_>, _mdl: &'_ str, _temp: f64) -> anyhow::Result<ChatResponse> {
        Err(anyhow::anyhow!("{PROVIDER_ERR_SENTINEL}"))
    }
}

/// Echo tool returning the `"message"` string argument.
struct StubEchoTool;

#[prx_async_trait]
impl Tool for StubEchoTool {
    fn name(&'_ self) -> &'_ str {
        const TOOL_ID: &str = "echo";
        TOOL_ID
    }

    fn description(&'_ self) -> &'_ str {
        "Returns the supplied message field"
    }

    fn parameters_schema(&'_ self) -> serde_json::Value {
        let raw_schema = r#"{"type":"object","additionalProperties":false,"properties":{"message":{"type":"string"}}}"#;
        serde_json::from_str(raw_schema).expect("test: echo schema json")
    }

    async fn execute(&'_ self, input: serde_json::Value) -> anyhow::Result<ToolResult> {
        let key_name = "message";
        let echoed = input
            .get(key_name)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("(empty)");
        Ok(ok_tool_out(echoed))
    }
}

/// Tool returning `ToolResult { success: false, .. }` without raising an `Err`.
struct SoftFailureTool;

#[prx_async_trait]
impl Tool for SoftFailureTool {
    fn name(&'_ self) -> &'_ str {
        const TOOL_ID: &str = "fail";
        TOOL_ID
    }

    fn description(&'_ self) -> &'_ str {
        "Returns a structured tool failure"
    }

    fn parameters_schema(&'_ self) -> serde_json::Value {
        empty_object_schema()
    }

    async fn execute(&'_ self, _input: serde_json::Value) -> anyhow::Result<ToolResult> {
        Ok(err_tool_out("deliberate soft failure"))
    }
}

/// Tool returning an `Err` from `execute` to test error-branch recovery.
struct HardErrTool;

#[prx_async_trait]
impl Tool for HardErrTool {
    fn name(&'_ self) -> &'_ str {
        const TOOL_ID: &str = "panicker";
        TOOL_ID
    }

    fn description(&'_ self) -> &'_ str {
        "Raises an anyhow error during execution"
    }

    fn parameters_schema(&'_ self) -> serde_json::Value {
        empty_object_schema()
    }

    async fn execute(&'_ self, _input: serde_json::Value) -> anyhow::Result<ToolResult> {
        anyhow::bail!("hard execution error")
    }
}

/// Tool incrementing a shared call counter on each invocation.
struct InvocationCounterTool {
    invocations: Arc<Mutex<usize>>,
}

impl InvocationCounterTool {
    fn create() -> (Self, Arc<Mutex<usize>>) {
        let shared = Arc::new(Mutex::new(0_usize));
        (
            Self {
                invocations: Arc::clone(&shared),
            },
            shared,
        )
    }
}

#[prx_async_trait]
impl Tool for InvocationCounterTool {
    fn name(&'_ self) -> &'_ str {
        "counter"
    }

    fn description(&'_ self) -> &'_ str {
        "Increments an invocation counter"
    }

    fn parameters_schema(&'_ self) -> serde_json::Value {
        empty_object_schema()
    }

    async fn execute(&'_ self, _input: serde_json::Value) -> anyhow::Result<ToolResult> {
        let mut slot = self.invocations.lock().expect("test: lock counter");
        *slot += 1;
        let current = *slot;
        Ok(ok_tool_out(format!("invocation #{current}")))
    }
}

struct RecordingSessionsSpawnStub {
    recorded_args: Arc<Mutex<Vec<serde_json::Value>>>,
}

#[prx_async_trait]
impl Tool for RecordingSessionsSpawnStub {
    fn name(&'_ self) -> &'_ str {
        "sessions_spawn"
    }

    fn description(&'_ self) -> &'_ str {
        "Stub sub-agent spawner"
    }

    fn parameters_schema(&'_ self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }

    async fn execute(&'_ self, input: serde_json::Value) -> anyhow::Result<ToolResult> {
        self.recorded_args.lock().expect("test: lock recorded_args").push(input);
        Ok(ok_tool_out(
            "Sub-agent spawned in process mode (run_id: run-123). Will announce result when complete.",
        ))
    }
}

fn empty_object_schema() -> serde_json::Value {
    let raw_schema = r#"{"type":"object","additionalProperties":false,"properties":{}}"#;
    serde_json::from_str(raw_schema).expect("test: empty schema json")
}

fn noop_memory(dir: &std::path::Path) -> Arc<dyn Memory> {
    let mut mem_cfg = MemoryConfig::default();
    mem_cfg.backend = String::from("none");
    Arc::from(memory::create_memory(&mem_cfg, dir, Option::None).expect("test: create noop memory"))
}

fn sqlite_workspace_memory() -> (Arc<dyn Memory>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("test: create workspace tempdir");
    let mut mem_cfg = MemoryConfig::default();
    mem_cfg.backend = String::from("sqlite");
    let store =
        Arc::from(memory::create_memory(&mem_cfg, dir.path(), Option::None).expect("test: create sqlite memory"));
    (store, dir)
}

fn noop_observer() -> Arc<dyn Observer> {
    let sink: Arc<dyn Observer> = Arc::new(NoopObserver);
    sink
}

struct WorkspaceAgent {
    inner: Agent,
    dir: tempfile::TempDir,
}

impl std::ops::Deref for WorkspaceAgent {
    type Target = Agent;
    fn deref(&'_ self) -> &'_ Self::Target {
        &self.inner
    }
}

impl std::ops::DerefMut for WorkspaceAgent {
    fn deref_mut(&'_ mut self) -> &'_ mut Self::Target {
        &mut self.inner
    }
}

fn readonly_runtime_cfg(root: &std::path::Path) -> crate::config::Config {
    let mut cfg = crate::config::Config::default();
    cfg.workspace_dir = root.to_path_buf();
    cfg.config_path = root.join("config.toml");
    cfg.default_model = Some(String::from("prx-local-model"));
    cfg.memory.auto_save = false;
    cfg.autonomy.level = crate::security::AutonomyLevel::ReadOnly;
    cfg.cost.prices.insert(
        String::from("prx-local-model"),
        crate::config::schema::ModelPricing {
            input: 1.0,
            output: 1.0,
            cache_write: 1.0,
            cache_read: 1.0,
        },
    );
    cfg.providers.models.push(crate::config::schema::ProviderModelConfig {
        provider: String::from("ollama"),
        model: Some(String::from("prx-local-model")),
        operations: Some(vec![crate::config::schema::ModelOperationSetting::Chat]),
        native_tools: Some(true),
        vision_input: Option::None,
        streaming: Option::None,
        structured_output: Option::None,
        tool_schema_dialect: Option::None,
        tool_call_dialect: Option::None,
        context_window: Option::None,
    });
    cfg
}

fn full_autonomy_runtime_cfg(root: &std::path::Path) -> crate::config::Config {
    let mut cfg = readonly_runtime_cfg(root);
    cfg.autonomy.level = crate::security::AutonomyLevel::Full;
    cfg
}

fn assemble_agent(
    model_provider: Box<dyn Provider>,
    tool_list: Vec<Box<dyn Tool>>,
    wire_dispatcher: Box<dyn ToolDispatcher>,
) -> WorkspaceAgent {
    let (store, dir) = sqlite_workspace_memory();
    let builder = Agent::builder()
        .runtime_config(readonly_runtime_cfg(dir.path()), "ollama")
        .provider(model_provider)
        .tools(tool_list)
        .memory(store)
        .observer(noop_observer())
        .tool_dispatcher(wire_dispatcher);
    WorkspaceAgent {
        inner: finalize_agent(builder),
        dir,
    }
}

fn assemble_agent_with_autosave(
    model_provider: Box<dyn Provider>,
    store: Arc<dyn Memory>,
    autosave_on: bool,
    root: &std::path::Path,
) -> crate::agent::agent::Agent {
    let builder = crate::agent::agent::Agent::builder()
        .runtime_config(readonly_runtime_cfg(root), "ollama")
        .provider(model_provider)
        .tools(Vec::new())
        .memory(store)
        .observer(noop_observer())
        .tool_dispatcher(native_wire())
        .workspace_dir(root.to_path_buf())
        .auto_save(autosave_on);
    finalize_agent(builder)
}

fn assemble_agent_with_cfg(model_provider: Box<dyn Provider>, agent_cfg: AgentConfig) -> WorkspaceAgent {
    let (store, dir) = sqlite_workspace_memory();
    let builder = Agent::builder()
        .runtime_config(readonly_runtime_cfg(dir.path()), "ollama")
        .provider(model_provider)
        .tools(Vec::new())
        .memory(store)
        .observer(noop_observer())
        .tool_dispatcher(native_wire())
        .config(agent_cfg);
    WorkspaceAgent {
        inner: finalize_agent(builder),
        dir,
    }
}

fn native_tool_reply(invocations: Vec<ToolCall>) -> ChatResponse {
    build_chat_response(Some(String::default()), invocations)
}

fn plain_reply(body: &str) -> ChatResponse {
    build_chat_response(Some(String::from(body)), Vec::new())
}

fn xml_guided_reply(tool_name: &str, json_args: &str) -> ChatResponse {
    let payload = format!("<tool_call>\n{{\"name\": \"{tool_name}\", \"arguments\": {json_args}}}\n</tool_call>");
    plain_reply(&payload)
}

#[tokio::test(flavor = "current_thread")]
async fn turn_returns_text_when_no_tools_called() -> anyhow::Result<()> {
    Box::pin(tokio::time::timeout(TURN_TEST_TIMEOUT, async {
        let stub = Box::new(QueuedStubProvider::from_frames([plain_reply("Hello world")]));
        let mut harness = assemble_agent(stub, vec![Box::new(StubEchoTool)], Box::new(NativeToolDispatcher));

        let answer = harness.turn("hi").await?;
        assert_eq!(answer, "Hello world", "test: direct text response");

        let conn = rusqlite::Connection::open_with_flags(
            harness.dir.path().join("memory/brain.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let user_events: i64 = conn.query_row(
            "SELECT COUNT(*) FROM message_events WHERE role = 'user' AND event_type = 'message.created'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(user_events, 1, "test: single user message.created row recorded");

        let (src, chan, snd, body, sess_key, owner): (String, String, String, String, String, String) = conn
            .query_row(
                "SELECT source, channel, sender, content, session_key, owner_id \
                 FROM message_events WHERE role = 'user' AND event_type = 'message.created'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )?;
        assert_eq!(
            (src.as_str(), chan.as_str(), snd.as_str(), body.as_str()),
            ("agent", "agent_api", "embedded-caller", "hi"),
            "test: embedded API records its own source tuple"
        );
        assert!(sess_key.starts_with("agent_api:"), "test: agent_api session prefix");
        assert!(!owner.is_empty(), "test: owner_id stamped");
        Ok::<(), anyhow::Error>(())
    }))
    .await
    .expect("test: turn_returns_text_when_no_tools_called deadline")
}

#[tokio::test(flavor = "current_thread")]
async fn default_causal_embedded_turn_runs_delegate_child_and_confirms_cleanup() -> Result<()> {
    use crate::providers::credential_probe::{CredentialProbe, PROBE_MODEL};

    let (memory, workspace) = sqlite_workspace_memory();
    let child_probe = CredentialProbe::start_replying("delegate child complete").await;
    let child_provider = child_probe.custom_provider();
    let mut config = full_autonomy_runtime_cfg(workspace.path());
    config.providers.models.push(serde_json::from_value(serde_json::json!({
        "provider": child_provider,
        "model": PROBE_MODEL,
        "operations": ["chat"],
        "native_tools": false
    }))?);
    config.cost.prices.insert(
        format!("{child_provider}/{PROBE_MODEL}"),
        crate::config::schema::ModelPricing {
            input: 1.0,
            output: 1.0,
            cache_write: 1.0,
            cache_read: 1.0,
        },
    );
    let agents = HashMap::from([(
        "worker".to_owned(),
        crate::config::DelegateAgentConfig {
            rf_account_id: Option::None,
            messaging: crate::config::schema::AgentMessaging::default(),
            approval_wait_secs: 600,
            limits: crate::config::AgentLimits::default(),
            provider: child_provider,
            model: PROBE_MODEL.to_owned(),
            system_prompt: Option::None,
            api_key: Option::None,
            credential_ref: Option::None,
            temperature: Option::None,
            max_depth: 3,
            agentic: false,
            allowed_tools: Vec::new(),
            identity_dir: Option::None,
            memory_scope: Option::None,
            spawn_enabled: Option::None,
            enabled: true,
            autonomy: Option::None,
            parent: Option::None,
            profile: Option::None,
            skills: Option::None,
            tool_approvals: std::collections::BTreeMap::new(),
        },
    )]);
    config.agents = agents.clone();
    let security = Arc::new(crate::security::SecurityPolicy::from_config(
        &config.autonomy,
        workspace.path(),
    ));
    let delegate = crate::tools::DelegateTool::new(agents, Arc::clone(&security))
        .with_configured_providers(&crate::providers::ConfiguredProviders::from_config(&config))
        .with_model_catalog(crate::providers::selection::catalog_for(&config))
        .with_hint_config(&config)
        .with_reliability(config.reliability.clone())
        .with_multimodal_config(config.multimodal.clone())
        .with_shared_memory(Arc::clone(&memory))
        .with_event_recording(config.memory.event_recording_config());
    let (parent, parent_requests) = NativeEntrypointProvider::with_frames(vec![
        native_tool_reply(vec![ToolCall {
            id: "delegate-call".to_owned(),
            name: "delegate".to_owned(),
            arguments: serde_json::json!({"agent":"worker", "prompt":"inspect the child request"}).to_string(),
        }]),
        plain_reply("delegate parent complete"),
    ]);
    let mut agent = Agent::builder()
        .runtime_config(config, "ollama")
        .provider(Box::new(parent))
        .tools(vec![Box::new(delegate)])
        .memory(memory)
        .observer(noop_observer())
        .tool_dispatcher(native_wire())
        .security_policy(security)
        .build()?;

    let reply = agent
        .turn("use delegate with worker to inspect the child request")
        .await?;
    assert_eq!(reply, "delegate parent complete", "test: parent reply");
    assert_eq!(
        child_probe
            .requests()
            .iter()
            .filter(|request| request.path.contains("chat/completions"))
            .count(),
        1,
        "the configured Delegate child must make one real provider request"
    );
    assert!(
        parent_requests
            .lock()
            .expect("test: lock parent_requests")
            .iter()
            .any(|messages| messages
                .iter()
                .any(|message| message.role == "tool" && message.content.contains("delegate child complete"))),
        "the parent model must receive the real Delegate child result"
    );
    assert_eq!(
        agent.turn("hello after delegate cleanup").await?,
        "follow-up complete",
        "a follow-up turn proves the prior entrypoint cleanup acknowledgement settled"
    );
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn default_causal_embedded_turn_runs_sealed_spawn_child_and_confirms_cleanup() -> Result<()> {
    use crate::providers::credential_probe::{CredentialProbe, PROBE_MODEL};

    let (memory, workspace) = sqlite_workspace_memory();
    let child_probe = CredentialProbe::start_replying("spawn child complete").await;
    let provider_name = child_probe.custom_provider();
    let mut config = full_autonomy_runtime_cfg(workspace.path());
    config.default_provider = Some(provider_name.clone());
    config.default_model = Some(PROBE_MODEL.to_owned());
    config.reliability.provider_retries = 0;
    config.providers.models.push(serde_json::from_value(serde_json::json!({
        "provider": provider_name,
        "model": PROBE_MODEL,
        "operations": ["chat"],
        "native_tools": true
    }))?);
    config.cost.prices.insert(
        format!("{provider_name}/{PROBE_MODEL}"),
        crate::config::schema::ModelPricing {
            input: 1.0,
            output: 1.0,
            cache_write: 1.0,
            cache_read: 1.0,
        },
    );
    let security = Arc::new(crate::security::SecurityPolicy::from_config(
        &config.autonomy,
        workspace.path(),
    ));
    let model_catalog = crate::providers::selection::catalog_for(&config);
    let resolved = crate::providers::selection::check(
        &config,
        &provider_name,
        PROBE_MODEL,
        &crate::providers::catalog::Requirement::chat().with(crate::providers::catalog::Feature::NativeTools),
        crate::providers::catalog::UnknownPolicy::Invocation,
    )?;
    let child_provider: Arc<dyn Provider> = Arc::from(crate::providers::create_provider_for(
        &resolved,
        &model_catalog,
        &config.reliability,
        &config.cost,
        &crate::providers::provider_runtime_options_from_config(&config),
    )?);
    let spawn = SessionsSpawnTool::new(
        Arc::new(NullEntryChannel),
        &provider_name,
        PROBE_MODEL,
        0.0,
        Arc::clone(&security),
        workspace.path().to_path_buf(),
        config.multimodal.clone(),
        HashMap::new(),
        Option::None,
        crate::providers::provider_runtime_options_from_config(&config),
        config.sessions_spawn.clone(),
    )
    .with_test_parent_provider(child_provider)
    .with_configured_providers(&crate::providers::ConfiguredProviders::from_config(&config))
    .with_model_catalog(model_catalog)
    .with_hint_config(&config)
    .with_shared_memory(Arc::clone(&memory))
    .with_event_recording(config.memory.event_recording_config())
    .with_process_recovery(true)?;
    let runs = spawn.active_runs_arc();
    let child_registry = Arc::new(Vec::<Box<dyn Tool>>::new());
    assert!(spawn.tools_handle().set(&child_registry), "test: bind child registry");
    let (parent, parent_requests) = NativeEntrypointProvider::with_frames(vec![
        native_tool_reply(vec![ToolCall {
            id: "spawn-call".to_owned(),
            name: "sessions_spawn".to_owned(),
            arguments: serde_json::json!({
                "action":"spawn",
                "task":"complete the sealed child task",
                "mode":"task"
            })
            .to_string(),
        }]),
        plain_reply("spawn parent complete"),
    ]);
    let mut agent = Agent::builder()
        .runtime_config(config, provider_name)
        .provider(Box::new(parent))
        .tools(vec![Box::new(spawn)])
        .memory(memory)
        .observer(noop_observer())
        .tool_dispatcher(native_wire())
        .security_policy(security)
        .build()?;

    let reply = agent.turn("use sessions_spawn for the sealed child task").await?;
    assert_eq!(reply, "spawn parent complete", "test: spawn parent reply");
    assert!(
        parent_requests
            .lock()
            .expect("test: lock parent_requests")
            .iter()
            .any(|messages| messages
                .iter()
                .any(|message| message.role == "tool" && message.content.contains("Sub-agent spawned"))),
        "the parent model must receive the real sessions_spawn result"
    );
    let settlement = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let settled = runs.read().await.first().is_some_and(|run| {
                matches!(run.status, crate::tools::sessions_spawn::SubAgentStatus::Completed(_))
                    && run.task_control.as_ref().and_then(|control| control.finalization())
                        == Some(crate::tools::sessions_spawn::TaskFinalization::Natural)
            });
            if settled {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if settlement.is_err() {
        let snapshot = runs.read().await;
        panic!(
            "the independent sessions_spawn owner did not confirm natural child cleanup: requests={:?} runs={snapshot:?}",
            child_probe.requests()
        );
    }
    assert_eq!(
        child_probe
            .requests()
            .iter()
            .filter(|request| request.path.contains("chat/completions"))
            .count(),
        1,
        "the spawned child must make exactly one real provider request"
    );
    let runs_guard = runs.read().await;
    let child = runs_guard
        .first()
        .expect("the real sessions_spawn tool must register its child");
    assert!(
        matches!(&child.status, crate::tools::sessions_spawn::SubAgentStatus::Completed(text) if text == "spawn child complete"),
        "the registered child must reach its natural terminal result: {:?}",
        child.status
    );
    assert_eq!(
        child.task_control.as_ref().and_then(|control| control.finalization()),
        Some(crate::tools::sessions_spawn::TaskFinalization::Natural),
        "the independent child owner must confirm natural cleanup"
    );
    drop(runs_guard);
    assert_eq!(
        agent.turn("hello after spawn cleanup").await?,
        "follow-up complete",
        "a follow-up turn proves the prior entrypoint cleanup acknowledgement settled"
    );
    assert!(
        child_registry.is_empty(),
        "the sealed child registry remains the admitted strict subset"
    );
    Ok(())
}

struct OfferedToolsSpyProvider {
    advertised: Arc<Mutex<Vec<String>>>,
    frames: Mutex<VecDeque<ChatResponse>>,
}

#[prx_async_trait]
impl Provider for OfferedToolsSpyProvider {
    fn capabilities(&'_ self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: true,
            vision: false,
        }
    }

    async fn r#chat_with_system(
        &'_ self,
        _sys: Option<&'_ str>,
        _msg: &'_ str,
        _mdl: &'_ str,
        _temp: f64,
    ) -> anyhow::Result<String> {
        anyhow::bail!("offered-tools spy uses native chat")
    }

    async fn chat(&'_ self, req: ChatRequest<'_>, _mdl: &'_ str, _temp: f64) -> anyhow::Result<ChatResponse> {
        let mut guard = self.advertised.lock().expect("test: lock advertised");
        if guard.is_empty() {
            *guard = req.tools.unwrap_or(&[]).iter().map(|s| s.name.clone()).collect();
        }
        drop(guard);
        let reply = self
            .frames
            .lock()
            .expect("test: lock frames")
            .pop_front()
            .unwrap_or_else(|| plain_reply("spawned"));
        Ok(reply)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn heavy_task_routing_and_always_include_dispatch_sessions_spawn() {
    Box::pin(tokio::time::timeout(TURN_TEST_TIMEOUT, async {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let advertised = Arc::new(Mutex::new(Vec::new()));
        let spy = Box::new(OfferedToolsSpyProvider {
            advertised: Arc::clone(&advertised),
            frames: Mutex::new(VecDeque::from([
                native_tool_reply(vec![ToolCall {
                    id: String::from("sp-1"),
                    name: String::from("sessions_spawn"),
                    arguments: String::from(r#"{"action":"spawn"}"#),
                }]),
                plain_reply("spawned"),
            ])),
        });
        let (store, ws) = sqlite_workspace_memory();
        let mut cfg = full_autonomy_runtime_cfg(ws.path());
        cfg.tool_tiering.always_include.push(String::from("sessions_spawn"));
        let mut direct_agent = Agent::builder()
            .runtime_config(cfg, "ollama")
            .provider(spy)
            .tools(vec![Box::new(RecordingSessionsSpawnStub {
                recorded_args: Arc::clone(&recorded),
            })])
            .memory(store)
            .observer(noop_observer())
            .tool_dispatcher(native_wire())
            .build()
            .expect("test: build direct sessions_spawn agent");
        let _ = direct_agent
            .turn("please fix this bug for me")
            .await
            .expect("test: execute heavy turn");
        assert!(
            advertised
                .lock()
                .expect("test: lock advertised")
                .iter()
                .any(|t| t == "sessions_spawn"),
            "test: sessions_spawn advertised to model"
        );
        assert_eq!(
            recorded.lock().expect("test: lock recorded").len(),
            1,
            "test: stub invoked once"
        );

        let routed_calls = Arc::new(Mutex::new(Vec::new()));
        let (routed_store, routed_ws) = sqlite_workspace_memory();
        let mut routed_cfg = full_autonomy_runtime_cfg(routed_ws.path());
        routed_cfg
            .tool_tiering
            .always_include
            .push(String::from("sessions_spawn"));
        let mut routed_agent = Agent::builder()
            .runtime_config(routed_cfg, "ollama")
            .provider(Box::new(AlwaysErrProvider))
            .tools(vec![Box::new(RecordingSessionsSpawnStub {
                recorded_args: Arc::clone(&routed_calls),
            })])
            .memory(routed_store)
            .observer(noop_observer())
            .tool_dispatcher(native_wire())
            .task_routing_config(TaskRoutingConfig {
                default_intent: TaskRoutingIntentConfig::Simple,
                rules: vec![TaskRoutingRule {
                    keywords: vec![String::from("fix"), String::from("deploy")],
                    intent: TaskRoutingIntentConfig::Delegate,
                    model_hint: Option::None,
                    sub_agent_model: Some(String::from("prx-sub-model")),
                    priority: 10,
                }],
            })
            .build()
            .expect("test: build task-routed delegate agent");

        let delegate_out = routed_agent
            .turn("please fix this bug for me")
            .await
            .expect("test: task-routed delegate turn");
        assert!(
            delegate_out.contains("task run-123"),
            "test: delegate response mentions spawned run-123: {delegate_out}"
        );
        let captured = routed_calls.lock().expect("test: lock routed_calls");
        assert_eq!(captured.len(), 1, "test: one routed spawn call");
        assert_eq!(captured[0]["action"], "spawn", "test: spawn action");
        assert_eq!(captured[0]["mode"], "process", "test: process mode");
        assert_eq!(captured[0]["model"], "prx-sub-model", "test: sub_agent_model forwarded");
    }))
    .await
    .expect("test: sessions_spawn routing deadline");
}

#[tokio::test(flavor = "current_thread")]
async fn tool_loop_executes_single_chained_and_batched_invocations() {
    Box::pin(tokio::time::timeout(TURN_TEST_TIMEOUT, async {
        let single_provider = Box::new(QueuedStubProvider::from_frames([
            native_tool_reply(vec![ToolCall {
                id: String::from("call-echo"),
                name: String::from("echo"),
                arguments: String::from(r#"{"message":"tool-payload"}"#),
            }]),
            plain_reply("echo completed"),
        ]));
        let mut single_agent = assemble_agent(
            single_provider,
            vec![Box::new(StubEchoTool)],
            Box::new(NativeToolDispatcher),
        );
        let single_out = single_agent.turn("invoke echo").await.expect("test: single tool turn");
        assert!(!single_out.is_empty(), "test: single tool turn reply");

        let (chain_tool, chain_hits) = InvocationCounterTool::create();
        let chain_call = |cid: &str| {
            native_tool_reply(vec![ToolCall {
                id: String::from(cid),
                name: String::from("counter"),
                arguments: String::from("{}"),
            }])
        };
        let chain_provider = Box::new(QueuedStubProvider::from_frames([
            chain_call("step-1"),
            chain_call("step-2"),
            chain_call("step-3"),
            plain_reply("three sequential steps done"),
        ]));
        let (chain_mem, chain_ws) = sqlite_workspace_memory();
        let mut chain_cfg = full_autonomy_runtime_cfg(chain_ws.path());
        chain_cfg.tool_tiering.always_include.push(String::from("counter"));
        let mut chain_agent = Agent::builder()
            .runtime_config(chain_cfg, "ollama")
            .provider(chain_provider)
            .tools(vec![Box::new(chain_tool)])
            .memory(chain_mem)
            .observer(noop_observer())
            .tool_dispatcher(native_wire())
            .build()
            .expect("test: build chain agent");
        let chain_out = chain_agent
            .turn("run 3 sequential steps")
            .await
            .expect("test: sequential chain turn");
        assert!(!chain_out.is_empty(), "test: chain final reply");
        assert_eq!(
            *chain_hits.lock().expect("test: lock chain_hits"),
            3,
            "test: 3 sequential invocations"
        );

        let (batch_tool, batch_hits) = InvocationCounterTool::create();
        let batch_provider = Box::new(QueuedStubProvider::from_frames([
            native_tool_reply(vec![
                ToolCall {
                    id: String::from("b-1"),
                    name: String::from("counter"),
                    arguments: String::from("{}"),
                },
                ToolCall {
                    id: String::from("b-2"),
                    name: String::from("counter"),
                    arguments: String::from("{}"),
                },
                ToolCall {
                    id: String::from("b-3"),
                    name: String::from("counter"),
                    arguments: String::from("{}"),
                },
            ]),
            plain_reply("batch of three done"),
        ]));
        let (batch_mem, batch_ws) = sqlite_workspace_memory();
        let mut batch_cfg = full_autonomy_runtime_cfg(batch_ws.path());
        batch_cfg.tool_tiering.always_include.push(String::from("counter"));
        let mut batch_agent = Agent::builder()
            .runtime_config(batch_cfg, "ollama")
            .provider(batch_provider)
            .tools(vec![Box::new(batch_tool)])
            .memory(batch_mem)
            .observer(noop_observer())
            .tool_dispatcher(native_wire())
            .build()
            .expect("test: build batch agent");
        let batch_out = batch_agent.turn("run parallel batch").await.expect("test: batch turn");
        assert!(!batch_out.is_empty(), "test: batch final reply");
        assert_eq!(
            *batch_hits.lock().expect("test: lock batch_hits"),
            3,
            "test: all 3 batched calls executed"
        );
    }))
    .await
    .expect("test: tool loop execution deadline");
}

#[tokio::test(flavor = "current_thread")]
async fn tool_and_provider_error_boundaries_recover_or_propagate_cleanly() {
    Box::pin(tokio::time::timeout(TURN_TEST_TIMEOUT, async {
        let unknown_provider = Box::new(QueuedStubProvider::from_frames([
            native_tool_reply(vec![ToolCall {
                id: String::from("u-1"),
                name: String::from("unregistered_capability"),
                arguments: String::from("{}"),
            }]),
            plain_reply("handled missing tool"),
        ]));
        let mut unknown_agent = assemble_agent(
            unknown_provider,
            vec![Box::new(StubEchoTool)],
            Box::new(NativeToolDispatcher),
        );
        let unknown_reply = unknown_agent
            .turn("call unregistered_capability")
            .await
            .expect("test: unknown tool turn recovers");
        assert!(!unknown_reply.is_empty(), "test: unknown tool recovery text");
        let recorded_unknown = unknown_agent.history().iter().any(|entry| {
            matches!(
                entry,
                ConversationMessage::ToolResults(items)
                    if items.iter().any(|item| item.content.contains("unknown tool"))
            )
        });
        assert!(recorded_unknown, "test: history records unknown tool diagnostic");

        let soft_fail_provider = Box::new(QueuedStubProvider::from_frames([
            native_tool_reply(vec![ToolCall {
                id: String::from("sf-1"),
                name: String::from("fail"),
                arguments: String::from("{}"),
            }]),
            plain_reply("recovered after soft failure"),
        ]));
        let mut soft_fail_agent = assemble_agent(
            soft_fail_provider,
            vec![Box::new(SoftFailureTool)],
            Box::new(NativeToolDispatcher),
        );
        let soft_reply = soft_fail_agent
            .turn("trigger soft failure")
            .await
            .expect("test: soft failure turn recovers");
        assert!(!soft_reply.is_empty(), "test: soft failure recovery reply");

        let hard_err_provider = Box::new(QueuedStubProvider::from_frames([
            native_tool_reply(vec![ToolCall {
                id: String::from("he-1"),
                name: String::from("panicker"),
                arguments: String::from("{}"),
            }]),
            plain_reply("recovered after hard error"),
        ]));
        let mut hard_err_agent = assemble_agent(
            hard_err_provider,
            vec![Box::new(HardErrTool)],
            Box::new(NativeToolDispatcher),
        );
        let hard_reply = hard_err_agent
            .turn("trigger hard error")
            .await
            .expect("test: hard error turn recovers");
        assert!(!hard_reply.is_empty(), "test: hard error recovery reply");

        let mut broken_provider_agent =
            assemble_agent(Box::new(AlwaysErrProvider), Vec::new(), Box::new(NativeToolDispatcher));
        let propagated = broken_provider_agent
            .turn("ping failing provider")
            .await
            .expect_err("test: provider error must surface");
        let found_root_cause = propagated.chain().any(|c| c.to_string() == "provider error");
        assert!(found_root_cause, "test: preserved original provider error cause");
    }))
    .await
    .expect("test: error boundaries deadline");
}

#[tokio::test(flavor = "current_thread")]
async fn transcript_retention_system_prompt_idempotence_and_clear_history_hold() {
    Box::pin(tokio::time::timeout(TURN_TEST_TIMEOUT, async {
        let rounds = 11_usize;
        let frames: Vec<ChatResponse> = (0..rounds).map(|_| plain_reply("ack")).collect();
        let mut long_agent = assemble_agent_with_cfg(
            Box::new(QueuedStubProvider::from_frames(frames)),
            AgentConfig::default(),
        );
        assert!(long_agent.history().is_empty(), "test: transcript starts empty");

        for idx in 0..rounds {
            let prompt = format!("turn-{idx}");
            let _ = long_agent.turn(&prompt).await.expect("test: multi-turn step");
        }
        let got_len = long_agent.history().len();
        let want_len = rounds * 2 + 1;
        assert_eq!(got_len, want_len, "test: token-budgeted transcript retention");
        let sys_entries = long_agent
            .history()
            .iter()
            .filter(|e| matches!(e, ConversationMessage::Chat(m) if m.role == "system"))
            .count();
        assert_eq!(sys_entries, 1, "test: system prompt inserted once across turns");

        let mut seq_agent = assemble_agent(
            Box::new(QueuedStubProvider::from_frames([
                native_tool_reply(vec![ToolCall {
                    id: String::from("seq-tc"),
                    name: String::from("echo"),
                    arguments: String::from(r#"{"message":"echo-val"}"#),
                }]),
                plain_reply("final-prose"),
                plain_reply("after-reset"),
            ])),
            vec![Box::new(StubEchoTool)],
            Box::new(NativeToolDispatcher),
        );
        let first_ans = seq_agent.run_single("initial").await.expect("test: run_single turn");
        assert_eq!(first_ans, "final-prose", "test: run_single returns final reply");

        let snap = seq_agent.history();
        assert!(snap.len() >= 5, "test: system + user + call + result + assistant");
        assert!(matches!(&snap[0], ConversationMessage::Chat(m) if m.role == "system"));
        assert!(matches!(&snap[1], ConversationMessage::Chat(m) if m.role == "user"));
        assert!(matches!(&snap[2], ConversationMessage::AssistantToolCalls { .. }));
        assert!(matches!(&snap[3], ConversationMessage::ToolResults(_)));
        assert!(matches!(
            &snap[4],
            ConversationMessage::Chat(m) if m.role == "assistant" && m.content == "final-prose"
        ));

        seq_agent.clear_history();
        assert!(seq_agent.history().is_empty(), "test: clear_history empties transcript");
        let reset_ans = seq_agent.turn("post-clear").await.expect("test: turn after clear");
        assert_eq!(reset_ans, "after-reset", "test: post-clear reply");
        assert!(
            matches!(&seq_agent.history()[0], ConversationMessage::Chat(m) if m.role == "system"),
            "test: system prompt re-inserted after clear_history"
        );
    }))
    .await
    .expect("test: transcript fidelity deadline");
}

#[tokio::test(flavor = "current_thread")]
async fn autosave_persists_only_user_input_when_enabled_and_nothing_when_disabled() {
    Box::pin(tokio::time::timeout(TURN_TEST_TIMEOUT, async {
        let (on_store, on_ws) = sqlite_workspace_memory();
        let mut on_agent = assemble_agent_with_autosave(
            Box::new(QueuedStubProvider::from_frames([plain_reply("noted")])),
            Arc::clone(&on_store),
            true,
            on_ws.path(),
        );
        let statement = "Record maintenance window schedule for Friday";
        let _ = on_agent.turn(statement).await.expect("test: autosave=true turn");

        let saved_rows = on_store
            .list(Some(&MemoryCategory::Conversation), Option::None)
            .await
            .expect("test: list conversation memory");
        assert_eq!(saved_rows.len(), 1, "test: exactly one user row saved");
        assert!(saved_rows[0].key.starts_with("user_msg:"), "test: user_msg key prefix");
        assert_eq!(saved_rows[0].content, statement, "test: user text stored verbatim");
        assert!(
            saved_rows[0]
                .session_id
                .as_deref()
                .is_some_and(|sid| sid.starts_with("agent_api:")),
            "test: stamped with agent_api session id"
        );
        assert!(
            on_store
                .get("assistant_resp")
                .await
                .expect("test: lookup assistant_resp")
                .is_none(),
            "test: assistant output is never auto-saved"
        );

        let (off_store, off_ws) = sqlite_workspace_memory();
        let mut off_agent = assemble_agent_with_autosave(
            Box::new(QueuedStubProvider::from_frames([plain_reply("noted")])),
            Arc::clone(&off_store),
            false,
            off_ws.path(),
        );
        let _ = off_agent.turn(statement).await.expect("test: autosave=false turn");
        let off_rows = off_store
            .list(Some(&MemoryCategory::Conversation), Option::None)
            .await
            .expect("test: list disabled autosave memory");
        assert!(off_rows.is_empty(), "test: zero rows stored when auto_save=false");
    }))
    .await
    .expect("test: autosave deadline");
}

#[tokio::test(flavor = "current_thread")]
async fn xml_dispatcher_empty_response_fail_closed_and_intermediate_text_preservation() {
    Box::pin(tokio::time::timeout(TURN_TEST_TIMEOUT, async {
        let xml_provider = Box::new(QueuedStubProvider::from_frames([
            xml_guided_reply("echo", r#"{"message":"xml-payload"}"#),
            plain_reply("xml loop done"),
        ]));
        let mut xml_agent = assemble_agent(xml_provider, vec![Box::new(StubEchoTool)], Box::new(XmlToolDispatcher));
        let xml_ans = xml_agent.turn("run xml echo").await.expect("test: xml turn");
        assert!(!xml_ans.is_empty(), "test: xml dispatcher completes tool loop");

        for empty_frame in [
            ChatResponse {
                text: Some(String::default()),
                tool_calls: Vec::new(),
                reasoning_content: Option::None,
            },
            ChatResponse {
                text: Option::None,
                tool_calls: Vec::new(),
                reasoning_content: Option::None,
            },
        ] {
            let empty_provider = Box::new(QueuedStubProvider::from_frames([empty_frame.clone(), empty_frame]));
            let mut empty_agent = assemble_agent(empty_provider, Vec::new(), Box::new(NativeToolDispatcher));
            let err = empty_agent
                .turn("hi")
                .await
                .expect_err("test: two consecutive empty responses must fail closed");
            assert_eq!(
                err.to_string(),
                "model returned an empty response after one corrective retry",
                "test: Q89 corrective retry failure message"
            );
        }

        let mixed_args = r#"{"message":"probe"}"#;
        let mixed_provider = Box::new(QueuedStubProvider::from_frames([
            build_chat_response(
                Some(String::from("Inspecting state...")),
                vec![make_tool_call("mix-1", "echo", mixed_args)],
            ),
            plain_reply("Inspection complete"),
        ]));
        let mut mixed_agent = assemble_agent(mixed_provider, vec![Box::new(StubEchoTool)], native_wire());
        let mixed_ans = mixed_agent.turn("inspect").await.expect("test: mixed prose+tool turn");
        assert_eq!(mixed_ans, "Inspection complete", "test: mixed final prose");

        let matches_mixed = |entry: &ConversationMessage| match entry {
            ConversationMessage::Chat(c) => c.role == "assistant" && c.content.contains("Inspecting state"),
            ConversationMessage::AssistantToolCalls { text, tool_calls } => {
                text.as_deref() == Some("Inspecting state...")
                    && tool_calls.len() == 1
                    && tool_calls
                        .first()
                        .is_some_and(|c| c.id == "mix-1" && c.name == "echo" && c.arguments == mixed_args)
            }
            ConversationMessage::ToolResults(_) => false,
        };
        let build_sample = |prose: &str, cid: &str, cname: &str, cargs: &str| {
            assistant_tool_calls_entry(Some(prose), vec![make_tool_call(cid, cname, cargs)])
        };
        let valid_sample = matches_mixed(&build_sample("Inspecting state...", "mix-1", "echo", mixed_args));
        assert!(valid_sample, "test: matching sample accepted");
        for (p, i, n, a) in [
            ("other", "mix-1", "echo", mixed_args),
            ("Inspecting state...", "other", "echo", mixed_args),
            ("Inspecting state...", "mix-1", "other", mixed_args),
            ("Inspecting state...", "mix-1", "echo", "{}"),
        ] {
            let bad_sample = matches_mixed(&build_sample(p, i, n, a));
            assert!(!bad_sample, "test: predicate sensitivity");
        }
        let retained_mixed = mixed_agent.history().iter().any(matches_mixed);
        assert!(retained_mixed, "test: intermediate prose retained");
    }))
    .await
    .expect("test: xml/empty/mixed deadline");
}

#[core::prelude::v1::test]
fn builder_validation_and_dispatcher_wire_conversions_preserve_contracts() {
    let ws = tempfile::tempdir().expect("test: tempdir");
    let incomplete_builder = Agent::builder()
        .tools(Vec::new())
        .memory(noop_memory(ws.path()))
        .observer(noop_observer())
        .tool_dispatcher(native_wire())
        .workspace_dir(ws.path().to_path_buf());
    let missing_provider = crate::agent::agent::AgentBuilder::build(incomplete_builder);
    assert!(missing_provider.is_err(), "test: AgentBuilder requires provider");

    let sample_transcript = vec![
        ConversationMessage::Chat(ChatMessage::system("sys-prompt")),
        ConversationMessage::Chat(ChatMessage::user("user-question")),
        assistant_tool_calls_entry(Some("working"), vec![make_tool_call("call-7", "shell", "{}")]),
        ConversationMessage::ToolResults(vec![
            make_tool_result_msg("call-7", "res-a"),
            make_tool_result_msg("call-8", "res-b"),
        ]),
        ConversationMessage::Chat(ChatMessage::assistant("answer")),
    ];

    for item in &sample_transcript {
        let encoded = serde_json::to_string(item).expect("test: serialize ConversationMessage");
        let decoded: ConversationMessage =
            serde_json::from_str(&encoded).expect("test: deserialize ConversationMessage");
        assert_eq!(
            serde_json::to_value(item).expect("test: item value"),
            serde_json::to_value(&decoded).expect("test: decoded value"),
            "test: ConversationMessage JSON round-trip"
        );
    }

    let xml_wire = XmlToolDispatcher.to_provider_messages(&sample_transcript);
    assert_eq!(xml_wire.len(), 5, "test: XML projection produces 5 wire turns");
    assert_eq!(xml_wire[0].role, "system", "test: XML system role");
    assert_eq!(xml_wire[1].role, "user", "test: XML user role");
    assert_eq!(xml_wire[3].role, "user", "test: XML tool results wrapped in user role");

    let native_wire_out = NativeToolDispatcher.to_provider_messages(&sample_transcript[3..4]);
    assert_eq!(native_wire_out.len(), 2, "test: Native projection count");
    let all_tool_role = native_wire_out.iter().all(|m| m.role == "tool");
    assert!(all_tool_role, "test: Native tool result role");
}
