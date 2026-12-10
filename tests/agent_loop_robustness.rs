//! Integration resilience suites for the `Agent` tool loop: malformed tags, tool faults, empty completions, and 1,000-step runs.

use anyhow::ensure;
#[allow(clippy::unwrap_used)]
#[path = "support/embedded_agent.rs"]
mod embedded_agent;
#[path = "support/native_agent.rs"]
mod native_agent;

use embedded_agent::EmbeddedAgentFixture;
use openprx::agent::dispatcher::NativeToolDispatcher;
use openprx::providers::{ChatRequest, ChatResponse, Provider, ToolCall};
use openprx::tools::{Tool, ToolResult};
use parking_lot::Mutex;
use serde_json::Value as JsonDoc;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

type LoopOutcome<T = ()> = anyhow::Result<T>;

const SHORT_TURN_TIMEOUT: Duration = Duration::from_secs(30);
const THOUSAND_HOP_TIMEOUT: Duration = Duration::from_secs(240);
const LONG_CHAIN_STEPS: usize = 1_000;
const ECHO_TOOL_ID: &str = "echo";
const STEP_TOOL_ID: &str = "counter";
const FAULT_TOOL_ID: &str = "fault_injector";
const ECHO_SCHEMA_TEXT: &str = r#"{"type":"object","properties":{"message":{"type":"string"}}}"#;
const UNIT_SCHEMA_TEXT: &str = r#"{"type":"object","properties":{}}"#;

fn prose_turn(content: Option<&str>) -> ChatResponse {
    let body = content.map(String::from);
    ChatResponse {
        text: body,
        tool_calls: Vec::new(),
        reasoning_content: None,
    }
}

const fn tool_turn(batch: Vec<ToolCall>) -> ChatResponse {
    let empty_prose = String::new();
    ChatResponse {
        text: Some(empty_prose),
        tool_calls: batch,
        reasoning_content: None,
    }
}

fn call_spec(id: &str, name: &str, args_json: &str) -> ToolCall {
    let id_str = String::from(id);
    let name_str = String::from(name);
    let args_str = String::from(args_json);
    ToolCall {
        id: id_str,
        name: name_str,
        arguments: args_str,
    }
}

const fn make_success_result(text: String) -> ToolResult {
    let ok_flag = true;
    let no_err = None;
    ToolResult {
        success: ok_flag,
        output: text,
        error: no_err,
    }
}

fn make_failure_result(reason: &str) -> ToolResult {
    let ok_flag = false;
    let empty_out = String::new();
    let err_msg = Some(String::from(reason));
    ToolResult {
        success: ok_flag,
        output: empty_out,
        error: err_msg,
    }
}

struct ScriptedLoopProvider {
    script: Mutex<VecDeque<ChatResponse>>,
}

impl ScriptedLoopProvider {
    fn from_steps(steps: impl IntoIterator<Item = ChatResponse>) -> Self {
        let deque: VecDeque<ChatResponse> = steps.into_iter().collect();
        let script = Mutex::new(deque);
        Self { script }
    }
}

#[async_trait::async_trait]
impl Provider for ScriptedLoopProvider {
    async fn chat_with_system(&self, _s: Option<&str>, _p: &str, _m: &str, _t: f64) -> LoopOutcome<String> {
        Ok(String::from("fallback_reply"))
    }

    async fn chat(&self, _req: ChatRequest<'_>, _m: &str, _t: f64) -> LoopOutcome<ChatResponse> {
        let step = self.script.lock().pop_front();
        Ok(step.unwrap_or_else(|| prose_turn(Some("script_complete"))))
    }
}

#[derive(Default)]
struct RecordingEchoTool {
    seen_payloads: Arc<Mutex<Vec<String>>>,
}

impl RecordingEchoTool {
    fn with_log() -> (Self, Arc<Mutex<Vec<String>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen_payloads = Arc::clone(&log);
        (Self { seen_payloads }, log)
    }
}

#[async_trait::async_trait]
impl Tool for RecordingEchoTool {
    fn name(&self) -> &'static str {
        ECHO_TOOL_ID
    }

    fn description(&self) -> &'static str {
        "Echoes optional message parameter"
    }

    fn parameters_schema(&self) -> JsonDoc {
        serde_json::from_str(ECHO_SCHEMA_TEXT).unwrap_or_default()
    }

    async fn execute(&self, input: JsonDoc) -> LoopOutcome<ToolResult> {
        let rendered = input
            .pointer("/message")
            .and_then(JsonDoc::as_str)
            .unwrap_or("<default>")
            .to_owned();
        self.seen_payloads.lock().push(rendered.clone());
        Ok(make_success_result(rendered))
    }
}

