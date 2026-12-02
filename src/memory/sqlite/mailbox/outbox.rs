//! Sender acknowledgments and pending envelopes. These never emit an Ack.
use super::{
    SqliteMailbox,
    model::{OutboxMeta, decode, encode, sequence, uuid},
    pin::check_scope,
    storage_error, stream,
};
use crate::memory::sqlite::statement_cache::CachedStatements as _;
use crate::messaging::mailbox::{MailboxError, MailboxResult, MailboxScope, REPLAY_SECONDS, validate_body};
use crate::messaging::{
    DeliveryState, ExecRef, IdempotencyKey, MessageBody, MessageKind, PrxMessage, RecipientPin, SessionAddr,
};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use uuid::Uuid;

pub struct MailboxOutbound {
    message: PrxMessage,
    _lease: super::runtime::Lease,
}
impl MailboxOutbound {
    pub const fn message(&self) -> &PrxMessage {
        &self.message
    }
}

impl SqliteMailbox {
    /// Reuse only an owner-bound, non-erased route previously pinned online.
    pub(crate) fn known_remote_target(
        &self,
        workspace: &str,
        source: &SessionAddr,
        target: &SessionAddr,
    ) -> MailboxResult<Option<SessionAddr>> {
        let scope = self.session_scope(workspace, source, false)?;
        let writer = self.memory.pool.write();
        check_scope(&writer, &scope, source, None, true)?;
        let raw: Option<String> = writer.query_row_cached(
            "SELECT s.to_addr FROM prx_mailbox_seq s JOIN prx_mailbox_outbox o ON o.stream_id=s.stream_id WHERE s.sender_ma_scope_id=?1 AND s.from_addr=?2 AND json_extract(s.to_addr,'$.instance')=?3 AND json_extract(s.to_addr,'$.session')=?4 AND json_extract(s.to_addr,'$.agent')=?5 AND o.state IN(0,1,2) AND json_extract(o.envelope_meta,'$.body_erased_at') IS NULL ORDER BY o.id DESC LIMIT 1",
            params![scope.scope_id.to_string(), encode(source)?,target.instance,target.session,target.agent], |r| r.get(0)).optional().map_err(storage_error)?;
        raw.map(|raw| decode(&raw)).transpose()
    }
    pub fn pending_outbox(&self, scope: &MailboxScope, address: &SessionAddr) -> MailboxResult<Vec<MailboxOutbound>> {
        let writer = self.memory.pool.write();
        let tx = Transaction::new_unchecked(&writer, TransactionBehavior::Immediate).map_err(storage_error)?;
        check_scope(&tx, scope, address, None, true)?;
        if address.instance != self.local_instance {
            return Err(crate::messaging::mailbox::unauthorized(
                crate::messaging::mailbox::UnauthorizedReason::OutboxScopeMismatch,
            ));
        }
        let mut query=tx.prepare_cached("SELECT o.id,o.stream_id,o.seq,o.idempotency_key,o.message_id,o.body_bytes,o.envelope_meta FROM prx_mailbox_outbox o WHERE o.stream_id IN(SELECT stream_id FROM prx_mailbox_seq WHERE sender_ma_scope_id=?1 AND from_addr=?2) AND o.state IN(0,1) AND o.ma_scope_id=?1 ORDER BY o.stream_id,o.seq").map_err(storage_error)?;
        let rows = query
            .query_map(params![scope.scope_id.to_string(), encode(address)?], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Vec<u8>>(4)?,
                    r.get::<_, Vec<u8>>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .map_err(storage_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage_error)?;
        let mut messages = Vec::new();
        let mut remote_heads = std::collections::HashSet::new();
        for (_, stream_id, seq, idempotency, id, bytes, json) in rows {
            let stream = stream::load(&tx, stream_id)?;
            // Remote retry scheduling must hold the stream head during backoff.
            // Local queue/IPC owners need every pending slot to advance it.
            if stream.to.instance != self.local_instance && !remote_heads.insert(stream_id) {
                continue;
            }
            if stream.sender.as_ref() != Some(scope) {
                return Err(MailboxError::StaleIncarnation);
            }
            let id = uuid(&id)?;
            let meta: OutboxMeta = decode(&json)?;
            meta.common.validate(id)?;
            if meta.body_erased_at.is_some() {
                return Err(MailboxError::Fenced);
            }
            // Retry-After cannot postpone the terminal 24-hour deadline.
            if self.clock.now().saturating_sub(meta.created_at) < 86400
                && meta.next_attempt_at.is_some_and(|when| when > self.clock.now())
            {
                continue;
            }
            let mime = meta.body_mime.ok_or(MailboxError::CorruptState)?;
            validate_body(&mime)?;
            let token = meta.to_pin_token.ok_or(MailboxError::CorruptState)?;
            if token.is_empty() || meta.to_pin.generation < 1 {
                return Err(MailboxError::CorruptState);
            }
            let digest = meta.common.request_digest.clone();
            let outbound = MailboxOutbound {
                message: PrxMessage {
                    id,
                    idempotency: IdempotencyKey::parse(&idempotency).map_err(|_| MailboxError::CorruptState)?,
                    stream_id: Some(stream.wire_id),
                    seq: sequence(&seq)?,
                    ts: meta.wire_ts,
                    from: stream.from,
                    to: stream.to,
                    to_pin: RecipientPin {
                        incarnation: meta.to_pin.incarnation,
                        generation: meta.to_pin.generation,
                        token,
                    },
                    in_reply_to: meta.common.in_reply_to,
                    hop_count: meta.common.hop_count,
                    ancestry: meta.common.ancestry,
                    kind: MessageKind::Data,
                    body: MessageBody { mime, bytes },
                    origin: Some(meta.common.origin),
                    auth: meta.common.auth,
                    exec: meta.common.exec_run.map(|run| ExecRef { run: Some(run) }),
                    canonical_hash: None,
                },
                _lease: self.memory.mailbox_runtime.lease(scope.scope_id),
            };
            if crate::messaging::request_digest(outbound.message()) != digest {
                return Err(MailboxError::IdentityImmutable);
            }
            messages.push(outbound);
        }
        drop(query);
        tx.commit().map_err(storage_error)?;
        Ok(messages)
    }

    pub fn acknowledge(
        &self,
        scope: &MailboxScope,
        peer: &SessionAddr,
        id: Uuid,
        state: DeliveryState,
    ) -> MailboxResult<()> {
        self.update_outbox(scope, peer, id, Ok(state))
    }

    pub fn reject_outbox(
        &self,
        scope: &MailboxScope,
        peer: &SessionAddr,
        id: Uuid,
        error: MailboxError,
    ) -> MailboxResult<()> {
        self.update_outbox(scope, peer, id, Err(error))
    }

    fn update_outbox(
        &self,
        scope: &MailboxScope,
        peer: &SessionAddr,
        message_id: Uuid,
        outcome: MailboxResult<DeliveryState>,
    ) -> MailboxResult<()> {
        let now = self.clock.now();
        if now < 0 {
            return Err(MailboxError::InvalidMetadata);
        }
        let writer = self.memory.pool.write();
        let tx = Transaction::new_unchecked(&writer, TransactionBehavior::Immediate).map_err(storage_error)?;
        // Parent UNIQUE(W,O,id) is the query-backed lookup; ids are shared.
        let found=tx.query_row_cached("SELECT o.id,o.stream_id,o.state,o.envelope_meta FROM prx_mailbox_parents p JOIN prx_mailbox_outbox o ON o.id=p.id WHERE p.workspace_id=?1 AND p.owner_id=?2 AND p.message_id=?3 AND o.ma_scope_id=?4",params![scope.workspace_id,scope.owner_id,message_id.as_bytes().as_slice(),scope.scope_id.to_string()],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?))).optional().map_err(storage_error)?.ok_or(MailboxError::InvalidMetadata)?;
        let stream = stream::load(&tx, found.1)?;
        if stream.sender.as_ref() != Some(scope) || *peer != stream.to || stream.from.instance != self.local_instance {
            return Err(crate::messaging::mailbox::unauthorized(
                crate::messaging::mailbox::UnauthorizedReason::OutboxScopeMismatch,
            ));
        }
        check_scope(&tx, scope, &stream.from, None, true)?;
        let mut meta: OutboxMeta = decode(&found.3)?;
        meta.common.validate(message_id)?;
        if meta.body_erased_at.is_some() {
            return Err(MailboxError::Fenced);
        }
        let code = match outcome {
            Ok(state) => {
                // A delayed accepted Ack cannot regress a delivered/consumed Ack.
                let incoming = super::receipt::code(state);
                let previous = meta.ack_state.map(super::receipt::code).unwrap_or(-1);
                if incoming >= previous {
                    meta.ack_state = Some(state);
                }
                if found.2 == 3 {
                    return Ok(());
                }
                2
            }
            Err(error) => {
                if found.2 == 2 {
                    return Ok(());
                }
                meta.last_error = Some(error.to_string());
                3
            }
        };
        let terminal = *meta.terminal_at.get_or_insert(now);
        meta.updated_at = now;
        let expiry = terminal
            .checked_add(REPLAY_SECONDS)
            .ok_or(MailboxError::InvalidMetadata)?;
        tx.execute_cached(
            "UPDATE prx_mailbox_outbox SET state=?1,expires_at=?2,envelope_meta=?3 WHERE id=?4",
            params![code, expiry, encode(&meta)?, found.0],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)
    }
}

