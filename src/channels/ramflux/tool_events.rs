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

use super::Inner;
use super::outbound;
use crate::channels::rich::{TaskUpdateReply, ToolEvent, ToolEventKind, TurnState, TurnStatus};

/// Summary and task state of a call closed because its turn ended.
const CANCELLED: &str = "cancelled";

/// The tool calls of one live turn that reported `started` and no final event.
#[derive(Default)]
pub(super) struct OpenTools {
    calls: Vec<OpenCall>,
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
    if !track(inner, &conversation_id, &turn_id, event) {
        tracing::debug!("ramflux tool event dropped: its turn has ended");
        return;
    }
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
    inner.store_tool_event(&conversation_id, event);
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

/// Record `event` among the open calls of its turn. `false` when the turn is
/// not bound or its terminal status has left: the event is not sent.
fn track(inner: &Inner, conversation_id: &str, turn_id: &str, event: &ToolEvent) -> bool {
    let mut open = inner.open_tools.lock();
    if !inner.turn_running(conversation_id, turn_id) {
        return false;
    }
    let calls = &mut open.entry(turn_id.to_owned()).or_default().calls;
    match event.kind {
        ToolEventKind::Started => calls.push(OpenCall {
            tool_call_id: event.tool_call_id.clone(),
            tool_name: event.tool_name.clone(),
            iteration: event.iteration,
        }),
        ToolEventKind::Finished | ToolEventKind::Failed => {
            if let Some(index) = calls.iter().position(|call| call.tool_call_id == event.tool_call_id) {
                calls.remove(index);
            }
        }
        ToolEventKind::Progress => {}
    }
    true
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
            tool_call_id: call.tool_call_id,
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
}

/// Forget the open calls of a turn whose terminal status is not sent (it was
/// reported `bridge_lost`).
pub(super) fn forget_open(inner: &Inner, turn_id: &str) {
    inner.open_tools.lock().remove(turn_id);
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
