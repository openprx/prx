#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::needless_collect,
    clippy::unreadable_literal
)]
use super::*;
use crate::agent::tool_result_recording::MAX_TOOL_RESULT_INLINE_CHARS;
use crate::agent::turn_tests::{
    CONTEXT_BUDGET_FIXTURE_RESERVE_TOKENS, DelayTool, NativeScriptedProvider, RecordingTool, RefreshCountingTool,
    ScriptedProvider, WIDE_SCHEMA_TOOL_BODY_MARKER, WideSchemaTool, business_tool_specs_of,
    context_budget_fixture_config, context_budget_fixture_history, first_orphan_tool_index, tool_specs_of,
};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::memory::{
    DocumentIngestInput, DocumentRecord, Memory, MemoryCategory, MemoryEntry, MessageEvent, MessageEventInput,
    SqliteMemory,
};
use crate::observability::NoopObserver;
use crate::providers::ChatResponse;
use crate::providers::traits::ProviderCapabilities;
use crate::tools::ToolCategory;
use tempfile::TempDir;

struct VisionProvider {
    calls: Arc<AtomicUsize>,
    expected_user_text: Option<&'static str>,
}

#[async_trait]
impl Provider for VisionProvider {
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: false,
            vision: true,
        }
    }

    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok("ok".to_string())
    }

    async fn chat(&self, request: ChatRequest<'_>, _model: &str, _temperature: f64) -> anyhow::Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let marker_count = crate::multimodal::count_image_markers(request.messages);
        if marker_count == 0 {
            anyhow::bail!("expected image markers in request messages");
        }

        if let Some(expected_text) = self.expected_user_text {
            let user_text_found = request
                .messages
                .iter()
                .any(|message| message.role == "user" && message.content.contains(expected_text));
            if !user_text_found {
                anyhow::bail!("expected user text '{expected_text}' in multimodal request messages");
            }
        }

        if request.tools.is_some() {
            anyhow::bail!("no tools should be attached for this test");
        }

        Ok(ChatResponse {
            text: Some("vision-ok".to_string()),
            tool_calls: Vec::new(),
            reasoning_content: None,
        })
    }
}

/// Records the exact payload handed to the provider so a test can assert on
/// what the model really received, not on what the caller intended to send.
struct PayloadCapturingProvider {
    captured: Arc<Mutex<Vec<ChatMessage>>>,
}

#[async_trait]
impl Provider for PayloadCapturingProvider {
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: false,
            vision: true,
        }
    }

    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        Ok("ok".to_string())
    }

    async fn chat(&self, request: ChatRequest<'_>, _model: &str, _temperature: f64) -> anyhow::Result<ChatResponse> {
        if let Ok(mut captured) = self.captured.lock() {
            *captured = request.messages.to_vec();
        }
        Ok(ChatResponse {
            text: Some("answered".to_string()),
            tool_calls: Vec::new(),
            reasoning_content: None,
        })
    }
}

/// A tool with a one-line description and an empty schema: the control for
/// the oversized fixture above.
struct NarrowSchemaTool {
    name: &'static str,
}

#[async_trait]
impl Tool for NarrowSchemaTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "probe"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<crate::tools::ToolResult> {
        Ok(crate::tools::ToolResult {
            success: true,
            output: "ok".to_string(),
            error: None,
        })
    }
}

/// Declares native tool calling so the loop publishes real native tool
/// specs instead of prompt-guided instructions.
struct NativeToolProvider {
    text: &'static str,
    calls: Arc<AtomicUsize>,
    max_request_tokens: Arc<AtomicUsize>,
}

