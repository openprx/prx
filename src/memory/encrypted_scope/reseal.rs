//! The one-time reseal of a scope's stored message rows into format 2.
//!
//! A pass is kicked when a production view of the scope is built. The first
//! pass of a scope in a process waits [`START_DELAY`], so the startup ingress
//! recovery has replayed its rows first. It then pages through the candidate
//! rows of the database above the scope's persisted cursor, keeps the rows
//! this scope opens and that still hold a format-1 part, and hands them to the
//! store in short write transactions (adaptive chunks), which re-read every
//! row and run [`EncryptedScope::reseal_row`] on it. The store writes with no
//! erasure origin and keeps the recovery receipts of the rows verifiable.
//!
//! The pass ends in one of two ways. Done: the end of the scope was reached
//! with every chunk committed and no row reported blocked; after
//! [`DONE_GRACE`] the shared state is marked done and readers stop accepting
//! format 1 and the legacy id for this scope's message parts. Pending: the
//! account key is locked, a receipt's recovery key cannot be loaded, the
//! transcript index is not yet in this build's form, a row was reported
//! blocked, or the store failed; nothing more is done, format 1 stays
//! readable, and a later kick retries after [`RETRY_AFTER`].
//!
//! Only counts and durations are logged.

use super::EncryptedScope;
use super::seal_format::{EventPart, KeyLocked, PartFormat, SealKind, record_id_of};
use crate::memory::sealed_rows::{ResealState, ResealStop, ResealedParts, SealedRow, SealedRowStore};
use crate::memory::traits::Memory;
use crate::security::ramflux_aead::{AccountCrypto, CryptoError};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Wait before the first pass of a scope in a process.
const START_DELAY: Duration = Duration::from_secs(60);
/// Candidate rows read per page.
const SCAN_PAGE: usize = 500;
/// Chunk size bounds and start (rows per write transaction).
const CHUNK_MIN: usize = 1;
const CHUNK_START: usize = 8;
const CHUNK_MAX: usize = 64;
/// A chunk faster than this doubles the next one; slower than
/// [`CHUNK_SLOW`] halves it.
const CHUNK_FAST: Duration = Duration::from_millis(25);
const CHUNK_SLOW: Duration = Duration::from_millis(100);
/// Pause after a chunk: its own duration, within these bounds.
const PAUSE_MIN: Duration = Duration::from_millis(10);
const PAUSE_MAX: Duration = Duration::from_millis(250);
/// A kick after a pass ended Pending waits at least this long.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// Wait between the end of the scope and marking it done, so reads that
/// started before the last commit can still open format 1.
const DONE_GRACE: Duration = Duration::from_secs(5);

/// The cursor and state key of one scope: a MAC under the account key of
/// the JSON pair `(account_id, scope)`, so a pass that ran under another key
/// of the account has a cursor and a state of its own. `None` while the
/// account key is locked: no pass can run then, and format 1 stays readable.
/// The tag is stable for one key across lock, unlock and processes.
fn scope_tag(crypto: &AccountCrypto, account_id: &str, scope: &str) -> Option<String> {
    // Serialising two strings cannot fail.
    let pair = serde_json::to_string(&(account_id, scope)).ok()?;
    crypto.mac(account_id, "reseal-scope", pair.as_bytes()).ok()
}

/// A resolved reseal state of a scope: its tag, the state, and whether the
/// state is the one the store shares for every handle on the database file.
struct Resolved {
    tag: String,
    state: Arc<ResealState>,
    shared: bool,
}

/// The reseal state of a view, resolved on the first kick with the account
/// key unlocked. Held for the view's lifetime: the store keeps only a weak
/// reference to the state. Empty until then; `Some(None)` when the backend
/// has no reseal store.
#[derive(Default)]
pub(super) struct ResealSlot(OnceLock<Option<Resolved>>);

impl ResealSlot {
    /// The resolved state, if any.
    pub(super) fn state(&self) -> Option<&Arc<ResealState>> {
        self.0.get().and_then(Option::as_ref).map(|resolved| &resolved.state)
    }

    /// Resolve the state of the scope on `inner`'s database once. Nothing is
    /// kept while the account key is locked, so a later call tries again. A
    /// store that cannot match handles (an in-memory database) hands out a
    /// new state on every call; such a state is not shared.
    fn resolve(&self, inner: &dyn Memory, crypto: &AccountCrypto, account_id: &str, scope: &str) -> Option<&Resolved> {
        if let Some(resolved) = self.0.get() {
            return resolved.as_ref();
        }
        let resolved = match inner.sealed_row_store() {
            None => None,
            Some(store) => {
                let tag = scope_tag(crypto, account_id, scope)?;
                let state = store.reseal_state(&tag);
                let shared = Arc::ptr_eq(&state, &store.reseal_state(&tag));
                Some(Resolved { tag, state, shared })
            }
        };
        // A concurrent first kick may have set it; that value is kept.
        drop(self.0.set(resolved));
        self.0.get().and_then(Option::as_ref)
    }
}

