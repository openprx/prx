//! Outbound bridge methods. Every frame carries `turn_id`.
//!
//! Every method waits for the host's answer without a deadline. The wait ends
//! on the answer, on a disconnect, or when the frame's turn is cancelled.

use super::Inner;
use super::object_ref;
use super::protocol::{
    self, AttachmentFetchParams, AttachmentFetchResult, ReplyAttachmentParams, ReplySurfaceParams,
    ReplyTaskProposeParams, ReplyTaskUpdateParams, ReplyTextParams, ReplyTypingParams, TaskStepWire, ToolEventParams,
    TurnStatusParams,
};
use super::rpc::{RpcFailure, RpcHub};
use crate::channels::rich::{
    AttachmentReply, RichReply, SurfaceReply, TaskProposeReply, TaskStep, TaskUpdateReply, TextReply, ToolEvent,
    TurnState, TurnStatus, TypingReply,
};
use crate::tools::reply_attach::{OutputFile, OutputRefused, ReplyOutput, ReplyOutputSink};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

/// Send one rich reply.
///
/// # Errors
///
/// Returns an error when the bridge write fails or the reply kind is not
/// available yet. A rejected kind also emits `turn.status`.
pub async fn send_reply(inner: &Inner, reply: &RichReply) -> anyhow::Result<()> {
    let (conversation_id, turn_id) = reply_turn(reply);
    let terminal_status =
        matches!(reply, RichReply::Status(status) if matches!(status.state, TurnState::Done | TurnState::Failed));
    if inner.turn_closed(conversation_id, turn_id) {
        // Nothing of a turn follows its terminal status, a second terminal
        // status included: the first one wins.
        tracing::debug!(
            account = %inner_account_hash(inner),
            conversation_id = %conversation_id,
            turn_id = %turn_id,
            terminal = terminal_status,
            "ramflux frame dropped: its turn already reported its terminal status"
        );
        return Ok(());
    }
    match reply {
        RichReply::Text(text) => {
            if text.is_final {
                inner.note_final_output(&text.conversation_id, &text.turn_id, false);
                super::awareness::on_outbound_reply_submitted(inner, &text.turn_id, text.text.len());
            }
            send_text(inner, text).await
        }
        RichReply::Typing(typing) => send_typing(&inner.rpc, typing).await,
        RichReply::Status(status) => {
            if matches!(status.state, TurnState::Started) {
                inner.note_turn_started(&status.conversation_id, &status.turn_id);
                open_outputs(inner, &status.conversation_id, &status.turn_id);
                super::awareness::on_turn_processing(inner, &status.turn_id);
            }
            let terminal = terminal_status;
            if terminal && !inner.note_final_output(&status.conversation_id, &status.turn_id, true) {
                // The turn was reported `bridge_lost`; that is its terminal status.
                super::tool_events::forget_open(inner, &status.turn_id);
                settle_outputs(inner, &status.turn_id, false).await;
                inner.terminal_left(&status.conversation_id, &status.turn_id);
                return Ok(());
            }
            if terminal {
                // Every started tool call gets its final event first, and
                // every queued host task update is sent before the status.
                super::tool_events::close_open(inner, status).await;
                inner.flush_task_updates().await;
            }
            if terminal && inner.is_stopped_turn(&status.turn_id) {
                return send_stopped_terminal(inner, status).await;
            }
            match status.state {
                // The turn's reply is complete: its files follow the final
                // output and precede the terminal status.
                TurnState::Done => settle_outputs(inner, &status.turn_id, true).await,
                TurnState::Failed => settle_outputs(inner, &status.turn_id, false).await,
                // Mid-turn states, `awaiting_approval` included (the turn
                // waits at the bridge gate and continues): outputs stay.
                TurnState::Started
                | TurnState::Thinking
                | TurnState::ToolRunning
                | TurnState::AwaitingApproval
                | TurnState::ProviderWaiting => {}
            }
            let sent = send_status(&inner.rpc, status).await;
            if terminal {
                inner.terminal_left(&status.conversation_id, &status.turn_id);
                record_terminal_flow_status(inner, status);
            }
            sent
        }
        RichReply::Surface(surface) => send_surface(inner, surface).await,
        RichReply::TaskUpdate(update) => send_task_update(&inner.rpc, update).await,
        RichReply::TaskPropose(propose) => send_task_propose(&inner.rpc, propose).await,
        RichReply::Attachment(attachment) => {
            super::awareness::on_outbound_reply_submitted(
                inner,
                &attachment.turn_id,
                attachment.bytes_b64.as_ref().map_or(0, String::len),
            );
            send_attachment(&inner.rpc, attachment).await
        }
    }
}

fn record_terminal_flow_status(inner: &Inner, status: &TurnStatus) {
    use crate::observability::awareness::FlowTerminalOutcome;
    let (outcome, err_code) = match status.state {
        TurnState::Done => (FlowTerminalOutcome::Completed, None),
        TurnState::Failed => {
            let code = status.error.as_ref().map(|err| err.code.as_str());
            if code.is_some_and(|c| matches!(c, "cancelled" | "turn_aborted" | "agent_updated")) {
                (FlowTerminalOutcome::Cancelled, code)
            } else {
                (FlowTerminalOutcome::Failed, code)
            }
        }
        _ => return,
    };
    super::awareness::on_turn_terminal(inner, &status.turn_id, outcome, err_code);
}

/// The conversation and turn a reply belongs to.
fn reply_turn(reply: &RichReply) -> (&str, &str) {
    match reply {
        RichReply::Text(text) => (&text.conversation_id, &text.turn_id),
        RichReply::Typing(typing) => (&typing.conversation_id, &typing.turn_id),
        RichReply::Status(status) => (&status.conversation_id, &status.turn_id),
        RichReply::Surface(surface) => (&surface.conversation_id, &surface.turn_id),
        RichReply::TaskUpdate(update) => (&update.conversation_id, &update.turn_id),
        RichReply::TaskPropose(propose) => (&propose.conversation_id, &propose.turn_id),
        RichReply::Attachment(attachment) => (&attachment.conversation_id, &attachment.turn_id),
    }
}

