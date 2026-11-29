//! Outbound bridge methods. Every frame carries `turn_id`.
//!
//! Every method waits for the host's answer without a deadline. The wait ends
//! on the answer, on a disconnect, or when the frame's turn is cancelled.

use super::Inner;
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
use crate::tools::reply_attach::{OutputFile, ReplyOutput, ReplyOutputSink};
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
    match reply {
        RichReply::Text(text) => {
            if text.is_final {
                inner.note_final_output(&text.conversation_id, &text.turn_id, false);
            }
            let mut text = text.clone();
            if text.reply_target.is_none() {
                text.reply_target = inner.reply_target_for(&text.conversation_id);
            }
            send_text(&inner.rpc, &text).await
        }
        RichReply::Typing(typing) => send_typing(&inner.rpc, typing).await,
        RichReply::Status(status) => {
            if matches!(status.state, TurnState::Started) {
                open_outputs(inner, &status.conversation_id, &status.turn_id);
            }
            let terminal = matches!(status.state, TurnState::Done | TurnState::Failed);
            if terminal && !inner.note_final_output(&status.conversation_id, &status.turn_id, true) {
                // The turn was reported `bridge_lost`; that is its terminal status.
                settle_outputs(inner, &status.turn_id, false).await;
                return Ok(());
            }
            match status.state {
                // The turn's reply is complete: its files follow the final
                // output and precede the terminal status.
                TurnState::Done => settle_outputs(inner, &status.turn_id, true).await,
                TurnState::Failed => settle_outputs(inner, &status.turn_id, false).await,
                // Mid-turn states, `awaiting_approval` included (the turn
                // waits at the bridge gate and continues): outputs stay.
                TurnState::Started | TurnState::Thinking | TurnState::ToolRunning | TurnState::AwaitingApproval => {}
            }
            send_status(&inner.rpc, status).await
        }
        RichReply::Surface(surface) => send_surface(inner, surface).await,
        RichReply::TaskUpdate(update) => send_task_update(&inner.rpc, update).await,
        RichReply::TaskPropose(propose) => send_task_propose(&inner.rpc, propose).await,
        RichReply::Attachment(attachment) => send_attachment(&inner.rpc, attachment).await,
    }
}

pub async fn send_surface(inner: &super::Inner, surface: &SurfaceReply) -> anyhow::Result<()> {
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
        send_status(&inner.rpc, &status).await?;
        anyhow::bail!("surface rejected: {error}");
    }
    send_surface_frame(&inner.rpc, surface).await
}

async fn send_surface_frame(rpc: &RpcHub, surface: &SurfaceReply) -> anyhow::Result<()> {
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

pub async fn send_task_update(rpc: &RpcHub, update: &TaskUpdateReply) -> anyhow::Result<()> {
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
    request(rpc, protocol::METHOD_REPLY_TASK_UPDATE, &params).await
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
        bytes_b64,
    };
    drop(bytes);
    request(rpc, protocol::METHOD_REPLY_ATTACHMENT, &params).await
}

