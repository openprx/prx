//! Live & historical conversation turn traces for the Web Console.
//!
//! Captures provider reasoning/text deltas, tool invocations (arguments,
//! redacted outputs, durations, outcomes), retry attempts, context compactions,
//! and aggregated token usage per `(owner_id, session_id)`. Active traces stream
//! to browsers over `GET /api/sessions/{id}/stream` (SSE) and completed traces
//! are retained in bounded memory plus durable per-session JSONL under
//! `<state_dir>/console/traces/<sha256(owner_id + "\0" + session_id)>.jsonl`.

use super::{AppState, json_error, rf_message};
use crate::agent::live_frames::LiveFrameSink;
use crate::agent::tool_evidence::ToolCallOutcome;
use crate::agent::turn_contracts::{ToolLoopEvent, ToolLoopEventSink};
use crate::llm::route_decision::TokenUsage;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use chrono::Utc;
use fs2::FileExt as _;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    convert::Infallible,
    fs,
    io::Write as _,
    path::{Path as StdPath, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::broadcast;
use tokio_stream::{StreamExt as _, wrappers::BroadcastStream};
use tokio_util::sync::CancellationToken;

const MAX_HISTORY_TURNS: usize = 100;
const BROADCAST_CAPACITY: usize = 512;
const MAX_STEPS_PER_TURN: usize = 200;
const MAX_TOOL_ARGS_BYTES: usize = 8 * 1024;
const MAX_TOOL_RESULT_BYTES: usize = 16 * 1024;
const MAX_REASONING_BYTES: usize = 64 * 1024;
const MAX_TEXT_BYTES: usize = 128 * 1024;
const MAX_PREVIEW_BYTES: usize = 240;
const MAX_ERROR_BYTES: usize = 4 * 1024;
const SSE_KEEP_ALIVE_SECS: u64 = 15;

/// Process-wide serializer paired with an `fs2` file lock for atomic JSONL
/// trace updates under `$PRX_STATE/console/traces/`.
static TRACE_STORAGE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TurnTraceUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u32>,
}

