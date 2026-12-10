//! SQL for `rf_message_attempts` (AC-1b2a): one row per admitted attempt of
//! an rf message key, written in the transaction of the attempt's input
//! event. No expiry runs here: rows are kept at least 7 days by having no
//! deletion path but the incarnation purge (MA-01), which reaches them
//! through `ma_scope_id`. A message delete (AC-1b2b, `rf_delete.rs`) keeps
//! the rows and sets their deleted mark, so the mark lives exactly as long as
//! the idempotency record. Growth is one small row per rf message attempt.

use crate::memory::MessageEvent;
use crate::memory::rf_messages::{
    RfAdmission, RfAdmissionRefused, RfAttempt, RfAttemptLookup, RfHistoryIds, RfRun, RfRunReadback, run_terminal,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

const INTERRUPTED: i64 = 1;
// Startup publishes the interrupted outcome without spending the key's
// restart opportunity. Admission changes this to INTERRUPTED atomically.
pub(super) const RESTART_INTERRUPTED: i64 = 2;

/// Idempotent DDL. Called from schema init.
pub(super) fn init_schema(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS rf_message_attempts (
            workspace_id TEXT NOT NULL,
            owner_id TEXT NOT NULL,
            session_key TEXT NOT NULL,
            agent_key TEXT NOT NULL,
            incarnation TEXT NOT NULL,
            client_message_id TEXT NOT NULL,
            attempt INTEGER NOT NULL CHECK (attempt >= 1),
            request_hash TEXT NOT NULL,
            run_id TEXT,
            job_id TEXT,
            message_event_id TEXT NOT NULL,
            lifetime TEXT,
            interrupted INTEGER NOT NULL DEFAULT 0 CHECK (interrupted IN (0, 1, 2)),
            ma_scope_id TEXT REFERENCES agent_scopes(scope_id),
            created_at TEXT NOT NULL,
            PRIMARY KEY (workspace_id, owner_id, session_key, agent_key, incarnation, client_message_id, attempt),
            CHECK ((run_id IS NULL) = (job_id IS NULL))
        ) STRICT;
        CREATE UNIQUE INDEX IF NOT EXISTS idx_rf_message_attempts_run
            ON rf_message_attempts(workspace_id, run_id) WHERE run_id IS NOT NULL;
        CREATE UNIQUE INDEX IF NOT EXISTS idx_rf_message_attempts_job
            ON rf_message_attempts(workspace_id, job_id) WHERE job_id IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_rf_message_attempts_message_event
            ON rf_message_attempts(workspace_id, message_event_id);",
    )?;
    Ok(())
}

/// Whether the run has a terminal row: its `turn.finalized` or its
/// `turn.admission.failed` event.
pub(super) fn has_terminal(
    conn: &Connection,
    workspace_id: &str,
    owner_id: &str,
    run_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM message_events
             WHERE workspace_id = ?1 AND owner_id = ?2 AND idempotency_key IN (?3, ?4))",
        params![
            workspace_id,
            owner_id,
            format!("turn:{run_id}:final"),
            format!("turn:{run_id}:admission-failed")
        ],
        |row| row.get(0),
    )
}

/// Mark the run `interrupted` while it has no terminal row; `false` when it
/// has one (or no attempt holds the run).
fn interrupt(
    conn: &Connection,
    workspace_id: &str,
    owner_id: &str,
    run_id: &str,
    restartable: bool,
) -> anyhow::Result<bool> {
    if has_terminal(conn, workspace_id, owner_id, run_id)? {
        return Ok(false);
    }
    let changed = conn.execute(
        "UPDATE rf_message_attempts SET interrupted = ?4
         WHERE workspace_id = ?1 AND owner_id = ?2 AND run_id = ?3
           AND (interrupted=0 OR (interrupted=?5 AND ?4=?6))",
        params![
            workspace_id,
            owner_id,
            run_id,
            if restartable { RESTART_INTERRUPTED } else { INTERRUPTED },
            RESTART_INTERRUPTED,
            INTERRUPTED
        ],
    )?;
    if changed == 1 {
        super::sync_journal::interrupted(conn, workspace_id, owner_id, run_id)?;
    }
    // A settled interruption is terminal too: a stale resend must not
    // admit another attempt after a cancel or another admission won.
    Ok(changed == 1)
}

