//! Lazy recovery authority, owned by the SQLite writer transaction.
use super::{SqliteMemory, recovery_keys::KeyDirectory};
use crate::memory::ingress_recovery::{IngressAttestation, IngressAttestationError, IngressCapsule, PendingFacts};
use crate::memory::recovery_authority::{
    RecoveryChain, RecoveryEvidence, RecoveryFactsTooLarge, RecoveryKeyUnavailable, RecoveryMacDomain,
    RecoveryPublication, RecoveryReceipt, RecoveryRepository, RecoveryTag,
};
use crate::memory::traits::{MessageEvent, MessageEventInput};
use anyhow::Context;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, types::ValueRef};
use serde::{Deserialize, Serialize};

/// Number of stripes in the fixed per-key gate set.
pub(in crate::memory::sqlite) const RECOVERY_KEY_GATES: usize = 16;

/// Stripe for a key id. Equal ids always share a stripe, so per-id serialization
/// holds; distinct ids may share one, which only adds harmless waiting.
fn recovery_key_gate_index(id: &str) -> usize {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    // The remainder is below RECOVERY_KEY_GATES, so the cast cannot truncate.
    (hasher.finish() % RECOVERY_KEY_GATES as u64) as usize
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct RecoveryKeyLoadSite {
    pub entry: std::thread::ThreadId,
    pub exit: std::thread::ThreadId,
}

#[cfg(test)]
pub(crate) type RecoveryKeyLoadProbe = std::sync::Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
struct RecoveryKeyLoadGuard {
    sites: std::sync::Arc<parking_lot::Mutex<Vec<RecoveryKeyLoadSite>>>,
    entry: std::thread::ThreadId,
}

#[cfg(test)]
impl Drop for RecoveryKeyLoadGuard {
    fn drop(&mut self) {
        self.sites.lock().push(RecoveryKeyLoadSite {
            entry: self.entry,
            exit: std::thread::current().id(),
        });
    }
}

pub(in crate::memory::sqlite) const MAX_SERIALIZED_FACTS: usize =
    crate::memory::recovery_authority::MAX_SERIALIZED_RECOVERY_FACTS;
// Six identity/event-id strings of at most 1024 bytes expand by at most 6x.
// 40 KiB covers those strings, two 32-byte JSON digests, and structural keys.
// Each byte field expands by at most 4x; reserve equal pending/completion budgets.
const MAX_FACTS: usize = (MAX_SERIALIZED_FACTS - 40 * 1024) / 8;
/// Bound of one E3 evidence record: every persisted column of an event, each
/// framed with 9 bytes. The event-budget columns are at most
/// `MAX_RECOVERY_EVENT_BYTES` (checked at append); the reserve covers the
/// framing and the few system columns outside that budget (row id, scope id),
/// for up to 64 columns of at most `MAX_ID_BYTES` each.
const MAX_RECORD: usize = crate::memory::ingress_recovery::MAX_RECOVERY_EVENT_BYTES
    + 64 * (9 + crate::memory::ingress_recovery::MAX_ID_BYTES);

/// Key material could not be loaded or trusted. Only this class is memoized
/// per handle; schema and database failures stay retryable.
fn key_unavailable(error: anyhow::Error) -> anyhow::Error {
    anyhow::Error::new(RecoveryKeyUnavailable(format!("{error:#}")))
}

pub(in crate::memory::sqlite) fn schema(conn: &Connection) -> anyhow::Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='recovery_authority' AND type='table')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        conn.execute_batch(&format!(
            "CREATE TABLE recovery_authority (
            singleton INTEGER PRIMARY KEY CHECK(singleton=1),
            version INTEGER NOT NULL CHECK(version=1), backend_namespace TEXT NOT NULL,
            active_key_id TEXT NOT NULL
        );
        CREATE TABLE recovery_attestations (
            workspace_id TEXT NOT NULL, owner_id TEXT NOT NULL, source TEXT NOT NULL, run_id TEXT NOT NULL,
            input_event_id TEXT REFERENCES message_events(event_id) ON DELETE CASCADE,
            terminal_event_id TEXT REFERENCES message_events(event_id) ON DELETE CASCADE,
            version INTEGER NOT NULL CHECK(version=1), key_id TEXT NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('pending','settled')),
            facts BLOB NOT NULL CHECK(length(facts)<={MAX_SERIALIZED_FACTS}), mac BLOB NOT NULL CHECK(length(mac)=32),
            PRIMARY KEY(workspace_id,owner_id,source,run_id),
            CHECK((state='pending' AND input_event_id IS NOT NULL AND terminal_event_id IS NULL)
                  OR (state='settled' AND terminal_event_id IS NOT NULL)),
            UNIQUE(workspace_id,owner_id,source,input_event_id),
            UNIQUE(workspace_id,owner_id,source,terminal_event_id)
        );
        CREATE TRIGGER recovery_settled_immutable BEFORE UPDATE ON recovery_attestations
        WHEN OLD.state='settled' OR NEW.state<>'settled'
             OR OLD.workspace_id IS NOT NEW.workspace_id OR OLD.owner_id IS NOT NEW.owner_id
             OR OLD.source IS NOT NEW.source OR OLD.run_id IS NOT NEW.run_id
             OR OLD.input_event_id IS NOT NEW.input_event_id
        BEGIN SELECT RAISE(ABORT,'immutable recovery receipt'); END;"
        ))?;
    }
    super::agent_registry::add_scope_column(conn, "recovery_attestations")?;
    super::erasure_pool::install_table_triggers(conn, "recovery_attestations")?;
    transport_schema(conn)?;
    super::recovery_outbox::schema(conn)
}

