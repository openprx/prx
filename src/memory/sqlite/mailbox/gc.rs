//! Bounded per-scope retention; scope-prefix indexes serve erase and expiry.
use super::{
    SqliteMailbox,
    model::{OutboxMeta, decode},
    receipt,
    runtime::SweepStart,
    storage_error, stream,
};
use crate::memory::sqlite::statement_cache::CachedStatements as _;
use crate::messaging::DeliveryState;
use crate::messaging::mailbox::{MailboxError, MailboxResult, MailboxScope, REPLAY_SECONDS};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MailboxGc {
    pub bodies: usize,
    pub receipts: usize,
    pub outboxes: usize,
    pub parents: usize,
}

impl MailboxGc {
    /// Whether the pass removed nothing.
    pub const fn is_empty(&self) -> bool {
        self.bodies == 0 && self.receipts == 0 && self.outboxes == 0 && self.parents == 0
    }

    const fn add(&mut self, other: &Self) {
        self.bodies = self.bodies.saturating_add(other.bodies);
        self.receipts = self.receipts.saturating_add(other.receipts);
        self.outboxes = self.outboxes.saturating_add(other.outboxes);
        self.parents = self.parents.saturating_add(other.parents);
    }
}

pub(super) fn require_scope(conn: &Connection, scope: &MailboxScope) -> MailboxResult<()> {
    let exists:bool=conn.query_row_cached("SELECT EXISTS(SELECT 1 FROM agent_scopes WHERE scope_id=?1 AND workspace_id=?2 AND owner_id=?3 AND incarnation=?4 AND generation=?5)",params![scope.scope_id.to_string(),scope.workspace_id,scope.owner_id,scope.incarnation.to_string(),scope.generation],|r|r.get(0)).map_err(storage_error)?;
    if !exists {
        return Err(MailboxError::StaleIncarnation);
    }
    Ok(())
}

impl SqliteMailbox {
    /// Run the owner's retention pass inside the caller's transaction when its
    /// last committed pass is older than the interval. Returns whether it ran;
    /// the caller records it with `gc_done` once its transaction committed.
    ///
    /// `writing` is the stream the caller is about to write: the pass leaves
    /// every row of it alone, so it never deletes a row the writer is about to
    /// reference or rewrites progress the writer already loaded. Those rows
    /// go in a later pass.
    pub(super) fn gc_owner_if_due(
        &self,
        tx: &Connection,
        workspace: &str,
        owner: &str,
        now: i64,
        writing: i64,
    ) -> MailboxResult<bool> {
        if !self.memory.mailbox_runtime.gc_due(workspace, owner, now) {
            return Ok(false);
        }
        self.gc_owner_rows(tx, workspace, owner, writing)?;
        Ok(true)
    }