/// A local sender role makes the missing allocation reachable without an Ack
/// frame or a second transaction. Remote senders are handled by their transport.
pub(super) fn nack_gaps(
    conn: &rusqlite::Connection,
    stream: &stream::Stream,
    start: u64,
    end: u64,
    now: i64,
) -> MailboxResult<()> {
    nack_slots(
        conn,
        stream,
        start,
        end.checked_sub(1).ok_or(MailboxError::CorruptState)?,
        MailboxError::SeqAlreadyConsumed,
        now,
    )
}

pub(super) fn nack_slot(
    conn: &rusqlite::Connection,
    stream: &stream::Stream,
    seq: u64,
    error: MailboxError,
    now: i64,
) -> MailboxResult<()> {
    nack_slots(conn, stream, seq, seq, error, now)
}

fn nack_slots(
    conn: &rusqlite::Connection,
    stream: &stream::Stream,
    start: u64,
    end: u64,
    error: MailboxError,
    now: i64,
) -> MailboxResult<()> {
    let Some(sender) = stream.sender.as_ref() else {
        return Ok(());
    };
    match check_scope(conn, sender, &stream.from, None, true) {
        Ok(()) => {}
        Err(MailboxError::StaleIncarnation | MailboxError::ScopeErasing | MailboxError::Fenced) => return Ok(()),
        Err(error) => return Err(error),
    }
    // Accepted and Delivered Acks still permit a stale_run Nack.
    // Consumed is final.
    let include_acked = error == MailboxError::StaleRun;
    let mut query = conn.prepare_cached("SELECT id,message_id,envelope_meta,state FROM prx_mailbox_outbox WHERE stream_id=?1 AND (state IN(0,1) OR (?4 AND state=2)) AND seq>=?2 AND seq<=?3").map_err(storage_error)?;
    let rows = query
        .query_map(
            params![
                stream.id,
                start.to_be_bytes().as_slice(),
                end.to_be_bytes().as_slice(),
                include_acked
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .map_err(storage_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(storage_error)?;
    drop(query);
    for (id, message_id, json, state) in rows {
        let mut meta: OutboxMeta = decode(&json)?;
        if state == 2 {
            let ack = meta.ack_state.ok_or(MailboxError::CorruptState)?;
            if ack == DeliveryState::Consumed {
                continue;
            }
        }
        meta.common.validate(uuid(&message_id)?)?;
        if meta.body_erased_at.is_some() {
            return Err(MailboxError::CorruptState);
        }
        meta.last_error = Some(error.to_string());
        meta.updated_at = now;
        let terminal = *meta.terminal_at.get_or_insert(now);
        let expiry = terminal
            .checked_add(REPLAY_SECONDS)
            .ok_or(MailboxError::InvalidMetadata)?;
        conn.execute_cached("UPDATE prx_mailbox_outbox SET state=3,expires_at=?1,envelope_meta=?2 WHERE id=?3 AND ma_scope_id=?4 AND state IN(0,1,2)",params![expiry,encode(&meta)?,id,sender.scope_id.to_string()]).map_err(storage_error)?;
    }
    Ok(())
}