/// AUTH-02-1b tables, added lazily in the writer transaction so a database
/// that already holds AUTH-01 state migrates in place. The tombstone table has
/// no foreign key and is not erasure-indexed: it must outlive the erased input,
/// and it holds only the keyed digest of the stable key, never content.
fn transport_schema(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS recovery_transport_index (
            workspace_id TEXT NOT NULL, owner_id TEXT NOT NULL, source TEXT NOT NULL, run_id TEXT NOT NULL,
            transport_digest BLOB NOT NULL CHECK(length(transport_digest)=32),
            input_key_digest BLOB NOT NULL CHECK(length(input_key_digest)=32),
            key_id TEXT NOT NULL,
            PRIMARY KEY(workspace_id,owner_id,source,run_id),
            FOREIGN KEY(workspace_id,owner_id,source,run_id) REFERENCES recovery_attestations ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS recovery_tombstones (
            workspace_id TEXT NOT NULL, owner_id TEXT NOT NULL, source TEXT NOT NULL,
            input_key_digest BLOB NOT NULL CHECK(length(input_key_digest)=32),
            key_id TEXT NOT NULL,
            UNIQUE(workspace_id,owner_id,source,input_key_digest)
        );
        CREATE TRIGGER IF NOT EXISTS recovery_transport_tombstone AFTER DELETE ON recovery_transport_index
        BEGIN
            INSERT OR IGNORE INTO recovery_tombstones(workspace_id,owner_id,source,input_key_digest,key_id)
            VALUES(OLD.workspace_id,OLD.owner_id,OLD.source,OLD.input_key_digest,OLD.key_id);
        END;",
    )?;
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
struct BoundEvent {
    id: String,
    digest: Vec<u8>,
}
#[derive(Clone, Serialize, Deserialize)]
struct BoundFacts {
    chain: RecoveryChain,
    input: Option<BoundEvent>,
    terminal: Option<BoundEvent>,
    pending: Vec<u8>,
    completion: Vec<u8>,
}

fn validate_chain(chain: &RecoveryChain) -> anyhow::Result<()> {
    for field in [&chain.workspace_id, &chain.owner_id, &chain.source, &chain.run_id] {
        anyhow::ensure!(!field.is_empty() && field.len() <= 1024, "invalid recovery identity");
    }
    Ok(())
}

/// Encode every persisted column (including raw source/capsule bytes), with
/// explicit type/length framing. No lossy MessageEvent normalization is used.
pub(in crate::memory::sqlite) fn event(
    conn: &Connection,
    chain: &RecoveryChain,
    id: &str,
) -> anyhow::Result<RecoveryEvidence> {
    validate_chain(chain)?;
    anyhow::ensure!(!id.is_empty() && id.len() <= 1024, "invalid recovery event id");
    let record = conn.query_row("SELECT * FROM message_events WHERE event_id=?1 AND workspace_id=?2 AND owner_id=?3 AND source=?4 AND run_id=?5", params![id,chain.workspace_id,chain.owner_id,chain.source,chain.run_id], |row| {
        let mut record = Vec::new();
        for index in 0..row.as_ref().column_count() {
            let value = row.get_ref(index)?;
            // An unstamped scope column is absent from digests bound before the column existed.
            if matches!(value, ValueRef::Null) && row.as_ref().column_name(index)? == "ma_scope_id" { continue; }
            if !push_column(&mut record, value) {
                return Err(rusqlite::Error::InvalidQuery);
            }
        }
        Ok(record)
    })?;
    Ok(RecoveryEvidence {
        event_id: id.to_owned(),
        record,
    })
}

/// E3: append one column as `u8 tag ‖ u64be len ‖ bytes` (tags 0 NULL,
/// 1 INTEGER BE, 2 REAL bits BE, 3 TEXT, 4 BLOB). False when the record would
/// exceed its bound.
pub(in crate::memory::sqlite) fn push_column(record: &mut Vec<u8>, value: ValueRef<'_>) -> bool {
    let (tag, bytes): (u8, std::borrow::Cow<'_, [u8]>) = match value {
        ValueRef::Null => (0, std::borrow::Cow::Borrowed(&[])),
        ValueRef::Integer(value) => (1, std::borrow::Cow::Owned(value.to_be_bytes().to_vec())),
        ValueRef::Real(value) => (2, std::borrow::Cow::Owned(value.to_bits().to_be_bytes().to_vec())),
        ValueRef::Text(value) => (3, std::borrow::Cow::Borrowed(value)),
        ValueRef::Blob(value) => (4, std::borrow::Cow::Borrowed(value)),
    };
    if bytes.len() > MAX_RECORD || record.len().saturating_add(bytes.len()).saturating_add(9) > MAX_RECORD {
        return false;
    }
    record.push(tag);
    record.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    record.extend_from_slice(&bytes);
    true
}

/// E4: the event digest over an E3 record.
pub(in crate::memory::sqlite) fn event_digest(key: &ring::hmac::Key, record: &[u8]) -> Vec<u8> {
    domain_mac(key, b"prx.recovery.event.v1", record)
}

pub(in crate::memory::sqlite) fn framed(domain: &[u8], bytes: &[u8]) -> Vec<u8> {
    let mut framed = Vec::with_capacity(16 + domain.len() + bytes.len());
    framed.extend_from_slice(&(domain.len() as u64).to_be_bytes());
    framed.extend_from_slice(domain);
    framed.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    framed.extend_from_slice(bytes);
    framed
}
/// HMAC of the [`framed`] encoding of `domain` and `bytes`, fed in pieces so a large input is
/// never copied into one framed buffer. The tag equals the one-buffer form.
fn framed_tag(key: &ring::hmac::Key, domain: &[u8], bytes: &[u8]) -> ring::hmac::Tag {
    let mut context = ring::hmac::Context::with_key(key);
    context.update(&(domain.len() as u64).to_be_bytes());
    context.update(domain);
    context.update(&(bytes.len() as u64).to_be_bytes());
    context.update(bytes);
    context.sign()
}
fn domain_mac(key: &ring::hmac::Key, domain: &[u8], bytes: &[u8]) -> Vec<u8> {
    ring::hmac::sign(key, &framed(domain, bytes)).as_ref().to_vec()
}
fn bind(
    conn: &Connection,
    chain: &RecoveryChain,
    evidence: &RecoveryEvidence,
    key: &ring::hmac::Key,
) -> anyhow::Result<BoundEvent> {
    anyhow::ensure!(
        evidence.record.len() <= MAX_RECORD && event(conn, chain, &evidence.event_id)? == *evidence,
        "recovery event changed"
    );
    Ok(BoundEvent {
        id: evidence.event_id.clone(),
        digest: event_digest(key, &evidence.record),
    })
}
fn receipt_bytes(receipt: &RecoveryReceipt) -> anyhow::Result<Vec<u8>> {
    Ok(serde_json::to_vec(&(
        receipt.version,
        &receipt.backend_namespace,
        &receipt.key_id,
        &receipt.state,
        &receipt.facts,
    ))?)
}
fn receipt_domain(state: &str) -> anyhow::Result<&'static [u8]> {
    match state {
        "pending" => Ok(b"prx.recovery.pending.v1"),
        "settled" => Ok(b"prx.recovery.settled.v1"),
        _ => anyhow::bail!("invalid recovery state"),
    }
}
pub(in crate::memory::sqlite) fn sign(receipt: &mut RecoveryReceipt, key: &ring::hmac::Key) -> anyhow::Result<()> {
    receipt.mac = domain_mac(key, receipt_domain(&receipt.state)?, &receipt_bytes(receipt)?);
    Ok(())
}
pub(in crate::memory::sqlite) fn active(conn: &Connection) -> anyhow::Result<(String, String)> {
    let (version, namespace, id): (i64, String, String) = conn.query_row(
        "SELECT version,backend_namespace,active_key_id FROM recovery_authority WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    anyhow::ensure!(
        version == 1 && uuid::Uuid::parse_str(&namespace)?.to_string() == namespace,
        "invalid recovery authority"
    );
    Ok((namespace, id))
}
fn stored(conn: &Connection, chain: &RecoveryChain) -> anyhow::Result<Option<RecoveryReceipt>> {
    validate_chain(chain)?;
    let namespace = active(conn)?.0;
    Ok(conn.query_row("SELECT version,key_id,state,facts,mac FROM recovery_attestations WHERE workspace_id=?1 AND owner_id=?2 AND source=?3 AND run_id=?4", params![chain.workspace_id,chain.owner_id,chain.source,chain.run_id], |r| Ok(RecoveryReceipt { version:r.get(0)?,backend_namespace:namespace,key_id:r.get(1)?,state:r.get(2)?,facts:r.get(3)?,mac:r.get(4)? })).optional()?)
}
fn verify(
    conn: &Connection,
    directory: &KeyDirectory,
    chain: &RecoveryChain,
    receipt: &RecoveryReceipt,
) -> anyhow::Result<BoundFacts> {
    anyhow::ensure!(
        receipt.version == 1 && receipt.facts.len() <= MAX_SERIALIZED_FACTS,
        "invalid recovery receipt"
    );
    let key = directory.load(&receipt.key_id)?;
    // ring verifies the domain-framed receipt in constant time.
    let domain = receipt_domain(&receipt.state)?;
    let bytes = receipt_bytes(receipt)?;
    ring::hmac::verify(&key, &framed(domain, &bytes), &receipt.mac)
        .map_err(|_| anyhow::anyhow!("invalid recovery authentication"))?;
    let facts: BoundFacts = serde_json::from_slice(&receipt.facts)?;
    anyhow::ensure!(
        facts.chain == *chain
            && ((receipt.state == "pending" && facts.input.is_some() && facts.terminal.is_none())
                || (receipt.state == "settled" && facts.terminal.is_some())),
        "recovery scope or state mismatch"
    );
    let references: (Option<String>, Option<String>) = conn.query_row(
        "SELECT input_event_id,terminal_event_id FROM recovery_attestations WHERE workspace_id=?1 AND owner_id=?2 AND source=?3 AND run_id=?4",
        params![chain.workspace_id,chain.owner_id,chain.source,chain.run_id], |r| Ok((r.get(0)?,r.get(1)?)))?;
    anyhow::ensure!(
        references.0.as_deref() == facts.input.as_ref().map(|e| e.id.as_str())
            && references.1.as_deref() == facts.terminal.as_ref().map(|e| e.id.as_str()),
        "recovery reference mismatch"
    );
    for bound in [&facts.input, &facts.terminal].into_iter().flatten() {
        let current = event(conn, chain, &bound.id)?;
        ring::hmac::verify(&key, &framed(b"prx.recovery.event.v1", &current.record), &bound.digest)
            .map_err(|_| anyhow::anyhow!("recovery evidence changed"))?;
    }
    Ok(facts)
}

