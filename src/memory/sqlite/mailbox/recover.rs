//! The store-side wake queue: adopted messages whose waking turn never started,
//! or whose woken turn a graceful process stop cut off.
//!
//! A message is "adopted, not woken" while no `message_events` row names its
//! adoption row as `causation_event_id`, apart from the rows of runs recorded
//! in the receipt's `interrupted_runs`. The woken turn writes that row first,
//! so a turn that started is not replayed after a failure, a cancel or a
//! crash. Only a run that a graceful stop cut off before it stored a reply is
//! recorded there ([`SqliteMailbox::mark_shutdown_interrupted`]), and a message
//! waits again at most [`MAX_SHUTDOWN_REPLAYS`] times. The receiver keeps only a
//! row-id cursor and the ids it has claimed; payloads stay here until a poll
//! turns one into an input.
use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::{
    SqliteMailbox,
    deliver::wire_message,
    model::{DeliveryMeta, ReceiptMeta, decode, encode},
    pin::check_scope,
    receipt, storage_error, stream,
};
use crate::messaging::mailbox::{MailboxError, MailboxReceipt, MailboxResult, MailboxScope};
use crate::messaging::turn_stop::{MAX_SHUTDOWN_REPLAYS, StopMark};
use crate::messaging::{DeliveryState, PrxMessage, SessionAddr};

/// Rows read per statement while paging through the wake queue.
const WAKE_PAGE: i64 = 32;

/// The redelivery predicate over a receipt row aliased `r`, shared by every
/// wake query so they cannot drift: no `message_events` row of `workspace`
/// names `adoption` as its cause, apart from the rows of a run in
/// `interrupted_runs` (a child's rows count as its parent run's), and the
/// message was replayed at most [`MAX_SHUTDOWN_REPLAYS`] times. Without the
/// `interrupted_runs` key, `json_each` yields no row (so `NOT IN` holds for
/// every row) and `json_array_length` is NULL (so the bound reads 0): the
/// predicate is then exactly "named by no continuation row".
fn not_woken(adoption: &str, workspace: &str) -> String {
    format!(
        "NOT EXISTS(SELECT 1 FROM message_events c \
          WHERE c.causation_event_id={adoption} AND c.workspace_id={workspace} \
          AND (COALESCE(c.parent_run_id,c.run_id) IS NULL \
           OR COALESCE(c.parent_run_id,c.run_id) NOT IN \
            (SELECT value FROM json_each(r.receipt_meta,'$.interrupted_runs')))) \
         AND COALESCE(json_array_length(r.receipt_meta,'$.interrupted_runs'),0)<={MAX_SHUTDOWN_REPLAYS}"
    )
}

/// Rows of `?1`'s scope for target `?2` that wait for a wake: adopted
/// (`state=2`), body kept, below the wake depth, and not woken (see
/// [`not_woken`]). Served by `prx_mailbox_messages_scope_state_id` (scope,
/// state, id range) and the partial cause index on
/// `message_events(causation_event_id)`.
fn waiting() -> String {
    format!(
        "FROM prx_mailbox_messages m \
         JOIN prx_mailbox_seq s ON s.stream_id=m.stream_id \
         JOIN prx_mailbox_receipts r ON r.id=m.id \
         WHERE m.ma_scope_id=?1 AND m.state=2 AND s.to_addr=?2 \
         AND json_extract(r.receipt_meta,'$.body_erased_at') IS NULL \
         AND json_extract(r.receipt_meta,'$.common.hop_count')<8 \
         AND {}",
        not_woken("json_extract(r.receipt_meta,'$.adopted_message_event_id')", "?3")
    )
}

/// One pass over the wake queue of a session.
pub(crate) struct UnwokenScan {
    /// The oldest waiting message above the cursor that is not claimed.
    pub found: Option<(PrxMessage, MailboxReceipt)>,
    /// Every waiting row at or below this id is claimed, unusable or `found`.
    pub cursor: i64,
}