    /// Inside the caller's one transaction. Historical scopes are retained;
    /// enumerate them with the existing MA owner prefix and let each
    /// scope/expiry index identify eligible rows.
    fn gc_owner_rows(&self, tx: &Connection, workspace: &str, owner: &str, writing: i64) -> MailboxResult<()> {
        let mut query = tx
            .prepare_cached(
                "SELECT scope_id,incarnation,generation FROM agent_scopes WHERE workspace_id=?1 AND owner_id=?2",
            )
            .map_err(storage_error)?;
        let scopes = query
            .query_map(params![workspace, owner], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })
            .map_err(storage_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage_error)?;
        drop(query);
        for (id, inc, generation) in scopes {
            let scope = super::pin::scope_from_row(workspace.to_owned(), owner.to_owned(), id, inc, generation)?;
            self.gc_scope_rows(tx, &scope, Some(writing), RowFaults::Fail)?;
            // The first pass can drop terminal outboxes; the next can release
            // their expired parents in the same transaction.
            self.gc_scope_rows(tx, &scope, Some(writing), RowFaults::Fail)?;
        }
        Ok(())
    }

    pub fn gc_scope(&self, scope: &MailboxScope) -> MailboxResult<MailboxGc> {
        let now = self.clock.now();
        if now < 0 {
            return Err(MailboxError::InvalidMetadata);
        }
        let writer = self.memory.pool.write();
        let tx = Transaction::new_unchecked(&writer, TransactionBehavior::Immediate).map_err(storage_error)?;
        let report = self.gc_scope_rows(&tx, scope, None, RowFaults::Fail)?;
        tx.commit().map_err(storage_error)?;
        Ok(report)
    }

    /// One retention pass over `scope`, leaving the rows of stream `skip`.
    /// `faults` says what a row the pass cannot read does: fail the pass (the
    /// writer paths) or stay where it is while the pass goes on (the sweep).
    fn gc_scope_rows(
        &self,
        tx: &Connection,
        scope: &MailboxScope,
        skip: Option<i64>,
        faults: RowFaults,
    ) -> MailboxResult<MailboxGc> {
        let now = self.clock.now();
        require_scope(tx, scope)?;
        let mut report = MailboxGc::default();
        let mut query=tx.prepare_cached("SELECT id FROM prx_mailbox_receipts WHERE ma_scope_id=?1 AND expires_at<=?2 AND (state=2 OR json_extract(receipt_meta,'$.body_erased_at') IS NOT NULL) AND (?3 IS NULL OR stream_id<>?3) ORDER BY expires_at,id LIMIT 512").map_err(storage_error)?;
        let ids = query
            .query_map(params![scope.scope_id.to_string(), now, skip], |r| r.get::<_, i64>(0))
            .map_err(storage_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage_error)?;
        drop(query);
        for id in ids {
            let (bodies, receipts) = per_row(tx, faults, "prx_mailbox_receipts", id, || {
                gc_receipt(tx, scope, id, now)
            })?;
            report.bodies += bodies;
            report.receipts += receipts;
        }
        // Evaluate parents before deleting terminal outboxes in this pass.
        // A parent still referenced at the pass boundary stays until the next
        // pass; parent-first rowid allocation makes that retention harmless.
        // The scope's newest parent always stays: the table's highest rowid is
        // then never freed, so a later parent (and its outbox) never takes a
        // previously used id, however many passes run before the next publish.
        report.parents=tx.execute_cached("DELETE FROM prx_mailbox_parents WHERE id IN(SELECT p.id FROM prx_mailbox_parents p WHERE p.ma_scope_id=?1 AND p.expires_at<=?2 AND NOT EXISTS(SELECT 1 FROM prx_mailbox_outbox o WHERE o.id=p.id) AND p.id<(SELECT max(n.id) FROM prx_mailbox_parents n WHERE n.ma_scope_id=?1) AND (?3 IS NULL OR p.stream_id<>?3) ORDER BY p.expires_at,p.id LIMIT 512)",params![scope.scope_id.to_string(),now,skip]).map_err(storage_error)?;
        let mut query=tx.prepare_cached("SELECT id,message_id,envelope_meta FROM prx_mailbox_outbox WHERE ma_scope_id=?1 AND expires_at<=?2 AND state IN(2,3) AND (?3 IS NULL OR stream_id<>?3) ORDER BY expires_at,id LIMIT 512").map_err(storage_error)?;
        let outboxes = query
            .query_map(params![scope.scope_id.to_string(), now, skip], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, String>(2)?))
            })
            .map_err(storage_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage_error)?;
        drop(query);
        for (id, message_id, json) in outboxes {
            report.outboxes += per_row(tx, faults, "prx_mailbox_outbox", id, || {
                let meta: OutboxMeta = decode(&json)?;
                meta.common.validate(super::model::uuid(&message_id)?)?;
                let terminal = meta.terminal_at.ok_or(MailboxError::CorruptState)?;
                if terminal.checked_add(REPLAY_SECONDS).ok_or(MailboxError::CorruptState)? > now {
                    return Ok(0);
                }
                tx.execute_cached("DELETE FROM prx_mailbox_outbox WHERE id=?1", [id])
                    .map_err(storage_error)
            })?;
        }
        let cutoff = now.saturating_sub(REPLAY_SECONDS);
        let mut query=tx.prepare_cached("SELECT stream_id,updated_at FROM prx_mailbox_seq WHERE sender_ma_scope_id=?1 UNION SELECT stream_id,updated_at FROM prx_mailbox_seq WHERE recipient_ma_scope_id=?1").map_err(storage_error)?;
        let streams = query
            .query_map([scope.scope_id.to_string()], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(storage_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage_error)?;
        drop(query);
        // Retention never retires a stream: an idle stream keeps its consume
        // cursor, so the next message on it (after any pause) continues it and
        // a late seq at or below the cursor is still refused. Only expired
        // holes at or below the cursor are dropped.
        for (id, updated_at) in streams.into_iter().filter(|(id, _)| Some(*id) != skip) {
            per_row(tx, faults, "prx_mailbox_seq", id, || {
                let mut saved = stream::load(tx, id)?;
                saved
                    .progress
                    .seq_skipped
                    .retain(|hole| hole.seq > saved.progress.consume_cursor || hole.skipped_at > cutoff);
                stream::save_progress(tx, &saved, updated_at)
            })?;
        }
        Ok(report)
    }

    /// The retention pass for scopes nobody is writing, run off the daemon
    /// tick. A writer's own pass leaves the stream it writes alone, so an
    /// owner whose traffic all goes over one stream is collected only here.
    ///
    /// The rule is the writers' one: only rows already expired go. Each tick
    /// visits at most [`SWEEP_SCOPES_PER_TICK`] scopes, each in its own short
    /// writer transaction of two passes of at most 512 receipts, 512 parents
    /// and 512 outboxes each plus the scope's stream progress, so the writer lock is never
    /// held for the whole store. A scope with a live lease (an execution or a
    /// cached input) is left for a later sweep. A row the pass cannot read
    /// stays and is logged; a scope that fails is logged and the sweep goes
    /// on. A full cycle runs at most once per retention interval; a store
    /// with more scopes continues on the next tick.
    pub fn sweep_idle_scopes(&self) -> MailboxResult<MailboxGc> {
        let now = self.clock.now();
        if now < 0 {
            return Err(MailboxError::InvalidMetadata);
        }
        let runtime = &self.memory.mailbox_runtime;
        let after = match runtime.sweep_start(now) {
            SweepStart::NotDue => return Ok(MailboxGc::default()),
            SweepStart::NewCycle => None,
            SweepStart::After(cursor) => Some(cursor),
        };
        let listed = self.idle_sweep_batch(after.as_deref());
        let (report, next) = match listed {
            Ok(scopes) => {
                let next = if scopes.len() >= SWEEP_SCOPES_PER_TICK {
                    scopes.last().map(|(id, ..)| id.clone())
                } else {
                    None
                };
                (self.sweep_scopes(scopes), next)
            }
            Err(error) => {
                runtime.sweep_finish(None);
                return Err(error);
            }
        };
        runtime.sweep_finish(next);
        Ok(report)
    }

    fn idle_sweep_batch(&self, after: Option<&str>) -> MailboxResult<Vec<(String, String, String, String, i64)>> {
        let writer = self.memory.pool.write();
        let mut query = writer
            .prepare_cached("SELECT scope_id,workspace_id,owner_id,incarnation,generation FROM agent_scopes WHERE scope_id>?1 ORDER BY scope_id LIMIT ?2")
            .map_err(storage_error)?;
        let limit = i64::try_from(SWEEP_SCOPES_PER_TICK).map_err(|_| MailboxError::InvalidMetadata)?;
        query
            .query_map(params![after.unwrap_or_default(), limit], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(storage_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage_error)
    }

    fn sweep_scopes(&self, scopes: Vec<(String, String, String, String, i64)>) -> MailboxGc {
        let mut total = MailboxGc::default();
        for (id, workspace, owner, incarnation, generation) in scopes {
            let scope = match super::pin::scope_from_row(workspace, owner, id, incarnation, generation) {
                Ok(scope) => scope,
                Err(error) => {
                    tracing::warn!(error = %crate::agent::diagnostics::error_class(&error), "mailbox retention sweep skipped a scope it cannot read");
                    continue;
                }
            };
            if self.memory.mailbox_runtime.has_scope_leases(scope.scope_id) {
                continue;
            }
            match self.gc_idle_scope(&scope) {
                Ok(report) => total.add(&report),
                Err(error) => {
                    tracing::warn!(error = %crate::agent::diagnostics::error_class(&error), "mailbox retention sweep left a scope for a later pass");
                }
            }
        }
        total
    }

    fn gc_idle_scope(&self, scope: &MailboxScope) -> MailboxResult<MailboxGc> {
        let writer = self.memory.pool.write();
        let tx = Transaction::new_unchecked(&writer, TransactionBehavior::Immediate).map_err(storage_error)?;
        let mut report = self.gc_scope_rows(&tx, scope, None, RowFaults::Skip)?;
        // The first pass can drop terminal outboxes; the second can release
        // their expired parents in the same transaction.
        report.add(&self.gc_scope_rows(&tx, scope, None, RowFaults::Skip)?);
        tx.commit().map_err(storage_error)?;
        Ok(report)
    }
}