/// Why a pass ended Pending.
enum Ended {
    KeyUnavailable,
    RecoveryKeyUnavailable,
    Blocked,
    IndexNotReady,
    TransformFailed,
    StoreError,
}

impl Ended {
    fn of(error: &anyhow::Error) -> Self {
        match error.downcast_ref::<ResealStop>() {
            Some(ResealStop::KeyUnavailable) => Self::KeyUnavailable,
            Some(ResealStop::RecoveryKeyUnavailable) => Self::RecoveryKeyUnavailable,
            Some(ResealStop::Transform) => Self::TransformFailed,
            None => Self::StoreError,
        }
    }

    fn warn(&self) {
        match self {
            Self::KeyUnavailable => {
                tracing::warn!("sealed message reseal of a conversation ended pending: key unavailable");
            }
            Self::RecoveryKeyUnavailable => {
                tracing::warn!("sealed message reseal of a conversation ended pending: recovery key unavailable");
            }
            Self::Blocked => {
                tracing::warn!("sealed message reseal of a conversation ended pending: blocked by recovery");
            }
            Self::IndexNotReady => {
                tracing::warn!("sealed message reseal of a conversation ended pending: index not ready");
            }
            Self::TransformFailed => {
                tracing::warn!("sealed message reseal of a conversation ended pending: transform failed");
            }
            Self::StoreError => {
                tracing::warn!("sealed message reseal of a conversation ended pending: store error");
            }
        }
    }
}

/// What a finished pass did.
#[derive(Default)]
struct Counts {
    scanned: usize,
    resealed: usize,
    rebound: usize,
}

/// One running pass of one scope.
struct Pass {
    /// Used only for the transform (keys and scope); never for a write.
    scope: Arc<EncryptedScope>,
    store: Arc<dyn SealedRowStore>,
    state: Arc<ResealState>,
    tag: String,
}

/// Frees the scope when its pass task ends. A pass dropped before one of its
/// normal exits (runtime shutdown, a panic under unwind) counts as ended
/// Pending, so a later kick in the process starts the scope again.
struct RunGuard {
    state: Arc<ResealState>,
    ended: bool,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        if !self.ended {
            *self.state.last_failure.lock() = Some(Instant::now());
        }
        self.state.running.store(false, Ordering::Release);
    }
}

impl Pass {
    /// The pass task. `guard` is an argument, so it is part of the task from
    /// the spawn on and is dropped with a task that never ran.
    async fn run(self, mut guard: RunGuard, delay: bool) {
        if delay {
            tokio::time::sleep(START_DELAY).await;
        }
        let started = Instant::now();
        match self.sweep().await {
            Ok(counts) => {
                tokio::time::sleep(DONE_GRACE).await;
                self.state.done.store(true, Ordering::Release);
                tracing::info!(
                    rows_resealed = counts.resealed,
                    rows_scanned = counts.scanned,
                    receipts_rebound = counts.rebound,
                    elapsed_ms = started.elapsed().as_millis(),
                    "sealed message rows of a conversation resealed"
                );
            }
            Err(ended) => {
                *self.state.last_failure.lock() = Some(Instant::now());
                ended.warn();
            }
        }
        // Dropping the guard clears `running`, as every normal exit did.
        guard.ended = true;
    }

    /// Run `work` on the blocking pool with the store and the scope.
    async fn blocking<T, F>(&self, work: F) -> Result<T, Ended>
    where
        T: Send + 'static,
        F: FnOnce(&dyn SealedRowStore, &EncryptedScope) -> anyhow::Result<T> + Send + 'static,
    {
        let store = Arc::clone(&self.store);
        let scope = Arc::clone(&self.scope);
        crate::runtime::blocking::spawn_blocking(move || work(store.as_ref(), &scope))
            .await
            .map_err(|_| Ended::StoreError)?
            .map_err(|error| Ended::of(&error))
    }