/// Error code of a turn stopped because its agent was updated.
const AGENT_UPDATED_CODE: &str = "agent_updated";
const AGENT_UPDATED_MESSAGE: &str = "the agent was updated; this turn was stopped";

/// The terminal status of a turn an agent update stopped. Its cancellation
/// (`cancelled` or `turn_aborted`) is reported as `agent_updated`; any other
/// outcome keeps its own code. The frame is stored and written without
/// waiting for the host's answer, and the stop is released however the send
/// ends.
async fn send_stopped_terminal(inner: &Inner, status: &TurnStatus) -> anyhow::Result<()> {
    settle_outputs(inner, &status.turn_id, matches!(status.state, TurnState::Done)).await;
    let mut status = status.clone();
    if matches!(status.state, TurnState::Failed)
        && status
            .error
            .as_ref()
            .is_some_and(|error| matches!(error.code.as_str(), "cancelled" | "turn_aborted"))
    {
        status.error = Some(crate::channels::rich::TurnError {
            code: AGENT_UPDATED_CODE.to_owned(),
            message: AGENT_UPDATED_MESSAGE.to_owned(),
        });
    }
    let sent = post_status(inner, &status).await;
    inner.terminal_left(&status.conversation_id, &status.turn_id);
    record_terminal_flow_status(inner, &status);
    sent
}

/// Store and write one `turn.status` without waiting for its answer. The
/// frame stays queued for replay until the host acknowledges it.
pub(super) async fn post_status(inner: &Inner, status: &TurnStatus) -> anyhow::Result<()> {
    tracing::info!(
        account = %inner_account_hash(inner),
        conversation_id = %status.conversation_id,
        turn_id = %status.turn_id,
        state = ?status.state,
        approval_id = %status.approval_id.as_deref().unwrap_or(""),
        "ramflux turn status posted"
    );
    let params = TurnStatusParams {
        conversation_id: &status.conversation_id,
        turn_id: &status.turn_id,
        state: status.state,
        error: status.error.as_ref(),
        approval_id: status.approval_id.as_deref(),
    };
    let mut value = serde_json::to_value(params)?;
    inner.rpc.turn_ids.translate(&mut value);
    inner
        .rpc
        .post_as(protocol::METHOD_TURN_STATUS, &value, &status.turn_id)
        .await
        .map_err(|error| anyhow::anyhow!(error))
}

pub async fn send_surface(inner: &super::Inner, surface: &SurfaceReply) -> anyhow::Result<()> {
    let is_group = inner.is_group_conversation(&surface.conversation_id);
    if is_group
        && matches!(
            surface.op,
            crate::channels::rich::SurfaceOp::StreamAppend | crate::channels::rich::SurfaceOp::Close
        )
    {
        tracing::debug!(
            account = %inner_account_hash(inner),
            conversation_id = %surface.conversation_id,
            turn_id = %surface.turn_id,
            surface_id = %surface.surface_id,
            op = ?surface.op,
            "ramflux group reply.surface stream frame suppressed"
        );
        return Ok(());
    }
    if let Err(error) =
        super::surface_schema::validate(surface, &inner.config.surface_limits, &inner.config.allowed_block_types)
    {
        let status = crate::channels::rich::TurnStatus {
            conversation_id: surface.conversation_id.clone(),
            turn_id: surface.turn_id.clone(),
            state: crate::channels::rich::TurnState::Failed,
            error: Some(crate::channels::rich::TurnError {
                code: "surface_rejected".to_string(),
                message: error.to_string(),
            }),
            approval_id: None,
        };
        // The turn's terminal status, through the terminal path: open tool
        // calls are closed, outputs settled and the turn marked, so a later
        // terminal status (the turn's own `done`) is dropped. Boxed: this
        // path re-enters `send_reply`.
        Box::pin(send_reply(inner, &RichReply::Status(status))).await?;
        anyhow::bail!("surface rejected: {error}");
    }
    if is_group {
        let Some(fallback) = surface_fallback_text(surface) else {
            tracing::debug!(
                account = %inner_account_hash(inner),
                conversation_id = %surface.conversation_id,
                turn_id = %surface.turn_id,
                surface_id = %surface.surface_id,
                "ramflux group reply.surface suppressed without fallback text"
            );
            return Ok(());
        };
        tracing::debug!(
            account = %inner_account_hash(inner),
            conversation_id = %surface.conversation_id,
            turn_id = %surface.turn_id,
            surface_id = %surface.surface_id,
            "ramflux group reply.surface suppressed; falling back to reply.text"
        );
        let fallback_reply = TextReply {
            conversation_id: surface.conversation_id.clone(),
            turn_id: surface.turn_id.clone(),
            text: fallback,
            is_final: surface.is_final.unwrap_or(false),
            reply_target: None,
        };
        return Box::pin(send_reply(inner, &RichReply::Text(fallback_reply))).await;
    }
    if surface.is_final.unwrap_or(true) {
        super::awareness::on_outbound_reply_submitted(
            inner,
            &surface.turn_id,
            surface.fallback_text.as_ref().map_or(0, String::len),
        );
    }
    send_surface_frame(&inner.rpc, surface).await
}

/// Extract a human-readable text fallback from a [`SurfaceReply`] for group
/// conversations where `reply.surface` cards are not delivered.
#[must_use]
pub(super) fn surface_fallback_text(surface: &SurfaceReply) -> Option<String> {
    if let Some(fallback) = surface.fallback_text.as_deref() {
        let trimmed = fallback.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let blocks = surface.blocks.as_deref()?;
    let mut lines = Vec::new();
    for block in blocks {
        let Some(obj) = block.data.as_object() else {
            continue;
        };
        if let Some(text) = obj
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            lines.push(text.to_owned());
            continue;
        }
        if let Some(title) = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            lines.push(title.to_owned());
        }
        if let Some(label) = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|label| !label.is_empty())
            && let Some(val) = obj
                .get("value")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|val| !val.is_empty())
        {
            lines.push(format!("{label}: {val}"));
        }
    }
    if lines.is_empty() { None } else { Some(lines.join("\n")) }
}

