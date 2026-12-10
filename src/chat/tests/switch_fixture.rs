//! A durable transcript a context switch can reference, for chat tests that
//! drive a compaction. Since 58cc67aae the switch is the only compaction: it
//! builds a handoff only over cold messages it can tie to stored rows, so a
//! test history must be recorded first.
#![cfg(test)]

use std::sync::Arc;

use crate::agent::document_ingest::DocumentIngestRuntime;
use crate::memory::{Memory, MemoryFabric, SqliteMemory};
use crate::providers::ChatMessage;
use crate::runtime::envelope::RuntimeEnvelope;

/// A summary in the six-heading shape a handoff note accepts, with `marker`
/// as the only bullet under its first heading.
pub(crate) fn handoff_summary(marker: &str) -> String {
    format!(
        "## Goal and constraints\n- {marker}\n## Open items and next step\n- none\n## Decisions\n- none\n\
         ## State of the work\n- none\n## Files and artifacts\n- none\n## Tools and skills used\n- none"
    )
}

/// Records every user and assistant message of `messages` (the system prompt
/// loop-written notes and handoff notes skipped) as a row of `envelope`'s transcript in
/// `memory`, in order. User rows get the idempotency key `{key_prefix}-{index}`.
pub(crate) async fn record_transcript(
    memory: &Arc<dyn Memory>,
    envelope: &RuntimeEnvelope,
    messages: &[ChatMessage],
    key_prefix: &str,
) {
    let fabric = MemoryFabric::new(Arc::clone(memory), envelope.workspace_id.clone());
    for (index, message) in messages.iter().enumerate() {
        match message.role.as_str() {
            _ if crate::agent::compaction::is_validated_context_handoff_message(message) => {}
            "user" if !crate::agent::turn_contracts::is_loop_written_user_note(&message.content) => {
                fabric
                    .record_inbound_user_message(
                        envelope.message_scope(),
                        message.content.clone(),
                        Some(format!("{key_prefix}-{index}")),
                        None,
                    )
                    .await
                    .expect("test: record the user row");
            }
            "assistant" => {
                fabric
                    .record_assistant_message(envelope.message_scope(), message.content.clone())
                    .await
                    .expect("test: record the assistant row");
            }
            _ => {}
        }
    }
}

/// A real SQLite store holding one transcript, and the audit a switch reads
/// it through.
pub(crate) struct SwitchStore {
    _dir: tempfile::TempDir,
    pub(crate) memory: Arc<dyn Memory>,
    pub(crate) envelope: RuntimeEnvelope,
    pub(crate) audit: DocumentIngestRuntime,
}

impl SwitchStore {
    /// Records `messages` after the transcript already stored (see
    /// [`record_transcript`]).
    pub(crate) async fn record(&self, messages: &[ChatMessage], key_prefix: &str) {
        record_transcript(&self.memory, &self.envelope, messages, key_prefix).await;
    }
}

/// A [`SwitchStore`] whose transcript holds `messages` (see
/// [`record_transcript`]), under an agent envelope of `workspace`.
pub(crate) async fn switch_store(workspace: &str, messages: &[ChatMessage]) -> SwitchStore {
    let dir = tempfile::TempDir::new().expect("test: temp dir");
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(dir.path()).expect("test: sqlite memory"));
    let envelope = RuntimeEnvelope::agent(workspace, &format!("run-{workspace}"));
    record_transcript(&memory, &envelope, messages, workspace).await;
    let audit = DocumentIngestRuntime::from_envelope(Arc::clone(&memory), &envelope);
    SwitchStore {
        _dir: dir,
        memory,
        envelope,
        audit,
    }
}

/// The validated handoff note `messages` holds, in its stored form or as the
/// compact rendering of the provider view (`None` when there is none).
pub(crate) fn handoff_in(messages: &[ChatMessage]) -> Option<&ChatMessage> {
    messages
        .iter()
        .find(|message| crate::agent::compaction::is_validated_context_handoff_message(message))
}

/// `messages` as the provider receives them: each stored handoff note in its
/// compact rendering, every other message unchanged.
pub(crate) fn provider_rendering(messages: &[ChatMessage]) -> Vec<(String, String)> {
    messages
        .iter()
        .map(|message| {
            (
                message.role.clone(),
                crate::agent::compaction::render_context_handoff_for_provider(&message.role, &message.content)
                    .into_owned(),
            )
        })
        .collect()
}