impl NativeToolProvider {
    fn returning(text: &'static str) -> Self {
        Self {
            text,
            calls: Arc::new(AtomicUsize::new(0)),
            max_request_tokens: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Spy form: reports how often it was reached and the largest complete
    /// request it was asked to serve.
    fn recording(text: &'static str, calls: &Arc<AtomicUsize>, max_request_tokens: &Arc<AtomicUsize>) -> Self {
        Self {
            text,
            calls: Arc::clone(calls),
            max_request_tokens: Arc::clone(max_request_tokens),
        }
    }
}

#[async_trait]
impl Provider for NativeToolProvider {
    fn capabilities(&self) -> crate::providers::traits::ProviderCapabilities {
        crate::providers::traits::ProviderCapabilities {
            native_tool_calling: true,
            vision: false,
        }
    }

    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        Ok("summary".to_string())
    }

    async fn chat(&self, request: ChatRequest<'_>, _model: &str, _temperature: f64) -> anyhow::Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let tool_payload = crate::agent::turn_context::measure_native_tool_payload(request.tools.unwrap_or_default());
        let request_tokens = estimate_request_tokens(
            estimate_history_tokens_with_source(request.messages),
            tool_payload.measurement,
        );
        self.max_request_tokens.fetch_max(request_tokens, Ordering::SeqCst);
        Ok(ChatResponse {
            text: Some(self.text.to_string()),
            tool_calls: Vec::new(),
            reasoning_content: None,
        })
    }
}

struct RecordingBudgetProvider {
    first_call_tokens: Arc<AtomicUsize>,
}

#[async_trait]
impl Provider for RecordingBudgetProvider {
    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        Ok("summary".to_string())
    }

    async fn chat(&self, request: ChatRequest<'_>, _model: &str, _temperature: f64) -> anyhow::Result<ChatResponse> {
        self.first_call_tokens
            .compare_exchange(
                0,
                estimate_history_tokens(request.messages),
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .ok();
        Ok(ChatResponse {
            text: Some("done".to_string()),
            tool_calls: Vec::new(),
            reasoning_content: None,
        })
    }
}

/// Stands in for a chat template that accepts exactly one system message,
/// at index 0 (the deployed Qwen template is one). It also holds the
/// corrective retry to the prefix contract: the system message it sees on
/// the retry must be the byte-identical one it saw first.
struct StrictSystemPositionRetryProvider {
    calls: AtomicUsize,
    first_system: Mutex<Option<String>>,
}

#[async_trait]
impl Provider for StrictSystemPositionRetryProvider {
    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        anyhow::bail!("chat_with_system should not be used in strict system-position tests");
    }

    async fn chat(&self, request: ChatRequest<'_>, _model: &str, _temperature: f64) -> anyhow::Result<ChatResponse> {
        if request
            .messages
            .iter()
            .enumerate()
            .any(|(index, message)| message.role == "system" && index != 0)
        {
            anyhow::bail!("system message must be at the beginning");
        }
        let leading_system = request
            .messages
            .first()
            .filter(|message| message.role == "system")
            .map(|message| message.content.clone())
            .unwrap_or_default();
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            if let Ok(mut first) = self.first_system.lock() {
                *first = Some(leading_system);
            }
            return Ok(ChatResponse {
                text: Some(String::new()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            });
        }
        let first_system = self
            .first_system
            .lock()
            .ok()
            .and_then(|first| first.clone())
            .unwrap_or_default();
        if leading_system != first_system {
            anyhow::bail!("the corrective retry moved the system prefix");
        }
        let tail_carries_instruction = request.messages.last().is_some_and(|message| {
            message.role == "user" && message.content.contains(EMPTY_ASSISTANT_RESPONSE_RETRY_MESSAGE)
        });
        if !tail_carries_instruction {
            anyhow::bail!("corrective retry instruction did not reach the tail of the request");
        }
        Ok(ChatResponse {
            text: Some("Recovered answer.".to_string()),
            tool_calls: Vec::new(),
            reasoning_content: None,
        })
    }
}

/// Answers the first call with an empty response so the loop takes its
/// corrective-retry path, then echoes the tail user turn back verbatim:
/// exactly what a model does when it reads the corrective instruction as
/// the operator's latest request.
struct EchoTailRetryProvider {
    calls: AtomicUsize,
}

#[async_trait]
impl Provider for EchoTailRetryProvider {
    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        anyhow::bail!("chat_with_system should not be used in the echo fixture");
    }

    async fn chat(&self, request: ChatRequest<'_>, _model: &str, _temperature: f64) -> anyhow::Result<ChatResponse> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(ChatResponse {
                text: Some(String::new()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            });
        }
        let echoed = request
            .messages
            .last()
            .map(|message| message.content.clone())
            .unwrap_or_default();
        Ok(ChatResponse {
            text: Some(echoed),
            tool_calls: Vec::new(),
            reasoning_content: None,
        })
    }
}

