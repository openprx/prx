//! AG-UI (Agent-User Interaction) Protocol event encoder & HTTP endpoint.
//!
//! Translates [`ConsoleStreamEvent`]s from [`ConsoleTraceHub`] into canonical
//! AG-UI SSE `data: <json>\n\n` frames for both `GET /api/sessions/{id}/stream?protocol=ag-ui`
//! and the standalone `POST /api/ag-ui/run` endpoint.

use super::ag_ui_events::{
    ActivityItem, ActivityPayload, compose_ag_ui_turn_message, compute_execution_percent, emit_custom_tool_events,
    emit_raw_event, emit_step_pair, emit_tool_start, messages_snapshot_event, run_error_event, state_snapshot_event,
    turn_to_ag_ui_message,
};
use super::target::AgentField;
use super::trace::{ConsoleStreamEvent, ContextMeterSnapshot, TurnTraceStep, compute_context_meter_snapshot};
use super::{
    AppState, ConsoleSubmission, UploadGuard, console_runtime_envelope, json_error, operator_history_principal,
    rf_message, select_turn_target, submit_ag_ui_turn,
};
use crate::security::policy::ResourceRiskLevel;
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, convert::Infallible, time::Duration};
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;

#[cfg(test)]
#[path = "ag_ui_tests.rs"]
mod tests;

const SSE_KEEP_ALIVE_SECS: u64 = 15;
const SSE_CHANNEL_CAPACITY: usize = 128;
const MESSAGES_SNAPSHOT_LIMIT: usize = 100;

fn sse_response(rx: mpsc::Receiver<Result<Event, Infallible>>) -> Response {
    let keep_alive = KeepAlive::new()
        .interval(Duration::from_secs(SSE_KEEP_ALIVE_SECS))
        .text("keep-alive");
    Sse::new(ReceiverStream::new(rx)).keep_alive(keep_alive).into_response()
}

fn event_run_id(event: &ConsoleStreamEvent) -> &str {
    match event {
        ConsoleStreamEvent::TurnStarted { trace } | ConsoleStreamEvent::TurnFinished { trace } => &trace.run_id,
        ConsoleStreamEvent::StepUpsert { run_id, .. }
        | ConsoleStreamEvent::ReasoningDelta { run_id, .. }
        | ConsoleStreamEvent::TextDelta { run_id, .. } => run_id,
    }
}

/// Per-connection stateful translator converting [`ConsoleStreamEvent`]s into
/// spec-compliant paired AG-UI event sequences.
#[derive(Default)]
pub(super) struct AgUiStreamTranslator {
    session_id: String,
    open_thinking_id: Option<String>,
    open_text_id: Option<String>,
    open_tool_calls: Vec<String>,
    finished_tool_calls: HashSet<String>,
    activity: Option<ActivityPayload>,
}