impl TurnTraceUsage {
    /// Convert runtime [`TokenUsage`] into [`TurnTraceUsage`], returning `None`
    /// when no token counters were reported.
    pub(super) const fn from_token_usage(usage: &TokenUsage) -> Option<Self> {
        if usage.prompt_tokens.is_none()
            && usage.completion_tokens.is_none()
            && usage.total_tokens.is_none()
            && usage.cache_read_input_tokens.is_none()
            && usage.cache_creation_input_tokens.is_none()
            && usage.reasoning_tokens.is_none()
        {
            return None;
        }
        Some(Self {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            total_tokens: usage.total_tokens,
            cache_read_input_tokens: usage.cache_read_input_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            reasoning_tokens: usage.reasoning_tokens,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnTraceStep {
    Reasoning {
        id: String,
        status: String,
        text: String,
        started_at: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        finished_at: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    Tool {
        id: String,
        tool_call_id: String,
        name: String,
        args: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        started_at: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        finished_at: Option<String>,
    },
    Text {
        id: String,
        text: String,
        started_at: String,
    },
    Retry {
        id: String,
        attempt: u32,
        retry_class: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u64>,
        started_at: String,
    },
    Compaction {
        id: String,
        turns_before: usize,
        turns_after: usize,
        tokens_before: usize,
        tokens_after: usize,
        started_at: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextMeterSnapshot {
    pub used_tokens: u64,
    pub context_window: u64,
    pub percent: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TurnTrace {
    pub run_id: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_message_preview: Option<String>,
    pub status: String,
    pub started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnTraceUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    pub steps: Vec<TurnTraceStep>,
}

#[derive(Debug, Clone)]
pub enum ConsoleStreamEvent {
    TurnStarted {
        trace: TurnTrace,
    },
    StepUpsert {
        run_id: String,
        step: TurnTraceStep,
    },
    ReasoningDelta {
        run_id: String,
        step_id: String,
        delta: String,
    },
    TextDelta {
        run_id: String,
        step_id: String,
        delta: String,
    },
    TurnFinished {
        trace: TurnTrace,
    },
}

impl ConsoleStreamEvent {
    fn to_sse_event(&self) -> Option<Event> {
        let (name, payload) = match self {
            Self::TurnStarted { trace } => ("turn_started", json!({ "trace": trace })),
            Self::StepUpsert { run_id, step } => ("step_upsert", json!({ "run_id": run_id, "step": step })),
            Self::ReasoningDelta { run_id, step_id, delta } => (
                "reasoning_delta",
                json!({ "run_id": run_id, "step_id": step_id, "delta": delta }),
            ),
            Self::TextDelta { run_id, step_id, delta } => (
                "text_delta",
                json!({ "run_id": run_id, "step_id": step_id, "delta": delta }),
            ),
            Self::TurnFinished { trace } => ("turn_finished", json!({ "trace": trace })),
        };
        serde_json::to_string(&payload)
            .ok()
            .map(|data| Event::default().event(name).data(data))
    }
}

type SessionKey = (String, String);

struct ActiveTurn {
    trace: TurnTrace,
    started_instant: Instant,
    next_step_seq: u64,
    open_reasoning_started: Option<Instant>,
}

impl ActiveTurn {
    fn next_step_id(&mut self, prefix: &str) -> String {
        self.next_step_seq = self.next_step_seq.saturating_add(1);
        format!("{prefix}-{}", self.next_step_seq)
    }

    fn finalize_open_reasoning(&mut self) -> Option<TurnTraceStep> {
        let last = self.trace.steps.last_mut()?;
        if let TurnTraceStep::Reasoning {
            status,
            text,
            finished_at,
            duration_ms,
            ..
        } = last
            && status == "running"
        {
            *text = redact_and_truncate(text, MAX_REASONING_BYTES);
            *status = "done".to_owned();
            *finished_at = Some(Utc::now().to_rfc3339());
            let elapsed = self.open_reasoning_started.take().map_or(0, |started| {
                u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
            });
            *duration_ms = Some(elapsed);
            return Some(last.clone());
        }
        None
    }
}

struct SessionTraceSlot {
    active: Option<ActiveTurn>,
    history: VecDeque<TurnTrace>,
    history_loaded: bool,
    tx: broadcast::Sender<ConsoleStreamEvent>,
}

impl SessionTraceSlot {
    fn new() -> Self {
        let (tx, _rx) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            active: None,
            history: VecDeque::new(),
            history_loaded: false,
            tx,
        }
    }

    fn push_history(&mut self, trace: TurnTrace) {
        if let Some(pos) = self.history.iter().position(|existing| existing.run_id == trace.run_id) {
            self.history.remove(pos);
        }
        self.history.push_back(trace);
        while self.history.len() > MAX_HISTORY_TURNS {
            self.history.pop_front();
        }
    }
}

/// Shared trace hub stored on [`AppState`], scoped by `(owner_id, session_id)`.
#[derive(Default)]
pub struct ConsoleTraceHub {
    sessions: Mutex<HashMap<SessionKey, SessionTraceSlot>>,
}

impl std::fmt::Debug for ConsoleTraceHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.sessions.lock().len();
        f.debug_struct("ConsoleTraceHub")
            .field("session_count", &count)
            .finish()
    }
}

pub(super) struct ConsoleTraceFinish {
    pub(super) status: String,
    pub(super) assistant_message_id: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) model: Option<String>,
    pub(super) usage: Option<TurnTraceUsage>,
    pub(super) error: Option<String>,
    pub(super) decision_id: Option<String>,
}

impl ConsoleTraceHub {
    /// Start tracking a running turn for `(owner_id, session_id)`, broadcasting
    /// `turn_started` and returning a [`ToolLoopEventSink`] plus a drop-safe
    /// [`ConsoleTraceGuard`].
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_turn(
        self: &Arc<Self>,
        owner_id: String,
        session_id: String,
        run_id: String,
        user_message_preview: Option<&str>,
        provider: Option<String>,
        model: Option<String>,
        state_dir: PathBuf,
        cancellation: CancellationToken,
    ) -> (Arc<ConsoleTraceSink>, ConsoleTraceGuard) {
        let preview = user_message_preview
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| redact_and_truncate(text, MAX_PREVIEW_BYTES));
        let trace = TurnTrace {
            run_id: run_id.clone(),
            session_id: session_id.clone(),
            assistant_message_id: None,
            user_message_preview: preview,
            status: "running".to_owned(),
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            duration_ms: None,
            provider,
            model,
            usage: None,
            error: None,
            decision_id: None,
            steps: Vec::new(),
        };
        let key = (owner_id, session_id);
        let replaced_trace = {
            let mut sessions = self.sessions.lock();
            let slot = sessions.entry(key.clone()).or_insert_with(SessionTraceSlot::new);
            let replaced = slot.active.take().map(|mut previous| {
                let _ = previous.finalize_open_reasoning();
                finalize_trace_steps(&mut previous.trace.steps);
                previous.trace.status = "failed".to_owned();
                previous.trace.finished_at = Some(Utc::now().to_rfc3339());
                previous.trace.duration_ms =
                    Some(u64::try_from(previous.started_instant.elapsed().as_millis()).unwrap_or(u64::MAX));
                previous.trace.error = Some("Superseded by a newer turn".to_owned());
                let finished = previous.trace;
                slot.push_history(finished.clone());
                let _ = slot.tx.send(ConsoleStreamEvent::TurnFinished {
                    trace: finished.clone(),
                });
                finished
            });
            slot.active = Some(ActiveTurn {
                trace: trace.clone(),
                started_instant: Instant::now(),
                next_step_seq: 0,
                open_reasoning_started: None,
            });
            let _ = slot.tx.send(ConsoleStreamEvent::TurnStarted { trace });
            replaced
        };
        if let Some(replaced) = replaced_trace {
            spawn_persist_trace(state_dir.clone(), key.0.clone(), key.1.clone(), replaced);
        }
        let sink = Arc::new(ConsoleTraceSink {
            hub: Arc::clone(self),
            key: key.clone(),
            run_id: run_id.clone(),
        });
        let guard = ConsoleTraceGuard {
            hub: Arc::clone(self),
            key,
            run_id,
            state_dir,
            cancellation,
            finished: false,
        };
        (sink, guard)
    }

    fn record_event(&self, key: &SessionKey, run_id: &str, event: &ToolLoopEvent) {
        let mut sessions = self.sessions.lock();
        let Some(slot) = sessions.get_mut(key) else {
            return;
        };
        let Some(active) = slot.active.as_mut() else {
            return;
        };
        if active.trace.run_id != run_id {
            return;
        }
        let run_id_owned = active.trace.run_id.clone();
        match event {
            ToolLoopEvent::ReasoningDelta(delta) => {
                if delta.is_empty() {
                    return;
                }
                let redacted = crate::security::redaction::redact_secrets(delta);
                if redacted.is_empty() {
                    return;
                }
                if let Some(TurnTraceStep::Reasoning { id, status, text, .. }) = active.trace.steps.last_mut()
                    && status == "running"
                {
                    let remaining = MAX_REASONING_BYTES.saturating_sub(text.len());
                    let appended = truncate_utf8_bytes(&redacted, remaining);
                    if !appended.is_empty() {
                        text.push_str(&appended);
                        let _ = slot.tx.send(ConsoleStreamEvent::ReasoningDelta {
                            run_id: run_id_owned,
                            step_id: id.clone(),
                            delta: appended,
                        });
                    }
                    return;
                }
                if active.trace.steps.len() >= MAX_STEPS_PER_TURN {
                    return;
                }
                let id = active.next_step_id("reasoning");
                active.open_reasoning_started = Some(Instant::now());
                let step = TurnTraceStep::Reasoning {
                    id,
                    status: "running".to_owned(),
                    text: truncate_utf8_bytes(&redacted, MAX_REASONING_BYTES),
                    started_at: Utc::now().to_rfc3339(),
                    finished_at: None,
                    duration_ms: None,
                };
                active.trace.steps.push(step.clone());
                let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                    run_id: run_id_owned,
                    step,
                });
            }
            ToolLoopEvent::TextDelta(delta) => {
                if delta.is_empty() {
                    return;
                }
                let redacted = crate::security::redaction::redact_secrets(delta);
                if redacted.is_empty() {
                    return;
                }
                if let Some(closed) = active.finalize_open_reasoning() {
                    let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                        run_id: run_id_owned.clone(),
                        step: closed,
                    });
                }
                if let Some(TurnTraceStep::Text { id, text, .. }) = active.trace.steps.last_mut() {
                    let remaining = MAX_TEXT_BYTES.saturating_sub(text.len());
                    let appended = truncate_utf8_bytes(&redacted, remaining);
                    if !appended.is_empty() {
                        text.push_str(&appended);
                        let _ = slot.tx.send(ConsoleStreamEvent::TextDelta {
                            run_id: run_id_owned,
                            step_id: id.clone(),
                            delta: appended,
                        });
                    }
                    return;
                }
                if active.trace.steps.len() >= MAX_STEPS_PER_TURN {
                    return;
                }
                let step = TurnTraceStep::Text {
                    id: active.next_step_id("text"),
                    text: truncate_utf8_bytes(&redacted, MAX_TEXT_BYTES),
                    started_at: Utc::now().to_rfc3339(),
                };
                active.trace.steps.push(step.clone());
                let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                    run_id: run_id_owned,
                    step,
                });
            }
            ToolLoopEvent::ToolStarted {
                tool_call_id,
                name,
                args,
            } => {
                if let Some(closed) = active.finalize_open_reasoning() {
                    let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                        run_id: run_id_owned.clone(),
                        step: closed,
                    });
                }
                if active.trace.steps.len() >= MAX_STEPS_PER_TURN {
                    return;
                }
                let step = TurnTraceStep::Tool {
                    id: active.next_step_id("tool"),
                    tool_call_id: tool_call_id.clone(),
                    name: name.clone(),
                    args: redact_and_truncate(args, MAX_TOOL_ARGS_BYTES),
                    status: "running".to_owned(),
                    result: None,
                    duration_ms: None,
                    started_at: Utc::now().to_rfc3339(),
                    finished_at: None,
                };
                active.trace.steps.push(step.clone());
                let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                    run_id: run_id_owned,
                    step,
                });
            }
            ToolLoopEvent::ToolFinished {
                tool_call_id,
                name,
                success: _,
                duration_ms,
                result,
                outcome,
                refusal_cause: _,
            } => {
                let status_str = map_tool_outcome(*outcome).to_owned();
                let redacted_result = redact_and_truncate(result, MAX_TOOL_RESULT_BYTES);
                let finished_at_now = Utc::now().to_rfc3339();
                let matched = active.trace.steps.iter_mut().rev().find(|step| {
                    matches!(
                        step,
                        TurnTraceStep::Tool { tool_call_id: existing_id, .. }
                        if !tool_call_id.is_empty() && existing_id == tool_call_id
                    )
                });
                let target_step = if matched.is_some() {
                    matched
                } else {
                    active.trace.steps.iter_mut().rev().find(|step| {
                        matches!(
                            step,
                            TurnTraceStep::Tool { name: existing_name, status, .. }
                            if existing_name == name && status == "running"
                        )
                    })
                };
                if let Some(step) = target_step {
                    if let TurnTraceStep::Tool {
                        status,
                        result: existing_result,
                        duration_ms: existing_duration,
                        finished_at,
                        ..
                    } = step
                    {
                        *status = status_str;
                        *existing_result = Some(redacted_result);
                        *existing_duration = Some(*duration_ms);
                        *finished_at = Some(finished_at_now);
                    }
                    let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                        run_id: run_id_owned,
                        step: step.clone(),
                    });
                    return;
                }
                if let Some(closed) = active.finalize_open_reasoning() {
                    let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                        run_id: run_id_owned.clone(),
                        step: closed,
                    });
                }
                if active.trace.steps.len() >= MAX_STEPS_PER_TURN {
                    return;
                }
                let step = TurnTraceStep::Tool {
                    id: active.next_step_id("tool"),
                    tool_call_id: tool_call_id.clone(),
                    name: name.clone(),
                    args: String::new(),
                    status: status_str,
                    result: Some(redacted_result),
                    duration_ms: Some(*duration_ms),
                    started_at: finished_at_now.clone(),
                    finished_at: Some(finished_at_now),
                };
                active.trace.steps.push(step.clone());
                let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                    run_id: run_id_owned,
                    step,
                });
            }
            ToolLoopEvent::RetryAttempt {
                attempt,
                class,
                wait_ms,
                wait: _,
            } => {
                if let Some(closed) = active.finalize_open_reasoning() {
                    let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                        run_id: run_id_owned.clone(),
                        step: closed,
                    });
                }
                if active.trace.steps.len() >= MAX_STEPS_PER_TURN {
                    return;
                }
                let step = TurnTraceStep::Retry {
                    id: active.next_step_id("retry"),
                    attempt: *attempt,
                    retry_class: class.label().to_owned(),
                    wait_ms: *wait_ms,
                    started_at: Utc::now().to_rfc3339(),
                };
                active.trace.steps.push(step.clone());
                let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                    run_id: run_id_owned,
                    step,
                });
            }
            ToolLoopEvent::ContextCompactionPatch {
                turns_before,
                tokens_before,
                turns_after,
                tokens_after,
                ..
            } => {
                if let Some(closed) = active.finalize_open_reasoning() {
                    let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                        run_id: run_id_owned.clone(),
                        step: closed,
                    });
                }
                if active.trace.steps.len() >= MAX_STEPS_PER_TURN {
                    return;
                }
                let step = TurnTraceStep::Compaction {
                    id: active.next_step_id("compaction"),
                    turns_before: *turns_before,
                    turns_after: *turns_after,
                    tokens_before: *tokens_before,
                    tokens_after: *tokens_after,
                    started_at: Utc::now().to_rfc3339(),
                };
                active.trace.steps.push(step.clone());
                let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                    run_id: run_id_owned,
                    step,
                });
            }
        }
    }

    fn finalize_turn_in_memory(&self, key: &SessionKey, run_id: &str, finish: ConsoleTraceFinish) -> Option<TurnTrace> {
        let mut sessions = self.sessions.lock();
        let slot = sessions.get_mut(key)?;
        if slot.active.as_ref().is_none_or(|active| active.trace.run_id != run_id) {
            return None;
        }
        let mut active = slot.active.take()?;
        let run_id_owned = active.trace.run_id.clone();
        if let Some(closed) = active.finalize_open_reasoning() {
            let _ = slot.tx.send(ConsoleStreamEvent::StepUpsert {
                run_id: run_id_owned,
                step: closed,
            });
        }
        finalize_trace_steps(&mut active.trace.steps);
        active.trace.status = finish.status;
        active.trace.finished_at = Some(Utc::now().to_rfc3339());
        active.trace.duration_ms =
            Some(u64::try_from(active.started_instant.elapsed().as_millis()).unwrap_or(u64::MAX));
        if finish.assistant_message_id.is_some() {
            active.trace.assistant_message_id = finish.assistant_message_id;
        }
        if finish.provider.is_some() {
            active.trace.provider = finish.provider;
        }
        if finish.model.is_some() {
            active.trace.model = finish.model;
        }
        if finish.usage.is_some() {
            active.trace.usage = finish.usage;
        }
        if finish.decision_id.is_some() {
            active.trace.decision_id = finish.decision_id;
        }
        active.trace.error = finish.error.map(|error| redact_and_truncate(&error, MAX_ERROR_BYTES));
        let trace = active.trace;
        slot.push_history(trace.clone());
        let _ = slot.tx.send(ConsoleStreamEvent::TurnFinished { trace: trace.clone() });
        Some(trace)
    }

    /// Subscribe to live stream events and atomically capture the current active
    /// trace snapshot under the same lock so no event between snapshot and stream
    /// start can be dropped.
    pub(super) fn subscribe_with_snapshot(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> (Option<TurnTrace>, broadcast::Receiver<ConsoleStreamEvent>) {
        let key = (owner_id.to_owned(), session_id.to_owned());
        let mut sessions = self.sessions.lock();
        let slot = sessions.entry(key).or_insert_with(SessionTraceSlot::new);
        let rx = slot.tx.subscribe();
        let active = slot.active.as_ref().map(|active| active.trace.clone());
        (active, rx)
    }

    /// Subscribe to live stream events and atomically capture the current active
    /// trace plus the latest historical trace carrying usage metadata.
    pub(super) fn subscribe_with_ag_ui_snapshot(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> (
        Option<TurnTrace>,
        Option<TurnTrace>,
        broadcast::Receiver<ConsoleStreamEvent>,
    ) {
        let key = (owner_id.to_owned(), session_id.to_owned());
        let mut sessions = self.sessions.lock();
        let slot = sessions.entry(key).or_insert_with(SessionTraceSlot::new);
        let rx = slot.tx.subscribe();
        let active = slot.active.as_ref().map(|active| active.trace.clone());
        let latest_with_usage = slot.history.iter().rev().find(|trace| trace.usage.is_some()).cloned();
        (active, latest_with_usage, rx)
    }

    pub(super) fn snapshot_for_ag_ui(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> (Option<TurnTrace>, Option<TurnTrace>) {
        let key = (owner_id.to_owned(), session_id.to_owned());
        let sessions = self.sessions.lock();
        sessions.get(&key).map_or((None, None), |slot| {
            let active = slot.active.as_ref().map(|active| active.trace.clone());
            let latest_with_usage = slot.history.iter().rev().find(|trace| trace.usage.is_some()).cloned();
            (active, latest_with_usage)
        })
    }

    pub(super) fn find_finished_trace(&self, owner_id: &str, session_id: &str, run_id: &str) -> Option<TurnTrace> {
        let key = (owner_id.to_owned(), session_id.to_owned());
        let sessions = self.sessions.lock();
        sessions
            .get(&key)
            .and_then(|slot| slot.history.iter().rev().find(|trace| trace.run_id == run_id).cloned())
    }

    fn current_active(&self, owner_id: &str, session_id: &str) -> Option<TurnTrace> {
        let key = (owner_id.to_owned(), session_id.to_owned());
        let sessions = self.sessions.lock();
        sessions
            .get(&key)
            .and_then(|slot| slot.active.as_ref().map(|active| active.trace.clone()))
    }

    /// Return the active trace (if any) and persisted/cached completed traces
    /// for `(owner_id, session_id)`.
    pub(in crate::gateway::api) async fn get_session_traces(
        &self,
        owner_id: &str,
        session_id: &str,
        state_dir: PathBuf,
    ) -> (Option<TurnTrace>, Vec<TurnTrace>) {
        let key = (owner_id.to_owned(), session_id.to_owned());
        let needs_load = {
            let sessions = self.sessions.lock();
            sessions.get(&key).is_none_or(|slot| !slot.history_loaded)
        };
        if needs_load {
            let owner_owned = owner_id.to_owned();
            let session_owned = session_id.to_owned();
            let disk_traces = crate::runtime::blocking::spawn_blocking(move || {
                load_traces_from_disk(&state_dir, &owner_owned, &session_owned)
            })
            .await
            .unwrap_or_default();
            let mut sessions = self.sessions.lock();
            let slot = sessions.entry(key.clone()).or_insert_with(SessionTraceSlot::new);
            if !slot.history_loaded {
                let mut merged = VecDeque::with_capacity(MAX_HISTORY_TURNS);
                let mut seen = HashSet::new();
                for trace in disk_traces {
                    if seen.insert(trace.run_id.clone()) {
                        merged.push_back(trace);
                    }
                }
                for trace in slot.history.drain(..) {
                    if !seen.insert(trace.run_id.clone()) {
                        if let Some(pos) = merged.iter().position(|existing| existing.run_id == trace.run_id) {
                            merged.remove(pos);
                        }
                    }
                    merged.push_back(trace);
                }
                while merged.len() > MAX_HISTORY_TURNS {
                    merged.pop_front();
                }
                slot.history = merged;
                slot.history_loaded = true;
            }
            let active = slot.active.as_ref().map(|active| active.trace.clone());
            let traces = slot.history.iter().cloned().collect();
            return (active, traces);
        }
        let sessions = self.sessions.lock();
        sessions.get(&key).map_or_else(
            || (None, Vec::new()),
            |slot| {
                (
                    slot.active.as_ref().map(|active| active.trace.clone()),
                    slot.history.iter().cloned().collect(),
                )
            },
        )
    }
}

/// [`ToolLoopEventSink`] that feeds [`ConsoleTraceHub`] without ever failing
/// the turn if no SSE client is connected.
pub(super) struct ConsoleTraceSink {
    hub: Arc<ConsoleTraceHub>,
    key: SessionKey,
    run_id: String,
}

impl ConsoleTraceSink {
    pub(super) fn record(&self, event: &ToolLoopEvent) {
        self.hub.record_event(&self.key, &self.run_id, event);
    }
}

#[async_trait::async_trait]
impl ToolLoopEventSink for ConsoleTraceSink {
    async fn emit(&self, event: ToolLoopEvent) -> anyhow::Result<()> {
        self.record(&event);
        Ok(())
    }
}

impl LiveFrameSink for ConsoleTraceSink {
    fn emit(&self, event: &ToolLoopEvent) {
        self.record(event);
    }

    fn thinking(&self) {}

    fn awaiting_approval(&self, _tool: &str) {}

    fn child_denial(
        &self,
        _tool: &str,
        _child_run_id: &str,
        _cause: crate::security::approval_ledger::run_call::RfDenialCause,
    ) {
    }
}

struct CompositeLiveFrameSink {
    primary: Arc<dyn LiveFrameSink>,
    trace: Arc<ConsoleTraceSink>,
}

impl LiveFrameSink for CompositeLiveFrameSink {
    fn emit(&self, event: &ToolLoopEvent) {
        self.primary.emit(event);
        self.trace.record(event);
    }

    fn thinking(&self) {
        self.primary.thinking();
    }

    fn awaiting_approval(&self, tool: &str) {
        self.primary.awaiting_approval(tool);
    }

    fn child_denial(
        &self,
        tool: &str,
        child_run_id: &str,
        cause: crate::security::approval_ledger::run_call::RfDenialCause,
    ) {
        self.primary.child_denial(tool, child_run_id, cause);
    }
}

/// Compose an optional rf [`LiveFrameSink`] with the Console trace sink so
/// Console turns receive every [`ToolLoopEvent`] (including provider wait
/// retries) without altering rf frames or turning Console into a session
/// authority that requires canonical history.
pub(super) fn compose_live_frames(
    primary: Option<Arc<dyn LiveFrameSink>>,
    trace: Option<Arc<ConsoleTraceSink>>,
) -> Option<Arc<dyn LiveFrameSink>> {
    match (primary, trace) {
        (Some(primary), Some(trace)) => Some(Arc::new(CompositeLiveFrameSink { primary, trace })),
        (Some(primary), None) => Some(primary),
        (None, Some(trace)) => Some(trace),
        (None, None) => None,
    }
}

/// Drop-safe turn trace finalizer. Guarantees no turn remains stuck in
/// `"running"` even on early `?`, cancellation, or task abort.
pub(super) struct ConsoleTraceGuard {
    hub: Arc<ConsoleTraceHub>,
    key: SessionKey,
    run_id: String,
    state_dir: PathBuf,
    cancellation: CancellationToken,
    finished: bool,
}

impl ConsoleTraceGuard {
    pub(super) async fn finish(&mut self, finish: ConsoleTraceFinish) {
        if self.finished {
            return;
        }
        self.finished = true;
        let Some(trace) = self.hub.finalize_turn_in_memory(&self.key, &self.run_id, finish) else {
            return;
        };
        let state_dir = self.state_dir.clone();
        let owner_id = self.key.0.clone();
        let session_id = self.key.1.clone();
        let _ = crate::runtime::blocking::spawn_blocking(move || {
            persist_trace_to_disk(&state_dir, &owner_id, &session_id, &trace);
        })
        .await;
    }

    pub(super) async fn finish_error(&mut self, status: &str, error: String) {
        self.finish(ConsoleTraceFinish {
            status: status.to_owned(),
            assistant_message_id: None,
            provider: None,
            model: None,
            usage: None,
            error: Some(error),
            decision_id: None,
        })
        .await;
    }
}

impl Drop for ConsoleTraceGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let cancelled = self.cancellation.is_cancelled();
        let finish = ConsoleTraceFinish {
            status: if cancelled { "cancelled" } else { "failed" }.to_owned(),
            assistant_message_id: None,
            provider: None,
            model: None,
            usage: None,
            error: Some(if cancelled {
                "Turn cancelled".to_owned()
            } else {
                "Turn interrupted".to_owned()
            }),
            decision_id: None,
        };
        if let Some(trace) = self.hub.finalize_turn_in_memory(&self.key, &self.run_id, finish) {
            spawn_persist_trace(self.state_dir.clone(), self.key.0.clone(), self.key.1.clone(), trace);
        }
    }
}

