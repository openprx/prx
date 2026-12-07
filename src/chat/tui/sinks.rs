use super::TuiState;
use parking_lot::Mutex;

// ── P3-4: TuiMirrorSink adapter ─────────────────────────────────────────────

/// Adapter that lets a shared `Arc<Mutex<TuiState>>` be plugged into the
/// channel-side `UiActor` as a [`TuiMirrorSink`].
///
/// `channels::terminal` lives in the library crate and cannot name
/// `TuiState` directly — see the trait doc for the seam design. This adapter
/// is the binary-side glue: each trait method maps onto the corresponding
/// `TuiState` mutator behind the existing parking_lot mutex. No new
/// `ConversationLine` variant is introduced, so the renderer's existing
/// view layer is untouched.
pub struct TuiStateMirrorSink {
    pub(super) state: std::sync::Arc<Mutex<TuiState>>,
}

impl TuiStateMirrorSink {
    pub const fn new(state: std::sync::Arc<Mutex<TuiState>>) -> Self {
        Self { state }
    }
}

impl crate::channels::terminal::TuiMirrorSink for TuiStateMirrorSink {
    fn push_assistant(&self, content: &str) {
        self.state.lock().push_assistant_message(content);
    }
    fn push_system(&self, content: &str) {
        self.state.lock().push_system_message(content);
    }
    fn push_tool_started(&self, tool_name: &str, args_full: &str) {
        self.state.lock().push_tool_result_started(tool_name, args_full);
    }
    fn mark_tool_finished(&self, tool_name: &str, success: bool, duration_ms: u64) -> bool {
        self.state
            .lock()
            .mark_last_tool_result_finished(tool_name, success, duration_ms, None)
    }
    // ── P3-5: streaming bridge ─────────────────────────────────────────
    fn start_stream(&self, draft_id: &str) {
        let _ = self.state.lock().start_stream(draft_id);
    }
    fn update_stream(&self, draft_id: &str, accumulated: &str, version: u64) {
        let _ = self.state.lock().update_stream(draft_id, accumulated, version);
    }
    fn finalize_stream(&self, draft_id: &str, final_text: &str) {
        self.state.lock().finalize_stream(draft_id, final_text);
    }
    fn cancel_stream(&self, draft_id: &str) {
        self.state.lock().cancel_stream(draft_id);
    }
}

// ── S4-A Commit 5: SnapshotDispatcherSink ───────────────────────────────────

/// Pure-mode-only Sink — UiActor events are translated into Redux Actions through
/// `ChatDispatcher` and take the reducer's single persistence path; `chat_mirror` is
/// no longer written.
///
/// Relation to [`TuiStateMirrorSink`]: in Pure mode the two are mutually exclusive.
/// The main LLM turn path in Pure mode dispatches
/// `Action::TurnStarted` / `Action::StreamChunkReceived` / `Action::StreamCompleted` /
/// `Action::ToolStarted` / `Action::ToolFinished` to the reducer directly from
/// `drive_start_turn_stream`; the equivalent UiEvents that reach UiActor are only a
/// channel-layer mirror broadcast, and re-dispatching them as Actions would make the
/// reducer double-write conversation_lines / draft. This Sink is therefore a **no-op**
/// in its main body (trace only) — the real writer of the reducer is the driver, and
/// the Sink merely acks UiActor events passively.
///
/// `push_system` is the system-notice path into the reducer:
/// `UiEvent::ToolProgress` / `UiEvent::DraftCancelled` / `UiEvent::SystemNotice`
/// (including unsolicited fallback sub-agent completion and kill notices sent
/// through `TerminalChannel::send`) are translated by UiActor into system
/// notices, and this Sink dispatches them as `Action::SystemMessageAdded` so the
/// reducer pushes the message into the UI ledger.
pub struct SnapshotDispatcherSink {
    pub(super) dispatcher: crate::chat::dispatcher::ChatDispatcher,
}

impl SnapshotDispatcherSink {
    pub const fn new(dispatcher: crate::chat::dispatcher::ChatDispatcher) -> Self {
        Self { dispatcher }
    }
}

