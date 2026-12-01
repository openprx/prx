//! Host side of message-log retention: when the store's retention pass runs.
//!
//! The pass itself lives in the SQLite store (`SyncStore::trim_message_log`).
//! This module decides the effective window, computes the cutoff and calls the
//! pass from the two triggers: memory creation (every process start) and an
//! hourly task in the gateway. A pass that used all its batches with expired
//! rows left is followed by more passes on one background thread, a short
//! pause apart, until a pass finds no more (see [`continue_in_background`]).
//! Nothing here is on a turn path.

use crate::config::SharedConfig;
use crate::memory::Memory;
use crate::memory::sync::{MessageTrim, SyncStore, TrimMode, TrimSkipped};
use chrono::{DateTime, Utc};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The rf sync journal keeps 14 days; the effective minimum is one day more.
const RF_SYNC_WINDOW_DAYS: u32 = 15;
/// Batches per hourly tick in the gateway.
const HOURLY_BATCHES: u32 = 20;
const FIRST_HOURLY_TICK: Duration = Duration::from_secs(60);
const HOURLY: Duration = Duration::from_secs(3600);
/// Batches of one continuation pass, and the pause before each one.
const CONTINUE_BATCHES: u32 = HOURLY_BATCHES;
const CONTINUE_PAUSE: Duration = Duration::from_secs(2);

/// Held while a pass of this process runs, so the start-up pass, the hourly
/// task and the continuation thread never run two passes at once.
static PASS_RUNNING: AtomicBool = AtomicBool::new(false);
/// Set while the continuation thread runs; at most one per process.
static CONTINUING: AtomicBool = AtomicBool::new(false);

/// Runs one pass unless another pass of this process runs (`None`).
fn guarded_pass(
    store: &dyn SyncStore,
    cutoff: DateTime<Utc>,
    max_batches: u32,
    mode: TrimMode,
) -> Option<anyhow::Result<MessageTrim>> {
    if PASS_RUNNING.swap(true, Ordering::AcqRel) {
        return None;
    }
    let result = store.trim_message_log(cutoff, max_batches, mode);
    PASS_RUNNING.store(false, Ordering::Release);
    Some(result)
}

/// Keeps passing on one background thread while expired rows remain: each
/// pass is `CONTINUE_BATCHES` bounded batches, [`CONTINUE_PAUSE`] after the
/// last one, so a large backlog drains in minutes without a restart instead of
/// one hourly pass at a time. The window `days` is the one of the pass that
/// found the backlog. Stops when a pass leaves nothing, on a failed pass (the
/// next start or hourly tick retries) and when the store shuts down. A second
/// call while the thread runs does nothing.
fn continue_in_background(store: Arc<dyn SyncStore>, days: u32) {
    if CONTINUING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = crate::runtime::blocking::spawn_detached_thread("prx-retention", move || {
        let shutdown = store.shutdown_signal();
        let started = std::time::Instant::now();
        let mut passes: u32 = 0;
        let mut events: u64 = 0;
        while !shutdown.is_cancelled() {
            std::thread::sleep(CONTINUE_PAUSE);
            let Some(cutoff) = cutoff_for(days) else {
                break;
            };
            match guarded_pass(store.as_ref(), cutoff, CONTINUE_BATCHES, TrimMode::Hourly) {
                // Another pass runs now; look again after the pause.
                None => {}
                // A pass skipped while an rf snapshot is open deleted
                // nothing and decided nothing: look again after the pause.
                Some(Ok(trim)) if trim.skipped != TrimSkipped::No => log_pass(cutoff, &trim),
                Some(Ok(trim)) => {
                    passes = passes.saturating_add(1);
                    events = events.saturating_add(trim.events);
                    // Every continued pass is logged, one that deleted
                    // nothing too, so the operator sees the backlog shrink.
                    log_counts(cutoff, &trim);
                    if !trim.more {
                        let elapsed_ms: u64 = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                        tracing::info!(passes, events, elapsed_ms, "message log retention backlog drained");
                        break;
                    }
                }
                Some(Err(error)) => {
                    tracing::warn!(
                        error = %crate::agent::diagnostics::error_class(&error),
                        "message log retention pass failed"
                    );
                    break;
                }
            }
        }
        CONTINUING.store(false, Ordering::Release);
    });
    if let Err(error) = spawned {
        CONTINUING.store(false, Ordering::Release);
        tracing::warn!(
            error_kind = ?error.kind(),
            "message log retention could not continue in the background; the next pass retries"
        );
    }
}