/// Write the attempt row inside the input's append transaction, after the
/// input event row. A refusal is returned as an error, so the caller's
/// transaction rolls back and the input event is not written either.
pub(super) fn admit(
    tx: &Connection,
    admission: &RfAdmission,
    event: &MessageEvent,
    inserted: bool,
    lifetime: Option<&str>,
) -> anyhow::Result<()> {
    let key = &admission.key;
    anyhow::ensure!(
        inserted && event.workspace_id == key.workspace_id && event.owner_id.as_deref() == Some(key.owner_id.as_str()),
        "an admitted rf input must be a new event of the key's workspace and owner"
    );
    if let Some(previous) = admission.interrupts.as_deref()
        && !interrupt(tx, &key.workspace_id, &key.owner_id, previous, false)?
    {
        return Err(RfAdmissionRefused::Stale.into());
    }
    // A message deleted while this attempt was being admitted keeps its key
    // spent (AC-1b2b): the caller's lookup then answers `message_deleted`.
    let deleted: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM rf_message_attempts
             WHERE workspace_id = ?1 AND owner_id = ?2 AND session_key = ?3 AND agent_key = ?4
               AND incarnation = ?5 AND client_message_id = ?6 AND deleted_at IS NOT NULL)",
        params![
            key.workspace_id,
            key.owner_id,
            key.session_key,
            key.agent_key,
            key.incarnation,
            key.client_message_id
        ],
        |row| row.get(0),
    )?;
    if deleted {
        return Err(RfAdmissionRefused::Stale.into());
    }
    let scope: Option<String> = tx.query_row(
        "SELECT ma_scope_id FROM message_events WHERE event_id = ?1",
        params![event.event_id],
        |row| row.get(0),
    )?;
    let written = tx.execute(
        "INSERT INTO rf_message_attempts (
            workspace_id, owner_id, session_key, agent_key, incarnation, client_message_id, attempt,
            request_hash, run_id, job_id, message_event_id, lifetime, ma_scope_id, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT DO NOTHING",
        params![
            key.workspace_id,
            key.owner_id,
            key.session_key,
            key.agent_key,
            key.incarnation,
            key.client_message_id,
            admission.attempt,
            admission.request_hash,
            admission.run.as_ref().map(|run| run.run_id.as_str()),
            admission.run.as_ref().map(|run| run.job_id.as_str()),
            event.event_id,
            lifetime,
            scope,
            chrono::Utc::now().to_rfc3339(),
        ],
    )?;
    if written == 0 {
        return Err(RfAdmissionRefused::Taken.into());
    }
    super::sync_journal::admission(tx, admission, event)?;
    Ok(())
}

/// The attempt columns, then the payloads of the run's two terminal rows.
macro_rules! attempt_select {
    ($condition:literal) => {
        concat!(
            "SELECT a.owner_id, a.session_key, a.agent_key, a.attempt, a.request_hash, a.run_id, a.job_id,
                    a.message_event_id, a.lifetime, a.interrupted,
                    a.deleted_at IS NOT NULL, a.reply_deleted_at IS NOT NULL,
                    (SELECT e.raw_payload_json FROM message_events e WHERE e.workspace_id = a.workspace_id
                        AND e.owner_id = a.owner_id AND e.idempotency_key = 'turn:' || a.run_id || ':final'),
                    (SELECT e.raw_payload_json FROM message_events e WHERE e.workspace_id = a.workspace_id
                        AND e.owner_id = a.owner_id AND e.idempotency_key = 'turn:' || a.run_id || ':admission-failed')
             FROM rf_message_attempts a WHERE a.workspace_id = ?1 AND ",
            $condition,
            " ORDER BY a.attempt DESC LIMIT 1"
        )
    };
}

type AttemptRow = (
    RfAttempt,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
);