fn spawn_persist_trace(state_dir: PathBuf, owner_id: String, session_id: String, trace: TurnTrace) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn_blocking(move || {
            persist_trace_to_disk(&state_dir, &owner_id, &session_id, &trace);
        });
    }
}

const fn map_tool_outcome(outcome: ToolCallOutcome) -> &'static str {
    match outcome {
        ToolCallOutcome::Ok => "succeeded",
        ToolCallOutcome::AwaitingApproval => "awaiting_approval",
        ToolCallOutcome::Cancelled => "cancelled",
        ToolCallOutcome::Denied { .. } | ToolCallOutcome::Refused | ToolCallOutcome::PlanOnly => "denied",
        ToolCallOutcome::Error | ToolCallOutcome::Unknown => "failed",
    }
}

fn finalize_trace_steps(steps: &mut [TurnTraceStep]) {
    for step in steps {
        match step {
            TurnTraceStep::Reasoning { text, .. } => {
                *text = redact_and_truncate(text, MAX_REASONING_BYTES);
            }
            TurnTraceStep::Text { text, .. } => {
                *text = redact_and_truncate(text, MAX_TEXT_BYTES);
            }
            TurnTraceStep::Tool { args, result, .. } => {
                *args = redact_and_truncate(args, MAX_TOOL_ARGS_BYTES);
                if let Some(value) = result.as_mut() {
                    *value = redact_and_truncate(value, MAX_TOOL_RESULT_BYTES);
                }
            }
            TurnTraceStep::Retry { .. } | TurnTraceStep::Compaction { .. } => {}
        }
    }
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = 0usize;
    for (idx, ch) in input.char_indices() {
        let next = idx.saturating_add(ch.len_utf8());
        if next > max_bytes {
            break;
        }
        end = next;
    }
    input.get(..end).unwrap_or_default().to_owned()
}

