//! End-to-end integration suites for `Agent` turn execution, tool dispatchers, transcript growth, and scoped memory injection.

use anyhow::ensure;
#[path = "support/answer_agent.rs"]
mod answer_agent;
#[allow(clippy::unwrap_used)]
#[path = "support/embedded_agent.rs"]
mod embedded_agent;
#[path = "support/native_agent.rs"]
mod native_agent;
#[path = "support/plain_chat.rs"]
mod plain_chat;
#[path = "support/selected_memory.rs"]
mod selected_memory;

use embedded_agent::EmbeddedAgentFixture;
use openprx::agent::agent::Agent;
use openprx::agent::dispatcher::{NativeToolDispatcher, XmlToolDispatcher};
use openprx::agent::memory_loader::SelectedMemoryFormatter;
use openprx::config::{Config, schema::ModelPricing};
use openprx::memory::{Memory, SqliteMemory};
use openprx::observability::NoopObserver;
use openprx::providers::traits::ChatMessage;
use openprx::providers::{ChatRequest, ChatResponse, ConversationMessage, Provider, ToolCall};
use openprx::security::AutonomyLevel;
use openprx::tools::memory_search::MemorySearchTool;
use openprx::tools::{Tool, ToolResult};
use parking_lot::Mutex;
use plain_chat::without_time_tail;
use serde_json::Value as JsonDoc;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

type SuiteOutcome<T = ()> = anyhow::Result<T>;

const TURN_DEADLINE: Duration = Duration::from_secs(30);
const MIRROR_TOOL_NAME: &str = "echo";
const TALLY_TOOL_NAME: &str = "counter";
const MIRROR_SCHEMA_RAW: &str = r#"{"type":"object","properties":{"message":{"type":"string"}}}"#;
const EMPTY_SCHEMA_RAW: &str = r#"{"type":"object","properties":{}}"#;

fn build_prose_reply(body: &str) -> ChatResponse {
    let owned = String::from(body);
    ChatResponse {
        text: Some(owned),
        tool_calls: Vec::new(),
        reasoning_content: None,
    }
}

const fn build_tool_reply(invocations: Vec<ToolCall>) -> ChatResponse {
    let blank = String::new();
    ChatResponse {
        text: Some(blank),
        tool_calls: invocations,
        reasoning_content: None,
    }
}

fn build_invocation(call_id: &str, tool_name: &str, raw_json: &str) -> ToolCall {
    let id_val = String::from(call_id);
    let name_val = String::from(tool_name);
    let args_val = String::from(raw_json);
    ToolCall {
        id: id_val,
        name: name_val,
        arguments: args_val,
    }
}

const fn build_ok_tool_result(payload: String) -> ToolResult {
    let passed = true;
    let no_fault = None;
    ToolResult {
        success: passed,
        output: payload,
        error: no_fault,
    }
}

struct QueueProvider {
    q: Mutex<VecDeque<ChatResponse>>,
    log: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
    native: bool,
}

impl QueueProvider {
    fn scripted(replies: impl IntoIterator<Item = ChatResponse>) -> Self {
        let q = Mutex::new(replies.into_iter().collect());
        let log = Arc::new(Mutex::new(Vec::new()));
        Self { q, log, native: false }
    }

    fn capturing(replies: impl IntoIterator<Item = ChatResponse>) -> (Self, Arc<Mutex<Vec<Vec<ChatMessage>>>>) {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let q = Mutex::new(replies.into_iter().collect());
        let log = Arc::clone(&sink);
        (Self { q, log, native: true }, sink)
    }
}

#[async_trait::async_trait]
impl Provider for QueueProvider {
    fn supports_native_tools(&self) -> bool {
        self.native
    }

    async fn chat_with_system(&self, _s: Option<&str>, _m: &str, _id: &str, _t: f64) -> SuiteOutcome<String> {
        Ok(String::from("unused_system_entrypoint"))
    }

    async fn chat(&self, req: ChatRequest<'_>, _model_id: &str, _temp: f64) -> SuiteOutcome<ChatResponse> {
        self.log.lock().push(req.messages.to_vec());
        let next_item = self.q.lock().pop_front();
        Ok(next_item.unwrap_or_else(|| build_prose_reply("queue_exhausted")))
    }
}

struct MirrorTool;