/// Most scopes one daemon-tick sweep visits.
pub const SWEEP_SCOPES_PER_TICK: usize = 64;

/// What a retention pass does with a row it cannot read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowFaults {
    /// Fail the pass: the writer paths keep their behaviour.
    Fail,
    /// Undo that row's changes, log it and go on with the next row.
    Skip,
}

/// Run one row's retention under `faults`. In skip mode the row's work runs
/// inside a savepoint, so a failure halfway through leaves the row whole.
fn per_row<T: Default>(
    tx: &Connection,
    faults: RowFaults,
    table: &'static str,
    row: i64,
    work: impl FnOnce() -> MailboxResult<T>,
) -> MailboxResult<T> {
    if faults == RowFaults::Fail {
        return work();
    }
    tx.execute_batch("SAVEPOINT mailbox_gc_row").map_err(storage_error)?;
    match work() {
        Ok(value) => {
            tx.execute_batch("RELEASE mailbox_gc_row").map_err(storage_error)?;
            Ok(value)
        }
        Err(error) => {
            tx.execute_batch("ROLLBACK TO mailbox_gc_row; RELEASE mailbox_gc_row")
                .map_err(storage_error)?;
            tracing::warn!(table, row, error = %crate::agent::diagnostics::error_class(&error), "mailbox retention left a row it cannot read");
            Ok(T::default())
        }
    }
}