    /// The pass over the scope's rows above its cursor (design 2.2).
    async fn sweep(&self) -> Result<Counts, Ended> {
        if !self.blocking(|store, _| store.index_ready()).await? {
            return Err(Ended::IndexNotReady);
        }
        let tag = self.tag.clone();
        let mut after = self.blocking(move |store, _| store.reseal_cursor(&tag)).await?;
        let mut counts = Counts::default();
        let mut blocked_floor: Option<i64> = None;
        let mut chunk = CHUNK_START;
        loop {
            let page = self
                .blocking(move |store, _| store.sealed_candidates(after, SCAN_PAGE))
                .await?;
            let Some(last) = page.last().map(|row| row.id) else {
                break;
            };
            counts.scanned = counts.scanned.saturating_add(page.len());
            // The page's rows of this scope that still hold a format-1 part,
            // ascending as the page is.
            let ours = self
                .blocking(move |_, scope| {
                    let mut ours = Vec::new();
                    for row in &page {
                        if scope.reseal_row(row)?.is_some() {
                            ours.push(row.id);
                        }
                    }
                    Ok(ours)
                })
                .await?;
            if ours.is_empty() && blocked_floor.is_none() {
                let tag = self.tag.clone();
                self.blocking(move |store, _| store.set_reseal_cursor(&tag, last))
                    .await?;
            }
            let mut rest = ours.as_slice();
            while let Some((ids, tail)) = rest.split_at_checked(chunk.min(rest.len())) {
                if ids.is_empty() {
                    break;
                }
                let ids = ids.to_vec();
                let tag = self.tag.clone();
                let cap = blocked_floor.map(|first| first.saturating_sub(1));
                let started = Instant::now();
                let outcome = self
                    .blocking(move |store, scope| {
                        store.reseal_rows(&tag, &ids, cap, &|row: &SealedRow| scope.reseal_row(row))
                    })
                    .await?;
                let took = started.elapsed();
                counts.resealed = counts.resealed.saturating_add(outcome.changed);
                counts.rebound = counts.rebound.saturating_add(outcome.receipts_rebound);
                if let Some(first) = outcome.first_blocked {
                    blocked_floor = Some(blocked_floor.map_or(first, |floor| floor.min(first)));
                }
                chunk = next_chunk(chunk, took);
                tokio::time::sleep(took.clamp(PAUSE_MIN, PAUSE_MAX)).await;
                rest = tail;
            }
            after = last;
        }
        if blocked_floor.is_some() {
            return Err(Ended::Blocked);
        }
        Ok(counts)
    }
}

/// The adaptive chunk rule: double after a fast chunk, halve after a slow one.
fn next_chunk(chunk: usize, took: Duration) -> usize {
    if took < CHUNK_FAST {
        chunk.saturating_mul(2).min(CHUNK_MAX)
    } else if took > CHUNK_SLOW {
        (chunk / 2).max(CHUNK_MIN)
    } else {
        chunk
    }
}

const fn locked(_: KeyLocked) -> ResealStop {
    ResealStop::KeyUnavailable
}

/// A seal that fails for a locked key ends the chunk as such; any other
/// failure is a transform failure.
const fn seal_stop(error: &CryptoError) -> ResealStop {
    match error {
        CryptoError::Locked => ResealStop::KeyUnavailable,
        CryptoError::AadMismatch | CryptoError::Truncated | CryptoError::Store(_) => ResealStop::Transform,
    }
}

impl EncryptedScope {
    /// A view of this scope on `inner`, a derived handle (erasure origin,
    /// write provenance) on the same database. It holds this view's reseal
    /// slot when the state in it is shared, or not resolved yet (the key was
    /// locked), so the state is resolved once per base view; otherwise it
    /// resolves its own, as a new view does.
    pub(super) fn derived(&self, inner: Arc<dyn Memory>) -> Self {
        let reseal = match self.reseal.0.get() {
            None => Arc::clone(&self.reseal),
            Some(Some(resolved)) if resolved.shared => Arc::clone(&self.reseal),
            Some(_) => Arc::new(ResealSlot::default()),
        };
        Self {
            inner,
            crypto: Arc::clone(&self.crypto),
            account_id: self.account_id.clone(),
            scope: self.scope.clone(),
            reseal,
        }
    }