impl SqliteMailbox {
    /// Sessions `(owner, session, agent)` holding an adopted message that no
    /// continuation input names. Startup uses it to find the sessions whose
    /// receiver must be registered. Paged by scope through the scope/state index.
    pub(crate) fn unwoken_sessions(&self, workspace: &str) -> MailboxResult<Vec<(String, String, Option<String>)>> {
        let writer = self.memory.pool.write();
        let mut query = writer
            .prepare(&format!(
                "SELECT DISTINCT e.owner_id,e.session_key,e.agent_id FROM prx_mailbox_messages m \
                 JOIN prx_mailbox_receipts r ON r.id=m.id \
                 JOIN message_events e ON e.event_id=json_extract(r.receipt_meta,'$.adopted_message_event_id') \
                 WHERE m.ma_scope_id IN(SELECT scope_id FROM agent_scopes WHERE workspace_id=?1) AND m.state=2 \
                 AND e.workspace_id=?1 \
                 AND json_extract(r.receipt_meta,'$.common.hop_count')<8 \
                 AND {}",
                not_woken("e.event_id", "?1")
            ))
            .map_err(storage_error)?;
        query
            .query_map(params![workspace], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(storage_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage_error)
    }

    /// Claimed ids that no longer wait (their turn wrote its first row, or the
    /// row is gone). The receiver drops them from its claimed set.
    pub(crate) fn settled_claims(
        &self,
        scope: &MailboxScope,
        address: &SessionAddr,
        claimed: &BTreeSet<i64>,
    ) -> MailboxResult<Vec<i64>> {
        let writer = self.memory.pool.write();
        let target = encode(address)?;
        let scope_id = scope.scope_id.to_string();
        let mut query = writer
            .prepare(&format!("SELECT EXISTS(SELECT 1 {} AND m.id=?4)", waiting()))
            .map_err(storage_error)?;
        let mut settled = Vec::new();
        for id in claimed {
            let waiting: bool = query
                .query_row(params![scope_id, target, scope.workspace_id, id], |r| r.get(0))
                .map_err(storage_error)?;
            if !waiting {
                settled.push(*id);
            }
        }
        Ok(settled)
    }

    /// The oldest waiting message of `address` with a row id above `after` that
    /// is not in `claimed`, oldest first. A row that fails its integrity checks
    /// is passed (never delivered). When nothing waits, the cursor moves to the
    /// highest adopted row of the session, so the next pass starts there.
    pub(crate) fn next_unwoken(
        &self,
        scope: &MailboxScope,
        address: &SessionAddr,
        after: i64,
        claimed: &BTreeSet<i64>,
    ) -> MailboxResult<UnwokenScan> {
        let writer = self.memory.pool.write();
        let tx = Transaction::new_unchecked(&writer, TransactionBehavior::Deferred).map_err(storage_error)?;
        check_scope(&tx, scope, address, None, true)?;
        let target = encode(address)?;
        let scope_id = scope.scope_id.to_string();
        let mut cursor = after;
        loop {
            let ids = {
                let mut query = tx
                    .prepare(&format!("SELECT m.id {} AND m.id>?4 ORDER BY m.id LIMIT ?5", waiting()))
                    .map_err(storage_error)?;
                query
                    .query_map(params![scope_id, target, scope.workspace_id, cursor, WAKE_PAGE], |r| {
                        r.get::<_, i64>(0)
                    })
                    .map_err(storage_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(storage_error)?
            };
            let full = i64::try_from(ids.len()).is_ok_and(|count| count >= WAKE_PAGE);
            for id in ids {
                cursor = id;
                if claimed.contains(&id) {
                    continue;
                }
                if let Some(found) = load_waiting(&tx, scope, id)? {
                    return Ok(UnwokenScan {
                        found: Some(found),
                        cursor,
                    });
                }
                tracing::warn!("session mailbox passed an adopted row that fails its checks");
            }
            if !full {
                break;
            }
        }
        // Ordered by the scope/state index, so this reads one row (`max()` over the
        // join would read the whole range).
        let highest: Option<i64> = tx
            .query_row(
                "SELECT m.id FROM prx_mailbox_messages m JOIN prx_mailbox_seq s ON s.stream_id=m.stream_id \
                 WHERE m.ma_scope_id=?1 AND m.state=2 AND s.to_addr=?2 ORDER BY m.id DESC LIMIT 1",
                params![scope_id, target],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        Ok(UnwokenScan {
            found: None,
            cursor: highest.map_or(cursor, |highest| highest.max(cursor)),
        })
    }

    /// Record that a graceful process stop cut off the woken turn of the
    /// adopted row `row_id` (scope `scope`, target `address`, adoption row
    /// `adopted`), in one transaction. Runs of that adoption that wrote their
    /// first row and are not recorded yet are appended to the receipt's
    /// `interrupted_runs` only when each has no final row or a readable
    /// `cancelled` one. Otherwise nothing is written: a run that stored its
    /// reply or ended `completed`/`succeeded`/`silent` is `Answered`, one that
    /// ended `failed` is `Failed`, and one whose final status cannot be read
    /// is `Unreadable`. A row that is not adopted by `adopted`, or whose turn
    /// wrote no row yet, is `NotStarted`. The woken-turn receivers write
    /// through the gateway's plain memory, so the final status is readable
    /// today and `Unreadable` is a safety net. If a woken-turn path ever
    /// writes through a sealing scope, the caller must read the final row
    /// through the memory API instead, otherwise replay is silently off for it.
    pub(crate) fn mark_shutdown_interrupted(
        &self,
        scope: uuid::Uuid,
        address: &SessionAddr,
        row_id: i64,
        adopted: uuid::Uuid,
    ) -> MailboxResult<StopMark> {
        let now = self.clock.now();
        let writer = self.memory.pool.write();
        let tx = Transaction::new_unchecked(&writer, TransactionBehavior::Immediate).map_err(storage_error)?;
        let target = encode(address)?;
        let row: Option<(String, String, String)> = tx
            .query_row(
                "SELECT r.workspace_id,r.owner_id,r.receipt_meta FROM prx_mailbox_receipts r \
                 JOIN prx_mailbox_seq s ON s.stream_id=r.stream_id \
                 WHERE r.id=?1 AND r.ma_scope_id=?2 AND r.state=2 AND s.to_addr=?3",
                params![row_id, scope.to_string(), target],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let Some((workspace, owner, raw)) = row else {
            return Ok(StopMark::NotStarted);
        };
        let mut meta: ReceiptMeta = decode(&raw)?;
        if meta.adopted_message_event_id != Some(adopted) {
            return Ok(StopMark::NotStarted);
        }
        // The continuation inputs of the adoption: one per woken run.
        let candidates: Vec<String> = {
            let mut query = tx
                .prepare(
                    "SELECT run_id FROM message_events WHERE causation_event_id=?1 AND workspace_id=?2 \
                     AND role='user' AND parent_run_id IS NULL AND run_id IS NOT NULL \
                     GROUP BY run_id ORDER BY MIN(id)",
                )
                .map_err(storage_error)?;
            query
                .query_map(params![adopted.to_string(), workspace], |r| r.get::<_, String>(0))
                .map_err(storage_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(storage_error)?
                .into_iter()
                .filter(|run| !meta.interrupted_runs.contains(run))
                .collect()
        };
        if candidates.is_empty() {
            return Ok(StopMark::NotStarted);
        }
        // Only plaintext columns and a JSON status that is readable as text
        // decide. An assistant reply row of the run (written in the same
        // transaction as its final row) means it answered, in every storage
        // mode. The woken-turn receivers write through the gateway's plain
        // memory, so the final status is readable today; a final row whose
        // status cannot be read is a safety net that keeps the run from being
        // marked, so a replay never repeats a turn that may have answered. If
        // a woken-turn path ever writes through a sealing scope, the caller
        // must read the final row through the memory API instead, otherwise
        // replay is silently off for it.
        let mut failed = false;
        let mut unreadable = false;
        for run in &candidates {
            let replied: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM message_events WHERE workspace_id=?1 AND owner_id=?2 \
                     AND run_id=?3 AND role='assistant' AND event_type='message.created')",
                    params![workspace, owner, run],
                    |r| r.get(0),
                )
                .map_err(storage_error)?;
            if replied {
                return Ok(StopMark::Answered);
            }
            // `None`: no final row. `Some(None)`: a final row whose status is
            // not readable text.
            let status: Option<Option<String>> = tx
                .query_row(
                    "SELECT CASE WHEN json_valid(raw_payload_json) \
                      AND json_type(raw_payload_json,'$.status')='text' \
                      THEN json_extract(raw_payload_json,'$.status') END \
                     FROM message_events WHERE workspace_id=?1 AND owner_id=?2 AND idempotency_key=?3",
                    params![workspace, owner, format!("turn:{run}:final")],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(storage_error)?;
            match status.as_ref().map(Option::as_deref) {
                None | Some(Some("cancelled")) => {}
                Some(Some("completed" | "succeeded" | "silent")) => return Ok(StopMark::Answered),
                Some(Some("failed")) => failed = true,
                // Sealed, missing or unknown: not provably a cancelled turn.
                Some(_) => unreadable = true,
            }
        }
        if unreadable {
            return Ok(StopMark::Unreadable);
        }
        if failed {
            return Ok(StopMark::Failed);
        }
        meta.interrupted_runs.extend(candidates);
        meta.updated_at = now;
        let attempts = meta.interrupted_runs.len();
        let changed = tx
            .execute(
                "UPDATE prx_mailbox_receipts SET receipt_meta=?1 WHERE id=?2 AND state=2",
                params![encode(&meta)?, row_id],
            )
            .map_err(storage_error)?;
        if changed != 1 {
            return Err(MailboxError::CorruptState);
        }
        tx.commit().map_err(storage_error)?;
        Ok(if attempts <= MAX_SHUTDOWN_REPLAYS {
            StopMark::Marked { attempts }
        } else {
            StopMark::LimitReached { attempts }
        })
    }

    /// The runs of the adopted row `row_id` of scope `scope` that a graceful
    /// process stop cut off, oldest first; none when the row is gone. Read only.
    pub(crate) fn interrupted_runs(&self, scope: uuid::Uuid, row_id: i64) -> MailboxResult<Vec<String>> {
        let writer = self.memory.pool.write();
        let raw: Option<String> = writer
            .query_row(
                "SELECT receipt_meta FROM prx_mailbox_receipts WHERE id=?1 AND ma_scope_id=?2",
                params![row_id, scope.to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        let Some(raw) = raw else {
            return Ok(Vec::new());
        };
        let meta: ReceiptMeta = decode(&raw)?;
        Ok(meta.interrupted_runs)
    }
}

/// Rebuild the wire message and receipt of a waiting row, with the checks of
/// delivery: same scope, consumed, body kept, adoption recorded, request digest.
fn load_waiting(tx: &Connection, scope: &MailboxScope, id: i64) -> MailboxResult<Option<(PrxMessage, MailboxReceipt)>> {
    let saved = receipt::load(tx, id)?;
    if saved.meta.adopted_message_event_id.is_none()
        || saved.state != DeliveryState::Consumed
        || saved.meta.body_erased_at.is_some()
        || saved.scope != *scope
    {
        return Ok(None);
    }
    let body: (String, Vec<u8>, String) = tx
        .query_row(
            "SELECT body_mime,body_bytes,delivery_meta FROM prx_mailbox_messages WHERE id=?1 AND ma_scope_id=?2",
            params![id, scope.scope_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(storage_error)?;
    let pin: DeliveryMeta = decode(&body.2)?;
    let stream = stream::load(tx, saved.stream_id)?;
    let message = wire_message(&saved, &stream, scope, body.0, body.1, pin.to_pin_token);
    if crate::messaging::request_digest(&message) != saved.meta.common.request_digest {
        return Ok(None);
    }
    Ok(Some((message, saved.result(tx)?)))
}
