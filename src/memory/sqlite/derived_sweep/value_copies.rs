//! The autosaved copies of a forgotten memory's value.
//!
//! A turn's input is autosaved as a memory of its own (`user_msg:<run>` and
//! the other conversation autosaves, all written with source
//! `semantic_promotion`), so the text a user asked to store under a key also
//! sits in the autosave of the turn that asked for it. When that key is
//! forgotten, the autosaves whose text holds the forgotten value are removed
//! with it, in the forgetting transaction, so the value does not come back
//! through recall or `memory_search`. Each copy goes through the delete
//! adapter of the rf forget (`rf_forget::delete_memory`), which also removes
//! its embeddings, links, drafts, trash and memory events; the full-text index
//! follows through the `memories` triggers, and attachments that cited the
//! copy are blanked by their trigger while the attachment rows stay.
//!
//! The forgotten memory itself is deleted through the same adapter
//! ([`delete_forgotten`]), so the embedding cache entry of its own text goes
//! with it.
//!
//! Not swept:
//!
//! - the saved chat record (`chat_session:<id>`): it is the visible transcript
//!   of the session and is not rewritten;
//! - the transcript itself (`message_events`);
//! - a value shorter than [`MIN_VALUE_CHARS`] characters, which would match
//!   unrelated text: only the memory itself is forgotten;
//! - a value this store cannot read (a sealed memory of an encrypted scope);
//! - copies this store cannot read (sealed rows): they are left and counted.
//!
//! Every readable forgotten value also adds the digests of its identifier-like
//! tokens to the forget set (`forgotten_digests`), in the same transaction, so
//! a later context switch can scrub them from its handoff summary.
use crate::memory::CopySweep;
use rusqlite::{Connection, OptionalExtension, params, types::Value};

/// Shortest forgotten value whose copies are searched for.
pub(in crate::memory::sqlite) const MIN_VALUE_CHARS: usize = 8;

/// The source the conversation autosaves are written with.
const AUTOSAVE_SOURCE: &str = "semantic_promotion";

/// A forgotten memory, read before it is deleted.
pub(in crate::memory::sqlite) struct ValueProbe {
    memory_id: String,
    /// The memory's workspace; `None` matches copies of every workspace of the owner.
    workspace_id: Option<String>,
    /// The memory's owner; `None` matches copies of every owner of the workspace.
    owner_id: Option<String>,
    /// The stored value; `None` when it is not text.
    value: Option<String>,
}