fn redact_and_truncate(input: &str, max_bytes: usize) -> String {
    let redacted = crate::security::redaction::redact_secrets(input);
    truncate_utf8_bytes(&redacted, max_bytes)
}

fn trace_dir(state_dir: &StdPath) -> PathBuf {
    state_dir.join("console").join("traces")
}

fn trace_file_hex(owner_id: &str, session_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(owner_id.as_bytes());
    hasher.update([0u8]);
    hasher.update(session_id.as_bytes());
    hex::encode(hasher.finalize())
}

fn trace_file_path(state_dir: &StdPath, owner_id: &str, session_id: &str) -> PathBuf {
    trace_dir(state_dir).join(format!("{}.jsonl", trace_file_hex(owner_id, session_id)))
}

fn ensure_private_dir(dir: &StdPath) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn parse_jsonl_traces(raw: &str) -> Vec<TurnTrace> {
    let mut out = VecDeque::with_capacity(MAX_HISTORY_TURNS);
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(trace) = serde_json::from_str::<TurnTrace>(trimmed) else {
            continue;
        };
        if let Some(pos) = out
            .iter()
            .position(|existing: &TurnTrace| existing.run_id == trace.run_id)
        {
            out.remove(pos);
        }
        out.push_back(trace);
        while out.len() > MAX_HISTORY_TURNS {
            out.pop_front();
        }
    }
    out.into_iter().collect()
}