/// One expired receipt and its body. Returns the bodies and receipts removed.
fn gc_receipt(tx: &Connection, scope: &MailboxScope, id: i64, now: i64) -> MailboxResult<(usize, usize)> {
    let saved = receipt::load(tx, id)?;
    if saved.scope != *scope {
        return Err(MailboxError::CorruptState);
    }
    if saved.expires_at > now {
        return Ok((0, 0));
    }
    let has_body: bool = tx
        .query_row_cached(
            "SELECT EXISTS(SELECT 1 FROM prx_mailbox_messages WHERE id=?1)",
            [id],
            |r| r.get(0),
        )
        .map_err(storage_error)?;
    let mut bodies = 0;
    if has_body {
        if saved.state != DeliveryState::Consumed {
            return Ok((0, 0));
        }
        let consumed = saved.meta.consumed_at.ok_or(MailboxError::CorruptState)?;
        if consumed.checked_add(REPLAY_SECONDS).ok_or(MailboxError::CorruptState)? > now {
            return Ok((0, 0));
        }
        // Body before receipt is a lifetime invariant, not a cascade.
        let count = tx
            .execute_cached(
                "DELETE FROM prx_mailbox_messages WHERE id=?1 AND state=2 AND ma_scope_id=?2",
                params![id, scope.scope_id.to_string()],
            )
            .map_err(storage_error)?;
        if count != 1 {
            return Err(MailboxError::CorruptState);
        }
        bodies = count;
    } else if saved.state != DeliveryState::Consumed && saved.meta.body_erased_at.is_none() {
        return Err(MailboxError::CorruptState);
    }
    let receipts = tx
        .execute_cached("DELETE FROM prx_mailbox_receipts WHERE id=?1", [id])
        .map_err(storage_error)?;
    Ok((bodies, receipts))
}