struct AlwaysFaultingTool;

#[async_trait::async_trait]
impl Tool for AlwaysFaultingTool {
    fn name(&self) -> &'static str {
        FAULT_TOOL_ID
    }

    fn description(&self) -> &'static str {
        "Simulates a downstream tool execution error"
    }

    fn parameters_schema(&self) -> JsonDoc {
        serde_json::from_str(UNIT_SCHEMA_TEXT).unwrap_or_default()
    }

    async fn execute(&self, _input: JsonDoc) -> LoopOutcome<ToolResult> {
        Ok(make_failure_result("upstream endpoint timed out after 5000ms"))
    }
}

struct AtomicStepTool {
    invocations: Arc<AtomicUsize>,
}

impl AtomicStepTool {
    fn create() -> (Self, Arc<AtomicUsize>) {
        let counter = Arc::new(AtomicUsize::new(0));
        let invocations = Arc::clone(&counter);
        (Self { invocations }, counter)
    }
}

#[async_trait::async_trait]
impl Tool for AtomicStepTool {
    fn name(&self) -> &'static str {
        STEP_TOOL_ID
    }

    fn description(&self) -> &'static str {
        "Records step progress"
    }

    fn parameters_schema(&self) -> JsonDoc {
        serde_json::from_str(UNIT_SCHEMA_TEXT).unwrap_or_default()
    }

    async fn execute(&self, _input: JsonDoc) -> LoopOutcome<ToolResult> {
        let current = self.invocations.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(make_success_result(format!("step_{current}")))
    }
}

fn assemble_embedded_agent(provider: ScriptedLoopProvider, tools: Vec<Box<dyn Tool>>) -> EmbeddedAgentFixture {
    let (builder, workspace) = embedded_agent::prepare(Box::new(provider), tools, Box::new(NativeToolDispatcher));
    EmbeddedAgentFixture::finish(builder, workspace)
}

