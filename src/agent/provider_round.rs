use crate::agent::turn_contracts::{ToolLoopCancelled, ToolLoopEvent, ToolLoopRuntimeAdapter, emit_tool_loop_event};
use crate::llm::route_decision::ProviderUsageAccumulator;
use crate::providers::{ChatMessage, Provider, ToolCall};
use anyhow::Result;
use std::collections::HashMap;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
struct StreamingProviderFailure {
    message: String,
    retryable: bool,
    /// The stream failed after the model had already produced text,
    /// reasoning or a tool call. Such a failure is never a request-size
    /// problem to compact and replay, whatever its message says.
    after_model_output: bool,
}

impl std::fmt::Display for StreamingProviderFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StreamingProviderFailure {}

/// Whether `err` is a streaming failure that happened after model output.
pub(super) fn is_stream_failure_after_model_output(err: &anyhow::Error) -> bool {
    err.chain()
        .find_map(|source| source.downcast_ref::<StreamingProviderFailure>())
        .is_some_and(|failure| failure.after_model_output)
}

pub(crate) fn tool_loop_error_is_retryable(err: &anyhow::Error) -> bool {
    err.chain()
        .find_map(|source| source.downcast_ref::<StreamingProviderFailure>())
        .is_some_and(|failure| failure.retryable)
}

fn streaming_error_is_context_overflow(err: &crate::providers::traits::StreamError) -> bool {
    use crate::providers::traits::StreamError;
    match err {
        StreamError::Provider(message) => {
            crate::recovery::overflow::is_context_overflow_error(&anyhow::anyhow!(message.clone()))
        }
        StreamError::Http(http_error) => {
            matches!(http_error.status(), Some(status) if status.as_u16() == 413)
        }
        StreamError::Json(_) | StreamError::InvalidSse(_) | StreamError::Io(_) | StreamError::RateLimited { .. } => {
            false
        }
    }
}

/// The retry class of a network timeout or connection failure the shared
/// stream loop retries; `None` for every other failure.
fn streaming_error_is_network_timeout(
    err: &crate::providers::traits::StreamError,
) -> Option<crate::providers::retry_notice::ProviderRetryClass> {
    use crate::providers::retry_notice::ProviderRetryClass;
    use crate::providers::traits::StreamError;
    match err {
        // A provider stall (`providers::liveness`) is an I/O timeout.
        StreamError::Io(io_error) if io_error.kind() == std::io::ErrorKind::TimedOut => {
            Some(ProviderRetryClass::Timeout)
        }
        StreamError::Io(_) => Some(ProviderRetryClass::Connection),
        StreamError::Http(http_error) => {
            if http_error.is_timeout() {
                Some(ProviderRetryClass::Timeout)
            } else if http_error.is_connect()
                || (http_error.status().is_none() && (http_error.is_body() || http_error.is_decode()))
            {
                Some(ProviderRetryClass::Connection)
            } else {
                None
            }
        }
        StreamError::InvalidSse(_) => Some(ProviderRetryClass::Connection),
        StreamError::Json(_) | StreamError::Provider(_) | StreamError::RateLimited { .. } => None,
    }
}

const SHARED_STREAM_NETWORK_RETRIES: u32 = 3;

const SHARED_STREAM_BACKOFF_BASE_MS: u64 = 500;

#[derive(Default)]
struct SharedToolCallAggregator {
    slots: HashMap<usize, SharedToolCallSlot>,
    completed: std::collections::HashSet<usize>,
}

#[derive(Default)]
struct SharedToolCallSlot {
    id: String,
    name: String,
    args: String,
}