/// The corrective instruction is the runtime talking, not the operator, so
/// it must be attributable wherever it surfaces. A model is free to quote
/// the turn it was handed back at the user, and nothing downstream strips
/// it; what the runtime owes is that every copy it puts into the request is
/// labelled, so an echo can be recognised and cut at the marker instead of
/// being read as the operator's own words.
///
/// MUTATION GUARD: drop `CORRECTIVE_ASIDE_PREFIX` from
/// `append_corrective_aside` and the split below finds no marker.
#[tokio::test]
async fn a_corrective_aside_stays_attributable_when_the_model_echoes_it() {
    use futures::FutureExt;
    let tmp = TempDir::new().expect("test: tempdir").keep();
    let driver = crate::agent::agent::native_decision_fixture::Driver::start_answer()
        .await
        .expect("owned actual Answer decision endpoint")
        .retain_evidence_at(tmp.clone());
    let endpoint = driver.endpoint().to_owned();
    driver
        .run_factory(|| async {
            let cleanup =
                crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
                    .expect("actual corrective-aside cleanup owner");
            let caught = cleanup
                .run(async {
                    Ok(std::panic::AssertUnwindSafe(async {
                        let provider = EchoTailRetryProvider {
                            calls: AtomicUsize::new(0),
                        };
                        let mut history = vec![
                            ChatMessage::system("sys"),
                            ChatMessage::user("summarise the release notes"),
                        ];
                        let admission = crate::agent::turn_tests::admission::AdmittedTurn::configured_answer(
                            tmp.as_path(),
                            "summarise the release notes",
                            &endpoint,
                        )
                        .await;
                        let result = run_turn(
                            &mut history,
                            crate::agent::turn_request::TurnRequest {
                                advice: None,
                                channel_name: "cli",
                                scope: None,
                                mode: ChatMode::default(),
                                silent: true,
                                expose_stay_silent: false,
                                multimodal: &crate::config::MultimodalConfig::default(),
                                schedule: crate::agent::turn_request::TurnSchedule {
                                    read_only_tool_concurrency_window: 2,
                                    priority_scheduling_enabled: false,
                                    low_priority_tool_names: Vec::new(),
                                },
                                compaction: None,
                                decision: admission.decision(),
                            },
                            crate::agent::turn_request::TurnServices {
                                provider: &provider,
                                provider_name: "ollama",
                                model: "prx-local-model",
                                temperature: 0.0,
                                tools_registry: Arc::new(Vec::new()),
                                observer: &NoopObserver,
                                hooks: &HookManager::new(tmp.as_path().to_path_buf()),
                                approval: None,
                                approval_resolver: None,
                                runtime_adapter: Some(admission.adapter()),
                                memory: ToolLoopMemory::none(),
                            },
                            crate::agent::turn_request::TurnDelivery {
                                cancellation: None,
                                on_delta: None,
                                on_tool_call: None,
                            },
                        )
                        .await;
                        let _ = admission.decision().context.terminal_execution_trace();
                        let (outcome, _trace) = result.expect("test: the corrective retry must complete the turn");

                        let ToolLoopOutcome::Text(answer) = outcome else {
                            panic!("test: the echo fixture returns text");
                        };
                        // Fixture proof: the model really did echo the instruction back.
                        assert!(
                            answer.contains(EMPTY_ASSISTANT_RESPONSE_RETRY_MESSAGE),
                            "the fixture must echo the corrective instruction: {answer}"
                        );
                        // Every copy of the instruction the runtime put into the request carries
                        // the marker, so the echo splits cleanly into operator text and aside.
                        let (operator_text, aside) = answer
                            .split_once(CORRECTIVE_ASIDE_PREFIX)
                            .expect("the corrective instruction must be labelled wherever it is emitted");
                        assert_eq!(
                            operator_text.trim(),
                            "summarise the release notes",
                            "everything before the marker must be exactly what the operator wrote: {answer}"
                        );
                        assert!(
                            aside.trim().starts_with("The previous assistant response was empty."),
                            "the marker must sit immediately before the runtime's instruction: {aside}"
                        );
                        // And the aside was only ever a request-local edit: the operator's own
                        // turn in the conversation is untouched, so the next turn cannot carry
                        // the instruction forward.
                        assert_eq!(
                            history
                                .iter()
                                .find(|message| message.role == "user")
                                .map(|message| message.content.as_str()),
                            Some("summarise the release notes"),
                            "the corrective aside must not be written back into the operator's turn: {history:?}"
                        );
                    })
                    .catch_unwind()
                    .await)
                })
                .await
                .expect("actual service queues and owner must drain");
            if let Err(panic) = caught {
                std::panic::resume_unwind(panic);
            }
        })
        .await;
}