async fn send_surface_frame(rpc: &RpcHub, surface: &SurfaceReply) -> anyhow::Result<()> {
    if surface.is_final.unwrap_or(false) {
        tracing::info!(
            conversation_id = %surface.conversation_id,
            turn_id = %surface.turn_id,
            surface_id = %surface.surface_id,
            op = ?surface.op,
            "ramflux reply surface"
        );
    } else {
        tracing::debug!(
            conversation_id = %surface.conversation_id,
            turn_id = %surface.turn_id,
            surface_id = %surface.surface_id,
            op = ?surface.op,
            "ramflux reply surface"
        );
    }
    let params = ReplySurfaceParams {
        conversation_id: &surface.conversation_id,
        turn_id: &surface.turn_id,
        op: surface.op,
        surface_id: &surface.surface_id,
        version: surface.version,
        base_hash: surface.base_hash.as_deref(),
        blocks: surface.blocks.as_deref(),
        actions: surface.actions.as_deref(),
        ops: surface.ops.as_ref(),
        block_id: surface.block_id.as_deref(),
        text_delta: surface.text_delta.as_deref(),
        is_final: surface.is_final,
        fallback_text: surface.fallback_text.as_deref(),
    };
    request(rpc, protocol::METHOD_REPLY_SURFACE, &params).await
}

/// One entry of a channel's host task-update queue.
pub(super) enum TaskUpdateJob {
    /// Send this update.
    Update(TaskUpdateReply),
    /// Answer once every entry queued before it has been handled.
    Flush(tokio::sync::oneshot::Sender<()>),
}

/// Drain a channel's host task-update queue: each update's frame is written
/// in queue order, so the host receives each task's versions in increasing
/// order, and no answer is waited for, so an unanswered update holds up
/// nothing. The queue is unbounded, like the eraser's: an update is never
/// refused or dropped for depth, and the forward loop that queues it never
/// waits. Ends when the channel closes the queue (`join_task_updater`).
/// Needs no task-local: everything it uses comes from `rpc`.
pub(super) async fn run_task_updates(rpc: Arc<RpcHub>, mut jobs: tokio::sync::mpsc::UnboundedReceiver<TaskUpdateJob>) {
    while let Some(job) = jobs.recv().await {
        match job {
            TaskUpdateJob::Update(update) => {
                if let Err(error) = write_task_update(&rpc, &update).await {
                    tracing::warn!(
                        conversation_id = %update.conversation_id,
                        turn_id = %update.turn_id,
                        task_id = %update.task_id,
                        %error,
                        "ramflux task intent was not projected"
                    );
                }
            }
            // Every update queued before it is written by now.
            TaskUpdateJob::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

pub async fn send_task_update(rpc: &RpcHub, update: &TaskUpdateReply) -> anyhow::Result<()> {
    request_value(rpc, protocol::METHOD_REPLY_TASK_UPDATE, &task_update_params(update)?).await
}

/// Write `update`'s frame without waiting for the host's answer.
async fn write_task_update(rpc: &RpcHub, update: &TaskUpdateReply) -> anyhow::Result<()> {
    rpc.request_unanswered(protocol::METHOD_REPLY_TASK_UPDATE, &task_update_params(update)?)
        .await
        .map_err(|error| anyhow::anyhow!(error))
}

fn task_update_params(update: &TaskUpdateReply) -> anyhow::Result<Value> {
    let steps = wire_steps(&update.steps);
    let params = ReplyTaskUpdateParams {
        conversation_id: &update.conversation_id,
        turn_id: &update.turn_id,
        task_id: &update.task_id,
        version: update.version,
        state: &update.state,
        steps: &steps,
        result_ref: update.result_ref.as_deref(),
        result_summary: update.result_summary.as_deref(),
    };
    Ok(serde_json::to_value(params)?)
}

pub async fn send_task_propose(rpc: &RpcHub, propose: &TaskProposeReply) -> anyhow::Result<()> {
    let steps = wire_steps(&propose.steps);
    let params = ReplyTaskProposeParams {
        conversation_id: &propose.conversation_id,
        turn_id: &propose.turn_id,
        task_id: &propose.task_id,
        title: &propose.title,
        steps: &steps,
    };
    request(rpc, protocol::METHOD_REPLY_TASK_PROPOSE, &params).await
}

/// Send one inline attachment a caller built itself. Streams are reserved:
/// a reply without inline bytes is an error.
pub async fn send_attachment(rpc: &RpcHub, attachment: &AttachmentReply) -> anyhow::Result<()> {
    if attachment.stream_id.is_some() {
        anyhow::bail!("reply.attachment streams are reserved");
    }
    let bytes_b64 = attachment
        .bytes_b64
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("reply.attachment needs inline bytes"))?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, bytes_b64)
        .map_err(|error| anyhow::anyhow!("reply.attachment bytes are not base64: {error}"))?;
    let attachment_id = uuid::Uuid::new_v4().to_string();
    let name = wire_name(attachment.name.as_deref().unwrap_or(""));
    let sha256 = sha256_hex(&bytes);
    let params = ReplyAttachmentParams {
        conversation_id: &attachment.conversation_id,
        turn_id: &attachment.turn_id,
        attachment_id: &attachment_id,
        name: &name,
        mime: &attachment.mime,
        size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        sha256: &sha256,
        bytes_b64: Some(bytes_b64),
        object_name: None,
    };
    drop(bytes);
    tracing::info!(
        conversation_id = %attachment.conversation_id,
        turn_id = %attachment.turn_id,
        attachment_id = %attachment_id,
        size = params.size,
        "ramflux reply attachment"
    );
    request(rpc, protocol::METHOD_REPLY_ATTACHMENT, &params).await
}

pub async fn send_tool_event(
    rpc: &RpcHub,
    conversation_id: &str,
    turn_id: &str,
    event: &ToolEvent,
) -> anyhow::Result<()> {
    tracing::info!(
        conversation_id = %conversation_id,
        turn_id = %turn_id,
        tool_call_id = %event.tool_call_id,
        kind = ?event.kind,
        iteration = event.iteration,
        duration_ms = event.duration_ms,
        "ramflux tool event"
    );
    let params = ToolEventParams {
        conversation_id,
        turn_id,
        kind: event.kind,
        tool_call_id: &event.tool_call_id,
        tool_name: &event.tool_name,
        iteration: event.iteration,
        duration_ms: event.duration_ms,
        summary: event.summary.as_deref(),
    };
    request(rpc, protocol::METHOD_TOOL_EVENT, &params).await
}

pub async fn fetch_attachment(
    rpc: &RpcHub,
    conversation_id: &str,
    turn_id: &str,
    object_id: &str,
    max_bytes: u64,
) -> anyhow::Result<AttachmentFetchResult> {
    tracing::info!(
        conversation_id = %conversation_id,
        turn_id = %turn_id,
        attachment_id = %object_id,
        max_bytes,
        "ramflux attachment fetch"
    );
    let params = AttachmentFetchParams {
        conversation_id,
        turn_id,
        object_id,
        max_bytes,
    };
    let value = serde_json::to_value(&params)?;
    let result = rpc
        .request(protocol::METHOD_ATTACHMENT_FETCH, &value)
        .await
        .map_err(|error| anyhow::anyhow!(error))?;
    Ok(serde_json::from_value(result)?)
}

fn wire_steps(steps: &[TaskStep]) -> Vec<TaskStepWire<'_>> {
    steps
        .iter()
        .map(|step| TaskStepWire {
            id: &step.id,
            title: &step.title,
            state: &step.state,
            needs_me: step.needs_me,
        })
        .collect()
}

