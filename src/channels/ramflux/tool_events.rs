//! Tool events of bridge turns: `tool.event`, the `tool_running` and
//! `thinking` states around them, and the runtime task updates.
//!
//! Every `tool.event` `started` is closed by exactly one final `tool.event`
//! of the same call. The tool loop sends `finished` or `failed` when the call
//! returns (a denied call is `failed`). A call still open when its turn ends
//! (a cancel, also one while its approval is pending) is closed here, right
//! before the turn's terminal `turn.status`: `failed` with summary
//! `cancelled`, and its task update `cancelled`. An `approval.resolved` of
//! the call is written when the ask ends, so it precedes both. No tool frame
//! follows the terminal status: an event that arrives after it is dropped.
//!
//! The progress events of a turn (the tool loop starting its next round) are
//! one runtime task of that turn, `progress:<uuid>`, minted at the turn's
//! first round change and never used by another turn. It is `running` while
//! the turn goes on and ends with the turn, right before its terminal status:
//! `done`, `cancelled` (a cancel, its wall clock, an agent update, an abort)
//! or `failed`.
//!
//! On the wire every task id of a turn, a tool call's or the progress task's,
//! is [`wire_task_id`]: the turn id and the runtime id joined by `.`, in the
//! host's task id alphabet. Providers number tool calls per response
//! (`shell#0`), so the runtime id alone repeats across turns; the turn id
//! makes it unique per turn. Every frame of one task (`tool.event` and
//! `reply.task_update`, from `started` to its final event) carries the same
//! wire id. The bridge store keeps the runtime id.

use super::Inner;
use super::outbound;
use crate::channels::rich::{TaskUpdateReply, ToolEvent, ToolEventKind, TurnState, TurnStatus};

/// Summary and task state of a call closed because its turn ended.
const CANCELLED: &str = "cancelled";

/// Terminal error codes of a turn that was stopped rather than failing.
const STOPPED_CODES: &[&str] = &["cancelled", "turn_timeout", "turn_aborted", "agent_updated"];

/// The longest task id the host accepts, in bytes.
const TASK_ID_MAX_BYTES: usize = 512;

/// The wire id of runtime task `task_id` of turn `turn_id`:
/// `<turn_id>.<task_id>`, every byte outside `[A-Za-z0-9_.-]` replaced by
/// `-` (`shell#0` of turn `t1` is `t1.shell-0`). Never empty, at most
/// [`TASK_ID_MAX_BYTES`]: a longer id keeps its `.<task_id>` tail whole and
/// shortens the turn id part (a tail that alone is too long keeps its last
/// bytes).
pub(super) fn wire_task_id(turn_id: &str, task_id: &str) -> String {
    let tail_bytes = task_id.len().saturating_add(1);
    let tail_kept = tail_bytes.min(TASK_ID_MAX_BYTES);
    let head_kept = turn_id.len().min(TASK_ID_MAX_BYTES - tail_kept);
    let mut id = String::with_capacity(head_kept + tail_kept);
    id.extend(turn_id.bytes().take(head_kept).map(task_id_char));
    id.extend(
        std::iter::once(b'.')
            .chain(task_id.bytes())
            .skip(tail_bytes - tail_kept)
            .map(task_id_char),
    );
    id
}

/// `byte` when it is in the host's task id alphabet `[A-Za-z0-9_.-]`, else `-`.
fn task_id_char(byte: u8) -> char {
    if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-') {
        char::from(byte)
    } else {
        '-'
    }
}

/// The tool calls of one live turn that reported `started` and no final event.
#[derive(Default)]
pub(super) struct OpenTools {
    calls: Vec<OpenCall>,
    /// The id of the turn's progress task, once it has one.
    progress: Option<String>,
    /// The wire id of every task the turn reported, whose versions are
    /// forgotten when the turn ends.
    tasks: Vec<String>,
}

struct OpenCall {
    tool_call_id: String,
    tool_name: String,
    iteration: u64,
}

/// Project one tool event of the active turn. An event of a turn that is no
/// longer bound, or whose terminal status has left, is dropped.
pub(super) async fn on_tool_event(inner: &Inner, event: &ToolEvent) {
    let Some(active) = crate::channels::rich_turn::active_turn() else {
        tracing::warn!("ramflux tool event dropped because no turn is active");
        return;
    };
    let (conversation_id, turn_id) = (active.conversation_id, active.turn_id);
    let Some(tracked) = track(inner, &conversation_id, &turn_id, event) else {
        tracing::debug!("ramflux tool event dropped: its turn has ended");
        return;
    };
    let mut event = std::borrow::Cow::Borrowed(event);
    if let Tracked::Progress(id) = tracked {
        event.to_mut().tool_call_id = id;
    }
    // The bridge store keeps the runtime id; every frame carries the wire id.
    inner.store_tool_event(&conversation_id, &event);
    event.to_mut().tool_call_id = wire_task_id(&turn_id, &event.tool_call_id);
    let event = event.as_ref();
    let state = match event.kind {
        ToolEventKind::Started | ToolEventKind::Progress => TurnState::ToolRunning,
        ToolEventKind::Finished | ToolEventKind::Failed => TurnState::Thinking,
    };
    let status = TurnStatus {
        conversation_id: conversation_id.clone(),
        turn_id: turn_id.clone(),
        state,
        error: None,
        approval_id: None,
    };
    if let Err(error) = outbound::send_status(&inner.rpc, &status).await {
        tracing::warn!(%error, "ramflux tool lifecycle status was not sent");
    }
    if let Err(error) = outbound::send_tool_event(&inner.rpc, &conversation_id, &turn_id, event).await {
        tracing::warn!(error = %error, tool = %event.tool_name, "ramflux tool event was not sent");
    }
    let task_state = match event.kind {
        ToolEventKind::Started | ToolEventKind::Progress => "running",
        ToolEventKind::Finished => "done",
        ToolEventKind::Failed => "failed",
    };
    send_task_state(inner, &conversation_id, &turn_id, &event.tool_call_id, task_state).await;
}