impl AgUiStreamTranslator {
    pub(super) fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Self::default()
        }
    }

    fn reset(&mut self) {
        *self = Self::new(std::mem::take(&mut self.session_id));
    }

    fn close_thinking(&mut self, out: &mut Vec<Value>, ts: i64) {
        if self.open_thinking_id.take().is_some() {
            out.push(json!({ "type": "THINKING_TEXT_MESSAGE_END", "timestamp": ts }));
            out.push(json!({ "type": "THINKING_END", "timestamp": ts }));
        }
    }

    fn close_text(&mut self, out: &mut Vec<Value>, ts: i64) {
        if let Some(message_id) = self.open_text_id.take() {
            out.push(json!({ "type": "TEXT_MESSAGE_END", "messageId": message_id, "timestamp": ts }));
        }
    }

    fn close_all(&mut self, out: &mut Vec<Value>, ts: i64) {
        self.close_thinking(out, ts);
        self.close_text(out, ts);
        for tool_call_id in self.open_tool_calls.drain(..) {
            out.push(json!({ "type": "TOOL_CALL_END", "toolCallId": tool_call_id, "timestamp": ts }));
        }
        self.finished_tool_calls.clear();
        self.activity = None;
    }

    fn open_thinking(&mut self, step_id: &str, out: &mut Vec<Value>, ts: i64) {
        self.close_text(out, ts);
        if self.open_thinking_id.as_deref() != Some(step_id) {
            self.close_thinking(out, ts);
            out.push(json!({ "type": "THINKING_START", "timestamp": ts }));
            out.push(json!({ "type": "THINKING_TEXT_MESSAGE_START", "timestamp": ts }));
            self.open_thinking_id = Some(step_id.to_owned());
        }
    }

    fn open_text(&mut self, step_id: &str, out: &mut Vec<Value>, ts: i64) {
        self.close_thinking(out, ts);
        if self.open_text_id.as_deref() != Some(step_id) {
            self.close_text(out, ts);
            out.push(
                json!({ "type": "TEXT_MESSAGE_START", "messageId": step_id, "role": "assistant", "timestamp": ts }),
            );
            self.open_text_id = Some(step_id.to_owned());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_execution_activity(
        &mut self,
        run_id: &str,
        call_id: &str,
        name: &str,
        status: &str,
        duration_ms: Option<u64>,
        out: &mut Vec<Value>,
        ts: i64,
    ) {
        let exec_id = format!("exec-{run_id}");
        if let Some(activity) = self.activity.as_mut()
            && activity.message_id == exec_id
        {
            if let Some(item) = activity.items.iter_mut().find(|item| item.id == call_id) {
                item.status = status.to_owned();
                item.duration_ms = duration_ms;
            } else {
                activity.items.push(ActivityItem {
                    id: call_id.to_owned(),
                    label: name.to_owned(),
                    status: status.to_owned(),
                    duration_ms,
                });
            }
            let percent = compute_execution_percent(&activity.items);
            out.push(json!({
                "type": "ACTIVITY_DELTA",
                "messageId": activity.message_id,
                "activityType": activity.activity_type,
                "patch": [
                    { "op": "replace", "path": "/percent", "value": percent },
                    { "op": "replace", "path": "/items", "value": activity.items },
                ],
                "timestamp": ts,
            }));
            return;
        }

        let activity = ActivityPayload {
            message_id: exec_id,
            activity_type: "EXECUTION".to_owned(),
            title: "Execution".to_owned(),
            items: vec![ActivityItem {
                id: call_id.to_owned(),
                label: name.to_owned(),
                status: status.to_owned(),
                duration_ms,
            }],
        };
        let percent = compute_execution_percent(&activity.items);
        out.push(json!({
            "type": "ACTIVITY_SNAPSHOT",
            "messageId": activity.message_id,
            "activityType": activity.activity_type,
            "content": { "title": activity.title, "percent": percent, "items": activity.items },
            "replace": true,
            "timestamp": ts,
        }));
        self.activity = Some(activity);
    }

    pub(super) fn translate(
        &mut self,
        event: &ConsoleStreamEvent,
        context_on_finish: Option<&ContextMeterSnapshot>,
    ) -> Vec<Value> {
        let ts = Utc::now().timestamp_millis();
        let mut out = Vec::new();
        match event {
            ConsoleStreamEvent::TurnStarted { trace } => {
                self.close_all(&mut out, ts);
                out.push(json!({ "type": "RUN_STARTED", "threadId": self.session_id, "runId": trace.run_id, "timestamp": ts }));
            }
            ConsoleStreamEvent::ReasoningDelta { step_id, delta, .. } if !delta.is_empty() => {
                self.open_thinking(step_id, &mut out, ts);
                out.push(json!({ "type": "THINKING_TEXT_MESSAGE_CONTENT", "delta": delta, "timestamp": ts }));
            }
            ConsoleStreamEvent::TextDelta { step_id, delta, .. } if !delta.is_empty() => {
                self.open_text(step_id, &mut out, ts);
                out.push(
                    json!({ "type": "TEXT_MESSAGE_CONTENT", "messageId": step_id, "delta": delta, "timestamp": ts }),
                );
            }
            ConsoleStreamEvent::ReasoningDelta { .. } | ConsoleStreamEvent::TextDelta { .. } => {}
            ConsoleStreamEvent::StepUpsert { run_id, step } => self.translate_step(run_id, step, ts, &mut out),
            ConsoleStreamEvent::TurnFinished { trace } => {
                self.close_all(&mut out, ts);
                if let Some(ctx) = context_on_finish {
                    out.push(json!({
                        "type": "STATE_DELTA",
                        "delta": [{ "op": "replace", "path": "/context", "value": ctx }],
                        "timestamp": ts,
                    }));
                }
                if trace.status == "failed" || trace.status == "cancelled" {
                    let message = trace.error.as_deref().unwrap_or(trace.status.as_str());
                    out.push(run_error_event(&self.session_id, &trace.run_id, message, ts));
                } else {
                    out.push(json!({
                        "type": "RUN_FINISHED",
                        "threadId": self.session_id,
                        "runId": trace.run_id,
                        "timestamp": ts,
                        "result": {
                            "status": trace.status,
                            "duration_ms": trace.duration_ms,
                            "provider": trace.provider,
                            "model": trace.model,
                            "usage": trace.usage,
                            "assistant_message_id": trace.assistant_message_id,
                            "decision_id": trace.decision_id,
                        },
                    }));
                }
            }
        }
        out
    }

    fn translate_step(&mut self, run_id: &str, step: &TurnTraceStep, ts: i64, out: &mut Vec<Value>) {
        match step {
            TurnTraceStep::Reasoning { id, status, text, .. } => {
                if status == "running" {
                    let was_open = self.open_thinking_id.as_deref() == Some(id.as_str());
                    self.open_thinking(id, out, ts);
                    if !was_open && !text.is_empty() {
                        out.push(json!({ "type": "THINKING_TEXT_MESSAGE_CONTENT", "delta": text, "timestamp": ts }));
                    }
                } else if self.open_thinking_id.as_deref() == Some(id.as_str()) {
                    self.close_thinking(out, ts);
                }
            }
            TurnTraceStep::Tool {
                id,
                tool_call_id,
                name,
                args,
                status,
                result,
                duration_ms,
                ..
            } => {
                self.close_thinking(out, ts);
                self.close_text(out, ts);
                let call_id = if tool_call_id.is_empty() { id } else { tool_call_id }.as_str();
                let parent_id = format!("msg-{run_id}");
                if status == "running" {
                    if !self.open_tool_calls.iter().any(|c| c == call_id) && !self.finished_tool_calls.contains(call_id)
                    {
                        emit_tool_start(out, call_id, name, args, &parent_id, ts);
                        self.open_tool_calls.push(call_id.to_owned());
                        self.record_execution_activity(run_id, call_id, name, status, None, out, ts);
                    }
                    return;
                }
                if let Some(pos) = self.open_tool_calls.iter().position(|c| c == call_id) {
                    self.open_tool_calls.remove(pos);
                    out.push(json!({ "type": "TOOL_CALL_END", "toolCallId": call_id, "timestamp": ts }));
                } else if !self.finished_tool_calls.contains(call_id) {
                    emit_tool_start(out, call_id, name, args, &parent_id, ts);
                    out.push(json!({ "type": "TOOL_CALL_END", "toolCallId": call_id, "timestamp": ts }));
                }
                out.push(json!({
                    "type": "TOOL_CALL_RESULT",
                    "messageId": format!("tool-result-{id}"),
                    "toolCallId": call_id,
                    "content": result.as_deref().unwrap_or(""),
                    "role": "tool",
                    "status": status,
                    "duration_ms": duration_ms,
                    "timestamp": ts,
                }));
                let newly_finished = self.finished_tool_calls.insert(call_id.to_owned());
                self.record_execution_activity(run_id, call_id, name, status, *duration_ms, out, ts);
                if newly_finished {
                    emit_custom_tool_events(out, call_id, name, status, result.as_deref(), ts);
                }
            }
            TurnTraceStep::Text { id, text, .. } => {
                let was_open = self.open_text_id.as_deref() == Some(id.as_str());
                self.open_text(id, out, ts);
                if !was_open && !text.is_empty() {
                    out.push(
                        json!({ "type": "TEXT_MESSAGE_CONTENT", "messageId": id, "delta": text, "timestamp": ts }),
                    );
                }
            }
            TurnTraceStep::Retry { .. } => {
                self.close_thinking(out, ts);
                self.close_text(out, ts);
                let meta = serde_json::to_value(step).unwrap_or(Value::Null);
                emit_step_pair(out, "retry", &meta, ts);
                emit_raw_event(out, meta, ts);
            }
            TurnTraceStep::Compaction { .. } => {
                self.close_thinking(out, ts);
                self.close_text(out, ts);
                let meta = serde_json::to_value(step).unwrap_or(Value::Null);
                emit_step_pair(out, "compaction", &meta, ts);
                emit_raw_event(out, meta, ts);
            }
        }
    }
}

async fn load_session_messages_snapshot(
    state: &AppState,
    session_id: &str,
    api_principal: &super::super::ApiPrincipal,
) -> Vec<Value> {
    let Ok(Some(session)) = state.mem.get_conversation_session(session_id).await else {
        return Vec::new();
    };
    let envelope = console_runtime_envelope(state, &session.session_key, &session.channel, &session.sender);
    let principal = operator_history_principal(api_principal, &envelope);
    if session.channel == crate::memory::CALLER_KEYED_SESSION_CHANNEL {
        return state
            .mem
            .list_rf_history_turns(&principal, &session.session_key, MESSAGES_SNAPSHOT_LIMIT, 0)
            .await
            .map_or_else(
                |_| Vec::new(),
                |turns| {
                    turns
                        .into_iter()
                        .filter(|row| !row.deleted)
                        .enumerate()
                        .map(|(idx, row)| turn_to_ag_ui_message(idx, row.turn))
                        .collect()
                },
            );
    }
    state
        .mem
        .list_console_conversation_turns(&principal, session_id, MESSAGES_SNAPSHOT_LIMIT, 0)
        .await
        .map_or_else(
            |_| Vec::new(),
            |turns| {
                turns
                    .into_iter()
                    .enumerate()
                    .map(|(idx, turn)| turn_to_ag_ui_message(idx, turn))
                    .collect()
            },
        )
}

async fn send_values(tx: &mpsc::Sender<Result<Event, Infallible>>, values: &[Value]) -> bool {
    for value in values {
        if let Ok(data) = serde_json::to_string(value)
            && tx.send(Ok(Event::default().data(data))).await.is_err()
        {
            return false;
        }
    }
    true
}

/// `GET /api/sessions/{id}/stream?protocol=ag-ui` stream handler.
pub(super) async fn stream_session_ag_ui(
    state: AppState,
    session_id: String,
    api_principal: super::super::ApiPrincipal,
) -> Response {
    let owner_id = api_principal.owner_id.clone();
    let config = state.config.load_full();
    let state_dir = crate::auth::state_dir_from_config(&config);
    let _ = state
        .console_traces
        .get_session_traces(&owner_id, &session_id, state_dir)
        .await;
    let (active, latest, mut rx) = state
        .console_traces
        .subscribe_with_ag_ui_snapshot(&owner_id, &session_id);
    let ctx = compute_context_meter_snapshot(&config, active.as_ref(), latest.as_slice());
    let messages = load_session_messages_snapshot(&state, &session_id, &api_principal).await;
    let (sse_tx, sse_rx) = mpsc::channel(SSE_CHANNEL_CAPACITY);
    let _ = send_values(
        &sse_tx,
        &[
            state_snapshot_event(&session_id, active.as_ref(), ctx.as_ref()),
            messages_snapshot_event(messages),
        ],
    )
    .await;

    tokio::spawn(async move {
        let mut translator = AgUiStreamTranslator::new(session_id.clone());
        loop {
            tokio::select! {
                () = sse_tx.closed() => break,
                received = rx.recv() => match received {
                    Ok(event) => {
                        if !forward_run_event(&state, &mut translator, &sse_tx, &event).await.0 {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        translator.reset();
                        let cfg = state.config.load_full();
                        let (cur_active, cur_latest) = state.console_traces.snapshot_for_ag_ui(&owner_id, &session_id);
                        let ctx = compute_context_meter_snapshot(&cfg, cur_active.as_ref(), cur_latest.as_slice());
                        let snap = state_snapshot_event(&session_id, cur_active.as_ref(), ctx.as_ref());
                        if !send_values(&sse_tx, &[snap]).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });
    sse_response(sse_rx)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgUiClientTool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub parameters: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgUiRunInput {
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub messages: Vec<AgUiInputMessage>,
    #[serde(default)]
    pub tools: Vec<AgUiClientTool>,
    #[serde(default)]
    pub state: Option<Value>,
    #[serde(default)]
    pub forwarded_props: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct AgUiInputMessage {
    pub role: String,
    pub content: Value,
}

fn extract_last_user_message(messages: &[AgUiInputMessage]) -> Option<String> {
    let msg = messages.iter().rev().find(|m| m.role.eq_ignore_ascii_case("user"))?;
    let text = match &msg.content {
        Value::String(text) => text.trim().to_owned(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                part.as_str().or_else(|| {
                    let obj = part.as_object()?;
                    let is_text = obj
                        .get("type")
                        .and_then(Value::as_str)
                        .is_none_or(|kind| kind == "text" || kind == "input_text");
                    is_text.then(|| obj.get("text").and_then(Value::as_str)).flatten()
                })
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    (!text.is_empty()).then_some(text)
}

#[allow(clippy::result_large_err)]
async fn resolve_or_create_session(
    state: &AppState,
    principal: &super::super::ApiPrincipal,
    owner_authenticated: bool,
    requested_thread_id: Option<&str>,
) -> Result<String, Response> {
    if let Some(tid) = requested_thread_id.map(str::trim).filter(|s| !s.is_empty()) {
        if rf_message::is_caller_session_key(tid)
            && let Err(response) = rf_message::require_session_owner(state, tid, &principal.owner_id, false).await
        {
            return Err(*response);
        }
        match state.mem.get_conversation_session(tid).await {
            Ok(Some(_)) => return Ok(tid.to_owned()),
            Ok(None) => {}
            Err(error) => {
                tracing::error!("Failed to read session metadata from DB: {error}");
                return Err(json_error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to load session"));
            }
        }
    }
    if !owner_authenticated
        && let Err(error) =
            super::super::authorize_resource_mutation(state, "gateway_api:sessions:create", ResourceRiskLevel::Low)
    {
        return Err(error.into_response());
    }
    let session_id = format!("console-{}", uuid::Uuid::new_v4());
    if let Err(error) = state
        .mem
        .create_conversation_session(&session_id, &principal.owner_id)
        .await
    {
        tracing::error!(%error, "Failed to create AG-UI Console session");
        return Err(json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to create session",
        ));
    }
    let mut identity = crate::hooks::HookIdentity::for_session_key(session_id.clone(), "gateway");
    identity.owner = Some(principal.owner_id.clone());
    state
        .hooks
        .emit_for(
            &identity,
            crate::hooks::HookEvent::SessionOpened,
            json!({ "resumed": false, "surface": "console", "title": null }),
        )
        .await;
    Ok(session_id)
}

async fn forward_run_event(
    state: &AppState,
    translator: &mut AgUiStreamTranslator,
    sse_tx: &mpsc::Sender<Result<Event, Infallible>>,
    event: &ConsoleStreamEvent,
) -> (bool, bool) {
    let ctx = match event {
        ConsoleStreamEvent::TurnFinished { trace } => {
            compute_context_meter_snapshot(&state.config.load_full(), Some(trace), &[])
        }
        _ => None,
    };
    let frames = translator.translate(event, ctx.as_ref());
    (
        send_values(sse_tx, &frames).await,
        matches!(event, ConsoleStreamEvent::TurnFinished { .. }),
    )
}

async fn emit_finished_from_hub(
    state: &AppState,
    translator: &mut AgUiStreamTranslator,
    sse_tx: &mpsc::Sender<Result<Event, Infallible>>,
    owner_id: &str,
    session_id: &str,
    run_id: &str,
) -> bool {
    let Some(trace) = state.console_traces.find_finished_trace(owner_id, session_id, run_id) else {
        return false;
    };
    let _ = forward_run_event(state, translator, sse_tx, &ConsoleStreamEvent::TurnFinished { trace }).await;
    true
}

/// `POST /api/ag-ui/run` — standalone AG-UI run endpoint streaming canonical
/// AG-UI SSE frames for one submitted user turn until completion or error.
pub(in crate::gateway::api) async fn post_ag_ui_run(
    State(state): State<AppState>,
    axum::Extension(api_principal): axum::Extension<super::super::ApiPrincipal>,
    headers: HeaderMap,
    Json(input): Json<AgUiRunInput>,
) -> Response {
    let Some(raw_message) = extract_last_user_message(&input.messages) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "messages must contain a non-empty user message",
        );
    };
    let message = compose_ag_ui_turn_message(raw_message, &input.tools);
    tracing::debug!(
        client_tools = input.tools.len(),
        has_client_state = input.state.is_some(),
        "handling POST /api/ag-ui/run"
    );
    let turn_runtime = match state.admit_turn_runtime() {
        Ok(runtime) => runtime,
        Err(refusal) => return super::super::provider_not_ready(refusal),
    };
    let owner_authenticated = super::super::owner_authenticated(&state, &headers);
    let agent = input
        .forwarded_props
        .as_ref()
        .and_then(|props| props.get("agent"))
        .cloned()
        .map_or(AgentField::Omitted, AgentField::from_json);
    let selected = match select_turn_target(&state, turn_runtime, &api_principal, agent, owner_authenticated) {
        Ok(selected) => selected,
        Err(refusal) => return refusal.into_response(),
    };
    let session_id = match resolve_or_create_session(
        &state,
        &api_principal,
        owner_authenticated,
        input.thread_id.as_deref(),
    )
    .await
    {
        Ok(id) => id,
        Err(response) => return response,
    };
    let run_id = input
        .run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), ToOwned::to_owned);

    // Subscribe BEFORE submitting the async turn job so no event can be missed.
    let (_active, mut rx) = state
        .console_traces
        .subscribe_with_snapshot(&api_principal.owner_id, &session_id);
    let owner_id = api_principal.owner_id.clone();

    let job = match submit_ag_ui_turn(
        state.clone(),
        session_id.clone(),
        api_principal,
        ConsoleSubmission {
            selected,
            message,
            async_mode: true,
            uploads: UploadGuard::default(),
            owner_authenticated,
            rf: None,
        },
        run_id.clone(),
    )
    .await
    {
        Ok(job) => job,
        Err(response) => return *response,
    };

    let (sse_tx, sse_rx) = mpsc::channel(SSE_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        let mut translator = AgUiStreamTranslator::new(session_id.clone());
        let job_done = job.finished();
        tokio::pin!(job_done);
        let mut saw_terminal = false;
        loop {
            tokio::select! {
                () = sse_tx.closed() => break,
                received = rx.recv() => match received {
                    Ok(event) if event_run_id(&event) == run_id => {
                        let (sent, is_finished) = forward_run_event(&state, &mut translator, &sse_tx, &event).await;
                        if !sent || is_finished {
                            saw_terminal = is_finished;
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if emit_finished_from_hub(&state, &mut translator, &sse_tx, &owner_id, &session_id, &run_id).await {
                            saw_terminal = true;
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                () = &mut job_done => {
                    while let Ok(event) = rx.try_recv() {
                        if event_run_id(&event) == run_id
                            && forward_run_event(&state, &mut translator, &sse_tx, &event).await.1
                        {
                            saw_terminal = true;
                            break;
                        }
                    }
                    if !saw_terminal
                        && !emit_finished_from_hub(&state, &mut translator, &sse_tx, &owner_id, &session_id, &run_id)
                            .await
                    {
                        let err = run_error_event(&session_id, &run_id, "Run ended without trace completion", Utc::now().timestamp_millis());
                        let _ = send_values(&sse_tx, &[err]).await;
                    }
                    saw_terminal = true;
                    break;
                }
            }
        }
        if !saw_terminal && !sse_tx.is_closed() {
            let err = run_error_event(
                &session_id,
                &run_id,
                "Run stream closed unexpectedly",
                Utc::now().timestamp_millis(),
            );
            let _ = send_values(&sse_tx, &[err]).await;
        }
    });
    sse_response(sse_rx)
}