/// Receipts that bind legacy events being attributed to Main, split by whether
/// they authenticate against the events' current (pre-stamp) bytes.
#[derive(Default)]
pub(super) struct MainBinding {
    pub(super) verified: Vec<RecoveryChain>,
    /// Event ids bound by a receipt that did not verify; they must stay unstamped.
    pub(super) blocked: Vec<String>,
    /// The ids of `blocked` whose receipt failed because its recovery key or the
    /// recovery authority could not be loaded (not because it did not verify).
    pub(super) key_unusable: Vec<String>,
}

/// Historical keys are load-only: this never creates a key directory or a key.
fn memory_directory(conn: &Connection) -> anyhow::Result<KeyDirectory> {
    let path = conn
        .path()
        .filter(|path| !path.is_empty())
        .context("an in-memory store has no recovery keys")?;
    KeyDirectory::open(
        std::path::Path::new(path)
            .parent()
            .context("missing memory directory")?,
        false,
    )
}

/// The caller of [`verify_main_binding`], which words its log lines.
#[derive(Clone, Copy)]
pub(super) enum BindingContext {
    /// The attribution of unmigrated events to Main.
    Migration,
    /// The one-time reseal of sealed message rows. A receipt whose key cannot
    /// be loaded rolls the chunk back and ends the pass, so it is logged once.
    Reseal,
}