#[async_trait::async_trait]
impl Tool for MirrorTool {
    fn name(&self) -> &'static str {
        MIRROR_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Returns the supplied payload text verbatim"
    }

    fn parameters_schema(&self) -> JsonDoc {
        serde_json::from_str(MIRROR_SCHEMA_RAW).unwrap_or_default()
    }

    async fn execute(&self, params: JsonDoc) -> SuiteOutcome<ToolResult> {
        let extracted = params
            .pointer("/message")
            .and_then(JsonDoc::as_str)
            .unwrap_or("<missing>")
            .to_owned();
        Ok(build_ok_tool_result(extracted))
    }
}

struct HitCounterTool {
    hits: Arc<AtomicUsize>,
}

impl HitCounterTool {
    fn pair() -> (Self, Arc<AtomicUsize>) {
        let tally = Arc::new(AtomicUsize::new(0));
        let hits = Arc::clone(&tally);
        (Self { hits }, tally)
    }
}

#[async_trait::async_trait]
impl Tool for HitCounterTool {
    fn name(&self) -> &'static str {
        TALLY_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Increments an atomic invocation counter"
    }

    fn parameters_schema(&self) -> JsonDoc {
        serde_json::from_str(EMPTY_SCHEMA_RAW).unwrap_or_default()
    }

    async fn execute(&self, _params: JsonDoc) -> SuiteOutcome<ToolResult> {
        let ordinal = self.hits.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(build_ok_tool_result(format!("hit={ordinal}")))
    }
}

struct BracketedMemoryFormatter;

impl SelectedMemoryFormatter for BracketedMemoryFormatter {
    fn format_context(&self, items: &[&str]) -> SuiteOutcome<String> {
        ensure!(!items.is_empty(), "formatter requires non-empty memory slice");
        Ok(format!("[Memory context]\n{}\n\n", items.join("\n")))
    }
}

struct ScopedMemoryHarness {
    agent: selected_memory::AgentFixture,
    seeder: selected_memory::Driver,
    _sandbox: tempfile::TempDir,
}