/// FIX-P2-02: a thin `Memory` decorator that counts `ingest_document` calls
/// by document-id prefix and delegates everything else to an inner backend.
/// Used to prove the native-mode tool loop persists each tool result (the
/// untrusted external copy *and* the oversized `tool_output` document) exactly
/// once — a duplicate write is otherwise invisible because ingest is an
/// idempotent UPSERT keyed on a deterministic, content-addressed id.
struct CountingIngestMemory {
    inner: Arc<dyn Memory>,
    untrusted_copy_ingests: Arc<AtomicUsize>,
    tool_output_ingests: Arc<AtomicUsize>,
}

#[async_trait]
impl Memory for CountingIngestMemory {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn supports_document_ingest(&self) -> bool {
        self.inner.supports_document_ingest()
    }
    async fn ingest_document(&self, input: DocumentIngestInput) -> anyhow::Result<DocumentRecord> {
        let id = input.document_id.clone().unwrap_or_default();
        if id.starts_with("untrusted:") {
            self.untrusted_copy_ingests.fetch_add(1, Ordering::SeqCst);
        } else if id.starts_with("tool-output:") {
            self.tool_output_ingests.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.ingest_document(input).await
    }
    async fn search_document_chunks(
        &self,
        principal: &MemoryPrincipal,
        query: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<DocumentSearchResult>> {
        self.inner.search_document_chunks(principal, query, limit).await
    }
    async fn store(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.inner.store(key, content, category, session_id).await
    }
    async fn recall(&self, query: &str, limit: usize, session_id: Option<&str>) -> anyhow::Result<Vec<MemoryEntry>> {
        self.inner.recall(query, limit, session_id).await
    }
    async fn get(&self, key: &str) -> anyhow::Result<Option<MemoryEntry>> {
        self.inner.get(key).await
    }
    async fn list(
        &self,
        category: Option<&MemoryCategory>,
        session_id: Option<&str>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        self.inner.list(category, session_id).await
    }
    async fn forget(&self, key: &str) -> anyhow::Result<bool> {
        self.inner.forget(key).await
    }
    async fn count(&self) -> anyhow::Result<usize> {
        self.inner.count().await
    }
    async fn health_check(&self) -> bool {
        self.inner.health_check().await
    }
    async fn append_message_event(&self, input: MessageEventInput) -> anyhow::Result<MessageEvent> {
        self.inner.append_message_event(input).await
    }
    async fn find_message_event_by_idempotency_key(
        &self,
        workspace_id: &str,
        idempotency_key: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.inner
            .find_message_event_by_idempotency_key(workspace_id, idempotency_key)
            .await
    }
    async fn find_owned_message_event(
        &self,
        workspace_id: &str,
        owner_id: &str,
        event_id: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.inner
            .find_owned_message_event(workspace_id, owner_id, event_id)
            .await
    }
    async fn find_owned_message_event_by_idempotency_key(
        &self,
        workspace_id: &str,
        owner_id: &str,
        idempotency_key: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.inner
            .find_owned_message_event_by_idempotency_key(workspace_id, owner_id, idempotency_key)
            .await
    }
}

struct LargeOutputTool {
    output: String,
}

#[async_trait]
impl Tool for LargeOutputTool {
    fn name(&self) -> &str {
        "large_output"
    }

    fn description(&self) -> &str {
        "Returns a large output for document ingest tests"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<crate::tools::ToolResult> {
        Ok(crate::tools::ToolResult {
            success: true,
            output: self.output.clone(),
            error: None,
        })
    }
}

/// FIX-P2-02: large-output tool with a configurable name so a test can use the
/// `web_fetch` name (an untrusted-external-content tool) while still producing
/// oversized output that also triggers the `tool_output` document path.
struct NamedLargeOutputTool {
    name: String,
    output: String,
}

#[async_trait]
impl Tool for NamedLargeOutputTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Returns a large output under a configurable tool name for dedup tests"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<crate::tools::ToolResult> {
        Ok(crate::tools::ToolResult {
            success: true,
            output: self.output.clone(),
            error: None,
        })
    }
}

/// FIX-P2-02: in native mode the same tool result must be persisted exactly
/// once. Previously the generic loop *and* the native-history branch each
/// persisted both the untrusted external copy and the oversized tool_output
/// document, doubling I/O and storage. This drives a native-mode `web_fetch`
/// call with oversized output and asserts a single copy of each.
#[tokio::test]
async fn run_tool_call_loop_native_mode_persists_each_tool_output_once() {
    Box::pin(async {
        // Size the payload off the constant so it stays "large" regardless of
        // Behavior-limits Phase 1 raising MAX_TOOL_RESULT_INLINE_CHARS.
        let segment = "large native payload ";
        let repeats = MAX_TOOL_RESULT_INLINE_CHARS / segment.len() + 100;
        let large_output = format!("{}\n{}", "needle native dedup marker", segment.repeat(repeats));
        assert!(large_output.len() > MAX_TOOL_RESULT_INLINE_CHARS);

        let provider = NativeScriptedProvider::new(vec![
            ChatResponse {
                text: None,
                tool_calls: vec![ToolCall {
                    id: "call-1".to_string(),
                    name: "web_fetch".to_string(),
                    arguments: "{}".to_string(),
                }],
                reasoning_content: None,
            },
            ChatResponse {
                text: Some("done".to_string()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            },
        ]);
        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(NamedLargeOutputTool {
            name: "web_fetch".to_string(),
            output: large_output.clone(),
        })];
        let tmp = TempDir::new().unwrap();
        let inner: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let untrusted_copy_ingests = Arc::new(AtomicUsize::new(0));
        let tool_output_ingests = Arc::new(AtomicUsize::new(0));
        let memory: Arc<dyn Memory> = Arc::new(CountingIngestMemory {
            inner: Arc::clone(&inner),
            untrusted_copy_ingests: Arc::clone(&untrusted_copy_ingests),
            tool_output_ingests: Arc::clone(&tool_output_ingests),
        });
        let input = "Use web_fetch.";
        let mut history = vec![ChatMessage::system("test-system"), ChatMessage::user(input)];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let mut config = crate::config::Config::default();
        config.workspace_dir = tmp.path().to_path_buf();
        // Prediction-free opening (R9, R28): the fixture tool is configured Direct.
        config.tool_tiering.always_include.push("web_fetch".to_owned());
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_prediction_memory(
            config,
            input,
            Arc::clone(&tools_registry),
            Arc::clone(&memory),
        )
        .await;
        // Every registered business tool is configured Direct, so nothing is
        // left to search and the turn carries no search control.
        admission.assert_core_specs(&business_tool_specs_of(&tools_registry));

        let result = run_turn(
            &mut history,
            crate::agent::turn_request::TurnRequest {
                advice: None,
                channel_name: "cli",
                scope: None,
                mode: ChatMode::default(),
                silent: true,
                expose_stay_silent: false,
                multimodal: &crate::config::MultimodalConfig::default(),
                schedule: crate::agent::turn_request::TurnSchedule {
                    read_only_tool_concurrency_window: 2,
                    priority_scheduling_enabled: false,
                    low_priority_tool_names: Vec::new(),
                },
                compaction: None,
                decision: admission.decision(),
            },
            crate::agent::turn_request::TurnServices {
                provider: &provider,
                provider_name: "ollama",
                model: "prx-local-model",
                temperature: 0.0,
                tools_registry,
                observer: &NoopObserver,
                hooks: &crate::hooks::HookManager::new(tmp.path().to_path_buf()),
                approval: None,
                approval_resolver: None,
                runtime_adapter: Some(admission.adapter()),
                memory: admission.memory_runtime_with_ingest(),
            },
            crate::agent::turn_request::TurnDelivery {
                cancellation: None,
                on_delta: None,
                on_tool_call: None,
            },
        )
        .await
        .map(|(outcome, _trace)| outcome.into_text())
        .expect("native dedup tool loop should complete");
        assert_eq!(result, "done");

        let requests = provider.requests();
        assert_eq!(
            requests.len(),
            2,
            "the native tool round must reach its follow-up request"
        );
        let follow_up = requests.get(1).expect("test: native follow-up request");
        let envelope_index = follow_up
            .iter()
            .position(|message| message.role == "assistant" && message.content.contains("\"tool_calls\""))
            .expect("test: assistant tool-call envelope must precede the result");
        let tool_result = follow_up
            .get(envelope_index.saturating_add(1))
            .expect("test: tool result must immediately follow its assistant envelope");
        assert_eq!(tool_result.role, "tool");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&tool_result.content)
                .expect("test: native tool result JSON")
                .get("tool_call_id")
                .and_then(serde_json::Value::as_str),
            Some("call-1"),
            "the ordered result must answer the call in the preceding envelope"
        );

        // Persistence uses deterministic, content-addressed document ids, so a
        // duplicate write is an idempotent UPSERT — invisible at the document
        // level. The counting decorator records every `ingest_document` call, so
        // the previously-buggy native branch (which persisted both the untrusted
        // copy and the oversized tool_output document a second time) would show a
        // count of 2 here. Each must be exactly 1.
        assert_eq!(
            untrusted_copy_ingests.load(Ordering::SeqCst),
            1,
            "untrusted external copy must be persisted exactly once in native mode (no duplicate write)"
        );
        assert_eq!(
            tool_output_ingests.load(Ordering::SeqCst),
            1,
            "oversized tool_output document must be persisted exactly once in native mode (no duplicate write)"
        );

        // Sanity: the untrusted copy is in the store and correctly tagged, while
        // the recall hard-filter would still exclude it from trusted context.
        let mut chunks = inner
            .search_document_chunks(&admission.principal(), "needle native dedup marker", 50)
            .await
            .unwrap();
        assert!(
            chunks
                .iter()
                .any(|r| r.source_kind.as_deref() == Some("untrusted_external")),
            "untrusted external copy should be present in the store for provenance"
        );
        drop_untrusted_external_results(&mut chunks);
        assert!(
            chunks
                .iter()
                .all(|r| r.source_kind.as_deref() != Some("untrusted_external")),
            "recall hard-filter must drop the untrusted external copy"
        );
    })
    .await;
}