async fn send_text(inner: &Inner, text: &TextReply) -> anyhow::Result<()> {
    let mentions = if inner.is_group_conversation(&text.conversation_id) && inner.auth.supports_reply_mentions() {
        let peers = match inner.cached_group_peers(&text.conversation_id) {
            Some(cached) => Some(cached),
            None if inner.auth.supports_group_roster() => {
                inner.fetch_group_peers(&text.conversation_id, None).await.ok()
            }
            None => None,
        };
        let self_owned = inner.self_principals();
        let self_refs: Vec<&str> = self_owned.iter().map(String::as_str).collect();
        let candidates = super::roster::extract_reply_mentions(&text.text, peers.as_deref(), &self_refs);
        inner.reserve_turn_mentions(&text.turn_id, &candidates)
    } else {
        Vec::new()
    };

    if text.is_final {
        tracing::info!(
            conversation_id = %text.conversation_id,
            turn_id = %text.turn_id,
            bytes = text.text.len(),
            mentions = mentions.len(),
            "ramflux reply text"
        );
    } else {
        tracing::debug!(
            conversation_id = %text.conversation_id,
            turn_id = %text.turn_id,
            bytes = text.text.len(),
            mentions = mentions.len(),
            "ramflux reply text chunk"
        );
    }

    let expected_message_id = inner.turn_message_id(&text.turn_id);
    let sanitized_reply_target = match (text.reply_target.as_deref(), expected_message_id.as_deref()) {
        (Some(target), Some(expected)) if target != expected => {
            tracing::warn!(
                account = %inner_account_hash(inner),
                conversation_id = %text.conversation_id,
                turn_id = %text.turn_id,
                "ramflux outbound reply.text dropped mismatched reply target"
            );
            None
        }
        (Some(target), _) if !target.trim().is_empty() => Some(target),
        _ => None,
    };

    let params = ReplyTextParams {
        conversation_id: &text.conversation_id,
        turn_id: &text.turn_id,
        text: &text.text,
        is_final: text.is_final,
        reply_target: sanitized_reply_target,
        mentions: mentions.clone(),
    };
    let value = serde_json::to_value(&params)?;
    match inner.rpc.request(protocol::METHOD_REPLY_TEXT, &value).await {
        Ok(_) | Err(RpcFailure::Cancelled) => Ok(()),
        Err(RpcFailure::Remote {
            code: super::roster::JSONRPC_INVALID_PARAMS,
            ..
        }) if !mentions.is_empty() => {
            inner.release_turn_mentions(&text.turn_id, &mentions);
            inner.invalidate_group_roster(&text.conversation_id);
            tracing::warn!(
                account = %inner_account_hash(inner),
                conversation_id = %text.conversation_id,
                turn_id = %text.turn_id,
                mention_count = mentions.len(),
                code = super::roster::JSONRPC_INVALID_PARAMS,
                "ramflux reply.text with mentions rejected with -32602; retrying once without mentions"
            );
            let retry_params = ReplyTextParams {
                conversation_id: &text.conversation_id,
                turn_id: &text.turn_id,
                text: &text.text,
                is_final: text.is_final,
                reply_target: sanitized_reply_target,
                mentions: Vec::new(),
            };
            request(&inner.rpc, protocol::METHOD_REPLY_TEXT, &retry_params).await
        }
        Err(error) => Err(anyhow::anyhow!(error)),
    }
}

pub async fn send_typing(rpc: &RpcHub, typing: &TypingReply) -> anyhow::Result<()> {
    let params = ReplyTypingParams {
        conversation_id: &typing.conversation_id,
        turn_id: &typing.turn_id,
        on: typing.on,
    };
    request(rpc, protocol::METHOD_REPLY_TYPING, &params).await
}

