//! `prx chat --transcript <ID|last>`: print the stored record of one chat
//! session as a single JSON document on stdout and exit.
//!
//! The read needs only the state directory: memory is opened the way
//! `--list-sessions` opens it, and no provider, tool or daemon is started.
//! `last` names the chat session of the newest stored row, so a turn that was
//! killed before its session snapshot was saved is still found.

use std::io::Write as _;

use crate::chat::chat_events::{chat_runtime_envelope, chat_session_id_from_key};
use crate::config::Config;
use crate::context::transcript::Transcript;
use crate::memory::{Memory, MemoryVisibility};
use crate::runtime::envelope::RuntimeEnvelope;

/// Newest rows of the workspace searched for the session `last` names.
const LAST_SESSION_SCAN_ROWS: usize = 500;
/// Key prefix of the session a spawned child run records under.
const SPAWN_SESSION_PREFIX: &str = "spawn:";

/// Print the transcript of chat session `session` (an id, its `chat:` key, or
/// `last`), only its newest run when `last_run_only`. Nothing is written to
/// stdout unless the whole document was built.
///
/// # Errors
///
/// An unknown or empty session, an unreadable store, or a failed write.
pub async fn print_transcript(config: Config, session: &str, last_run_only: bool) -> anyhow::Result<()> {
    let ctx = super::entry::build_context(config, true, None).await?;
    let config = std::sync::Arc::clone(&ctx.config);
    let (memory, fabric) = super::startup::chat_memory(&ctx, &config)?;
    let workspace_id = fabric.workspace_id();
    let principal = match session.trim() {
        // A spawned child's own session (`spawn:<run id>`), read as the terminal owner.
        child if child.starts_with(SPAWN_SESSION_PREFIX) && child.len() > SPAWN_SESSION_PREFIX.len() => {
            let mut principal = chat_runtime_envelope(workspace_id, "").memory_principal();
            principal.session_key = Some(child.to_owned());
            principal.legacy_session_key = None;
            principal
        }
        named => {
            let session_id = match named {
                "last" => newest_session_id(memory.as_ref(), workspace_id).await?,
                named => chat_session_id_from_key(named).to_owned(),
            };
            anyhow::ensure!(!session_id.is_empty(), "no chat session id given");
            chat_runtime_envelope(workspace_id, &session_id).memory_principal()
        }
    };
    let document = Transcript::new(memory.as_ref(), principal)
        .export(last_run_only)
        .await?;
    let text = serde_json::to_string_pretty(&document)?;
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{text}")?;
    stdout.flush()?;
    Ok(())
}

/// The id of the terminal chat session that wrote the newest of the
/// workspace's recent rows.
async fn newest_session_id(memory: &dyn Memory, workspace_id: &str) -> anyhow::Result<String> {
    let prefix = RuntimeEnvelope::chat_canonical_session_key("");
    let principal = RuntimeEnvelope::chat_canonical(workspace_id, "", MemoryVisibility::Workspace).memory_principal();
    let rows = memory
        .list_message_events_recent(&principal, LAST_SESSION_SCAN_ROWS)
        .await?;
    rows.iter()
        .filter(|event| event.parent_session_key.is_none())
        .filter_map(|event| {
            let id = event.session_key.as_deref()?.strip_prefix(prefix.as_str())?;
            (!id.is_empty()).then_some((event.id, id))
        })
        .max_by_key(|(row, _)| *row)
        .map(|(_, id)| id.to_owned())
        .ok_or_else(|| {
            anyhow::anyhow!("no chat session among the newest {LAST_SESSION_SCAN_ROWS} stored rows; pass its id")
        })
}
