//! The set of runs a dispatcher started.
//!
//! Task-locals do not cross `tokio::spawn`, so the dispatcher captures its
//! config generation, config manager and turn-cleanup tracker once and every
//! spawned run re-installs them: a run uses the generation its dispatcher was
//! started under and is owned by that dispatcher's cleanup tracker. Each run
//! also gets its own cleanup scope whose cancellation follows the dispatcher's
//! shutdown token. Dropping the set aborts every run it holds.
use super::{CONFIG_GENERATION, CONFIG_MANAGER};
use crate::runtime::turn_cleanup::{CleanupScope, CleanupTracker, current_tracker};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::task::{JoinError, JoinSet};
use tokio_util::sync::CancellationToken;

pub(super) type RunFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

pub(super) struct RunSet {
    runs: JoinSet<()>,
    in_flight: Arc<Mutex<HashSet<String>>>,
    generation: Option<Arc<crate::config::ConfigGeneration>>,
    manager: Option<crate::config::SharedConfig>,
    tracker: Option<Arc<CleanupTracker>>,
    shutdown: CancellationToken,
}

/// Removes its run's key from the in-flight set when the run ends, including
/// when it is aborted.
struct InFlight {
    set: Arc<Mutex<HashSet<String>>>,
    key: String,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.set.lock().remove(&self.key);
    }
}

impl RunSet {
    /// Capture the task-locals of the calling dispatcher.
    pub(super) fn capture(shutdown: CancellationToken) -> Self {
        Self {
            runs: JoinSet::new(),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            generation: CONFIG_GENERATION.try_with(Arc::clone).ok(),
            manager: CONFIG_MANAGER.try_with(Arc::clone).ok(),
            tracker: current_tracker(),
            shutdown,
        }
    }

    /// Whether a run under `key` is still in flight in this process.
    pub(super) fn contains(&self, key: &str) -> bool {
        self.in_flight.lock().contains(key)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// Number of runs in flight.
    pub(super) fn len(&self) -> usize {
        self.runs.len()
    }

    /// Wait for the next run to end. Callers check [`Self::is_empty`] first.
    pub(super) async fn join_next(&mut self) -> Option<Result<(), JoinError>> {
        self.runs.join_next().await
    }

    /// The cleanup scope a run will be owned by, taken before its claim so a
    /// claim is never made while the cleanup owner refuses new work (it is
    /// shutting down). `None` then, and the caller claims nothing.
    pub(super) fn reserve(&self) -> Option<CleanupScope> {
        match CleanupScope::new(self.tracker.as_ref(), self.shutdown.child_token()) {
            Ok(scope) => Some(scope),
            Err(error) => {
                tracing::warn!(
                    target: "xin",
                    error = %crate::agent::diagnostics::error_class(&error),
                    "xin run not started: cleanup owner closed"
                );
                None
            }
        }
    }

    /// Spawn `run` under `key`, owned by `scope` (from [`Self::reserve`]).
    pub(super) fn spawn(&mut self, scope: CleanupScope, key: String, run: impl Future<Output = ()> + Send + 'static) {
        self.in_flight.lock().insert(key.clone());
        let guard = InFlight {
            set: Arc::clone(&self.in_flight),
            key,
        };
        let owned: RunFuture = Box::pin(async move {
            let _guard = guard;
            if let Err(error) = scope
                .run(async move {
                    run.await;
                    Ok(())
                })
                .await
            {
                tracing::warn!(
                    target: "xin",
                    error = %crate::agent::diagnostics::error_class(&error),
                    "xin run cleanup incomplete"
                );
            }
        });
        let with_generation: RunFuture = match self.generation.clone() {
            Some(generation) => Box::pin(CONFIG_GENERATION.scope(generation, owned)),
            None => owned,
        };
        let with_manager: RunFuture = match self.manager.clone() {
            Some(manager) => Box::pin(CONFIG_MANAGER.scope(manager, with_generation)),
            None => with_generation,
        };
        self.runs.spawn(with_manager);
    }
}

/// A run started outside the dispatch pass (for example a gateway "run now")
/// and handed to the dispatcher of its store, with its in-flight key.
pub(super) type HandedRun = (String, RunFuture);

type HandoffSender = tokio::sync::mpsc::UnboundedSender<HandedRun>;

/// The hand-off channel of the dispatcher running in this process for each
/// Xin store, keyed by the store path. The value carries the registration
/// number so a stopping dispatcher removes only its own entry.
static HANDOFFS: std::sync::OnceLock<Mutex<HashMap<PathBuf, (u64, HandoffSender)>>> = std::sync::OnceLock::new();
static NEXT_HANDOFF: AtomicU64 = AtomicU64::new(1);

/// The registry key of a store: its canonical path, as the wake notifier uses.
fn store_key(db_path: &Path) -> PathBuf {
    std::fs::canonicalize(db_path).unwrap_or_else(|_| db_path.to_path_buf())
}

fn handoffs() -> &'static Mutex<HashMap<PathBuf, (u64, HandoffSender)>> {
    HANDOFFS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A dispatcher's registration as the owner of runs handed to its store.
/// Dropping it unregisters the dispatcher.
pub(super) struct Handoff {
    path: PathBuf,
    id: u64,
    receiver: tokio::sync::mpsc::UnboundedReceiver<HandedRun>,
}

impl Handoff {
    /// Register the calling dispatcher for the store at `db_path`; the newest
    /// registration wins.
    pub(super) fn register(db_path: &Path) -> Self {
        // Unbounded: each message is one run that is already claimed, sent by
        // a caller that claims synchronously and never waits; a bound would
        // only make such a claim wait or be dropped.
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let id = NEXT_HANDOFF.fetch_add(1, Ordering::Relaxed);
        let path = store_key(db_path);
        handoffs().lock().insert(path.clone(), (id, sender));
        Self { path, id, receiver }
    }

    /// The next handed-over run.
    pub(super) async fn recv(&mut self) -> Option<HandedRun> {
        self.receiver.recv().await
    }
}

impl Drop for Handoff {
    fn drop(&mut self) {
        let mut map = handoffs().lock();
        if map.get(&self.path).is_some_and(|(id, _)| *id == self.id) {
            map.remove(&self.path);
        }
    }
}

/// Start `run` (an already claimed run under `key`): on the dispatcher of the
/// store at `db_path` when one runs in this process, so the run is owned by
/// it and stopped with it; otherwise as its own task with a root cleanup
/// scope. Fails only when called outside a tokio runtime.
pub(super) fn start_handed(db_path: &Path, key: String, run: RunFuture) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Handle::try_current()?;
    let handed = {
        let path = store_key(db_path);
        let map = handoffs().lock();
        match map.get(&path) {
            Some((_, sender)) => sender.send((key, run)).map_err(|refused| refused.0),
            None => Err((key, run)),
        }
    };
    let Err((_key, run)) = handed else {
        return Ok(());
    };
    let scope = CleanupScope::new(None, CancellationToken::new())?;
    runtime.spawn(async move {
        if let Err(error) = scope
            .run(async move {
                run.await;
                Ok(())
            })
            .await
        {
            tracing::warn!(
                target: "xin",
                error = %crate::agent::diagnostics::error_class(&error),
                "xin run cleanup incomplete"
            );
        }
    });
    Ok(())
}