pub async fn send_status(rpc: &RpcHub, status: &TurnStatus) -> anyhow::Result<()> {
    tracing::info!(
        conversation_id = %status.conversation_id,
        turn_id = %status.turn_id,
        state = ?status.state,
        approval_id = %status.approval_id.as_deref().unwrap_or(""),
        "ramflux turn status"
    );
    let params = TurnStatusParams {
        conversation_id: &status.conversation_id,
        turn_id: &status.turn_id,
        state: status.state,
        error: status.error.as_ref(),
        approval_id: status.approval_id.as_deref(),
    };
    request(rpc, protocol::METHOD_TURN_STATUS, &params).await
}

/// Send `turn.status` `provider_waiting` for turn `turn_id`: it waits
/// `wait_ms` for the provider, until `retry_at`. Nothing is sent unless the
/// connected host listed `turn_status_provider_waiting_v1` in its hello: an
/// unannounced state would break its parser.
pub(super) async fn send_provider_wait(
    inner: &Inner,
    conversation_id: &str,
    turn_id: &str,
    wait_ms: u64,
    retry_at: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<()> {
    if !inner.auth.provider_waiting() {
        return Ok(());
    }
    tracing::info!(
        account = %inner_account_hash(inner),
        conversation_id = %conversation_id,
        turn_id = %turn_id,
        wait_ms,
        "ramflux turn provider waiting"
    );
    let params = protocol::ProviderWaitingParams {
        conversation_id,
        turn_id,
        state: TurnState::ProviderWaiting,
        wait_ms,
        retry_at: retry_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };
    super::awareness::on_turn_provider_waiting(turn_id);
    request(&inner.rpc, protocol::METHOD_TURN_STATUS, &params).await
}

/// Write `attachment.refused` for the inbound attachment `object_id` of the
/// active turn, in order and without waiting for its answer. Nothing is sent
/// unless the connected host listed `bridge_attachment_refused_v1` in its
/// hello, or after the turn's terminal status. The frame is not stored or
/// replayed; a failure is logged without content and the turn goes on.
pub(super) async fn send_attachment_refused(inner: &Inner, object_id: &str, code: protocol::AttachmentRefusedCode) {
    if !inner.auth.attachment_refused() {
        return;
    }
    let account = inner_account_hash(inner);
    let Some(turn) = crate::channels::rich_turn::active_turn() else {
        tracing::debug!(
            account = %account,
            attachment_id = %object_id,
            "attachment.refused has no active turn"
        );
        return;
    };
    if inner.turn_closed(&turn.conversation_id, &turn.turn_id) {
        return;
    }
    let params = protocol::AttachmentRefusedParams {
        conversation_id: &turn.conversation_id,
        turn_id: &turn.turn_id,
        object_id,
        code,
    };
    let mut value = match serde_json::to_value(&params) {
        Ok(value) => value,
        Err(error) => {
            tracing::debug!(
                account = %account,
                conversation_id = %turn.conversation_id,
                turn_id = %turn.turn_id,
                attachment_id = %object_id,
                %error,
                "attachment.refused could not be encoded"
            );
            return;
        }
    };
    inner.rpc.turn_ids.translate(&mut value);
    if let Err(error) = inner
        .rpc
        .post_as(protocol::METHOD_ATTACHMENT_REFUSED, &value, &turn.turn_id)
        .await
    {
        tracing::debug!(
            account = %account,
            conversation_id = %turn.conversation_id,
            turn_id = %turn.turn_id,
            attachment_id = %object_id,
            %error,
            "attachment.refused was not sent"
        );
    } else {
        tracing::info!(
            account = %account,
            conversation_id = %turn.conversation_id,
            turn_id = %turn.turn_id,
            attachment_id = %object_id,
            code = ?code,
            "ramflux attachment refused"
        );
    }
}

/// Write one frame and wait for its answer. A cancelled turn does not wait:
/// its frame is written (a `reply.*` stays replayable until acknowledged)
/// and the call returns at once, so cancellation ends a turn that is waiting
/// on a silent host.
async fn request(rpc: &RpcHub, method: &str, params: &impl Serialize) -> anyhow::Result<()> {
    let value = serde_json::to_value(params)?;
    request_value(rpc, method, &value).await
}

async fn request_value(rpc: &RpcHub, method: &str, value: &Value) -> anyhow::Result<()> {
    match rpc.request(method, value).await {
        Ok(_) | Err(RpcFailure::Cancelled) => Ok(()),
        Err(error) => Err(anyhow::anyhow!(error)),
    }
}

// ── Reply attachments (`reply_attach`) ───────────────────────────────────────
//
// Each live turn has one output list, keyed by the internal turn id and kept
// here rather than on the turn slot. The list is opened when the turn reports
// `started`, bound to the tool through `tools::reply_attach`, and settled only
// by the turn's terminal status: sent before `done`, erased on `failed`, on a
// `bridge_lost` turn, and on cancellation. Nothing is time-based: a list
// outlives an approval wait of any length. The bytes live as a sealed chunked
// copy in the channel store under the erase index of the turn's source
// message; the list holds only their metadata.
//
// With the connection's `object_dir` (`bridge_object_ref_v1`) a file goes
// out as `object_name`: prx writes `<object_dir>/<attachment_id>` from the
// sealed copy just before the frame. The copy stays until the host answers
// (the outbox drops it with the acknowledged row), so a reconnect or restart
// writes the file again into the new connection's directory before replay.
// Without `object_dir` a file goes inline, up to the host's inline limit.
//
// Several account instances share this process and this map. Keys cannot
// collide: every turn id is a fresh v4 UUID minted by the turn loop, and each
// list also records its instance, so an instance settles only its own lists.
// The leftover sweep runs per account and lists only that account's rows.

/// Live output lists by internal turn id. An entry stays until its turn is
/// settled, so a sweep never removes the bytes of a turn being settled.
static TURN_OUTPUTS: std::sync::LazyLock<parking_lot::Mutex<HashMap<String, Arc<TurnOutputs>>>> =
    std::sync::LazyLock::new(Default::default);

/// Accounts whose leftover outputs this process has removed.
static SWEPT_ACCOUNTS: std::sync::LazyLock<parking_lot::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// Longest wire name, in bytes.
const MAX_NAME_BYTES: usize = 255;

/// Reply attachments of one live turn, in registration order.
struct TurnOutputs {
    inner: Weak<Inner>,
    conversation_id: String,
    turn_id: String,
    state: parking_lot::Mutex<OutputState>,
}

#[derive(Default)]
struct OutputState {
    /// Set when the turn settles; later registrations are refused.
    closed: bool,
    entries: Vec<OutputEntry>,
}

struct OutputEntry {
    /// `None` while the copy is being written; such an entry is never sent.
    record: Option<ReplyOutput>,
    key: String,
}

/// The inline refusal shown to the model.
fn too_large(size: u64) -> OutputRefused {
    OutputRefused(format!(
        "attachment_too_large: {size} bytes; this connection carries at most {} bytes inline",
        object_ref::INLINE_MAX_BYTES
    ))
}

impl ReplyOutputSink for TurnOutputs {
    fn register(&self, file: OutputFile) -> anyhow::Result<ReplyOutput> {
        let inner = self
            .inner
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("the bridge channel has stopped"))?;
        // Decided from the connection as it is now; checked again at send.
        let inline = object_ref::current_dir(&inner).is_none();
        if inline && file.size > object_ref::INLINE_MAX_BYTES {
            return Err(too_large(file.size).into());
        }
        let account = inner
            .account_id
            .lock()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("the bridge account is not available"))?;
        // The binding of this turn to its message, as the channel holds it.
        let source = inner
            .slot_turns
            .lock()
            .get(&self.turn_id)
            .filter(|bound| bound.key.conversation == self.conversation_id)
            .map(|bound| bound.source.clone())
            .ok_or_else(|| anyhow::anyhow!("this turn can no longer take attachments"))?;
        let attachment_id = uuid::Uuid::new_v4().to_string();
        let key = super::storage::reply_output_key(&self.turn_id, &attachment_id);
        {
            let mut state = self.state.lock();
            if state.closed {
                anyhow::bail!("this turn has ended; nothing was attached");
            }
            // Listed before the copy exists, so a sweep that lists the copy
            // also finds it claimed.
            state.entries.push(OutputEntry {
                record: None,
                key: key.clone(),
            });
        }
        // Indexed under the source message before the copy exists, so a
        // message erase reaches it.
        super::erase_index::note(
            &inner.store,
            &inner.crypto,
            &account,
            &self.conversation_id,
            &source,
            None,
            Some(&super::storage::reply_output_object(&self.turn_id, &attachment_id)),
            None,
        );
        let mut reader = object_ref::DigestReader::new(std::io::BufReader::new(file.file), 0);
        let stored = inner.store.put_reply_output(
            &inner.crypto,
            &account,
            &self.conversation_id,
            &source,
            &key,
            &mut reader,
        );
        let (size, sha256, _) = reader.finish();
        let refused = match &stored {
            Err(error) => Some(anyhow::anyhow!("the attachment was not stored: {error}")),
            // The file grew past the inline limit while it was copied.
            Ok(_) if inline && size > object_ref::INLINE_MAX_BYTES => Some(too_large(size).into()),
            Ok(_) => None,
        };
        if let Some(error) = refused {
            self.state.lock().entries.retain(|entry| entry.key != key);
            remove_output(&inner, &account, &self.conversation_id, &key);
            return Err(error);
        }
        let record = ReplyOutput {
            attachment_id,
            name: wire_name(&file.name),
            mime: file.mime,
            size,
            sha256,
        };
        {
            let mut state = self.state.lock();
            if !state.closed {
                if let Some(entry) = state.entries.iter_mut().find(|entry| entry.key == key) {
                    entry.record = Some(record.clone());
                    tracing::info!(
                        account = %account_hash(&account),
                        conversation_id = %self.conversation_id,
                        turn_id = %self.turn_id,
                        attachment_id = %record.attachment_id,
                        size = record.size,
                        "ramflux reply attachment registered"
                    );
                    return Ok(record);
                }
            }
        }
        // The turn settled while the copy was written.
        remove_output(&inner, &account, &self.conversation_id, &key);
        anyhow::bail!("the turn ended while the attachment was stored")
    }
}