/// Verify, before any mutation, every receipt binding one of `events`.
pub(super) fn verify_main_binding(
    conn: &Connection,
    events: &[String],
    context: BindingContext,
) -> anyhow::Result<MainBinding> {
    let mut out = MainBinding::default();
    let present: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='recovery_attestations' AND type='table')",
        [],
        |r| r.get(0),
    )?;
    if !present || events.is_empty() {
        return Ok(out);
    }
    let ids = serde_json::to_string(events)?;
    let rows = conn
        .prepare(
            "SELECT workspace_id,owner_id,source,run_id,input_event_id,terminal_event_id,version,key_id,state,facts,mac
             FROM recovery_attestations
             WHERE input_event_id IN (SELECT value FROM json_each(?1))
                OR terminal_event_id IN (SELECT value FROM json_each(?1))",
        )?
        .query_map([ids], |r| {
            let chain = RecoveryChain {
                workspace_id: r.get(0)?,
                owner_id: r.get(1)?,
                source: r.get(2)?,
                run_id: r.get(3)?,
            };
            let receipt = RecoveryReceipt {
                version: r.get(6)?,
                backend_namespace: String::new(),
                key_id: r.get(7)?,
                state: r.get(8)?,
                facts: r.get(9)?,
                mac: r.get(10)?,
            };
            Ok((
                chain,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                receipt,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let authority = active(conn);
    let directory = memory_directory(conn);
    let mut key_logged = false;
    for (chain, input, terminal, mut receipt) in rows {
        let outcome = match (&authority, &directory) {
            (Ok((namespace, _)), Ok(directory)) => {
                receipt.backend_namespace.clone_from(namespace);
                directory
                    .load(&receipt.key_id)
                    .map_err(|error| ("recovery_key_unusable", error))
                    .and_then(|_| {
                        verify(conn, directory, &chain, &receipt)
                            .map(|_| ())
                            .map_err(|error| ("recovery_receipt_unverifiable", error))
                    })
            }
            _ => Err((
                "recovery_key_unusable",
                anyhow::anyhow!("recovery authority unavailable"),
            )),
        };
        match outcome {
            Ok(()) => out.verified.push(chain),
            Err((reason, error)) => {
                let key_unusable = reason == "recovery_key_unusable";
                match context {
                    BindingContext::Migration => {
                        tracing::warn!(reason = %crate::agent::diagnostics::text_class(reason), run_id = %crate::agent::diagnostics::text_class(&chain.run_id), error = %crate::agent::diagnostics::error_class(&error), "recovery receipt left on its unmigrated events");
                    }
                    BindingContext::Reseal if key_unusable => {
                        if !key_logged {
                            key_logged = true;
                            tracing::warn!(reason = %crate::agent::diagnostics::text_class(reason), run_id = %crate::agent::diagnostics::text_class(&chain.run_id), error = %crate::agent::diagnostics::error_class(&error), "sealed message reseal chunk rolled back: recovery receipt key unusable");
                        }
                    }
                    BindingContext::Reseal => {
                        tracing::warn!(reason = %crate::agent::diagnostics::text_class(reason), run_id = %crate::agent::diagnostics::text_class(&chain.run_id), error = %crate::agent::diagnostics::error_class(&error), "recovery receipt that did not verify left as it is by the reseal");
                    }
                }
                if key_unusable {
                    out.key_unusable.extend(input.iter().chain(terminal.iter()).cloned());
                }
                out.blocked.extend(input.into_iter().chain(terminal));
            }
        }
    }
    Ok(out)
}

/// Rebind verified receipts to the already-stamped event rows with the
/// receipt's own historical key. The immutability trigger is dropped and
/// restored verbatim inside the caller's transaction; every rebound receipt is
/// re-verified before returning, and any failure aborts the caller's savepoint.
pub(super) fn rebind_main_binding(conn: &Connection, chains: &[RecoveryChain]) -> anyhow::Result<()> {
    if chains.is_empty() {
        return Ok(());
    }
    let directory = memory_directory(conn)?;
    let trigger: String = conn.query_row(
        "SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='recovery_settled_immutable'",
        [],
        |r| r.get(0),
    )?;
    conn.execute_batch("DROP TRIGGER recovery_settled_immutable")?;
    for chain in chains {
        let receipt = stored(conn, chain)?.context("missing recovery receipt")?;
        let key = directory.load(&receipt.key_id)?;
        let mut facts: BoundFacts = serde_json::from_slice(&receipt.facts)?;
        for bound in [&mut facts.input, &mut facts.terminal].into_iter().flatten() {
            bound.digest = domain_mac(&key, b"prx.recovery.event.v1", &event(conn, chain, &bound.id)?.record);
        }
        let mut next = RecoveryReceipt {
            facts: serde_json::to_vec(&facts)?,
            mac: Vec::new(),
            ..receipt
        };
        anyhow::ensure!(
            next.facts.len() <= MAX_SERIALIZED_FACTS,
            "rebound recovery facts too large"
        );
        sign(&mut next, &key)?;
        conn.execute(
            "UPDATE recovery_attestations SET facts=?1,mac=?2 WHERE workspace_id=?3 AND owner_id=?4 AND source=?5 AND run_id=?6",
            params![next.facts, next.mac, chain.workspace_id, chain.owner_id, chain.source, chain.run_id],
        )?;
        verify(conn, &directory, chain, &next)?;
    }
    conn.execute_batch(&trigger)?;
    Ok(())
}

// Recovery commits require SQLite FULL synchronization, independent of the
// ordinary memory writer's NORMAL policy. Restore the connection on all paths.
pub(in crate::memory::sqlite) struct FullSync<'a>(&'a Connection, i64);
impl<'a> FullSync<'a> {
    pub(in crate::memory::sqlite) fn new(conn: &'a Connection) -> anyhow::Result<Self> {
        let previous = conn.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        Ok(Self(conn, previous))
    }
}
impl Drop for FullSync<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.0.pragma_update(None, "synchronous", self.1) {
            tracing::error!(error = %crate::agent::diagnostics::error_class(&error), "failed to restore SQLite synchronization");
        }
    }
}