pub async fn send_tool_event(
    rpc: &RpcHub,
    conversation_id: &str,
    turn_id: &str,
    event: &ToolEvent,
) -> anyhow::Result<()> {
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

pub async fn send_text(rpc: &RpcHub, text: &TextReply) -> anyhow::Result<()> {
    let params = ReplyTextParams {
        conversation_id: &text.conversation_id,
        turn_id: &text.turn_id,
        text: &text.text,
        is_final: text.is_final,
        reply_target: text.reply_target.as_deref(),
    };
    request(rpc, protocol::METHOD_REPLY_TEXT, &params).await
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
    let params = TurnStatusParams {
        conversation_id: &status.conversation_id,
        turn_id: &status.turn_id,
        state: status.state,
        error: status.error.as_ref(),
        approval_id: status.approval_id.as_deref(),
    };
    request(rpc, protocol::METHOD_TURN_STATUS, &params).await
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
// outlives an approval wait of any length. The bytes live sealed in the
// channel store under the erase index of the turn's source message; the list
// holds only their metadata.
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
    record: ReplyOutput,
    key: String,
}

impl ReplyOutputSink for TurnOutputs {
    fn register(&self, file: OutputFile) -> anyhow::Result<ReplyOutput> {
        let inner = self
            .inner
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("the bridge channel has stopped"))?;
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
        let record = ReplyOutput {
            attachment_id,
            name: wire_name(&file.name),
            mime: file.mime,
            size: u64::try_from(file.bytes.len()).unwrap_or(u64::MAX),
            sha256: sha256_hex(&file.bytes),
        };
        {
            let mut state = self.state.lock();
            if state.closed {
                anyhow::bail!("this turn has ended; nothing was attached");
            }
            // Listed before the bytes exist, so a sweep that lists the bytes
            // also finds them claimed.
            state.entries.push(OutputEntry {
                record: record.clone(),
                key: key.clone(),
            });
        }
        let stored = inner.store.put_reply_output(
            &inner.crypto,
            &account,
            &self.conversation_id,
            &source,
            &key,
            &file.bytes,
        );
        drop(file.bytes);
        if let Err(error) = stored {
            self.state.lock().entries.retain(|entry| entry.key != key);
            anyhow::bail!("the attachment was not stored: {error}");
        }
        if self.state.lock().closed {
            // The turn settled while the bytes were written.
            remove_output(&inner, &account, &self.conversation_id, &key);
            anyhow::bail!("the turn ended while the attachment was stored");
        }
        Ok(record)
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
/// lock, so every claimed output is seen.
fn sweep_leftovers(inner: &Inner, turns: &HashMap<String, Arc<TurnOutputs>>) {
    let Some(account) = inner.account_id.lock().clone() else {
        return;
    };
    // Without the transactional store no output can have been stored.
    if SWEPT_ACCOUNTS.lock().contains(&account) || inner.store.backend().is_err() {
        return;
    }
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
        .collect();
    match inner.store.sweep_reply_outputs(&account, |key| live.contains(key)) {
        Ok(()) => {
            SWEPT_ACCOUNTS.lock().insert(account);
        }
        Err(error) => tracing::warn!(%error, "ramflux leftover reply attachments were not removed"),
    }
}

/// Settle a turn's outputs: send them in registration order when `send`,
/// then remove the stored bytes. A cancelled or erased turn sends nothing
/// more; what was already sent stays sent.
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
            if sending {
                send_output(inner, &outputs, account, entry).await;
            }
            remove_output(inner, account, &outputs.conversation_id, &entry.key);
        }
    } else if !entries.is_empty() {
        tracing::warn!("ramflux reply attachments were not settled: the bridge account is not available");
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

/// Send one stored output and wait for its acknowledgement. The frame is in
/// the replay set, so it is sealed to the outbox before it is written.
async fn send_output(inner: &Inner, outputs: &TurnOutputs, account: &str, entry: &OutputEntry) {
    let plaintext = match inner
        .store
        .load_reply_output(&inner.crypto, account, &outputs.conversation_id, &entry.key)
    {
        Ok(Some(plaintext)) => plaintext,
        Ok(None) => {
            tracing::debug!("ramflux reply attachment was erased before it was sent");
            return;
        }
        Err(error) => {
            tracing::warn!(%error, "ramflux reply attachment was not read");
            return;
        }
    };
    let bytes_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &plaintext);
    drop(plaintext);
    let params = ReplyAttachmentParams {
        conversation_id: &outputs.conversation_id,
        turn_id: &outputs.turn_id,
        attachment_id: &entry.record.attachment_id,
        name: &entry.record.name,
        mime: &entry.record.mime,
        size: entry.record.size,
        sha256: &entry.record.sha256,
        bytes_b64: "",
    };
    let mut value = match serde_json::to_value(&params) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(%error, "ramflux reply attachment was not encoded");
            return;
        }
    };
    // The encoded bytes move into the frame, so only one copy is held here.
    if let Some(object) = value.as_object_mut() {
        object.insert("bytes_b64".to_owned(), Value::String(bytes_b64));
    }
    if let Err(error) = request_value(&inner.rpc, protocol::METHOD_REPLY_ATTACHMENT, &value).await {
        tracing::warn!(%error, "ramflux reply attachment was not delivered");
    }
}

fn remove_output(inner: &Inner, account: &str, conversation_id: &str, key: &str) {
    if let Err(error) = inner.store.remove_reply_output(account, conversation_id, key) {
        tracing::warn!(%error, "ramflux reply attachment was not removed");
    }
}

/// A display name safe for the frame: path separators and control
/// characters become `_`, and at most [`MAX_NAME_BYTES`] bytes remain, the
/// extension kept.
fn wire_name(raw: &str) -> String {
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
