//! Removal of the stored tool-output documents that no tool result of their
//! workspace names any more, and of the stored tool-output document of a
//! result that is stored without its text (a memory read masked because a
//! later call of its batch forgot a key it printed, see
//! `agent/turn_engine/batch_forget.rs`).
//!
//! A tool-output document id is derived from the tool and the output alone,
//! so a byte-identical output of the same tool in two workspaces has one
//! `documents` row, owned by the workspace that stored it last. The guard
//! therefore works per workspace: a sweep deletes only a document its own
//! workspace owns, and only when no tool result row of that workspace names
//! it; rows of other workspaces neither keep nor delete it.

use super::SqliteMemory;
use super::rf_forget;
use rusqlite::{Connection, OptionalExtension, params};

const TOOL_OUTPUT_KINDS: &str = "('tool_output', 'untrusted_external')";
const UNTRUSTED_PREFIX: &str = "untrusted:";

/// Delete the tool-output document `id` when its owning workspace is
/// `workspace` (any workspace for `None`) and no tool result row of that
/// workspace names it (by id, or by id without the `untrusted:` prefix).
/// Returns whether it was deleted; the caller rebuilds the document index.
pub(super) fn delete_if_unquoted(tx: &Connection, id: &str, workspace: Option<&str>) -> anyhow::Result<bool> {
    let owner: Option<String> = tx
        .query_row(
            &format!(
                "SELECT workspace_id FROM documents WHERE document_id = ?1 AND source_kind IN {TOOL_OUTPUT_KINDS}"
            ),
            params![id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(owner) = owner else {
        return Ok(false);
    };
    if workspace.is_some_and(|workspace| workspace != owner) {
        return Ok(false);
    }
    let quoted: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM message_events
             WHERE workspace_id = ?3 AND event_type = 'tool.result.recorded' AND json_valid(raw_payload_json)
               AND json_extract(raw_payload_json, '$.document.document_id') IN (?1, replace(?1, ?2, '')))",
        params![id, UNTRUSTED_PREFIX, owner],
        |row| row.get(0),
    )?;
    if quoted {
        return Ok(false);
    }
    rf_forget::delete_document(tx, id, true)
}

impl SqliteMemory {
    /// Delete the tool-output document `document_id` (and its `untrusted:`
    /// variant) unless a stored tool result row of its workspace still names
    /// it, the same rule as the forget sweep; rebuilds the document index when
    /// one went. Returns whether a document was deleted.
    pub(super) async fn delete_tool_output_document_impl(&self, document_id: &str) -> anyhow::Result<bool> {
        let pool = self.pool.clone();
        let document = document_id.to_string();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<bool> {
            let conn = pool.write();
            let tx = conn.unchecked_transaction()?;
            let base = document.strip_prefix(UNTRUSTED_PREFIX).unwrap_or(&document).to_owned();
            let mut deleted = false;
            for id in [base.clone(), format!("{UNTRUSTED_PREFIX}{base}")] {
                deleted |= delete_if_unquoted(&tx, &id, None)?;
            }
            rf_forget::rebuild_indexes(&tx, false, deleted)?;
            tx.commit()?;
            Ok(deleted)
        })
        .await?
    }
}