fn load_traces_from_disk(state_dir: &StdPath, owner_id: &str, session_id: &str) -> Vec<TurnTrace> {
    let path = trace_file_path(state_dir, owner_id, session_id);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    parse_jsonl_traces(&raw)
}

fn persist_trace_to_disk(state_dir: &StdPath, owner_id: &str, session_id: &str, trace: &TurnTrace) {
    let _guard = TRACE_STORAGE_LOCK.lock();
    let dir = trace_dir(state_dir);
    if let Err(error) = ensure_private_dir(&dir) {
        tracing::warn!(%error, "Failed to prepare console trace directory");
        return;
    }
    let lock_path = dir.join(".traces.lock");
    let Ok(lock_file) = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
    else {
        tracing::warn!("Failed to open console trace lock file");
        return;
    };
    if let Err(error) = lock_file.lock_exclusive() {
        tracing::warn!(%error, "Failed to acquire console trace lock");
        return;
    }

    let hex_name = trace_file_hex(owner_id, session_id);
    let final_path = dir.join(format!("{hex_name}.jsonl"));
    let mut entries = fs::read_to_string(&final_path)
        .ok()
        .map_or_else(Vec::new, |raw| parse_jsonl_traces(&raw));
    entries.retain(|existing| existing.run_id != trace.run_id);
    entries.push(trace.clone());
    if entries.len() > MAX_HISTORY_TURNS {
        let drop_count = entries.len().saturating_sub(MAX_HISTORY_TURNS);
        entries.drain(..drop_count);
    }

    let mut buffer = String::new();
    for entry in &entries {
        if let Ok(line) = serde_json::to_string(entry) {
            buffer.push_str(&line);
            buffer.push('\n');
        }
    }

    let tmp_path = dir.join(format!("{hex_name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new().create_new(true).write(true).open(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(buffer.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp_path, &final_path)?;
        Ok(())
    })();
    if let Err(error) = write_res {
        tracing::warn!(%error, "Failed to persist console turn trace");
        let _ = fs::remove_file(&tmp_path);
    }
    let _ = lock_file.unlock();
}