fn same_hex(left: &str, right: &[u8]) -> bool {
    crate::memory::ingress_recovery::same_bytes(left.as_bytes(), hex::encode(right).as_bytes())
}

/// Outcome of the stable-key tombstone fence.
pub(super) enum Fence {
    Clear,
    Tombstoned,
}

/// Whether a stable user input key was accepted and later erased. Backend-wide:
/// it runs inside every append transaction for a user `message.created` input
/// with a stable key, whether or not a recorder or the decision plane exists.
/// It reads and refuses only: it never activates the authority, never creates
/// `.recovery_keys`, a key or a table, and returns `Clear` with no key opened
/// when the database holds no tombstone table or no tombstone for the scope.
/// An owner scopes the match to `(workspace, owner, source)`; no owner matches
/// by workspace alone, as the UNIQUE live dedup does. The digest is checked under
/// every key id stored for the matching rows, each by `ring::hmac::verify`.
/// A key a matching row needs but cannot load is a typed refusal.
pub(super) fn stable_key_fence(
    conn: &Connection,
    key_root: Option<&std::path::Path>,
    input: &MessageEventInput,
) -> anyhow::Result<Fence> {
    let Some(input_key) = input
        .idempotency_key
        .as_deref()
        .filter(|_| input.role == "user" && input.event_type == "message.created")
    else {
        return Ok(Fence::Clear);
    };
    let present: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='recovery_tombstones' AND type='table')",
        [],
        |r| r.get(0),
    )?;
    if !present {
        return Ok(Fence::Clear);
    }
    let read = |r: &rusqlite::Row<'_>| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?));
    let rows = match &input.owner_id {
        Some(owner) => conn
            .prepare(
                "SELECT key_id,input_key_digest FROM recovery_tombstones WHERE workspace_id=?1 AND owner_id=?2 AND source=?3",
            )?
            .query_map(params![input.workspace_id, owner, input.source.as_str()], read)?
            .collect::<rusqlite::Result<Vec<_>>>()?,
        None => conn
            .prepare("SELECT key_id,input_key_digest FROM recovery_tombstones WHERE workspace_id=?1")?
            .query_map(params![input.workspace_id], read)?
            .collect::<rusqlite::Result<Vec<_>>>()?,
    };
    if rows.is_empty() {
        return Ok(Fence::Clear);
    }
    // The load error is dropped on purpose: it must never match
    // `is_key_unavailable` or leak a path.
    let unavailable = || {
        anyhow::Error::new(crate::memory::ingress_recovery::StableKeyFenceUnavailable {
            workspace: input.workspace_id.clone(),
            source: input.source.as_str().to_owned(),
        })
    };
    let directory = key_root
        .ok_or_else(unavailable)
        .and_then(|root| KeyDirectory::open(root, false).map_err(|_| unavailable()))?;
    let signed = framed(RecoveryMacDomain::InputKeyV3.bytes(), input_key.as_bytes());
    let mut keys: std::collections::HashMap<String, ring::hmac::Key> = std::collections::HashMap::new();
    for (key_id, digest) in rows {
        if !keys.contains_key(&key_id) {
            keys.insert(key_id.clone(), directory.load(&key_id).map_err(|_| unavailable())?);
        }
        if keys
            .get(&key_id)
            .is_some_and(|key| ring::hmac::verify(key, &signed, &digest).is_ok())
        {
            return Ok(Fence::Tombstoned);
        }
    }
    Ok(Fence::Clear)
}

fn same_fact(ok: bool, name: &'static str) -> anyhow::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(IngressAttestationError::Mismatch(name).into())
    }
}