/// Open the output list of a turn that just started.
fn open_outputs(inner: &Inner, conversation_id: &str, turn_id: &str) {
    let outputs = {
        let mut turns = TURN_OUTPUTS.lock();
        if turns.contains_key(turn_id) {
            return;
        }
        sweep_leftovers(inner, &turns);
        let outputs = Arc::new(TurnOutputs {
            inner: inner.self_weak.clone(),
            conversation_id: conversation_id.to_owned(),
            turn_id: turn_id.to_owned(),
            state: parking_lot::Mutex::new(OutputState::default()),
        });
        turns.insert(turn_id.to_owned(), Arc::clone(&outputs));
        outputs
    };
    crate::tools::reply_attach::bind_turn_sink(conversation_id, turn_id, outputs);
}

/// Once per account and process: remove outputs no live turn claims (an
/// earlier process stopped before their turn ended). Runs under the list
/// lock, so every claimed output is seen. An output whose frame waits in the
/// outbox for its answer is claimed too: replay needs its copy.
fn sweep_leftovers(inner: &Inner, turns: &HashMap<String, Arc<TurnOutputs>>) {
    let Some(account) = inner.account_id.lock().clone() else {
        return;
    };
    // Without the transactional store no output can have been stored.
    if SWEPT_ACCOUNTS.lock().contains(&account) || inner.store.backend().is_err() {
        return;
    }
    let account_tag = account_hash(&account);
    let pending = match inner.pending_attachments(&account) {
        Ok(pending) => pending,
        Err(error) => {
            tracing::warn!(
                account = %account_tag,
                %error,
                "ramflux leftover reply attachments were not removed"
            );
            return;
        }
    };
    let live: HashSet<String> = turns
        .values()
        .flat_map(|outputs| {
            outputs
                .state
                .lock()
                .entries
                .iter()
                .map(|entry| entry.key.clone())
                .collect::<Vec<_>>()
        })
        .chain(
            pending
                .iter()
                .map(|attachment| super::storage::reply_output_key(&attachment.turn, &attachment.attachment_id)),
        )
        .collect();
    match inner.store.sweep_reply_outputs(&account, |key| live.contains(key)) {
        Ok(()) => {
            SWEPT_ACCOUNTS.lock().insert(account);
        }
        Err(error) => tracing::warn!(
            account = %account_tag,
            %error,
            "ramflux leftover reply attachments were not removed"
        ),
    }
}