impl SharedToolCallAggregator {
    fn ingest(&mut self, chunk: crate::providers::traits::ToolCallChunk) -> Option<ToolCall> {
        use crate::providers::traits::ToolCallChunkStatus;
        match chunk.status {
            ToolCallChunkStatus::Streaming => {
                let slot = self.slots.entry(chunk.index).or_default();
                if slot.id.is_empty() && !chunk.id.is_empty() {
                    slot.id = chunk.id;
                }
                if slot.name.is_empty() && !chunk.name.is_empty() {
                    slot.name = chunk.name;
                }
                if let Some(delta) = chunk.arguments_delta {
                    slot.args.push_str(&delta);
                }
                None
            }
            ToolCallChunkStatus::Completed => {
                if !self.completed.insert(chunk.index) {
                    return None;
                }
                let slot = self.slots.entry(chunk.index).or_default();
                let id = if chunk.id.is_empty() { slot.id.clone() } else { chunk.id };
                let name = if chunk.name.is_empty() {
                    slot.name.clone()
                } else {
                    chunk.name
                };
                let arguments = if chunk.args.is_empty() {
                    slot.args.clone()
                } else {
                    chunk.args
                };
                Some(ToolCall { id, name, arguments })
            }
        }
    }
}

/// Run `future`, one provider request of a turn, with a turn wait sink that
/// forwards every provider wait to the turn's live frames (the gateway's run
/// stream, also for a child run on its parent's surface) as a
/// [`ToolLoopEvent::RetryAttempt`] with its wait. A turn without live frames
/// keeps the sink its surface installed around the turn (a bridge turn), or
/// none (the TUI and stderr then show the wait). Callers pass a boxed
/// `future`, so the wrappers move a pointer rather than the request's state.
pub(super) async fn with_provider_wait_frames<F: Future>(adapter: &ToolLoopRuntimeAdapter, future: F) -> F::Output {
    let Some(live) = adapter.live_frames.clone() else {
        return future.await;
    };
    let sink: crate::runtime::operator_notice::ProviderWaitSink = std::sync::Arc::new(move |wait| {
        live.emit(&ToolLoopEvent::RetryAttempt {
            attempt: wait.retry,
            class: wait.class.retry_class(),
            wait_ms: Some(wait.wait_ms),
            wait: Some(wait.clone()),
        });
    });
    crate::runtime::operator_notice::with_turn_wait_sink(Some(sink), future).await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_streaming_provider_turn(
    provider: &dyn Provider,
    messages: &[ChatMessage],
    tool_specs: Option<&[crate::tools::ToolSpec]>,
    provider_name: &str,
    model: &str,
    temperature: f64,
    cancellation: Option<&CancellationToken>,
    adapter: &ToolLoopRuntimeAdapter,
    relay_text: bool,
) -> Result<crate::providers::traits::ChatTrace> {
    use crate::providers::traits::{ChatResponse, StreamChunk, StreamOptions};
    use futures::StreamExt;

    let mut network_attempt = 0_u32;
    loop {
        if cancellation.is_some_and(CancellationToken::is_cancelled) {
            return Err(ToolLoopCancelled.into());
        }

        let started_at = chrono::Utc::now();
        let options = StreamOptions::new(true).with_tools(tool_specs.unwrap_or_default().to_vec());
        let stream = provider.stream_chat_with_history(messages, model, temperature, options);
        tokio::pin!(stream);
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut calls = Vec::new();
        let mut call_aggregator = SharedToolCallAggregator::default();
        let mut usage = ProviderUsageAccumulator::new();
        let mut route_attempts = Vec::new();
        let mut served_member: Option<String> = None;
        let mut stream_response_id: Option<String> = None;
        let mut emitted_model_output = false;
        let mut relayed_visible_text = false;

        let stream_result: Result<()> = loop {
            let next = if let Some(token) = cancellation {
                tokio::select! {
                    biased;
                    () = token.cancelled() => return Err(ToolLoopCancelled.into()),
                    next = stream.next() => next,
                }
            } else {
                stream.next().await
            };
            match next {
                Some(Ok(StreamChunk {
                    delta,
                    reasoning: reasoning_delta,
                    is_final,
                    usage: chunk_usage,
                    tool_calls,
                    route_attempt,
                    served_member: chunk_served_member,
                    provider_response_id: chunk_response_id,
                    ..
                })) => {
                    // Any chunk at all — text, reasoning, a tool-call
                    // fragment or an empty frame — is evidence the provider
                    // connection is alive. Resets the idle window. SSE
                    // keep-alives never become chunks; they are judged on
                    // bytes by `providers::liveness`.
                    crate::agent::idle::beat(crate::agent::idle::ProgressKind::ProviderStream);
                    if let Some(route_attempt) = route_attempt {
                        route_attempts.push(route_attempt);
                    }
                    if chunk_served_member.is_some() {
                        served_member = chunk_served_member;
                    }
                    if stream_response_id.is_none() && chunk_response_id.is_some() {
                        stream_response_id = chunk_response_id;
                    }
                    if let Some(chunk_usage) = chunk_usage {
                        usage.record(chunk_usage);
                    }
                    emitted_model_output |= !delta.is_empty()
                        || reasoning_delta.as_ref().is_some_and(|value| !value.is_empty())
                        || !tool_calls.is_empty();
                    for chunk in tool_calls {
                        if let Some(call) = call_aggregator.ingest(chunk) {
                            calls.push(call);
                        }
                    }
                    if !delta.is_empty() {
                        text.push_str(&delta);
                        if relay_text {
                            relayed_visible_text = true;
                            emit_tool_loop_event(adapter, ToolLoopEvent::TextDelta(delta)).await?;
                        }
                    }
                    if let Some(reasoning_delta) = reasoning_delta
                        && !reasoning_delta.is_empty()
                    {
                        reasoning.push_str(&reasoning_delta);
                        emit_tool_loop_event(adapter, ToolLoopEvent::ReasoningDelta(reasoning_delta)).await?;
                    }
                    if is_final {
                        break Ok(());
                    }
                }
                Some(Err(error)) => break Err(anyhow::Error::new(error)),
                None => break Ok(()),
            }
        };

        match stream_result {
            Ok(()) => {
                let finished_at = chrono::Utc::now();
                let tokens_used = usage.finish_or_estimate_completion_chars(
                    text.chars().count().saturating_add(reasoning.chars().count()),
                );
                let successful_attempt = route_attempts
                    .iter()
                    .rev()
                    .find(|attempt| attempt.status == crate::llm::route_decision::AttemptStatus::Success);
                let final_provider =
                    successful_attempt.map_or_else(|| provider_name.to_string(), |attempt| attempt.provider.clone());
                let final_model = successful_attempt.map_or_else(|| model.to_string(), |attempt| attempt.model.clone());
                if route_attempts.is_empty() {
                    route_attempts.push(crate::llm::route_decision::ProviderAttempt {
                        seq: 1,
                        provider: final_provider.clone(),
                        model: final_model.clone(),
                        started_at,
                        finished_at,
                        status: crate::llm::route_decision::AttemptStatus::Success,
                        error_class: None,
                        error_message: None,
                        provider_response_id: stream_response_id,
                    });
                } else if let Some(id) = stream_response_id
                    && let Some(attempt) = route_attempts
                        .iter_mut()
                        .rev()
                        .find(|attempt| attempt.status == crate::llm::route_decision::AttemptStatus::Success)
                    && attempt.provider_response_id.is_none()
                {
                    attempt.provider_response_id = Some(id);
                }
                return Ok(crate::providers::traits::ChatTrace {
                    response: ChatResponse {
                        text: Some(text),
                        tool_calls: calls,
                        reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
                    },
                    attempts: route_attempts,
                    final_provider,
                    final_model,
                    served_member,
                    tokens_used,
                });
            }
            Err(error) => {
                let Some(stream_error) = error.downcast_ref::<crate::providers::traits::StreamError>() else {
                    return Err(error);
                };
                if relayed_visible_text {
                    return Err(StreamingProviderFailure {
                        message: format!(
                            "stream interrupted after model output; refusing unsafe request replay: {stream_error}"
                        ),
                        retryable: false,
                        after_model_output: true,
                    }
                    .into());
                }
                if !emitted_model_output && streaming_error_is_context_overflow(stream_error) {
                    return Err(anyhow::anyhow!(stream_error.to_string()));
                }
                let Some(retry_class) = streaming_error_is_network_timeout(stream_error) else {
                    if emitted_model_output {
                        return Err(StreamingProviderFailure {
                            message: format!(
                                "stream interrupted after model output; refusing unsafe request replay: {stream_error}"
                            ),
                            retryable: false,
                            after_model_output: true,
                        }
                        .into());
                    }
                    return Err(StreamingProviderFailure {
                        message: stream_error.to_string(),
                        retryable: matches!(
                            stream_error,
                            crate::providers::traits::StreamError::Http(_)
                                | crate::providers::traits::StreamError::Io(_)
                                | crate::providers::traits::StreamError::RateLimited { .. }
                        ),
                        after_model_output: false,
                    }
                    .into());
                };
                network_attempt = network_attempt.saturating_add(1);
                if network_attempt > SHARED_STREAM_NETWORK_RETRIES {
                    return Err(StreamingProviderFailure {
                        message: format!("network retries exhausted ({SHARED_STREAM_NETWORK_RETRIES}): {stream_error}"),
                        retryable: false,
                        after_model_output: emitted_model_output,
                    }
                    .into());
                }
                if emitted_model_output {
                    tracing::warn!(
                        attempt = network_attempt,
                        partial_output = emitted_model_output,
                        "guarded streaming round interrupted by transient network error; discarding partial output and retrying"
                    );
                }
                crate::agent::idle::beat(crate::agent::idle::ProgressKind::ProviderRetry);
                let backoff_ms =
                    SHARED_STREAM_BACKOFF_BASE_MS.saturating_mul(1_u64 << network_attempt.saturating_sub(1).min(31));
                emit_tool_loop_event(
                    adapter,
                    ToolLoopEvent::RetryAttempt {
                        attempt: network_attempt,
                        class: retry_class,
                        wait_ms: Some(backoff_ms),
                        wait: None,
                    },
                )
                .await?;
                let sleep = tokio::time::sleep(std::time::Duration::from_millis(backoff_ms));
                tokio::pin!(sleep);
                if let Some(token) = cancellation {
                    tokio::select! {
                        biased;
                        () = token.cancelled() => return Err(ToolLoopCancelled.into()),
                        () = &mut sleep => {}
                    }
                } else {
                    sleep.await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::traits::{
        ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamError, StreamOptions, StreamResult,
        ToolCallChunk,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_adapter() -> ToolLoopRuntimeAdapter {
        let (_, tool_execution_context) =
            crate::agent::execution_policy::agent_tool_execution_context(None, "cli", None);
        ToolLoopRuntimeAdapter {
            live_frames: None,
            guarded_delivery: true,
            provider_trace: None,
            events: None,
            stream_provider: true,
            tool_execution_service: None,
            tool_execution_context,
            allowed_tool_names: None,
        }
    }

    struct ScriptedStreamProvider {
        calls: Arc<AtomicUsize>,
        factory: Box<dyn Fn(usize) -> Vec<StreamResult<StreamChunk>> + Send + Sync>,
    }

    #[async_trait]
    impl Provider for ScriptedStreamProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }

        async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
            Ok(String::new())
        }

        async fn chat(&self, _: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse {
                text: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
            })
        }

        fn supports_streaming(&self) -> bool {
            true
        }

        fn stream_chat_with_history(
            &self,
            _: &[ChatMessage],
            _: &str,
            _: f64,
            _: StreamOptions,
        ) -> BoxStream<'static, StreamResult<StreamChunk>> {
            let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
            stream::iter((self.factory)(attempt)).boxed()
        }
    }

    #[tokio::test]
    async fn guarded_stream_retries_after_partial_text_tool_call_and_reasoning_on_transient_errors() {
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = ScriptedStreamProvider {
            calls: Arc::clone(&calls),
            factory: Box::new(|attempt| match attempt {
                0 => vec![
                    Ok(StreamChunk::reasoning_delta("stale thinking")),
                    Ok(StreamChunk::delta("stale text")),
                    Ok(StreamChunk::tool_call_chunk(vec![ToolCallChunk::new(
                        "call_stale",
                        "shell",
                        r#"{"command":"echo stale"}"#,
                        0,
                    )])),
                    Err(StreamError::Io(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "no data for 120 s",
                    ))),
                ],
                1 => vec![
                    Ok(StreamChunk::delta("truncated sse")),
                    Err(StreamError::InvalidSse("unexpected EOF in SSE frame".to_string())),
                ],
                _ => vec![
                    Ok(StreamChunk::reasoning_delta("fresh thinking")),
                    Ok(StreamChunk::delta("fresh text")),
                    Ok(StreamChunk::tool_call_chunk(vec![ToolCallChunk::new(
                        "call_fresh",
                        "shell",
                        r#"{"command":"echo ok"}"#,
                        0,
                    )])),
                    Ok(StreamChunk::final_chunk()),
                ],
            }),
        };

        let adapter = test_adapter();
        let trace = run_streaming_provider_turn(
            &provider,
            &[ChatMessage::user("hello")],
            None,
            "custom",
            "qwen3.7-plus",
            0.0,
            None,
            &adapter,
            false,
        )
        .await
        .expect("guarded stream must recover cleanly after transient interruptions");

        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(trace.response.text.as_deref(), Some("fresh text"));
        assert_eq!(trace.response.reasoning_content.as_deref(), Some("fresh thinking"));
        assert_eq!(trace.response.tool_calls.len(), 1);
        assert_eq!(
            trace.response.tool_calls.first().map(|call| call.id.as_str()),
            Some("call_fresh")
        );
    }

    #[tokio::test]
    async fn unguarded_stream_refuses_replay_after_relayed_text_delta() {
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = ScriptedStreamProvider {
            calls: Arc::clone(&calls),
            factory: Box::new(|_| {
                vec![
                    Ok(StreamChunk::delta("already shown")),
                    Err(StreamError::Io(std::io::Error::other("socket reset"))),
                ]
            }),
        };

        let adapter = test_adapter();
        let err = run_streaming_provider_turn(
            &provider,
            &[ChatMessage::user("hello")],
            None,
            "custom",
            "qwen3.7-plus",
            0.0,
            None,
            &adapter,
            true,
        )
        .await
        .expect_err("unguarded stream must refuse replay once text was relayed");

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(is_stream_failure_after_model_output(&err));
        assert!(!tool_loop_error_is_retryable(&err));
        assert!(err.to_string().contains("after model output"));
    }

    #[tokio::test]
    async fn guarded_stream_does_not_retry_non_network_provider_error_after_output() {
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = ScriptedStreamProvider {
            calls: Arc::clone(&calls),
            factory: Box::new(|_| {
                vec![
                    Ok(StreamChunk::delta("partial")),
                    Err(StreamError::Provider("maximum context length exceeded".to_string())),
                ]
            }),
        };

        let adapter = test_adapter();
        let err = run_streaming_provider_turn(
            &provider,
            &[ChatMessage::user("hello")],
            None,
            "custom",
            "qwen3.7-plus",
            0.0,
            None,
            &adapter,
            false,
        )
        .await
        .expect_err("non-network provider error after output must fail fast");

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(is_stream_failure_after_model_output(&err));
        assert!(!tool_loop_error_is_retryable(&err));
    }
}