/// FIX #2 (#3): a native-tool provider that scripts BOTH the response and the
/// `ChatTrace` attribution per turn. The first turn returns a tool call while
/// reporting a serving provider that *deviates* from the routed selection (a
/// fallback). The second turn returns clean final text on the routed
/// provider. This lets `run_turn` exercise the real
/// cross-turn `any_turn_had_fallback` aggregation, not a `from_trace` helper.
struct TraceScriptedProvider {
    turns: Arc<Mutex<VecDeque<ScriptedTurn>>>,
}

struct ScriptedTurn {
    response: ChatResponse,
    final_provider: String,
    /// Number of attempts to record (>1 also signals a fallback).
    attempts: Vec<crate::llm::route_decision::ProviderAttempt>,
}

#[async_trait]
impl Provider for TraceScriptedProvider {
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: true,
            vision: false,
        }
    }

    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        anyhow::bail!("chat_with_system unused in trace-scripted provider tests")
    }

    async fn chat_traced(
        &self,
        _request: ChatRequest<'_>,
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<crate::providers::traits::ChatTrace> {
        let turn = self
            .turns
            .lock()
            .expect("turns lock valid")
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("trace-scripted provider exhausted turns"))?;
        Ok(crate::providers::traits::ChatTrace {
            response: turn.response,
            attempts: turn.attempts,
            final_provider: turn.final_provider,
            final_model: model.to_string(),
            served_member: None,
            tokens_used: TokenUsage::default(),
        })
    }
}

