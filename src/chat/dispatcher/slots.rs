//! Persistence-ownership guard, the online model and provider slots, and the provider-turn lifecycle events.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::providers::Provider;

// ─── RuntimeDualWriteGuard ─────────────────────────────────────────────────────

/// Dual-write suppression counter (Step 5a-1; 5a-5 Codex P1 fix: bool → AtomicU64 counter).
///
/// In Both/Redux mode the legacy path still runs while business Effects really execute. To keep
/// persistent resources such as history / session from being written twice, the reducer path does a +1
/// before executing a business Effect, and the legacy path skips its own write when the counter is > 0.
///
/// **5a-5 fix**: this used to be an `AtomicBool`, which had a serious timing window — when several
/// effects held a `DualWriteGuardScope` concurrently, one scope's drop cleared the whole active state,
/// letting another still-running effect's legacy path through. It is now an `AtomicU64` counter: each
/// scope enters with `fetch_add(1)` and exits with `fetch_sub(1)`, and `is_active()` is simply `> 0`.
///
/// The guard is held by `chat::run` as an `Arc<AtomicU64>` and shared by the dispatcher and the legacy path.
/// It is only constructed in Both/Redux mode; Off mode does not construct it (the legacy path writes once as usual).
///
/// Note: the guard is not a mutex — it is a policy switch, not a lock. When the legacy path finds the
/// counter > 0 it simply `continue`s; there is no wait semantics. That rules out any deadlock during dual writes.
#[derive(Debug, Clone)]
pub struct RuntimeDualWriteGuard {
    /// Active scope count (> 0 → the legacy path skips the matching persistence).
    pub(super) active: Arc<AtomicU64>,
}

impl RuntimeDualWriteGuard {
    /// Construct a new guard (active=0, the legacy path persists as usual).
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Let the legacy path query whether Redux has preempted it (count > 0).
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire) > 0
    }

    /// Test observability: return the current active scope count (cfg(test) only, production code does not need it).
    #[cfg(test)]
    #[must_use]
    pub fn active_count(&self) -> u64 {
        self.active.load(Ordering::Acquire)
    }

    /// Create an RAII scope: +1 on entry, automatic -1 on exit (or panic).
    ///
    /// When several scopes exist at once the counter accumulates; it only returns to 0 after every scope drops.
    /// This fixes the "early drop wrongly clears" problem of the pre-5a-4 bool version.
    #[must_use]
    pub fn enter_scope(&self) -> DualWriteGuardScope {
        DualWriteGuardScope::enter(Arc::clone(&self.active))
    }
}

impl Default for RuntimeDualWriteGuard {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII scope for [`RuntimeDualWriteGuard`].
///
/// Entry accumulates via `fetch_add(1)`; `Drop` releases via `fetch_sub(1)`, on both normal exit and
/// panic unwind, so the counter always reflects the number of active scopes.
///
/// Constructed through `RuntimeDualWriteGuard::enter_scope()`.
pub struct DualWriteGuardScope {
    inner: Arc<AtomicU64>,
}

impl DualWriteGuardScope {
    pub(super) fn enter(inner: Arc<AtomicU64>) -> Self {
        inner.fetch_add(1, Ordering::Release);
        Self { inner }
    }
}

impl Drop for DualWriteGuardScope {
    fn drop(&mut self) {
        // saturating_sub via fetch_update would be safer, but counters are
        // strictly balanced (every fetch_add followed by exactly one Drop),
        // so fetch_sub is correct. Underflow would indicate a logic bug.
        self.inner.fetch_sub(1, Ordering::Release);
    }
}

// ─── ModelSlot (BUG-07: switch model online) ──────────────────────────────────

/// Hot-swappable model name handle.
///
/// BUG-07: `/model <name>` must update the model on the chat::run main loop side, while the code that
/// actually reads the model, `drive_start_turn_stream`, runs in a spawned dispatcher subtask (across the
/// spawn boundary, `EffectDeps` has already been moved into `EffectExecutor`). `Arc<RwLock<Arc<str>>>`
/// provides interior mutability: the main loop calls [`Self::set`] to replace it, and the subtask calls
/// [`Self::current`] at the start of each turn to read the newest value (for switching model on the same
/// provider, the provider itself is called per-call with a model, so no rebuild is needed). Reads happen
/// once per turn, so RwLock overhead is negligible, and it is naturally Send + Sync with no extra bounds.
#[derive(Clone)]
pub struct ModelSlot(Arc<parking_lot::RwLock<Arc<str>>>);

impl ModelSlot {
    /// Construct with the initial model name.
    #[must_use]
    pub fn new(model: Arc<str>) -> Self {
        Self(Arc::new(parking_lot::RwLock::new(model)))
    }