fn attempt_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AttemptRow> {
    Ok((
        RfAttempt {
            owner_id: row.get(0)?,
            session_key: row.get(1)?,
            agent_key: row.get(2)?,
            attempt: row.get(3)?,
            request_hash: row.get(4)?,
            run: None,
            message_event_id: row.get(7)?,
            lifetime: row.get(8)?,
            terminal: None,
            restartable: false,
            deleted: row.get(10)?,
            reply_deleted: row.get(11)?,
        },
        row.get(5)?,
        row.get(6)?,
        row.get(12)?,
        row.get(13)?,
        row.get(9)?,
    ))
}

/// Read one attempt and its run's terminal in one statement.
pub(super) fn read(
    conn: &Connection,
    workspace_id: &str,
    lookup: &RfAttemptLookup,
) -> anyhow::Result<Option<RfAttempt>> {
    let row = match lookup {
        RfAttemptLookup::Latest(key) => conn
            .query_row(
                attempt_select!(
                    "a.owner_id = ?2 AND a.session_key = ?3 AND a.agent_key = ?4 AND a.incarnation = ?5
                     AND a.client_message_id = ?6"
                ),
                params![
                    workspace_id,
                    key.owner_id,
                    key.session_key,
                    key.agent_key,
                    key.incarnation,
                    key.client_message_id
                ],
                attempt_row,
            )
            .optional()?,
        RfAttemptLookup::Run {
            owner_id,
            session_key,
            run_id,
        } => conn
            .query_row(
                attempt_select!("a.owner_id = ?2 AND a.session_key = ?3 AND a.run_id = ?4"),
                params![workspace_id, owner_id, session_key, run_id],
                attempt_row,
            )
            .optional()?,
        RfAttemptLookup::Job(job_id) => conn
            .query_row(
                attempt_select!("a.job_id = ?2"),
                params![workspace_id, job_id],
                attempt_row,
            )
            .optional()?,
    };
    let Some((mut attempt, run_id, job_id, final_payload, admission_failure, interrupted)) = row else {
        return Ok(None);
    };
    attempt.run = match (run_id, job_id) {
        (Some(run_id), Some(job_id)) => Some(RfRun { run_id, job_id }),
        (None, None) => None,
        _ => anyhow::bail!("an rf attempt row holds a run without its job"),
    };
    if attempt.run.is_some() {
        attempt.terminal = run_terminal(final_payload.as_deref(), admission_failure.as_deref(), interrupted != 0)?;
        attempt.restartable =
            interrupted == RESTART_INTERRUPTED && final_payload.is_none() && admission_failure.is_none();
    }
    Ok(Some(attempt))
}