fn success_attempt(seq: u32, provider: &str, model: &str) -> crate::llm::route_decision::ProviderAttempt {
    use crate::llm::route_decision::AttemptStatus;
    let now = chrono::Utc::now();
    crate::llm::route_decision::ProviderAttempt {
        seq,
        provider: provider.to_string(),
        model: model.to_string(),
        started_at: now,
        finished_at: now,
        status: AttemptStatus::Success,
        error_class: None,
        error_message: None,
        provider_response_id: None,
    }
}

fn failed_attempt(seq: u32, provider: &str, model: &str) -> crate::llm::route_decision::ProviderAttempt {
    use crate::llm::route_decision::AttemptStatus;
    let now = chrono::Utc::now();
    crate::llm::route_decision::ProviderAttempt {
        seq,
        provider: provider.to_string(),
        model: model.to_string(),
        started_at: now,
        finished_at: now,
        status: AttemptStatus::Failed,
        error_class: Some("retryable".to_string()),
        error_message: Some("500 transient".to_string()),
        provider_response_id: None,
    }
}

#[tokio::test]
async fn run_tool_call_loop_aggregates_intermediate_turn_fallback() {
    Box::pin(async {
        // #3: turn 1 (tool-call turn) falls back — its trace records a failed
        // attempt on the routed provider then a success on a DIFFERENT provider.
        // Turn 2 returns clean final text on the routed provider with a single
        // success attempt. The returned `ToolLoopTrace` must carry
        // `any_turn_had_fallback = true` so the chat layer records the whole user
        // turn as FallbackSuccess (not a clean Success) — locking the cross-turn
        // sticky-fallback aggregation end to end at the loop layer.
        let routed_provider = "ollama";
        let routed_model = "prx-local-model";

        let provider = TraceScriptedProvider {
            turns: Arc::new(Mutex::new(VecDeque::from(vec![
                // Turn 1: a native tool call, served by a DEVIATED provider after a
                // failed attempt on the routed one → this turn had a fallback.
                ScriptedTurn {
                    response: ChatResponse {
                        text: None,
                        tool_calls: vec![ToolCall {
                            id: "call-1".to_string(),
                            name: "file_read".to_string(),
                            arguments: "{}".to_string(),
                        }],
                        reasoning_content: None,
                    },
                    final_provider: "deviated-provider".to_string(),
                    attempts: vec![
                        failed_attempt(1, routed_provider, routed_model),
                        success_attempt(2, "deviated-provider", routed_model),
                    ],
                },
                // Turn 2: clean final answer on the routed provider, single attempt.
                ScriptedTurn {
                    response: ChatResponse {
                        text: Some("final clean answer".to_string()),
                        tool_calls: Vec::new(),
                        reasoning_content: None,
                    },
                    final_provider: routed_provider.to_string(),
                    attempts: vec![success_attempt(1, routed_provider, routed_model)],
                },
            ]))),
        };

        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(RecordingTool {
            name: "file_read".to_string(),
            execution_order: Arc::new(std::sync::Mutex::new(Vec::new())),
        })];
        let mut history = vec![
            ChatMessage::system("sys"),
            ChatMessage::user("use file_read then answer"),
        ];
        let tmp = TempDir::new().unwrap();

        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_tools(
            tmp.path(),
            "use file_read then answer",
            Arc::clone(&tools_registry),
        )
        .await;
        let expected_specs = tools_registry
            .iter()
            .filter(|tool| tool.name() != "capability_search")
            .map(|tool| tool.spec())
            .collect::<Vec<_>>();
        admission.assert_selected_specs(&expected_specs);
        let (text, trace) = run_turn(
            &mut history,
            crate::agent::turn_request::TurnRequest {
                advice: None,
                channel_name: "cli",
                scope: None,
                mode: ChatMode::default(),
                silent: true,
                expose_stay_silent: false,
                multimodal: &crate::config::MultimodalConfig::default(),
                schedule: crate::agent::turn_request::TurnSchedule {
                    read_only_tool_concurrency_window: 2,
                    priority_scheduling_enabled: false,
                    low_priority_tool_names: Vec::new(),
                },
                compaction: None,
                decision: admission.decision(),
            },
            crate::agent::turn_request::TurnServices {
                provider: &provider,
                provider_name: routed_provider,
                model: routed_model,
                temperature: 0.0,
                tools_registry,
                observer: &NoopObserver,
                hooks: &crate::hooks::HookManager::new(tmp.path().to_path_buf()),
                approval: None,
                approval_resolver: None,
                runtime_adapter: Some(admission.adapter()),
                memory: ToolLoopMemory::none(),
            },
            crate::agent::turn_request::TurnDelivery {
                cancellation: None,
                on_delta: None,
                on_tool_call: None,
            },
        )
        .await
        .map(|(outcome, trace)| (outcome.into_text(), trace))
        .expect("multi-turn loop should complete");

        assert_eq!(text, "final clean answer");
        // The returning (final) turn was clean and on the routed provider...
        assert_eq!(trace.final_provider.as_deref(), Some(routed_provider));
        assert_eq!(trace.final_model.as_deref(), Some(routed_model));
        assert_eq!(trace.attempts.len(), 1, "final turn recorded a single success attempt");
        // ...but an EARLIER turn fell back, so the sticky aggregate flag is set.
        assert!(
            trace.any_turn_had_fallback,
            "an intermediate tool-call turn fell back → any_turn_had_fallback must be true"
        );

        // End-to-end: feed the loop trace into the same `from_trace` call the chat
        // layer uses. The clean final turn alone would be `Success`, but the
        // earlier-turn fallback flag must promote it to `FallbackSuccess` /
        // `earlier_turn_fallback`.
        use crate::llm::route_decision::{ExecutionStatus, RouteDecision};
        let decision = RouteDecision::single_candidate(routed_provider, routed_model);
        let now = chrono::Utc::now();
        let outcome = crate::llm::route_decision::ProviderExecutionOutcome::from_trace(
            &decision,
            trace.attempts,
            trace.final_provider.unwrap_or_default(),
            trace.final_model.unwrap_or_default(),
            now,
            now,
            trace.any_turn_had_fallback,
        );
        assert_eq!(
            outcome.status,
            ExecutionStatus::FallbackSuccess,
            "earlier-turn fallback must make the whole user turn a FallbackSuccess"
        );
        assert_eq!(outcome.fallback_reason.as_deref(), Some("earlier_turn_fallback"));
    })
    .await;
}