    /// Start this scope's pass unless it is done, running, or ended Pending
    /// less than [`RETRY_AFTER`] ago. Needs an unlocked account key (for the
    /// scope's tag), a Tokio runtime and a backend with a reseal store;
    /// without any of them nothing starts and format 1 stays readable.
    pub(super) fn kick(&self) {
        let Some(resolved) = self
            .reseal
            .resolve(self.inner.as_ref(), &self.crypto, &self.account_id, &self.scope)
        else {
            return;
        };
        let state = &resolved.state;
        // A running pass is checked here only to skip the store lookup; the
        // compare-exchange below decides.
        if state.done.load(Ordering::Acquire)
            || state.running.load(Ordering::Acquire)
            || state.last_failure.lock().is_some_and(|at| at.elapsed() < RETRY_AFTER)
        {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(store) = self.inner.sealed_row_store() else {
            return;
        };
        let tag = resolved.tag.clone();
        if state
            .running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard = RunGuard {
            state: Arc::clone(state),
            ended: false,
        };
        let delay = !state.started_once.swap(true, Ordering::AcqRel);
        let pass = Pass {
            scope: Arc::new(self.opener()),
            store,
            state: Arc::clone(state),
            tag,
        };
        runtime.spawn(pass.run(guard, delay));
    }

    /// The reseal transform (design 2.4): a pure function of the row and the
    /// scope's key. `Ok(None)` leaves the row as it is: its content is not a
    /// sealed message record of this scope, or every part is already in
    /// format 2 or does not open. Otherwise every format-1 part (content,
    /// payload, and the sealed fields inside a payload) is sealed again in
    /// format 2 under the row's own record ids; format-2 parts, parts that do
    /// not open and every clear key are kept byte for byte.
    pub(super) fn reseal_row(&self, row: &SealedRow) -> Result<Option<ResealedParts>, ResealStop> {
        let key = row.idempotency_key.as_deref();
        let content = match self
            .judge_event_part(key, &row.event_id, EventPart::Content, &row.content)
            .map_err(locked)?
        {
            PartFormat::Current => None,
            PartFormat::Legacy(body) => Some(self.reseal_body(row, EventPart::Content, &body)?),
            PartFormat::Foreign => return Ok(None),
        };
        let payload = match row.raw_payload_json.as_deref() {
            Some(payload) => self.reseal_payload(row, payload)?,
            None => None,
        };
        if content.is_none() && payload.is_none() {
            return Ok(None);
        }
        Ok(Some(ResealedParts {
            content: content.unwrap_or_else(|| row.content.clone()),
            raw_payload_json: payload.or_else(|| row.raw_payload_json.clone()),
        }))
    }

    /// Seal `body` again as `part` of `row`, in format 2 under the row's record id.
    fn reseal_body(&self, row: &SealedRow, part: EventPart, body: &str) -> Result<String, ResealStop> {
        let key = row.idempotency_key.as_deref();
        let record_id = format!("{}{}", record_id_of(key, &row.event_id), part.suffix());
        self.seal(SealKind::message(key.is_some(), part), &record_id, body)
            .map_err(|error| seal_stop(&error))
    }

    /// The new value of one sealed part, or `None` when it is kept.
    fn reseal_part(&self, row: &SealedRow, part: EventPart, stored: &str) -> Result<Option<String>, ResealStop> {
        match self
            .judge_event_part(row.idempotency_key.as_deref(), &row.event_id, part, stored)
            .map_err(locked)?
        {
            PartFormat::Legacy(body) => self.reseal_body(row, part, &body).map(Some),
            PartFormat::Current | PartFormat::Foreign => Ok(None),
        }
    }

    /// The new payload of `row`, or `None` when it is kept. The shapes are
    /// those `reveal` opens, in its order: a wrapper with a sealed
    /// `encrypted_child_payload` (and the sealed `removed_content`,
    /// `removed_payload` and `original_payload_json` beside it, which `reveal`
    /// opens when the child payload does not), the whole payload sealed, an
    /// ingress wrapper with a sealed `original_payload_json`. Every other key
    /// of a wrapper is kept.
    fn reseal_payload(&self, row: &SealedRow, payload: &str) -> Result<Option<String>, ResealStop> {
        let parsed = serde_json::from_str::<serde_json::Value>(payload).ok();
        if let Some(serde_json::Value::Object(wrapper)) = &parsed
            && wrapper
                .get("encrypted_child_payload")
                .is_some_and(serde_json::Value::is_string)
        {
            let mut wrapper = wrapper.clone();
            let mut changed = false;
            for (field, part) in [
                ("encrypted_child_payload", EventPart::Payload),
                ("removed_content", EventPart::Content),
                ("removed_payload", EventPart::Payload),
                ("original_payload_json", EventPart::Payload),
            ] {
                let Some(stored) = wrapper.get(field).and_then(serde_json::Value::as_str) else {
                    continue;
                };
                if let Some(sealed) = self.reseal_part(row, part, stored)? {
                    wrapper.insert(field.to_owned(), serde_json::Value::String(sealed));
                    changed = true;
                }
            }
            return Ok(changed.then(|| serde_json::Value::Object(wrapper).to_string()));
        }
        match self
            .judge_event_part(
                row.idempotency_key.as_deref(),
                &row.event_id,
                EventPart::Payload,
                payload,
            )
            .map_err(locked)?
        {
            PartFormat::Legacy(body) => return self.reseal_body(row, EventPart::Payload, &body).map(Some),
            PartFormat::Current => return Ok(None),
            PartFormat::Foreign => {}
        }
        if let Some(serde_json::Value::Object(mut wrapper)) = parsed
            && let Some(stored) = wrapper
                .get("original_payload_json")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
            && let Some(sealed) = self.reseal_part(row, EventPart::Payload, &stored)?
        {
            wrapper.insert("original_payload_json".to_owned(), serde_json::Value::String(sealed));
            return Ok(Some(serde_json::Value::Object(wrapper).to_string()));
        }
        Ok(None)
    }
}