#[allow(clippy::result_large_err)]
async fn verify_session_access(
    state: &AppState,
    session_id: &str,
    owner_id: &str,
    require_exists: bool,
) -> Result<(), Response> {
    if rf_message::is_caller_session_key(session_id)
        && let Err(response) = rf_message::require_session_owner(state, session_id, owner_id, false).await
    {
        return Err(*response);
    }
    if !require_exists {
        return Ok(());
    }
    match state.mem.get_conversation_session(session_id).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => {
            if rf_message::is_caller_session_key(session_id) {
                Err(rf_message::session_unknown())
            } else {
                Err(json_error(StatusCode::NOT_FOUND, "Session not found"))
            }
        }
        Err(error) => {
            tracing::error!("Failed to load session metadata from DB: {error}");
            Err(json_error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to load session"))
        }
    }
}

fn resolve_model_context_window(
    config: &crate::config::Config,
    provider: Option<&str>,
    model: Option<&str>,
) -> Option<u64> {
    let provider_raw = provider.map(str::trim).filter(|s| !s.is_empty()).or_else(|| {
        config
            .default_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    })?;
    let model_raw = model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| config.default_model.as_deref().map(str::trim).filter(|s| !s.is_empty()))?;

    let provider_id = crate::providers::ProviderId::of(provider_raw);
    let catalog_model = crate::providers::catalog::ReleaseCatalog::embedded_ref()
        .ok()
        .and_then(|catalog| catalog.model(&provider_id, model_raw));

    if let Some(row) = catalog_model
        && let Some(window) = config.model_settings.get(&row.id).and_then(|s| s.context_window)
        && window > 0
    {
        return Some(window);
    }

    let exact_key = format!("{}/{}", provider_id.catalog_name().unwrap_or(provider_raw), model_raw);
    if let Some(window) = config.model_settings.get(&exact_key).and_then(|s| s.context_window)
        && window > 0
    {
        return Some(window);
    }

    let raw_key = format!("{provider_raw}/{model_raw}");
    if raw_key != exact_key
        && let Some(window) = config.model_settings.get(&raw_key).and_then(|s| s.context_window)
        && window > 0
    {
        return Some(window);
    }

    catalog_model
        .and_then(|row| row.limits.context_window)
        .filter(|&w| w > 0)
        .map(u64::from)
}

pub(super) fn compute_context_meter_snapshot(
    config: &crate::config::Config,
    active: Option<&TurnTrace>,
    traces: &[TurnTrace],
) -> Option<ContextMeterSnapshot> {
    let source_trace = active
        .filter(|trace| trace.usage.is_some())
        .or_else(|| traces.iter().rev().find(|trace| trace.usage.is_some()))?;
    let usage = source_trace.usage.as_ref()?;
    let used_tokens = u64::from(usage.prompt_tokens.or(usage.total_tokens)?);
    let context_window =
        resolve_model_context_window(config, source_trace.provider.as_deref(), source_trace.model.as_deref())?;
    if context_window == 0 {
        return None;
    }
    let pct_u64 = (used_tokens.saturating_mul(100) / context_window).min(100);
    let percent = u8::try_from(pct_u64).unwrap_or(100);
    Some(ContextMeterSnapshot {
        used_tokens,
        context_window,
        percent,
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        cache_read_tokens: usage.cache_read_input_tokens,
    })
}

#[derive(Debug, Deserialize, Default)]
pub(in crate::gateway::api) struct SessionStreamQuery {
    pub protocol: Option<String>,
}

/// `GET /api/sessions/{id}/traces` — returns active and historical turn traces
/// for the authenticated session.
pub(in crate::gateway::api) async fn get_session_traces(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    axum::Extension(api_principal): axum::Extension<super::super::ApiPrincipal>,
) -> Response {
    if let Err(response) = verify_session_access(&state, &session_id, &api_principal.owner_id, true).await {
        return response;
    }
    let config = state.config.load_full();
    let state_dir = crate::auth::state_dir_from_config(&config);
    let (active, traces) = state
        .console_traces
        .get_session_traces(&api_principal.owner_id, &session_id, state_dir)
        .await;
    let context = compute_context_meter_snapshot(&config, active.as_ref(), &traces);
    (
        StatusCode::OK,
        Json(json!({
            "session_id": session_id,
            "active": active,
            "traces": traces,
            "context": context,
        })),
    )
        .into_response()
}