/// Write the pending attestation and its transport index row for an event this
/// transaction just inserted. Every fact is checked against the inserted event
/// and the capsule before anything is written.
pub(super) fn attest_ingress(
    tx: &rusqlite::Transaction<'_>,
    directory: &KeyDirectory,
    capsule: &IngressCapsule,
    attestation: &IngressAttestation,
    row: &MessageEvent,
) -> anyhow::Result<()> {
    let facts = PendingFacts::parse(&attestation.facts)?;
    facts.check_capsule(capsule)?;
    same_fact(facts.channel == row.channel, "channel")?;
    same_fact(facts.session_key == row.session_key, "session_key")?;
    same_fact(
        crate::runtime::turn_source::ingress_event_surface(&row.source, row.channel.as_deref(), &row.visibility)
            .is_some_and(|surface| surface.as_str() == facts.surface),
        "surface",
    )?;
    // Sentinel: None ⇒ 0; see PendingFacts::generation.
    same_fact(facts.generation == row.config_generation_id.unwrap_or(0), "generation")?;
    // The transport tag was verified against the accepted plaintext input by the
    // first layer that held it, and is bound here to the inserted event.
    same_fact(
        attestation.verified_input_event_id() == Some(row.event_id.as_str())
            && attestation.verified_input_event_id() == Some(facts.input_event_id.as_str()),
        "transport_binding",
    )?;
    let key = directory.load(&facts.key_id)?;
    same_fact(
        attestation.input_key.key_id == facts.key_id
            && same_hex(&facts.input_key_digest, &attestation.input_key.tag)
            && ring::hmac::verify(
                &key,
                &framed(RecoveryMacDomain::InputKeyV3.bytes(), capsule.input_key.as_bytes()),
                &attestation.input_key.tag,
            )
            .is_ok(),
        "input_key_digest",
    )?;
    let chain = RecoveryChain {
        workspace_id: capsule.scope.workspace_id.clone(),
        owner_id: capsule.scope.owner_id.clone(),
        source: capsule.scope.source.as_str().to_owned(),
        run_id: capsule.run_id.clone(),
    };
    // The evidence is read back from the inserted row; `publish_in` rechecks it.
    let publication = RecoveryPublication {
        input: Some(event(tx, &chain, &row.event_id)?),
        chain,
        terminal: None,
        facts: attestation.facts.clone(),
    };
    check_publication(&publication, false)?;
    publish_in(tx, directory, &publication, false)?;
    tx.execute(
        "INSERT INTO recovery_transport_index(workspace_id,owner_id,source,run_id,transport_digest,input_key_digest,key_id) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            publication.chain.workspace_id,
            publication.chain.owner_id,
            publication.chain.source,
            publication.chain.run_id,
            attestation.transport.tag.as_slice(),
            attestation.input_key.tag.as_slice(),
            facts.key_id
        ],
    )?;
    Ok(())
}

impl SqliteMemory {
    /// The single shared warning for this handle; never repeated.
    fn warn_unavailable_once(&self) {
        if self.recovery_warned.set(()).is_ok() {
            tracing::warn!("recovery authority unavailable; activation will not be retried");
        }
    }

    /// Load a capsule's key. A key that cannot be loaded is remembered for this
    /// handle: later artifacts needing it fail at once, without a file read and
    /// without regeneration.
    /// Check, load and failure publication for one key id are serialized, so a
    /// queued caller never reloads a key after its failure was recorded.
    fn capsule_key(&self, id: &str) -> anyhow::Result<ring::hmac::Key> {
        #[cfg(test)]
        let _load_site = RecoveryKeyLoadGuard {
            sites: std::sync::Arc::clone(&self.recovery_key_load_sites),
            entry: std::thread::current().id(),
        };
        #[cfg(test)]
        {
            let probe = self.recovery_key_load_probe.lock().clone();
            if let Some(probe) = probe {
                probe();
            }
        }
        // The index is always below the fixed length; a miss cannot occur.
        let _serial = self
            .recovery_key_gates
            .get(recovery_key_gate_index(id))
            .map(|gate| gate.lock());
        if self.recovery_unusable.lock().contains(id) {
            return Err(anyhow::Error::new(RecoveryKeyUnavailable(format!(
                "recovery key {id} unusable"
            ))));
        }
        let loaded = KeyDirectory::open(self.db_path.parent().context("missing memory directory")?, false)
            .and_then(|directory| directory.load(id));
        match loaded {
            Ok(key) => Ok(key),
            Err(error) => {
                self.recovery_unusable.lock().insert(id.to_owned());
                self.warn_unavailable_once();
                Err(key_unavailable(error))
            }
        }
    }