/// Maps the configured `memory.message_retention_days` to the effective window.
/// `0` disables the pass. `1..=14` run as 15 and warn once per process. No
/// value is refused.
pub(crate) fn effective_days(days: u32) -> Option<u32> {
    match days {
        0 => None,
        1..RF_SYNC_WINDOW_DAYS => {
            static WARNED: Once = Once::new();
            WARNED.call_once(|| {
                tracing::warn!(
                    days,
                    "memory.message_retention_days is below the rf sync window; using {RF_SYNC_WINDOW_DAYS}"
                );
            });
            Some(RF_SYNC_WINDOW_DAYS)
        }
        _ => Some(days),
    }
}

/// The oldest kept instant for an effective window. `None` only when the
/// window reaches past the representable calendar, where nothing is old enough.
fn cutoff_for(days: u32) -> Option<DateTime<Utc>> {
    Utc::now().checked_sub_days(chrono::Days::new(u64::from(days)))
}

/// Runs one retention pass for the memory backend built at process start.
/// Best effort: failures are logged and swallowed, like the hygiene pass.
pub fn run_once(memory: &dyn Memory, days: u32, max_batches: u32) {
    let Some(days) = effective_days(days) else {
        return;
    };
    let Some(store) = memory.sync_store() else {
        tracing::debug!("message log retention has no effect on this memory backend");
        return;
    };
    let Some(cutoff) = cutoff_for(days) else {
        return;
    };
    match guarded_pass(store.as_ref(), cutoff, max_batches, TrimMode::Startup) {
        None => {}
        Some(Ok(trim)) => {
            log_pass(cutoff, &trim);
            if trim.more {
                continue_in_background(store, days);
            }
        }
        Some(Err(error)) => tracing::warn!(
            error = %crate::agent::diagnostics::error_class(&error),
            "message log retention pass failed"
        ),
    }
}

/// Runs the pass every hour in the gateway. The window is read from the live
/// configuration on each tick, so an operator who changes the key at runtime
/// gets the next tick applied. Stops when the shutdown token is cancelled.
pub fn spawn_hourly(store: Arc<dyn SyncStore>, config: SharedConfig, shutdown: CancellationToken) {
    tokio::spawn(async move {
        let first = tokio::time::Instant::now() + FIRST_HOURLY_TICK;
        let mut tick = tokio::time::interval_at(first, HOURLY);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = tick.tick() => {}
            }
            let configured = config.pin().effective.memory.message_retention_days;
            let Some(days) = effective_days(configured) else {
                continue;
            };
            let Some(cutoff) = cutoff_for(days) else {
                continue;
            };
            let sync = Arc::clone(&store);
            let pass = crate::runtime::blocking::spawn_blocking(move || {
                guarded_pass(sync.as_ref(), cutoff, HOURLY_BATCHES, TrimMode::Hourly)
            });
            match pass.await {
                // The continuation thread or another pass runs; it goes on.
                Ok(None) => {}
                Ok(Some(Ok(trim))) => {
                    log_pass(cutoff, &trim);
                    if trim.more {
                        continue_in_background(Arc::clone(&store), days);
                    }
                }
                Ok(Some(Err(error))) => tracing::warn!(
                    error = %crate::agent::diagnostics::error_class(&error),
                    "message log retention pass failed"
                ),
                Err(_) => tracing::warn!("message log retention task did not finish"),
            }
        }
    });
}

/// Logs counts and the effective cutoff only. Never session keys, ids or text.
fn log_pass(cutoff: DateTime<Utc>, trim: &MessageTrim) {
    match trim.skipped {
        TrimSkipped::No => {}
        TrimSkipped::Throttled => {
            tracing::debug!(reason = "throttled", "message log retention pass skipped");
            return;
        }
        TrimSkipped::SnapshotOpen => {
            tracing::debug!(reason = "snapshot_open", "message log retention pass skipped");
            return;
        }
    }
    let deleted = trim.events
        + trim.runs
        + trim.turns
        + trim.attempts
        + trim.links
        + trim.documents
        + trim.traces
        + trim.compactions
        + trim.notices;
    if deleted > 0 {
        log_counts(cutoff, trim);
    }
}

/// The counts line of one pass (see [`log_pass`]).
fn log_counts(cutoff: DateTime<Utc>, trim: &MessageTrim) {
    let cutoff_unix_secs: i64 = cutoff.timestamp();
    tracing::info!(
        cutoff_unix_secs,
        events = trim.events,
        runs = trim.runs,
        turns = trim.turns,
        attempts = trim.attempts,
        links = trim.links,
        documents = trim.documents,
        traces = trim.traces,
        compactions = trim.compactions,
        notices = trim.notices,
        batches = trim.batches,
        more = trim.more,
        "message log retention pass"
    );
}