/// `GET /api/sessions/{id}/stream` — authenticated SSE stream delivering an
/// initial `snapshot` followed by live `turn_started`, `step_upsert`,
/// `reasoning_delta`, `text_delta`, and `turn_finished` events (or canonical
/// AG-UI frames when `?protocol=ag-ui`).
pub(in crate::gateway::api) async fn stream_session_events(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<SessionStreamQuery>,
    axum::Extension(api_principal): axum::Extension<super::super::ApiPrincipal>,
) -> Response {
    if let Err(response) = verify_session_access(&state, &session_id, &api_principal.owner_id, false).await {
        return response;
    }
    if query.protocol.as_deref() == Some("ag-ui") {
        return super::ag_ui::stream_session_ag_ui(state, session_id, api_principal.owner_id).await;
    }
    let (active, rx) = state
        .console_traces
        .subscribe_with_snapshot(&api_principal.owner_id, &session_id);
    let snapshot_payload = serde_json::to_string(&json!({
        "session_id": session_id,
        "active": active,
    }))
    .unwrap_or_else(|_| "{}".to_owned());
    let initial = tokio_stream::once(Ok::<Event, Infallible>(
        Event::default().event("snapshot").data(snapshot_payload),
    ));

    let hub = Arc::clone(&state.console_traces);
    let owner_id = api_principal.owner_id;
    let stream_session_id = session_id;
    let live = BroadcastStream::new(rx).filter_map(move |item| {
        item.map_or_else(
            |_| {
                let current = hub.current_active(&owner_id, &stream_session_id);
                serde_json::to_string(&json!({
                    "session_id": stream_session_id,
                    "active": current,
                }))
                .ok()
                .map(|data| Ok::<Event, Infallible>(Event::default().event("snapshot").data(data)))
            },
            |event| event.to_sse_event().map(Ok::<Event, Infallible>),
        )
    });

    Sse::new(initial.chain(live))
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(SSE_KEEP_ALIVE_SECS))
                .text("keep-alive"),
        )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::retry_notice::ProviderRetryClass;

    #[tokio::test]
    async fn trace_lifecycle_redacts_secrets_persists_jsonl_and_isolates_owners() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let hub = Arc::new(ConsoleTraceHub::default());
        let cancel = CancellationToken::new();
        let (sink, mut guard) = hub.start_turn(
            "owner-a".to_owned(),
            "console-sess-1".to_owned(),
            "run-1".to_owned(),
            Some("Check token=sk-live-secret1234567890abcd"),
            Some("openai".to_owned()),
            Some("gpt-6.2-sol".to_owned()),
            tmp.path().to_path_buf(),
            cancel,
        );

        let (snap_active, mut rx) = hub.subscribe_with_snapshot("owner-a", "console-sess-1");
        assert_eq!(snap_active.as_ref().map(|t| t.run_id.as_str()), Some("run-1"));
        assert!(
            snap_active
                .as_ref()
                .and_then(|t| t.user_message_preview.as_deref())
                .is_some_and(|p| !p.contains("sk-live-secret1234567890abcd") && p.contains("[REDACTED]"))
        );

        ToolLoopEventSink::emit(
            sink.as_ref(),
            ToolLoopEvent::ReasoningDelta("Thinking about ".to_owned()),
        )
        .await
        .expect("emit reasoning 1");
        ToolLoopEventSink::emit(
            sink.as_ref(),
            ToolLoopEvent::ReasoningDelta("api_key=sk-proj-1234567890abcdef1234567890".to_owned()),
        )
        .await
        .expect("emit reasoning 2");
        ToolLoopEventSink::emit(
            sink.as_ref(),
            ToolLoopEvent::ToolStarted {
                tool_call_id: "call_1".to_owned(),
                name: "shell".to_owned(),
                args: r#"{"command":"echo token=ghp_1234567890abcdefghijklmnop"}"#.to_owned(),
            },
        )
        .await
        .expect("emit tool start");
        ToolLoopEventSink::emit(
            sink.as_ref(),
            ToolLoopEvent::ToolFinished {
                tool_call_id: "call_1".to_owned(),
                name: "shell".to_owned(),
                success: true,
                duration_ms: 42,
                result: "Authorization: Bearer super-secret-jwt-value".to_owned(),
                outcome: ToolCallOutcome::Ok,
                refusal_cause: None,
            },
        )
        .await
        .expect("emit tool finish");
        ToolLoopEventSink::emit(
            sink.as_ref(),
            ToolLoopEvent::RetryAttempt {
                attempt: 1,
                class: ProviderRetryClass::RateLimit,
                wait_ms: Some(500),
                wait: None,
            },
        )
        .await
        .expect("emit retry");
        ToolLoopEventSink::emit(sink.as_ref(), ToolLoopEvent::TextDelta("All ".to_owned()))
            .await
            .expect("emit text 1");
        ToolLoopEventSink::emit(sink.as_ref(), ToolLoopEvent::TextDelta("done.".to_owned()))
            .await
            .expect("emit text 2");

        guard
            .finish(ConsoleTraceFinish {
                status: "completed".to_owned(),
                assistant_message_id: Some("evt-assistant-1".to_owned()),
                provider: Some("openai".to_owned()),
                model: Some("gpt-6.2-sol".to_owned()),
                usage: Some(TurnTraceUsage {
                    prompt_tokens: Some(120),
                    completion_tokens: Some(45),
                    total_tokens: Some(165),
                    cache_read_input_tokens: Some(60),
                    cache_creation_input_tokens: None,
                    reasoning_tokens: Some(20),
                }),
                error: None,
                decision_id: None,
            })
            .await;

        // Verify broadcast events sequence.
        let mut saw_reasoning_delta = false;
        let mut saw_text_delta = false;
        let mut saw_finished = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                ConsoleStreamEvent::ReasoningDelta { delta, .. } => {
                    assert!(!delta.contains("sk-proj-1234567890abcdef1234567890"));
                    saw_reasoning_delta = true;
                }
                ConsoleStreamEvent::TextDelta { .. } => saw_text_delta = true,
                ConsoleStreamEvent::TurnFinished { trace } => {
                    assert_eq!(trace.status, "completed");
                    assert_eq!(trace.assistant_message_id.as_deref(), Some("evt-assistant-1"));
                    assert_eq!(trace.steps.len(), 4);
                    saw_finished = true;
                }
                _ => {}
            }
        }
        assert!(saw_reasoning_delta);
        assert!(saw_text_delta);
        assert!(saw_finished);

        // Fresh hub reads persisted JSONL from disk for owner-a, and sees nothing for owner-b.
        let reloaded = ConsoleTraceHub::default();
        let (active_a, traces_a) = reloaded
            .get_session_traces("owner-a", "console-sess-1", tmp.path().to_path_buf())
            .await;
        assert!(active_a.is_none());
        assert_eq!(traces_a.len(), 1);
        let stored = traces_a.first().expect("stored trace");
        assert_eq!(stored.run_id, "run-1");
        assert_eq!(stored.usage.as_ref().and_then(|u| u.total_tokens), Some(165));
        let serialized = serde_json::to_string(stored).expect("serialize");
        assert!(!serialized.contains("sk-live-secret1234567890abcd"));
        assert!(!serialized.contains("sk-proj-1234567890abcdef1234567890"));
        assert!(!serialized.contains("ghp_1234567890abcdefghijklmnop"));
        assert!(!serialized.contains("super-secret-jwt-value"));

        match stored.steps.first().expect("reasoning step") {
            TurnTraceStep::Reasoning {
                status, duration_ms, ..
            } => {
                assert_eq!(status, "done");
                assert!(duration_ms.is_some());
            }
            other => panic!("expected reasoning step, got {other:?}"),
        }
        match stored.steps.get(1).expect("tool step") {
            TurnTraceStep::Tool {
                name,
                status,
                duration_ms,
                result,
                ..
            } => {
                assert_eq!(name, "shell");
                assert_eq!(status, "succeeded");
                assert_eq!(*duration_ms, Some(42));
                assert!(result.as_deref().is_some_and(|r| r.contains("[REDACTED]")));
            }
            other => panic!("expected tool step, got {other:?}"),
        }

        let (active_b, traces_b) = reloaded
            .get_session_traces("owner-b", "console-sess-1", tmp.path().to_path_buf())
            .await;
        assert!(active_b.is_none());
        assert_eq!(traces_b, Vec::new());
    }

    #[tokio::test]
    async fn drop_guard_finalizes_abandoned_turn_cleanly() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let hub = Arc::new(ConsoleTraceHub::default());
        let cancel = CancellationToken::new();
        {
            let (_sink, _guard) = hub.start_turn(
                "owner-a".to_owned(),
                "console-sess-drop".to_owned(),
                "run-drop".to_owned(),
                None,
                None,
                None,
                tmp.path().to_path_buf(),
                cancel.clone(),
            );
            cancel.cancel();
        }
        let (active, traces) = hub
            .get_session_traces("owner-a", "console-sess-drop", tmp.path().to_path_buf())
            .await;
        assert!(active.is_none());
        assert_eq!(traces.len(), 1);
        assert_eq!(traces.first().map(|t| t.status.as_str()), Some("cancelled"));
    }

    #[test]
    fn truncate_utf8_bytes_preserves_multibyte_boundaries() {
        let sample = "caf\u{00e9}\u{2014}hello";
        let truncated = truncate_utf8_bytes(sample, 7);
        assert_eq!(truncated, "caf\u{00e9}");
        assert!(truncated.len() <= 7);
    }

    #[tokio::test]
    async fn routes_serve_traces_and_sse_stream_events() {
        use crate::gateway::api::{router as api_router, test_support};
        use axum::body::Body;
        use tower::ServiceExt as _;

        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = crate::config::Config::default();
        config.workspace_dir = tmp.path().to_owned();
        config.config_path = tmp.path().join("config.toml");
        config.autonomy.level = crate::security::AutonomyLevel::Full;
        let state = test_support::app_state(config);
        let owner_id = crate::security::install_owner::InstallOwnerId::for_tests()
            .as_str()
            .to_owned();
        let auth_header = format!("Bearer {}", test_support::TOKEN);

        let router = api_router(state.clone()).with_state(state.clone());

        // Missing session returns 404.
        let missing = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri("/sessions/console-missing/traces")
                    .header("authorization", &auth_header)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        // Create a Console session.
        let session_id = "console-trace-route-test";
        state
            .mem
            .create_conversation_session(session_id, &owner_id)
            .await
            .expect("create session");

        // Open SSE stream before starting a turn.
        let sse_resp = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri(format!("/sessions/{session_id}/stream"))
                    .header("authorization", &auth_header)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("sse response");
        assert_eq!(sse_resp.status(), StatusCode::OK);
        let mut stream = sse_resp.into_body().into_data_stream();

        let state_dir = crate::auth::state_dir_from_config(&state.config.load_full());
        let (sink, mut guard) = state.console_traces.start_turn(
            owner_id,
            session_id.to_owned(),
            "run-sse-1".to_owned(),
            Some("hello"),
            Some("openai".to_owned()),
            Some("gpt-6.2-sol".to_owned()),
            state_dir,
            CancellationToken::new(),
        );
        LiveFrameSink::emit(sink.as_ref(), &ToolLoopEvent::ReasoningDelta("thinking".to_owned()));
        LiveFrameSink::emit(sink.as_ref(), &ToolLoopEvent::TextDelta("answer".to_owned()));
        guard
            .finish(ConsoleTraceFinish {
                status: "completed".to_owned(),
                assistant_message_id: Some("evt-99".to_owned()),
                provider: Some("openai".to_owned()),
                model: Some("gpt-6.2-sol".to_owned()),
                usage: None,
                error: None,
                decision_id: None,
            })
            .await;

        let mut collected = String::new();
        while !collected.contains("event: turn_finished") {
            let chunk = tokio::time::timeout(Duration::from_secs(3), stream.next())
                .await
                .expect("frame timeout")
                .expect("frame present")
                .expect("frame ok");
            collected.push_str(&String::from_utf8_lossy(&chunk));
        }
        assert!(collected.contains("event: snapshot"), "{collected}");
        assert!(collected.contains("event: turn_started"), "{collected}");
        assert!(collected.contains("event: step_upsert"), "{collected}");
        assert!(collected.contains("event: turn_finished"), "{collected}");

        // GET /sessions/{id}/traces returns the finished trace.
        let traces_resp = router
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri(format!("/sessions/{session_id}/traces"))
                    .header("authorization", &auth_header)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("traces response");
        assert_eq!(traces_resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(traces_resp.into_body(), 64 * 1024)
            .await
            .expect("bytes");
        let payload: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(test_support::at(&payload, "/session_id"), session_id);
        assert!(test_support::at(&payload, "/active").is_null());
        assert_eq!(test_support::at(&payload, "/traces/0/run_id"), "run-sse-1");
        assert_eq!(test_support::at(&payload, "/traces/0/assistant_message_id"), "evt-99");
        assert_eq!(test_support::at(&payload, "/traces/0/status"), "completed");
    }
}