    fn recovery_activate(&self, rotate: bool) -> anyhow::Result<String> {
        let writer = self.pool.write();
        let sync = FullSync::new(&writer)?;
        let tx = rusqlite::Transaction::new_unchecked(&writer, TransactionBehavior::Immediate)?;
        let initialized: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='recovery_authority')",
            [],
            |r| r.get(0),
        )?;
        schema(&tx)?;
        let established: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM recovery_authority)", [], |r| r.get(0))?;
        anyhow::ensure!(!initialized || established, "missing established recovery authority");
        let directory = KeyDirectory::open(self.db_path.parent().context("missing memory directory")?, !established)
            .map_err(key_unavailable)?;
        let namespace = if established {
            let (namespace, id) = active(&tx)?;
            if self.recovery_unusable.lock().contains(&id) {
                return Err(anyhow::Error::new(RecoveryKeyUnavailable(format!(
                    "recovery key {id} unusable"
                ))));
            }
            directory.load(&id).map_err(key_unavailable)?;
            // Every retained generation stays available, even during rotation.
            let mut stmt = tx.prepare(
                "SELECT key_id FROM recovery_attestations
                 UNION SELECT key_id FROM recovery_tombstones
                 UNION SELECT key_id FROM recovery_cost_outbox",
            )?;
            for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
                directory.load(&id?).map_err(key_unavailable)?;
            }
            drop(stmt);
            if !rotate {
                tx.commit()?;
                drop(sync);
                return Ok(id);
            }
            namespace
        } else {
            anyhow::ensure!(!rotate, "cannot rotate missing recovery authority");
            let history: i64 = tx.query_row("SELECT count(*) FROM recovery_attestations", [], |r| r.get(0))?;
            anyhow::ensure!(history == 0, "missing established recovery authority");
            uuid::Uuid::new_v4().to_string()
        };
        let id = directory.create().map_err(key_unavailable)?;
        directory.load(&id).map_err(key_unavailable)?;
        tx.execute("INSERT INTO recovery_authority(singleton,version,backend_namespace,active_key_id) VALUES(1,1,?1,?2) ON CONFLICT(singleton) DO UPDATE SET active_key_id=excluded.active_key_id", params![namespace,id])?;
        tx.commit()?;
        drop(sync);
        // Retain every generation, including orphan files from failed commits.
        Ok(id)
    }

    fn recovery_publish(&self, publication: &RecoveryPublication, settle: bool) -> anyhow::Result<RecoveryReceipt> {
        check_publication(publication, settle)?;
        let writer = self.pool.write();
        let sync = FullSync::new(&writer)?;
        let tx = rusqlite::Transaction::new_unchecked(&writer, TransactionBehavior::Immediate)?;
        let directory = KeyDirectory::open(self.db_path.parent().context("missing memory directory")?, false)?;
        let receipt = publish_in(&tx, &directory, publication, settle)?;
        tx.commit()?;
        drop(sync);
        Ok(receipt)
    }
}

fn check_publication(publication: &RecoveryPublication, settle: bool) -> anyhow::Result<()> {
    validate_chain(&publication.chain)?;
    anyhow::ensure!(
        publication
            .input
            .as_ref()
            .zip(publication.terminal.as_ref())
            .is_none_or(|(input, terminal)| input.event_id != terminal.event_id),
        "input cannot be terminal evidence"
    );
    if publication.facts.len() > MAX_FACTS {
        return Err(RecoveryFactsTooLarge { limit: MAX_FACTS }.into());
    }
    anyhow::ensure!(settle == publication.terminal.is_some(), "invalid recovery publication");
    anyhow::ensure!(settle || publication.input.is_some(), "pending reception needs input");
    Ok(())
}

/// Publish inside the caller's transaction. The caller owns `FullSync` and the
/// commit, so a combined transaction (ingress append + attestation) stays atomic.
pub(in crate::memory::sqlite) fn publish_in(
    tx: &rusqlite::Transaction<'_>,
    directory: &KeyDirectory,
    publication: &RecoveryPublication,
    settle: bool,
) -> anyhow::Result<RecoveryReceipt> {
    // Publication is load-only: activation is a separate explicit operation.
    let (namespace, active_id) = active(tx)?;
    let previous = stored(tx, &publication.chain)?;
    let key_id = previous
        .as_ref()
        .filter(|r| !settle || r.state == "settled")
        .map_or(active_id, |r| r.key_id.clone());
    let key = directory.load(&key_id)?;
    let input = publication
        .input
        .as_ref()
        .map(|e| bind(tx, &publication.chain, e, &key))
        .transpose()?;
    let terminal = publication
        .terminal
        .as_ref()
        .map(|e| bind(tx, &publication.chain, e, &key))
        .transpose()?;

    let terminal_bytes = serde_json::to_vec(&terminal)?;
    let old_facts = previous
        .as_ref()
        .map(|r| verify(tx, directory, &publication.chain, r))
        .transpose()?;
    if let Some(old) = &old_facts {
        anyhow::ensure!(
            old.input.as_ref().map(|e| &e.id) == input.as_ref().map(|e| &e.id),
            crate::memory::recovery_authority::RecoveryTerminalConflict
        );
        if !settle || previous.as_ref().is_some_and(|r| r.state == "settled") {
            anyhow::ensure!(
                if settle {
                    serde_json::to_vec(&old.terminal)? == terminal_bytes && old.completion == publication.facts
                } else {
                    old.pending == publication.facts
                },
                crate::memory::recovery_authority::RecoveryTerminalConflict
            );
            return previous.context("missing prior receipt");
        }
    } else {
        anyhow::ensure!(!settle || input.is_none(), "settlement requires pending reception");
    }
    let facts = BoundFacts {
        chain: publication.chain.clone(),
        input,
        terminal,
        pending: if settle {
            old_facts.map_or_else(Vec::new, |f| f.pending)
        } else {
            publication.facts.clone()
        },
        completion: if settle { publication.facts.clone() } else { Vec::new() },
    };
    let mut receipt = RecoveryReceipt {
        version: 1,
        backend_namespace: namespace,
        key_id,
        state: if settle { "settled" } else { "pending" }.into(),
        facts: serde_json::to_vec(&facts)?,
        mac: Vec::new(),
    };
    if receipt.facts.len() > MAX_SERIALIZED_FACTS {
        return Err(RecoveryFactsTooLarge {
            limit: MAX_SERIALIZED_FACTS,
        }
        .into());
    }
    sign(&mut receipt, &key)?;
    tx.execute("INSERT INTO recovery_attestations(workspace_id,owner_id,source,run_id,input_event_id,terminal_event_id,version,key_id,state,facts,mac,ma_scope_id) VALUES(?1,?2,?3,?4,?5,?6,1,?7,?8,?9,?10,(SELECT ma_scope_id FROM message_events WHERE event_id=COALESCE(?5,?6))) ON CONFLICT(workspace_id,owner_id,source,run_id) DO UPDATE SET terminal_event_id=excluded.terminal_event_id,key_id=excluded.key_id,state=excluded.state,facts=excluded.facts,mac=excluded.mac,ma_scope_id=excluded.ma_scope_id", params![publication.chain.workspace_id,publication.chain.owner_id,publication.chain.source,publication.chain.run_id,facts.input.as_ref().map(|e| &e.id),facts.terminal.as_ref().map(|e| &e.id),receipt.key_id,receipt.state,receipt.facts,receipt.mac])?;
    Ok(receipt)
}

