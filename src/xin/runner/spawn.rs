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
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::task::{JoinError, JoinSet};
use tokio_util::sync::CancellationToken;

type RunFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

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