/// Records entry into the backend and returns a failed tool result. Its
/// counter distinguishes backend failure from rejection before dispatch.
struct RefusingTool {
    name: &'static str,
    executions: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for RefusingTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "Refuses every call"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<crate::tools::ToolResult> {
        self.executions.fetch_add(1, Ordering::SeqCst);
        Ok(crate::tools::ToolResult {
            success: false,
            output: String::new(),
            error: Some("fixture backend refused the operation".to_string()),
        })
    }
}

/// A tool that takes a fixed slice of time and counts its invocations, so a
/// test can assert both how long a turn really ran and how many rounds of
/// real work it did.
struct SteadyTool {
    delay: Duration,
    executions: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for SteadyTool {
    fn name(&self) -> &str {
        "delay_progress"
    }

    fn description(&self) -> &str {
        "Sleeps for a fixed interval and reports progress"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": { "value": { "type": "string" } }
        })
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<crate::tools::ToolResult> {
        tokio::time::sleep(self.delay).await;
        let round = self.executions.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(crate::tools::ToolResult {
            success: true,
            output: format!("tick {round}"),
            error: None,
        })
    }
}

#[path = "engine_surface.rs"]
mod engine_surface;

#[path = "engine_budget.rs"]
mod engine_budget;

#[path = "engine_stay_silent.rs"]
mod stay_silent_outcome;

#[inline(never)]
fn q79_boxed_fixture_work<'a, F: std::future::Future + 'a>(
    work: F,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = F::Output> + 'a>> {
    Box::pin(work)
}

#[path = "provider_overflow.rs"]
mod provider_overflow;

#[path = "handoff_trim.rs"]
mod handoff_trim;

#[path = "turn_engine_request_context.rs"]
mod request_context;

#[path = "turn_engine_media_and_middleware.rs"]
mod media_and_middleware;

#[path = "turn_engine_dialect_fallback.rs"]
mod dialect_fallback;