impl crate::channels::terminal::TuiMirrorSink for SnapshotDispatcherSink {
    fn push_assistant(&self, content: &str) {
        // In Pure mode assistant text is pushed to conversation_lines by the driver's
        // Action::StreamCompleted through the reducer. UiActor's push_assistant is a
        // channel-layer side mirror; dispatching it again would duplicate lines, so we
        // only leave a trace here for observability.
        tracing::trace!(
            site = "snapshot_sink.push_assistant",
            chars = content.chars().count(),
            "Pure mode ignores the UiActor side path (reducer is the single source)"
        );
    }
    fn push_system(&self, content: &str) {
        // System messages (ToolProgress / DraftCancelled, ...) are written into the UI
        // ledger through the reducer as the single source.
        let _ = self.dispatcher.dispatch_or_log(
            crate::chat::action::Action::SystemMessageAdded {
                text: content.to_string(),
            },
            "snapshot_sink.push_system",
        );
    }
    fn push_tool_started(&self, tool_name: &str, args_full: &str) {
        // The driver already dispatched Action::ToolStarted; Pure mode ignores the
        // UiActor side path.
        tracing::trace!(
            site = "snapshot_sink.push_tool_started",
            tool = %crate::agent::diagnostics::text_class(tool_name),
            args_len = args_full.chars().count(),
            "Pure mode ignores the UiActor side path (driver already dispatched ToolStarted)"
        );
    }
    fn mark_tool_finished(&self, tool_name: &str, success: bool, duration_ms: u64) -> bool {
        // The driver already dispatched Action::ToolFinished. Returning false tells
        // UiActor that this sink did not update any card "on its own" — the real update
        // happens inside the reducer, triggered by the Action the driver dispatched.
        // UiActor no longer relies on this return value for a fallback (real path).
        tracing::trace!(
            site = "snapshot_sink.mark_tool_finished",
            tool = %crate::agent::diagnostics::text_class(tool_name),
            success,
            duration_ms,
            "Pure mode ignores the UiActor side path (driver already dispatched ToolFinished)"
        );
        false
    }
    fn start_stream(&self, draft_id: &str) {
        tracing::trace!(
            site = "snapshot_sink.start_stream",
            draft_id = %crate::agent::diagnostics::text_class(draft_id),
            "Pure mode ignores the UiActor side path (driver already dispatched TurnStarted)"
        );
    }
    fn update_stream(&self, draft_id: &str, accumulated: &str, version: u64) {
        tracing::trace!(
            site = "snapshot_sink.update_stream",
            draft_id = %crate::agent::diagnostics::text_class(draft_id),
            version,
            chars = accumulated.chars().count(),
            "Pure mode ignores the UiActor side path (driver already dispatched StreamChunkReceived)"
        );
    }
    fn finalize_stream(&self, draft_id: &str, final_text: &str) {
        tracing::trace!(
            site = "snapshot_sink.finalize_stream",
            draft_id = %crate::agent::diagnostics::text_class(draft_id),
            chars = final_text.chars().count(),
            "Pure mode ignores the UiActor side path (driver already dispatched StreamCompleted)"
        );
    }
    fn cancel_stream(&self, draft_id: &str) {
        tracing::trace!(
            site = "snapshot_sink.cancel_stream",
            draft_id = %crate::agent::diagnostics::text_class(draft_id),
            "Pure mode ignores the UiActor side path (driver already dispatched StreamCancelled)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::TerminalChannel;
    use crate::channels::traits::{Channel, SendMessage};
    use crate::chat::action::Action;
    use crate::chat::dispatcher::ChatDispatcher;

    #[tokio::test]
    async fn unsolicited_subagent_notice_reaches_system_message_added_in_pure_tui() {
        let (dispatcher, mut action_rx) = ChatDispatcher::new();
        let sink = SnapshotDispatcherSink::new(dispatcher);
        let (redraw_tx, mut redraw_rx) = tokio::sync::mpsc::channel::<()>(1);
        let terminal = TerminalChannel::new(true);
        terminal.with_tui_mirror(Box::new(sink), redraw_tx).await;

        terminal
            .send(&SendMessage::with_subject(
                "Sub-agent `run-1` completed: \x1b[31m42\x1b[0m",
                "user",
                TerminalChannel::SYSTEM_NOTICE_SUBJECT,
            ))
            .await
            .expect("terminal send succeeds");

        let action = tokio::time::timeout(std::time::Duration::from_secs(2), action_rx.recv())
            .await
            .expect("action arrives promptly")
            .expect("action channel open");
        match action {
            Action::SystemMessageAdded { text } => {
                assert_eq!(text, "Sub-agent `run-1` completed: 42");
            }
            other => panic!("expected SystemMessageAdded, got {other:?}"),
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), redraw_rx.recv())
                .await
                .is_ok(),
            "redraw signal must be sent for unsolicited notice"
        );
    }

    #[tokio::test]
    async fn main_turn_final_message_still_does_not_duplicate_in_pure_tui() {
        let (dispatcher, mut action_rx) = ChatDispatcher::new();
        let sink = SnapshotDispatcherSink::new(dispatcher);
        let (redraw_tx, _redraw_rx) = tokio::sync::mpsc::channel::<()>(1);
        let terminal = TerminalChannel::new(true);
        terminal.with_tui_mirror(Box::new(sink), redraw_tx).await;

        // Normal main-turn fallback FinalMessage (recipient="user", no SYSTEM_NOTICE_SUBJECT)
        terminal
            .send(&SendMessage::new("main turn assistant reply", "user"))
            .await
            .expect("terminal send succeeds");
        // Follow with a sentinel system notice so we know UiActor processed the preceding FinalMessage.
        terminal
            .send(&SendMessage::new("after-final sentinel", "terminal:user"))
            .await
            .expect("sentinel send succeeds");

        let first = tokio::time::timeout(std::time::Duration::from_secs(2), action_rx.recv())
            .await
            .expect("sentinel action arrives")
            .expect("action channel open");
        match first {
            Action::SystemMessageAdded { text } => assert_eq!(text, "after-final sentinel"),
            other => panic!("expected only sentinel SystemMessageAdded (no duplicate FinalMessage), got {other:?}"),
        }
        assert!(
            action_rx.try_recv().is_err(),
            "main-turn FinalMessage must not emit an extra action"
        );
    }
}