/// The run readback (`run_readback_v1`) of one attempt's run, in one
/// statement on durable rows only. The attempt row is found by its owner,
/// session and run (unique index `idx_rf_message_attempts_run`), so a run of
/// another session or another owner is `None` like an unknown one. The
/// reply is the history row the run's `turn:{run}:final` names
/// (`assistant_event_id`) in the attempt's session; it is served only while
/// neither delete mark is set and that row is not a tombstone, the same
/// `conversation_turns.deleted_at` filter the history listing applies. An
/// rf approval of the run waits while it has fewer `rf-decision:` rows than
/// `approval.call.pending` rows carrying an rf record; the unary `+` keeps
/// both counts on the run index (`idx_message_events_retention_run`) instead
/// of an owner or type index that spans every run.
pub(super) fn readback(
    conn: &Connection,
    workspace_id: &str,
    owner_id: &str,
    session_key: &str,
    run_id: &str,
) -> anyhow::Result<Option<RfRunReadback>> {
    type Row = (
        String,
        String,
        i64,
        i64,
        bool,
        Option<String>,
        Option<String>,
        Option<String>,
        bool,
        i64,
        i64,
    );
    let row: Option<Row> = conn
        .query_row(
            "SELECT a.agent_key, a.client_message_id, a.attempt, a.interrupted,
                    a.deleted_at IS NOT NULL OR a.reply_deleted_at IS NOT NULL,
                    f.raw_payload_json,
                    (SELECT x.raw_payload_json FROM message_events x WHERE x.workspace_id = a.workspace_id
                        AND x.owner_id = a.owner_id AND x.idempotency_key = 'turn:' || a.run_id || ':admission-failed'),
                    c.content, c.deleted_at IS NOT NULL,
                    (SELECT COUNT(*) FROM message_events p WHERE p.workspace_id = a.workspace_id
                        AND p.run_id = a.run_id AND +p.owner_id = a.owner_id AND +p.event_type = 'approval.call.pending'
                        AND (CASE WHEN json_valid(p.raw_payload_json)
                            THEN json_extract(p.raw_payload_json, '$.record.rf') END) IS NOT NULL),
                    (SELECT COUNT(*) FROM message_events d WHERE d.workspace_id = a.workspace_id
                        AND d.run_id = a.run_id AND +d.owner_id = a.owner_id AND +d.event_type = 'tool.approval.resolved'
                        AND d.idempotency_key LIKE 'rf-decision:%')
             FROM rf_message_attempts a
             LEFT JOIN message_events f ON f.workspace_id = a.workspace_id AND f.owner_id = a.owner_id
                 AND f.idempotency_key = 'turn:' || a.run_id || ':final'
             LEFT JOIN conversation_turns c ON c.message_event_id = (CASE WHEN json_valid(f.raw_payload_json)
                     THEN json_extract(f.raw_payload_json, '$.assistant_event_id') END)
                 AND c.session_key = a.session_key AND c.role = 'assistant'
             WHERE a.workspace_id = ?1 AND a.owner_id = ?2 AND a.session_key = ?3 AND a.run_id = ?4
             LIMIT 1",
            params![workspace_id, owner_id, session_key, run_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                ))
            },
        )
        .optional()?;
    let Some((
        agent_key,
        client_message_id,
        attempt,
        interrupted,
        marked,
        final_payload,
        admission_failure,
        reply,
        reply_tombstoned,
        pending,
        decided,
    )) = row
    else {
        return Ok(None);
    };
    let terminal = run_terminal(final_payload.as_deref(), admission_failure.as_deref(), interrupted != 0)?;
    let deleted = marked || reply_tombstoned;
    Ok(Some(RfRunReadback {
        agent_key,
        client_message_id,
        attempt,
        terminal,
        awaiting_approval: terminal.is_none() && pending > decided,
        deleted,
        reply: reply.filter(|_| !deleted),
    }))
}

/// The ids of a page of history rows (`event_ids`, a JSON array of message
/// event ids) in one query: each event by its unique `event_id`, its attempt
/// by `idx_rf_message_attempts_message_event` (the unary `+` keeps the
/// owner index, which spans every event of the owner, out of the plan).
/// Only this owner's events of this workspace answer; an event with neither
/// id is left out.
pub(super) fn history_ids(
    conn: &Connection,
    workspace_id: &str,
    owner_id: &str,
    event_ids: &str,
) -> anyhow::Result<std::collections::HashMap<String, RfHistoryIds>> {
    let mut statement = conn.prepare(
        "SELECT e.event_id, a.client_message_id, e.run_id
         FROM message_events e
         LEFT JOIN rf_message_attempts a ON a.workspace_id = e.workspace_id AND a.owner_id = e.owner_id
             AND a.message_event_id = e.event_id
         WHERE e.event_id IN (SELECT value FROM json_each(?3))
           AND +e.workspace_id = ?1 AND +e.owner_id = ?2
           AND (a.client_message_id IS NOT NULL OR e.run_id IS NOT NULL)",
    )?;
    let rows = statement.query_map(params![workspace_id, owner_id, event_ids], |row| {
        Ok((
            row.get::<_, String>(0)?,
            RfHistoryIds {
                client_message_id: row.get(1)?,
                run_id: row.get(2)?,
            },
        ))
    })?;
    let mut ids = std::collections::HashMap::new();
    for row in rows {
        let (event_id, found) = row?;
        ids.insert(event_id, found);
    }
    Ok(ids)
}

/// [`interrupt`] in its own IMMEDIATE transaction.
pub(super) fn interrupt_run(
    conn: &Connection,
    workspace_id: &str,
    owner_id: &str,
    run_id: &str,
    restartable: bool,
) -> anyhow::Result<bool> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let marked = interrupt(&tx, workspace_id, owner_id, run_id, restartable)?;
    tx.commit()?;
    Ok(marked)
}