#[tokio::test(flavor = "current_thread")]
async fn malformed_xml_fragments_and_sparse_or_unknown_calls_recover_cleanly() -> LoopOutcome {
    tokio::time::timeout(SHORT_TURN_TIMEOUT, async {
        let stray_xml = ScriptedLoopProvider::from_steps([prose_turn(Some(
            "Diagnostic summary complete. Trailing fragment </tool_call> ignored.",
        ))]);
        let mut xml_agent = assemble_embedded_agent(stray_xml, vec![Box::new(RecordingEchoTool::default())]);
        let xml_out = xml_agent.turn("check stray tag").await?;
        ensure!(!xml_out.is_empty(), "stray closing XML tag must not break prose return");

        let sparse_args = ScriptedLoopProvider::from_steps([
            tool_turn(vec![call_spec("c_empty", ECHO_TOOL_ID, "{}")]),
            prose_turn(Some("handled omitted optional field")),
        ]);
        let mut sparse_agent = assemble_embedded_agent(sparse_args, vec![Box::new(RecordingEchoTool::default())]);
        let sparse_out = sparse_agent.turn("invoke without message key").await?;
        ensure!(!sparse_out.is_empty(), "sparse JSON object arguments must succeed");

        let unknown_call = ScriptedLoopProvider::from_steps([
            tool_turn(vec![call_spec("c_unknown", "unregistered_tool_name", "{}")]),
            prose_turn(Some("recovered after unknown tool error")),
        ]);
        let mut unknown_agent = assemble_embedded_agent(unknown_call, vec![Box::new(RecordingEchoTool::default())]);
        let unknown_out = unknown_agent.turn("invoke absent tool").await?;
        ensure!(!unknown_out.is_empty(), "unknown tool call must recover cleanly");

        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn single_and_mixed_tool_failures_propagate_observations_without_looping() -> LoopOutcome {
    tokio::time::timeout(SHORT_TURN_TIMEOUT, async {
        let single_fault = ScriptedLoopProvider::from_steps([
            tool_turn(vec![call_spec("f_1", FAULT_TOOL_ID, "{}")]),
            prose_turn(Some("reported downstream fault")),
        ]);
        let mut fault_agent = assemble_embedded_agent(single_fault, vec![Box::new(AlwaysFaultingTool)]);
        let fault_reply = fault_agent.turn("run faulting tool").await?;
        ensure!(!fault_reply.is_empty(), "agent must complete turn after tool failure");

        let mixed_batch = ScriptedLoopProvider::from_steps([
            tool_turn(vec![
                call_spec("m_ok", ECHO_TOOL_ID, r#"{"message":"healthy_branch"}"#),
                call_spec("m_err", FAULT_TOOL_ID, "{}"),
            ]),
            prose_turn(Some("consolidated partial success and error")),
        ]);
        let mut mixed_agent = assemble_embedded_agent(
            mixed_batch,
            vec![Box::new(RecordingEchoTool::default()), Box::new(AlwaysFaultingTool)],
        );
        let mixed_reply = mixed_agent.turn("run mixed batch").await?;
        ensure!(
            !mixed_reply.is_empty(),
            "mixed success/failure batch must complete cleanly"
        );

        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thousand_step_progressing_tool_sequence_runs_to_natural_completion() -> LoopOutcome {
    tokio::time::timeout(THOUSAND_HOP_TIMEOUT, async {
        let (step_tool, tally) = AtomicStepTool::create();
        let mut sequence: Vec<ChatResponse> = (0..LONG_CHAIN_STEPS)
            .map(|idx| tool_turn(vec![call_spec(&format!("hop_{idx}"), STEP_TOOL_ID, "{}")]))
            .collect();
        sequence.push(prose_turn(Some("completed thousand hops")));

        let provider = Box::new(ScriptedLoopProvider::from_steps(sequence));
        native_agent::run(provider, STEP_TOOL_ID, |builder, ws| async move {
            let mut agent = EmbeddedAgentFixture::finish(builder.tools(vec![Box::new(step_tool)]), ws);
            let final_text = agent.turn("execute long chain").await?;
            ensure!(
                final_text == "completed thousand hops",
                "unexpected final reply after 1,000 tool hops: {final_text}"
            );
            ensure!(
                tally.load(Ordering::SeqCst) == LONG_CHAIN_STEPS,
                "expected all 1,000 tool invocations to execute"
            );
            Ok::<(), anyhow::Error>(())
        })
        .await??;

        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn degenerate_empty_none_and_whitespace_completions_do_not_panic() -> LoopOutcome {
    tokio::time::timeout(SHORT_TURN_TIMEOUT, async {
        for degenerate in [prose_turn(Some("")), prose_turn(None), prose_turn(Some("  \t\n  "))] {
            let provider = ScriptedLoopProvider::from_steps([degenerate]);
            let mut agent = assemble_embedded_agent(provider, vec![Box::new(RecordingEchoTool::default())]);
            let _outcome = agent.turn("probe degenerate output").await;
        }
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn non_ascii_unicode_and_escaped_nested_json_arguments_round_trip() -> LoopOutcome {
    tokio::time::timeout(SHORT_TURN_TIMEOUT, async {
        let expected_unicode = "Καλημέρα κόσμε — €42 🚀";
        let expected_nested = r#"{"outer":{"depth":4,"active":true}}"#;
        let unicode_payload = r#"{"message":"Καλημέρα κόσμε — €42 🚀"}"#;
        let nested_payload = r#"{"message":"{\"outer\":{\"depth\":4,\"active\":true}}"}"#;

        let (echo_tool, captured_args) = RecordingEchoTool::with_log();
        let provider = Box::new(ScriptedLoopProvider::from_steps([
            tool_turn(vec![call_spec("u_1", ECHO_TOOL_ID, unicode_payload)]),
            tool_turn(vec![call_spec("n_1", ECHO_TOOL_ID, nested_payload)]),
            prose_turn(Some("special payloads processed")),
        ]));

        native_agent::run(provider, ECHO_TOOL_ID, |builder, ws| async move {
            let mut agent = EmbeddedAgentFixture::finish(builder.tools(vec![Box::new(echo_tool)]), ws);
            let summary = agent.turn("test complex tool arguments").await?;
            ensure!(summary == "special payloads processed");
            let recorded = captured_args.lock().clone();
            ensure!(
                recorded == [expected_unicode, expected_nested],
                "tool execution must preserve Unicode and nested JSON payloads verbatim: {recorded:?}"
            );
            Ok::<(), anyhow::Error>(())
        })
        .await??;

        Ok(())
    })
    .await?
}