/// What `track` made of an event whose turn is still running.
enum Tracked {
    /// A call event; it is sent under its own id.
    Call,
    /// A progress event, sent under the id of the turn's progress task.
    Progress(String),
}

/// Record `event` among the open calls of its turn. `None` when the turn is
/// not bound or its terminal status has left: the event is not sent. For a
/// progress event, the id of the turn's progress task.
fn track(inner: &Inner, conversation_id: &str, turn_id: &str, event: &ToolEvent) -> Option<Tracked> {
    let mut open = inner.open_tools.lock();
    if !inner.turn_running(conversation_id, turn_id) {
        return None;
    }
    let tools = open.entry(turn_id.to_owned()).or_default();
    let calls = &mut tools.calls;
    match event.kind {
        ToolEventKind::Started => {
            calls.push(OpenCall {
                tool_call_id: event.tool_call_id.clone(),
                tool_name: event.tool_name.clone(),
                iteration: event.iteration,
            });
            tools.tasks.push(wire_task_id(turn_id, &event.tool_call_id));
        }
        ToolEventKind::Finished | ToolEventKind::Failed => {
            if let Some(index) = calls.iter().position(|call| call.tool_call_id == event.tool_call_id) {
                calls.remove(index);
            }
        }
        ToolEventKind::Progress => {
            let id = match &tools.progress {
                Some(id) => id.clone(),
                None => {
                    let id = format!("progress:{}", uuid::Uuid::new_v4());
                    tools.tasks.push(wire_task_id(turn_id, &id));
                    tools.progress = Some(id.clone());
                    id
                }
            };
            return Some(Tracked::Progress(id));
        }
    }
    Some(Tracked::Call)
}

/// Close what `status`, the turn's terminal status, leaves open: each open
/// call gets its final `tool.event` and task update. Written before the
/// terminal status itself.
pub(super) async fn close_open(inner: &Inner, status: &TurnStatus) {
    let Some(open) = inner.open_tools.lock().remove(&status.turn_id) else {
        return;
    };
    for call in open.calls {
        let event = ToolEvent {
            kind: ToolEventKind::Failed,
            tool_call_id: wire_task_id(&status.turn_id, &call.tool_call_id),
            tool_name: call.tool_name,
            iteration: call.iteration,
            duration_ms: None,
            summary: Some(CANCELLED.to_owned()),
        };
        if let Err(error) =
            outbound::send_tool_event(&inner.rpc, &status.conversation_id, &status.turn_id, &event).await
        {
            tracing::warn!(error = %error, tool = %event.tool_name, "ramflux closing tool event was not sent");
        }
        send_task_state(
            inner,
            &status.conversation_id,
            &status.turn_id,
            &event.tool_call_id,
            CANCELLED,
        )
        .await;
    }
    if let Some(progress) = open.progress {
        let state = match status.state {
            TurnState::Done => "done",
            _ if status
                .error
                .as_ref()
                .is_some_and(|error| STOPPED_CODES.contains(&error.code.as_str())) =>
            {
                CANCELLED
            }
            _ => "failed",
        };
        let progress = wire_task_id(&status.turn_id, &progress);
        send_task_state(inner, &status.conversation_id, &status.turn_id, &progress, state).await;
    }
    forget_versions(inner, &open.tasks);
}

/// Forget the task versions of a turn that ended: its wire ids never return.
fn forget_versions(inner: &Inner, tasks: &[String]) {
    let mut versions = inner.task_versions.lock();
    for task in tasks {
        versions.remove(task);
    }
}

/// Forget the open calls of a turn whose terminal status is not sent (it was
/// reported `bridge_lost`).
pub(super) fn forget_open(inner: &Inner, turn_id: &str) {
    let open = inner.open_tools.lock().remove(turn_id);
    if let Some(open) = open {
        forget_versions(inner, &open.tasks);
    }
}

/// Send `reply.task_update` `state` for runtime task `task_id`, with the next
/// version of that task.
async fn send_task_state(inner: &Inner, conversation_id: &str, turn_id: &str, task_id: &str, state: &str) {
    let version = {
        let mut versions = inner.task_versions.lock();
        let next = versions.entry(task_id.to_owned()).or_insert(0);
        *next = next.saturating_add(1);
        *next
    };
    let update = TaskUpdateReply {
        conversation_id: conversation_id.to_owned(),
        turn_id: turn_id.to_owned(),
        task_id: task_id.to_owned(),
        version,
        state: state.to_owned(),
        steps: Vec::new(),
        result_ref: None,
        result_summary: None,
    };
    if let Err(error) = outbound::send_task_update(&inner.rpc, &update).await {
        tracing::debug!(error = %error, "ramflux task update was not sent");
    }
}