fn assemble_scoped_memory_harness(provider: QueueProvider, seeded_fact: &str) -> SuiteOutcome<ScopedMemoryHarness> {
    let mut dir_builder = tempfile::Builder::new();
    dir_builder.prefix("prx-e2e-mem-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        dir_builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let sandbox = dir_builder.tempdir()?;

    let mut cfg = Config {
        workspace_dir: sandbox.path().to_path_buf(),
        config_path: sandbox.path().join("config.toml"),
        default_model: Some(String::from("prx-local-model")),
        ..Config::default()
    };
    cfg.memory.auto_save = false;
    cfg.skills.open_skills_dir = Some(sandbox.path().join("open-skills").to_string_lossy().into_owned());
    cfg.skills.openclaw_skills_dir = Some(sandbox.path().join("openclaw-skills").to_string_lossy().into_owned());
    cfg.autonomy.level = AutonomyLevel::ReadOnly;
    cfg.cost.prices.insert(
        String::from("prx-local-model"),
        ModelPricing {
            input: 1.0,
            output: 1.0,
            cache_write: 1.0,
            cache_read: 1.0,
        },
    );
    cfg.providers.models.push(toml::from_str(
        "provider = \"ollama\"\nmodel = \"prx-local-model\"\noperations = [\"chat\"]\nnative_tools = true\n",
    )?);

    let sqlite = Arc::new(SqliteMemory::new(sandbox.path())?);
    let seeder = selected_memory::Driver::start(Arc::clone(&sqlite), sandbox.path(), seeded_fact);
    let dyn_mem: Arc<dyn Memory> = sqlite;
    let search_tool = MemorySearchTool::new(sandbox.path().to_path_buf(), Arc::clone(&dyn_mem), true);
    let dispatcher = Box::new(NativeToolDispatcher);
    let formatter = Box::new(BracketedMemoryFormatter);

    let built = Agent::builder()
        .runtime_config(cfg, "ollama")
        .provider(Box::new(provider))
        .tools(vec![Box::new(search_tool)])
        .memory(dyn_mem)
        .observer(Arc::new(NoopObserver))
        .tool_dispatcher(dispatcher)
        .selected_memory_formatter(formatter)
        .build()?;

    Ok(ScopedMemoryHarness {
        agent: selected_memory::AgentFixture(built),
        seeder,
        _sandbox: sandbox,
    })
}

fn build_native_fixture(provider: QueueProvider, tools: Vec<Box<dyn Tool>>) -> EmbeddedAgentFixture {
    let (builder, workspace) = embedded_agent::prepare(Box::new(provider), tools, Box::new(NativeToolDispatcher));
    EmbeddedAgentFixture::finish(builder, workspace)
}

fn build_xml_fixture(provider: QueueProvider, tools: Vec<Box<dyn Tool>>) -> EmbeddedAgentFixture {
    let (builder, workspace) = embedded_agent::prepare(Box::new(provider), tools, Box::new(XmlToolDispatcher));
    EmbeddedAgentFixture::finish(builder, workspace)
}

#[tokio::test(flavor = "current_thread")]
async fn direct_prose_turn_completes_without_tool_hops() -> SuiteOutcome {
    tokio::time::timeout(TURN_DEADLINE, async {
        let provider = QueueProvider::scripted([build_prose_reply("direct answer nominal")]);
        let mut fixture = build_native_fixture(provider, vec![Box::new(MirrorTool)]);
        let output = fixture.turn("ping").await?;
        ensure!(!output.is_empty(), "expected non-empty assistant prose");
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn single_native_tool_hop_feeds_result_into_final_reply() -> SuiteOutcome {
    tokio::time::timeout(TURN_DEADLINE, async {
        let provider = QueueProvider::scripted([
            build_tool_reply(vec![build_invocation(
                "call_01",
                MIRROR_TOOL_NAME,
                r#"{"message":"mirrored"}"#,
            )]),
            build_prose_reply("echo cycle finished"),
        ]);
        let mut fixture = build_native_fixture(provider, vec![Box::new(MirrorTool)]);
        let output = fixture.turn("invoke mirror").await?;
        ensure!(!output.is_empty(), "expected final prose after tool hop");
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn xml_dispatcher_extracts_embedded_tag_and_completes_turn() -> SuiteOutcome {
    tokio::time::timeout(TURN_DEADLINE, async {
        let xml_payload = "<tool_call>\n{\"name\":\"echo\",\"arguments\":{\"message\":\"xml_route\"}}\n</tool_call>";
        let provider = QueueProvider::scripted([build_prose_reply(xml_payload), build_prose_reply("xml hop complete")]);
        let mut fixture = build_xml_fixture(provider, vec![Box::new(MirrorTool)]);
        let output = fixture.turn("run xml tool").await?;
        ensure!(!output.is_empty(), "expected final prose from XML tool loop");
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn chained_and_batched_native_tool_dispatches_execute_exact_call_counts() -> SuiteOutcome {
    tokio::time::timeout(TURN_DEADLINE, async {
        let (chained_tool, chained_hits) = HitCounterTool::pair();
        let chained_provider = Box::new(QueueProvider::scripted([
            build_tool_reply(vec![build_invocation("step_1", TALLY_TOOL_NAME, "{}")]),
            build_tool_reply(vec![build_invocation("step_2", TALLY_TOOL_NAME, "{}")]),
            build_prose_reply("two sequential hops done"),
        ]));

        native_agent::run(chained_provider, TALLY_TOOL_NAME, |builder, ws| async move {
            let mut fixture = EmbeddedAgentFixture::finish(builder.tools(vec![Box::new(chained_tool)]), ws);
            let reply = fixture.turn("increment sequentially").await?;
            ensure!(!reply.is_empty(), "chained tool turn must produce prose");
            ensure!(chained_hits.load(Ordering::SeqCst) == 2, "expected 2 sequential hits");
            Ok::<(), anyhow::Error>(())
        })
        .await??;

        let (batch_tool, batch_hits) = HitCounterTool::pair();
        let batch_provider = Box::new(QueueProvider::scripted([
            build_tool_reply(vec![
                build_invocation("par_a", TALLY_TOOL_NAME, "{}"),
                build_invocation("par_b", TALLY_TOOL_NAME, "{}"),
            ]),
            build_prose_reply("parallel batch done"),
        ]));

        native_agent::run(batch_provider, TALLY_TOOL_NAME, |builder, ws| async move {
            let mut fixture = EmbeddedAgentFixture::finish(builder.tools(vec![Box::new(batch_tool)]), ws);
            let reply = fixture.turn("increment concurrently").await?;
            ensure!(!reply.is_empty(), "batched tool turn must produce prose");
            ensure!(batch_hits.load(Ordering::SeqCst) == 2, "expected 2 batched hits");
            Ok::<(), anyhow::Error>(())
        })
        .await??;

        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn unregistered_tool_request_returns_error_observation_and_recovers() -> SuiteOutcome {
    tokio::time::timeout(TURN_DEADLINE, async {
        let provider = QueueProvider::scripted([
            build_tool_reply(vec![build_invocation("bad_1", "missing_capability_xyz", "{}")]),
            build_prose_reply("handled unknown capability"),
        ]);
        let mut fixture = build_native_fixture(provider, vec![Box::new(MirrorTool)]);
        let output = fixture.turn("trigger unknown capability").await?;
        ensure!(
            !output.is_empty(),
            "agent must recover after unregistered tool dispatch"
        );
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn multi_turn_answer_session_accumulates_provider_and_agent_transcripts() -> SuiteOutcome {
    tokio::time::timeout(TURN_DEADLINE, async {
        let (provider, captured) = QueueProvider::capturing([
            build_prose_reply("reply_alpha"),
            build_prose_reply("reply_beta"),
            build_prose_reply("reply_gamma"),
        ]);

        Box::pin(answer_agent::run(Box::new(provider), |builder, ws| async move {
            let mut fixture = EmbeddedAgentFixture::finish(builder.tools(vec![Box::new(MirrorTool)]), ws);

            let out_a = fixture.turn("prompt_alpha").await?;
            let out_b = fixture.turn("prompt_beta").await?;
            let out_c = fixture.turn("prompt_gamma").await?;
            ensure!(out_a == "reply_alpha" && out_b == "reply_beta" && out_c == "reply_gamma");

            let snapshots = captured.lock().clone();
            ensure!(snapshots.len() == 3, "expected 3 provider invocations");

            let first_req = snapshots
                .first()
                .ok_or_else(|| anyhow::anyhow!("missing first request"))?;
            ensure!(first_req.first().map(|m| m.role.as_str()) == Some("system"));
            ensure!(
                first_req
                    .get(1)
                    .is_some_and(|m| m.role == "user" && m.content.contains("prompt_alpha"))
            );

            let second_req = snapshots
                .get(1)
                .ok_or_else(|| anyhow::anyhow!("missing second request"))?;
            let second_users: Vec<&str> = second_req
                .iter()
                .filter(|m| m.role == "user")
                .map(|m| m.content.as_str())
                .collect();
            let second_assts: Vec<&str> = second_req
                .iter()
                .filter(|m| m.role == "assistant")
                .map(|m| m.content.as_str())
                .collect();
            ensure!(second_users.len() == 2 && second_assts == ["reply_alpha"]);
            ensure!(
                second_users.first().is_some_and(|s| s.contains("prompt_alpha"))
                    && second_users.get(1).is_some_and(|s| s.contains("prompt_beta"))
            );

            let third_req = snapshots
                .get(2)
                .ok_or_else(|| anyhow::anyhow!("missing third request"))?;
            let third_users: Vec<&str> = third_req
                .iter()
                .filter(|m| m.role == "user")
                .map(|m| m.content.as_str())
                .collect();
            let third_assts: Vec<&str> = third_req
                .iter()
                .filter(|m| m.role == "assistant")
                .map(|m| m.content.as_str())
                .collect();
            ensure!(third_users.len() == 3 && third_assts == ["reply_alpha", "reply_beta"]);
            ensure!(third_users.get(2).is_some_and(|s| s.contains("prompt_gamma")));

            let stored = fixture.history();
            ensure!(stored.len() == 7, "expected system + 3 user/assistant pairs");
            ensure!(matches!(stored.first(), Some(ConversationMessage::Chat(c)) if c.role == "system"));
            ensure!(
                matches!(stored.get(6), Some(ConversationMessage::Chat(c)) if c.role == "assistant" && c.content == "reply_gamma")
            );
            Ok::<(), anyhow::Error>(())
        }))
        .await??;

        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn scoped_sqlite_memory_enriches_single_and_multi_turn_prompts() -> SuiteOutcome {
    tokio::time::timeout(TURN_DEADLINE, async {
        let (provider, captured) = QueueProvider::capturing([
            build_prose_reply("warmup_ack"),
            build_prose_reply("enriched_one"),
            build_prose_reply("enriched_two"),
        ]);

        let mut harness =
            assemble_scoped_memory_harness(provider, "alpha beta query actor_tag: prx_user project: openprx")?;
        let warm_reply = harness.agent.turn(selected_memory::WARM_UP_INPUT).await?;
        ensure!(warm_reply == "warmup_ack");
        harness.seeder.seed_agent_session().await?;

        let ans_one = harness.agent.turn("alpha query").await?;
        ensure!(ans_one == "enriched_one");
        let ans_two = harness.agent.turn("beta query").await?;
        ensure!(ans_two == "enriched_two");

        let logs = captured.lock().clone();
        ensure!(logs.len() == 3, "expected warm-up + 2 enriched provider requests");

        let turn_one_req = logs
            .get(1)
            .ok_or_else(|| anyhow::anyhow!("missing turn 1 provider log"))?;
        let turn_one_user = turn_one_req
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .ok_or_else(|| anyhow::anyhow!("missing user message in turn 1"))?;

        ensure!(
            turn_one_user.content.starts_with("[Memory context]\n")
                && !turn_one_user.content.contains("[Current session context]"),
            "expected recalled memory preamble without duplicate session block: {}",
            turn_one_user.content
        );
        ensure!(turn_one_user.content.contains("actor_tag: prx_user"));
        ensure!(
            without_time_tail(&turn_one_user.content)
                .ends_with("\n\n[End of recalled records. The user's message follows.]\nalpha query"),
            "enriched turn must close with recall delimiter, user text, and runtime clock tail"
        );

        let turn_two_req = logs
            .get(2)
            .ok_or_else(|| anyhow::anyhow!("missing turn 2 provider log"))?;
        let turn_two_users: Vec<&ChatMessage> = turn_two_req.iter().filter(|m| m.role == "user").collect();
        ensure!(turn_two_users.len() == 3, "turn 2 must replay warm-up and both turns");
        ensure!(
            turn_two_users
                .first()
                .is_some_and(|m| without_time_tail(&m.content) == selected_memory::WARM_UP_INPUT)
        );
        ensure!(
            turn_two_users
                .get(1)
                .is_some_and(|m| m.content == turn_one_user.content),
            "turn 1 enriched prompt must replay verbatim on turn 2"
        );
        ensure!(turn_two_users.get(2).is_some_and(
            |m| m.content.contains("[Memory context]") && without_time_tail(&m.content).ends_with("beta query")
        ));

        let history_slice = harness.agent.history();
        ensure!(history_slice.len() == 7);
        let Some(ConversationMessage::Chat(recorded_turn_one)) = history_slice.get(3) else {
            anyhow::bail!("expected Chat variant at history slot 3");
        };
        ensure!(recorded_turn_one.role == "user" && recorded_turn_one.content == turn_one_user.content);
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn unseeded_memory_skips_formatter_and_forwards_plain_user_prompt() -> SuiteOutcome {
    struct FailIfCalledFormatter;
    impl SelectedMemoryFormatter for FailIfCalledFormatter {
        fn format_context(&self, _items: &[&str]) -> SuiteOutcome<String> {
            anyhow::bail!("SelectedMemoryFormatter must remain uninvoked when recall is empty")
        }
    }

    tokio::time::timeout(TURN_DEADLINE, async {
        let (provider, captured) = QueueProvider::capturing([build_prose_reply("unmodified_reply")]);
        Box::pin(answer_agent::run(Box::new(provider), |builder, ws| async move {
            let mut fixture =
                EmbeddedAgentFixture::finish(builder.selected_memory_formatter(Box::new(FailIfCalledFormatter)), ws);
            let out = fixture.turn("plain check").await?;
            ensure!(out == "unmodified_reply");

            let logs = captured.lock().clone();
            let first_req = logs.first().ok_or_else(|| anyhow::anyhow!("missing request log"))?;
            let user_turn = first_req
                .iter()
                .find(|m| m.role == "user")
                .ok_or_else(|| anyhow::anyhow!("missing user message"))?;
            ensure!(
                without_time_tail(&user_turn.content) == "plain check",
                "plain turn must not carry memory prefix"
            );
            Ok::<(), anyhow::Error>(())
        }))
        .await??;
        Ok(())
    })
    .await?
}