/// The probes of the memories selected by `memories_sql`, a constant statement
/// selecting `id, workspace_id, owner_id, content` with bound `values`. Call
/// before the memories are deleted. A row whose id is not text is skipped.
pub(in crate::memory::sqlite) fn value_probes(
    conn: &Connection,
    memories_sql: &str,
    values: impl rusqlite::Params,
) -> anyhow::Result<Vec<ValueProbe>> {
    let mut statement = conn.prepare(memories_sql)?;
    let rows = statement
        .query_map(values, |row| {
            Ok((
                row.get::<_, Value>(0)?,
                row.get::<_, Value>(1)?,
                row.get::<_, Value>(2)?,
                row.get::<_, Value>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, workspace, owner, content)| {
            let Value::Text(memory_id) = id else {
                return None;
            };
            Some(ValueProbe {
                memory_id,
                workspace_id: text(workspace),
                owner_id: text(owner),
                value: text(content),
            })
        })
        .collect())
}

/// Remove the autosaved copies of each probe's value (see the module doc), in
/// the caller's transaction, after the memories themselves are deleted.
/// Returns what the sweep did, summed over the probes.
pub(in crate::memory::sqlite) fn remove_value_copies(
    tx: &Connection,
    probes: &[ValueProbe],
) -> anyhow::Result<CopySweep> {
    let mut sweep = CopySweep::default();
    for probe in probes {
        let Some(value) = probe.value.as_deref().filter(|value| !looks_sealed(value)) else {
            sweep.value_unreadable = true;
            continue;
        };
        // The forget set is written before the length check: a short value
        // can still hold a qualifying token.
        super::forgotten_digests::record(tx, probe.workspace_id.as_deref(), probe.owner_id.as_deref(), value)?;
        if value.chars().count() < MIN_VALUE_CHARS {
            sweep.value_too_short = true;
            continue;
        }
        let candidates = candidates(tx, probe, value)?;
        for (id, content) in candidates {
            // The match is made on the stored text, never on a sealed or
            // non-text value; such a row is left and counted.
            let Some(content) = content.filter(|content| !looks_sealed(content)) else {
                sweep.unreadable = sweep.unreadable.saturating_add(1);
                continue;
            };
            if !content.contains(value) {
                continue;
            }
            if crate::memory::sqlite::rf_forget::delete_memory(tx, &id)? {
                sweep.removed = sweep.removed.saturating_add(1);
            }
        }
    }
    Ok(sweep)
}

/// Delete the forgotten memory `memory_id` itself, in the caller's transaction,
/// through the delete adapter of the rf forget (`rf_forget::delete_memory`), so
/// its own derived rows go with it: the embedding cache entries of its text,
/// its trash, links, drafts and memory events; its topic follows through the
/// `memory_topic_orphaned` trigger when no other row uses it. A topic that
/// other kept rows still use is kept; when its title holds the forgotten text
/// one info line says so, with no id or text. Returns whether the memory
/// was deleted.
pub(in crate::memory::sqlite) fn delete_forgotten(tx: &Connection, memory_id: &str) -> anyhow::Result<bool> {
    let held: Option<(Value, Value)> = tx
        .query_row(
            "SELECT topic_id, content FROM memories WHERE id = ?1",
            params![memory_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let deleted = crate::memory::sqlite::rf_forget::delete_memory(tx, memory_id)?;
    let Some((Value::Text(topic_id), Value::Text(value))) = held else {
        return Ok(deleted);
    };
    if looks_sealed(&value) {
        return Ok(deleted);
    }
    let kept: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM topics WHERE id = ?1 AND length(title) >= ?3 AND instr(?2, title) > 0)",
        params![topic_id, value, i64::try_from(MIN_VALUE_CHARS).unwrap_or(i64::MAX)],
        |row| row.get(0),
    )?;
    if kept {
        tracing::info!(
            "a forgotten memory's text stays in the title of a topic that other rows still use; the topic is kept"
        );
    }
    Ok(deleted)
}

/// The autosaves of the probe's workspace and owner that may hold `value`: the
/// rows whose text contains it, and the rows whose text cannot be read here.
/// A row of a fenced scope (an erase in progress) is left to the erase.
fn candidates(tx: &Connection, probe: &ValueProbe, value: &str) -> anyhow::Result<Vec<(String, Option<String>)>> {
    let mut statement = tx.prepare_cached(
        "SELECT id, content FROM memories
         WHERE source = ?1 AND id <> ?2 AND key NOT GLOB 'chat_session:*'
           AND (?3 IS NULL OR workspace_id = ?3) AND (?4 IS NULL OR owner_id = ?4)
           AND (typeof(content) <> 'text' OR instr(content, ?5) > 0
                OR (substr(content, 1, 4) = 'UkYx' AND length(content) >= 60)
                OR (substr(content, 1, 1) = '{' AND json_valid(content) AND json_type(content, '$.scope') IS NOT NULL))
           AND NOT EXISTS (SELECT 1 FROM agent_erase_fences f WHERE f.scope_id = memories.ma_scope_id)",
    )?;
    let rows = statement
        .query_map(
            params![
                AUTOSAVE_SOURCE,
                probe.memory_id,
                probe.workspace_id,
                probe.owner_id,
                value
            ],
            |row| Ok((row.get::<_, Value>(0)?, row.get::<_, Value>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, content)| match id {
            Value::Text(id) => Some((id, text(content))),
            _ => None,
        })
        .collect())
}

/// Whether `stored` is a record of an encrypted scope, in either of its forms:
/// base64 of RF1 ciphertext, or the JSON wrapper with a `scope` key.
fn looks_sealed(stored: &str) -> bool {
    use base64::Engine as _;
    let ciphertext = stored.starts_with("UkYx")
        && base64::engine::general_purpose::STANDARD
            .decode(stored.as_bytes())
            .is_ok_and(|blob| blob.starts_with(b"RF1"));
    ciphertext
        || (stored.starts_with('{')
            && serde_json::from_str::<serde_json::Value>(stored).is_ok_and(|value| value.get("scope").is_some()))
}

fn text(value: Value) -> Option<String> {
    match value {
        Value::Text(text) => Some(text),
        _ => None,
    }
}
