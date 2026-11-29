//! The store-side wake queue: adopted messages whose waking turn never started.
//!
//! A message is "adopted, not woken" while no `message_events` row names its
//! adoption row as `causation_event_id`. The woken turn writes that row first,
//! so a turn that started (even if it never finished) is never replayed. The
//! receiver keeps only a row-id cursor and the ids it has claimed; payloads stay
//! here until a poll turns one into an input.
use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::{
    SqliteMailbox,
    deliver::wire_message,
    model::{DeliveryMeta, decode, encode},
    pin::check_scope,
    receipt, storage_error, stream,
};
use crate::messaging::mailbox::{MailboxReceipt, MailboxResult, MailboxScope};
use crate::messaging::{DeliveryState, PrxMessage, SessionAddr};

/// Rows read per statement while paging through the wake queue.
const WAKE_PAGE: i64 = 32;

/// Rows of `?1`'s scope for target `?2` that wait for a wake: adopted
/// (`state=2`), body kept, below the wake depth, and named by no continuation
/// row. Served by `prx_mailbox_messages_scope_state_id` (scope, state, id range)
/// and the partial cause index on `message_events(causation_event_id)`.
macro_rules! waiting {
    () => {
        "FROM prx_mailbox_messages m \
         JOIN prx_mailbox_seq s ON s.stream_id=m.stream_id \
         JOIN prx_mailbox_receipts r ON r.id=m.id \
         WHERE m.ma_scope_id=?1 AND m.state=2 AND s.to_addr=?2 \
         AND json_extract(r.receipt_meta,'$.body_erased_at') IS NULL \
         AND json_extract(r.receipt_meta,'$.common.hop_count')<8 \
         AND NOT EXISTS(SELECT 1 FROM message_events c \
          WHERE c.causation_event_id=json_extract(r.receipt_meta,'$.adopted_message_event_id') \
          AND c.workspace_id=?3)"
    };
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
            .prepare(
                "SELECT DISTINCT e.owner_id,e.session_key,e.agent_id FROM prx_mailbox_messages m \
                 JOIN prx_mailbox_receipts r ON r.id=m.id \
                 JOIN message_events e ON e.event_id=json_extract(r.receipt_meta,'$.adopted_message_event_id') \
                 WHERE m.ma_scope_id IN(SELECT scope_id FROM agent_scopes WHERE workspace_id=?1) AND m.state=2 \
                 AND e.workspace_id=?1 \
                 AND json_extract(r.receipt_meta,'$.common.hop_count')<8 \
                 AND NOT EXISTS(SELECT 1 FROM message_events c \
                  WHERE c.causation_event_id=e.event_id AND c.workspace_id=?1)",
            )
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
            .prepare(concat!("SELECT EXISTS(SELECT 1 ", waiting!(), " AND m.id=?4)"))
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
                    .prepare(concat!(
                        "SELECT m.id ",
                        waiting!(),
                        " AND m.id>?4 ORDER BY m.id LIMIT ?5"
                    ))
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