impl RecoveryRepository for SqliteMemory {
    fn recovery_authority_refused(&self) -> bool {
        self.recovery_unavailable.get().is_some()
    }

    fn activate_recovery_authority(&self) -> anyhow::Result<String> {
        // Unavailable key material is sticky for this handle: never retried or
        // regenerated. A successful activation is not memoized, so every call
        // re-loads the active key and refuses one lost or corrupted afterwards.
        // The gate covers the check, the load and the failure publication, so
        // queued callers observe the recorded failure instead of loading again.
        let _serial = self.recovery_activation.lock();
        if let Some(reason) = self.recovery_unavailable.get() {
            return Err(anyhow::Error::new(RecoveryKeyUnavailable(format!(
                "recovery authority unavailable; activation was refused earlier: {reason}"
            ))));
        }
        #[cfg(test)]
        self.recovery_activation_attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match self.recovery_activate(false) {
            Ok(id) => Ok(id),
            Err(error) if crate::memory::recovery_authority::is_key_unavailable(&error) => {
                let reason = format!("{error:#}");
                crate::memory::recovery_authority::record_activation_refusal(&reason);
                let _ = self.recovery_unavailable.set(reason);
                self.warn_unavailable_once();
                Err(error)
            }
            Err(error) => Err(error),
        }
    }
    fn recovery_mac(
        &self,
        key_id: Option<&str>,
        domain: RecoveryMacDomain,
        bytes: &[u8],
    ) -> anyhow::Result<RecoveryTag> {
        anyhow::ensure!(bytes.len() <= domain.max_input(), "oversized recovery MAC input");
        let id = match key_id {
            Some(id) => id.to_owned(),
            None => {
                let writer = self.pool.write();
                active(&writer)?.1
            }
        };
        let key = self.capsule_key(&id)?;
        let signed = framed_tag(&key, domain.bytes(), bytes);
        let tag = signed.as_ref().try_into().context("invalid recovery MAC length")?;
        Ok(RecoveryTag { key_id: id, tag })
    }
    fn verify_recovery_mac(&self, tag: &RecoveryTag, domain: RecoveryMacDomain, bytes: &[u8]) -> anyhow::Result<()> {
        anyhow::ensure!(bytes.len() <= domain.max_input(), "oversized recovery MAC input");
        let key = self.capsule_key(&tag.key_id)?;
        let expected = framed_tag(&key, domain.bytes(), bytes);
        anyhow::ensure!(
            bool::from(subtle::ConstantTimeEq::ct_eq(expected.as_ref(), tag.tag.as_slice())),
            "invalid recovery authentication"
        );
        Ok(())
    }
    fn rotate_recovery_authority(&self) -> anyhow::Result<String> {
        self.recovery_activate(true)
    }
    fn recovery_event_evidence(&self, chain: &RecoveryChain, id: &str) -> anyhow::Result<RecoveryEvidence> {
        event(&self.pool.write(), chain, id)
    }
    fn record_recovery_pending(&self, publication: &RecoveryPublication) -> anyhow::Result<RecoveryReceipt> {
        self.recovery_publish(publication, false)
    }
    fn settle_recovery(&self, publication: &RecoveryPublication) -> anyhow::Result<RecoveryReceipt> {
        self.recovery_publish(publication, true)
    }
    fn read_recovery_receipt(&self, chain: &RecoveryChain) -> anyhow::Result<Option<RecoveryReceipt>> {
        let writer = self.pool.write();
        let tx = writer.unchecked_transaction()?;
        let directory = KeyDirectory::open(self.db_path.parent().context("missing memory directory")?, false)?;
        let receipt = stored(&tx, chain)?;
        if let Some(receipt) = &receipt {
            verify(&tx, &directory, chain, receipt)?;
        }
        tx.commit()?;
        Ok(receipt)
    }
    fn scan_recovery_costs(
        &self,
        workspace_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<crate::memory::recovery_authority::RecoveryCostScan> {
        super::recovery_outbox::scan_recovery_costs(self, workspace_id, after, limit)
    }
    fn recovery_outbox_present(&self) -> anyhow::Result<bool> {
        super::recovery_outbox::outbox_present(&self.pool.write())
    }
    fn recovery_cost_row(
        &self,
        workspace_id: &str,
        settlement_id: &str,
    ) -> anyhow::Result<Option<crate::memory::recovery_authority::RecoveryCostRow>> {
        super::recovery_outbox::recovery_cost_row(self, workspace_id, settlement_id)
    }
    fn finish_recovery_cost(
        &self,
        workspace_id: &str,
        settlement_id: &str,
        usage_digest: &[u8; 32],
        state: crate::memory::recovery_authority::RecoveryCostState,
    ) -> anyhow::Result<()> {
        super::recovery_outbox::finish_recovery_cost(self, workspace_id, settlement_id, usage_digest, state)
    }
}

#[cfg(all(test, unix))]
#[path = "tests/recovery_authority.rs"]
mod tests;