/// Settle a turn's outputs: send them in registration order when `send`,
/// then remove the stored copies, except the copy of a frame that waits for
/// its answer (replay needs it; the outbox drops it with the acknowledged
/// row). A cancelled or erased turn sends nothing more; what was already sent
/// stays sent.
async fn settle_outputs(inner: &Inner, turn_id: &str, send: bool) {
    let Some(outputs) = TURN_OUTPUTS
        .lock()
        .get(turn_id)
        .filter(|outputs| Weak::ptr_eq(&outputs.inner, &inner.self_weak))
        .cloned()
    else {
        return;
    };
    crate::tools::reply_attach::unbind_turn_sink(turn_id);
    let entries = {
        let mut state = outputs.state.lock();
        state.closed = true;
        std::mem::take(&mut state.entries)
    };
    let account = inner.account_id.lock().clone();
    if let Some(account) = account.as_deref() {
        let mut sending = send;
        for entry in &entries {
            sending = sending && !turn_cancelled(inner, &outputs.conversation_id, turn_id);
            let kept = match (&entry.record, sending) {
                (Some(record), true) => send_output(inner, &outputs, account, entry, record).await,
                _ => CopyFate::Remove,
            };
            if matches!(kept, CopyFate::Remove) {
                remove_output(inner, account, &outputs.conversation_id, &entry.key);
            }
        }
    } else if !entries.is_empty() {
        tracing::warn!(
            conversation_id = %outputs.conversation_id,
            turn_id = %turn_id,
            "ramflux reply attachments were not settled: the bridge account is not available"
        );
    }
    TURN_OUTPUTS.lock().remove(turn_id);
}

/// Whether the live slot of `turn_id` was cancelled.
fn turn_cancelled(inner: &Inner, conversation_id: &str, turn_id: &str) -> bool {
    inner
        .turns
        .lock()
        .get(conversation_id)
        .and_then(|slots| slots.iter().find(|slot| slot.turn_id == turn_id))
        .is_some_and(|slot| slot.token.is_cancelled())
}

/// What happens to an output's stored copy after its send.
enum CopyFate {
    Remove,
    /// The frame waits for its answer.
    Keep,
}

/// Send one stored output and wait for its acknowledgement. The frame is in
/// the replay set, so it is sealed to the outbox before it is written; it
/// never carries more than inline bytes or a file name.
async fn send_output(
    inner: &Inner,
    outputs: &TurnOutputs,
    account: &str,
    entry: &OutputEntry,
    record: &ReplyOutput,
) -> CopyFate {
    match object_ref::current_dir(inner) {
        Some(dir) => send_object(inner, outputs, account, entry, record, &dir).await,
        None => {
            send_inline(inner, outputs, account, entry, record).await;
            CopyFate::Remove
        }
    }
}

fn attachment_params<'a>(
    outputs: &'a TurnOutputs,
    record: &'a ReplyOutput,
    bytes_b64: Option<&'a str>,
    object_name: Option<&'a str>,
) -> ReplyAttachmentParams<'a> {
    ReplyAttachmentParams {
        conversation_id: &outputs.conversation_id,
        turn_id: &outputs.turn_id,
        attachment_id: &record.attachment_id,
        name: &record.name,
        mime: &record.mime,
        size: record.size,
        sha256: &record.sha256,
        bytes_b64,
        object_name,
    }
}

/// Write `<dir>/<attachment_id>` from the sealed copy (streamed, synced),
/// then send the frame naming it. On the host's error answer the file is
/// unlinked; once the host answered ok the file is the host's.
async fn send_object(
    inner: &Inner,
    outputs: &TurnOutputs,
    account: &str,
    entry: &OutputEntry,
    record: &ReplyOutput,
    dir: &std::path::Path,
) -> CopyFate {
    let written = {
        let Some(worker) = inner.self_weak.upgrade() else {
            return CopyFate::Remove;
        };
        let dir = dir.to_path_buf();
        let name = record.attachment_id.clone();
        let account = account.to_owned();
        let conversation = outputs.conversation_id.clone();
        let key = entry.key.clone();
        crate::runtime::blocking::spawn_blocking(move || {
            object_ref::write_object(&dir, &name, |output| {
                Ok(worker
                    .store
                    .open_reply_output(&worker.crypto, &account, &conversation, &key, output)?)
            })
        })
        .await
    };
    let account_tag = account_hash(account);
    match written {
        Ok(Ok(Some(_))) => {}
        Ok(Ok(None)) => {
            tracing::debug!(
                account = %account_tag,
                conversation_id = %outputs.conversation_id,
                turn_id = %outputs.turn_id,
                attachment_id = %record.attachment_id,
                "ramflux reply attachment was erased before it was sent"
            );
            return CopyFate::Remove;
        }
        Ok(Err(error)) => {
            tracing::warn!(
                account = %account_tag,
                conversation_id = %outputs.conversation_id,
                turn_id = %outputs.turn_id,
                attachment_id = %record.attachment_id,
                %error,
                "ramflux reply attachment file was not written"
            );
            return CopyFate::Remove;
        }
        Err(error) => {
            tracing::warn!(
                account = %account_tag,
                conversation_id = %outputs.conversation_id,
                turn_id = %outputs.turn_id,
                attachment_id = %record.attachment_id,
                %error,
                "ramflux reply attachment file was not written"
            );
            return CopyFate::Remove;
        }
    }
    let name = record.attachment_id.as_str();
    let params = attachment_params(outputs, record, None, Some(name));
    let value = match serde_json::to_value(&params) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                account = %account_tag,
                conversation_id = %outputs.conversation_id,
                turn_id = %outputs.turn_id,
                attachment_id = %record.attachment_id,
                %error,
                "ramflux reply attachment was not encoded"
            );
            object_ref::remove_object(dir, name);
            return CopyFate::Remove;
        }
    };
    match inner.rpc.request(protocol::METHOD_REPLY_ATTACHMENT, &value).await {
        Ok(_) => {
            tracing::info!(
                account = %account_tag,
                conversation_id = %outputs.conversation_id,
                turn_id = %outputs.turn_id,
                attachment_id = %record.attachment_id,
                size = record.size,
                transport = "object_ref",
                "ramflux reply attachment sent"
            );
            CopyFate::Remove
        }
        // Written or queued, not answered: replay sends it again.
        Err(RpcFailure::Cancelled | RpcFailure::ConnectionLost) => CopyFate::Keep,
        Err(error) => {
            tracing::warn!(
                account = %account_tag,
                conversation_id = %outputs.conversation_id,
                turn_id = %outputs.turn_id,
                attachment_id = %record.attachment_id,
                %error,
                "ramflux reply attachment was not delivered"
            );
            object_ref::remove_object(dir, name);
            CopyFate::Remove
        }
    }
}