    /// Read the current model name. Returns an owned `Arc<str>` (clone is just an Arc bump) to hold across await.
    #[must_use]
    pub fn current(&self) -> Arc<str> {
        Arc::clone(&self.0.read())
    }

    /// Replace the model name. The next turn's `current()` reads the new value.
    pub fn set(&self, model: Arc<str>) {
        *self.0.write() = model;
    }
}

impl From<Arc<str>> for ModelSlot {
    fn from(model: Arc<str>) -> Self {
        Self::new(model)
    }
}

impl From<&str> for ModelSlot {
    fn from(model: &str) -> Self {
        Self::new(Arc::from(model))
    }
}

// ─── ProviderSlot (Bug #3: switch provider online) ───────────────────────────────

/// Hot-swappable provider handle.
///
/// Bug #3: `/provider <name>` must rebuild the provider on the chat::run main loop side, while the code
/// that actually reads the provider, `drive_start_turn_stream`, runs in a spawned dispatcher subtask
/// (across the spawn boundary, `EffectDeps` has already been moved into `EffectExecutor`). Same shape as
/// [`ModelSlot`]: `Arc<RwLock<Arc<dyn Provider>>>` provides interior mutability. After the main loop
/// rebuilds the provider it calls [`Self::set`] to swap it atomically, and the subtask calls
/// [`Self::current`] to read the newest handle each turn. Reads happen once per turn, so RwLock overhead is negligible.
///
/// Note: `provider` itself is wrapped in an `Arc`, so clone is just an Arc bump; the whole provider is
/// replaced (not just the model) because providers differ entirely in auth/base-url/protocol, so it must be rebuilt.
#[derive(Clone)]
pub struct ProviderSlot(Arc<parking_lot::RwLock<Arc<dyn Provider>>>);

impl ProviderSlot {
    /// Construct with the initial provider handle.
    #[must_use]
    pub fn new(provider: Arc<dyn Provider>) -> Self {
        Self(Arc::new(parking_lot::RwLock::new(provider)))
    }

    /// Read the current provider handle. Returns an owned `Arc` (clone is just an Arc bump) to hold across await.
    #[must_use]
    pub fn current(&self) -> Arc<dyn Provider> {
        Arc::clone(&self.0.read())
    }

    /// Replace the provider handle. The next turn's `current()` reads the new value.
    pub fn set(&self, provider: Arc<dyn Provider>) {
        *self.0.write() = provider;
    }
}

#[derive(Debug)]
pub enum ProviderTurnLifecycleEvent {
    HandleAttached {
        task_id: crate::chat::turn_scheduler::TurnTaskId,
        lease_id: u64,
        abort_handle: tokio::task::AbortHandle,
    },
    Started {
        task_id: crate::chat::turn_scheduler::TurnTaskId,
        lease_id: u64,
    },
    /// The worker supervisor saw the worker task panic and asks the registry
    /// owner to accept the failure; `accepted` carries the answer back.
    FailureRequested {
        task_id: crate::chat::turn_scheduler::TurnTaskId,
        lease_id: u64,
        accepted: tokio::sync::oneshot::Sender<bool>,
    },
    /// Sent by the worker supervisor after every join result; the single
    /// exit path of a provider-turn worker.
    Exited {
        task_id: crate::chat::turn_scheduler::TurnTaskId,
        lease_id: u64,
    },
}

static PROVIDER_TURN_EXECUTION_LEASE_IDS: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_provider_turn_execution_lease_id() -> u64 {
    PROVIDER_TURN_EXECUTION_LEASE_IDS.fetch_add(1, Ordering::Relaxed)
}