/// Send one output inline. A copy over the inline limit is skipped: the
/// connection lost its `object_dir` after the output was registered.
async fn send_inline(inner: &Inner, outputs: &TurnOutputs, account: &str, entry: &OutputEntry, record: &ReplyOutput) {
    let account_tag = account_hash(account);
    if record.size > object_ref::INLINE_MAX_BYTES {
        tracing::warn!(
            account = %account_tag,
            conversation_id = %outputs.conversation_id,
            turn_id = %outputs.turn_id,
            attachment_id = %record.attachment_id,
            size = record.size,
            "ramflux reply attachment is over the inline limit of this connection; not sent"
        );
        return;
    }
    let mut plaintext = Vec::new();
    match inner.store.open_reply_output(
        &inner.crypto,
        account,
        &outputs.conversation_id,
        &entry.key,
        &mut plaintext,
    ) {
        Ok(Some(_)) => {}
        Ok(None) => {
            tracing::debug!(
                account = %account_tag,
                conversation_id = %outputs.conversation_id,
                turn_id = %outputs.turn_id,
                attachment_id = %record.attachment_id,
                "ramflux reply attachment was erased before it was sent"
            );
            return;
        }
        Err(error) => {
            tracing::warn!(
                account = %account_tag,
                conversation_id = %outputs.conversation_id,
                turn_id = %outputs.turn_id,
                attachment_id = %record.attachment_id,
                %error,
                "ramflux reply attachment was not read"
            );
            return;
        }
    }
    let bytes_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &plaintext);
    drop(plaintext);
    let params = attachment_params(outputs, record, None, None);
    let mut value = match serde_json::to_value(&params) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                account = %account_tag,
                conversation_id = %outputs.conversation_id,
                turn_id = %outputs.turn_id,
                attachment_id = %record.attachment_id,
                %error,
                "ramflux reply attachment was not encoded"
            );
            return;
        }
    };
    // The encoded bytes move into the frame, so only one copy is held here.
    if let Some(object) = value.as_object_mut() {
        object.insert("bytes_b64".to_owned(), Value::String(bytes_b64));
    }
    if let Err(error) = request_value(&inner.rpc, protocol::METHOD_REPLY_ATTACHMENT, &value).await {
        tracing::warn!(
            account = %account_tag,
            conversation_id = %outputs.conversation_id,
            turn_id = %outputs.turn_id,
            attachment_id = %record.attachment_id,
            %error,
            "ramflux reply attachment was not delivered"
        );
    } else {
        tracing::info!(
            account = %account_tag,
            conversation_id = %outputs.conversation_id,
            turn_id = %outputs.turn_id,
            attachment_id = %record.attachment_id,
            size = record.size,
            transport = "inline",
            "ramflux reply attachment sent"
        );
    }
}

fn remove_output(inner: &Inner, account: &str, conversation_id: &str, key: &str) {
    if let Err(error) = inner.store.remove_reply_output(account, conversation_id, key) {
        tracing::warn!(
            account = %account_hash(account),
            conversation_id = %conversation_id,
            %error,
            "ramflux reply attachment was not removed"
        );
    }
}

/// 12-hex SHA-256 prefix of a bridge account id for payload-free log correlation.
fn account_hash(account_id: &str) -> String {
    let mut hash = super::crypto::id_hash(account_id);
    hash.truncate(12);
    hash
}

fn inner_account_hash(inner: &Inner) -> String {
    inner
        .account_id
        .lock()
        .as_deref()
        .map_or_else(|| "-".to_owned(), account_hash)
}

/// A display name safe for the frame: path separators and control
/// characters become `_`, and at most [`MAX_NAME_BYTES`] bytes remain, the
/// extension kept.
pub(super) fn wire_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|ch| {
            if ch == '/' || ch == '\\' || ch.is_control() {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let cleaned = if cleaned.is_empty() {
        "attachment".to_owned()
    } else {
        cleaned
    };
    if cleaned.len() <= MAX_NAME_BYTES {
        return cleaned;
    }
    let extension = cleaned
        .rfind('.')
        .filter(|&dot| dot > 0)
        .and_then(|dot| cleaned.get(dot..))
        .filter(|extension| extension.len() < MAX_NAME_BYTES / 2)
        .unwrap_or("");
    let budget = MAX_NAME_BYTES.saturating_sub(extension.len());
    let mut stem_end = budget.min(cleaned.len().saturating_sub(extension.len()));
    while !cleaned.is_char_boundary(stem_end) {
        stem_end = stem_end.saturating_sub(1);
    }
    let stem = cleaned.get(..stem_end).unwrap_or("");
    format!("{stem}{extension}")
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}
