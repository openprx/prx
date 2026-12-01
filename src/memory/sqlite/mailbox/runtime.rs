//! Receiver-owned live execution/lease state, shared by every memory clone.
use crate::messaging::SessionAddr;
use crate::messaging::mailbox::MailboxScope;
use parking_lot::{Condvar, Mutex};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};
use uuid::Uuid;

/// Independently opened pools in the receiving process must share the same
/// lease registry; otherwise an erase through a second handle could miss IPC.
pub(in crate::memory::sqlite) fn for_database(path: &std::path::Path) -> anyhow::Result<Arc<Runtime>> {
    type Registry = Mutex<BTreeMap<std::path::PathBuf, std::sync::Weak<Runtime>>>;
    static REGISTRY: std::sync::OnceLock<Registry> = std::sync::OnceLock::new();
    let identity = std::fs::canonicalize(path)?;
    let mut entries = REGISTRY.get_or_init(Mutex::default).lock();
    entries.retain(|_, runtime| runtime.strong_count() > 0);
    if let Some(runtime) = entries.get(&identity).and_then(std::sync::Weak::upgrade) {
        return Ok(runtime);
    }
    let runtime = Arc::new(Runtime::default());
    entries.insert(identity, Arc::downgrade(&runtime));
    Ok(runtime)
}

#[derive(Default)]
pub(in crate::memory::sqlite) struct Runtime {
    drainers: Mutex<Vec<std::sync::Weak<dyn crate::messaging::mailbox::MailboxCacheDrainer>>>,
    state: Mutex<State>,
    changed: Condvar,
}
#[derive(Default)]
struct State {
    leases: BTreeMap<Uuid, (usize, usize)>,
    executions: HashMap<SessionAddr, (MailboxScope, String)>,
    /// `(workspace, owner)` -> clock second of its last committed retention pass.
    gc_at: HashMap<(String, String), i64>,
    sweep: Sweep,
}

/// Progress of the idle-scope retention sweep run off the daemon tick.
#[derive(Default)]
struct Sweep {
    /// A sweep is running; another tick does not start a second one.
    running: bool,
    /// Last scope id visited by an unfinished cycle; `None` starts a cycle.
    cursor: Option<String>,
    /// Clock second the last cycle started.
    started_at: Option<i64>,
}

/// Answer of [`Runtime::sweep_start`]: whether an idle-scope sweep starts now
/// and where.
pub(in crate::memory::sqlite) enum SweepStart {
    /// A sweep is running, or the last cycle started less than one retention
    /// interval ago; nothing starts.
    NotDue,
    /// A new cycle starts at the first scope.
    NewCycle,
    /// The unfinished cycle continues after this scope id.
    After(String),
}

/// Seconds between two retention passes of one owner, run by its next accept or
/// publish, and between two cycles of the idle-scope sweep run off the daemon
/// tick. Housekeeping only: nothing waits for it and nothing is refused.
const GC_INTERVAL_SECONDS: i64 = 300;

pub(in crate::memory::sqlite) struct Lease {
    runtime: Arc<Runtime>,
    scope: Uuid,
    cache: bool,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.runtime.state.lock();
        if let Some(count) = state.leases.get_mut(&self.scope) {
            if self.cache {
                count.1 = count.1.saturating_sub(1);
            } else {
                count.0 = count.0.saturating_sub(1);
            }
            if *count == (0, 0) {
                state.leases.remove(&self.scope);
            }
        }
        self.runtime.changed.notify_all();
    }
}
impl Runtime {
    pub fn lease(self: &Arc<Self>, scope: Uuid) -> Lease {
        let mut state = self.state.lock();
        state.leases.entry(scope).or_default().0 += 1;
        Lease {
            runtime: Arc::clone(self),
            scope,
            cache: false,
        }
    }
    pub fn cache_lease(self: &Arc<Self>, scope: Uuid) -> Lease {
        self.state.lock().leases.entry(scope).or_default().1 += 1;
        Lease {
            runtime: Arc::clone(self),
            scope,
            cache: true,
        }
    }
    pub fn set_execution(&self, addr: SessionAddr, scope: MailboxScope, run: Option<String>) {
        let mut state = self.state.lock();
        if let Some(run) = run {
            state.executions.insert(addr, (scope, run));
        } else if state.executions.get(&addr).is_some_and(|(bound, _)| bound == &scope) {
            state.executions.remove(&addr);
        }
    }
    pub fn close_execution(&self, addr: &SessionAddr, scope: &MailboxScope, run: &str) {
        let mut state = self.state.lock();
        if state
            .executions
            .get(addr)
            .is_some_and(|(bound, current)| bound == scope && current == run)
        {
            state.executions.remove(addr);
        }
    }
    pub fn execution(&self, addr: &SessionAddr, scope: &MailboxScope) -> Option<String> {
        self.state
            .lock()
            .executions
            .get(addr)
            .filter(|(bound, _)| bound == scope)
            .map(|(_, run)| run.clone())
    }
    pub fn has_leases(&self, scope: Uuid) -> bool {
        self.state.lock().leases.get(&scope).is_some_and(|counts| counts.0 > 0)
    }
    pub fn has_scope_leases(&self, scope: Uuid) -> bool {
        self.state.lock().leases.contains_key(&scope)
    }
    pub fn register_drainer(&self, drainer: &Arc<dyn crate::messaging::mailbox::MailboxCacheDrainer>) {
        let mut drainers = self.drainers.lock();
        drainers.retain(|drainer| drainer.strong_count() > 0);
        drainers.push(Arc::downgrade(drainer));
    }
    pub fn drain_and_join(&self, scope: Uuid, deadline: std::time::Duration) -> bool {
        let drainers: Vec<_> = self
            .drainers
            .lock()
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .collect();
        for drainer in drainers {
            drainer.drain(scope);
        }

        let Some(until) = std::time::Instant::now().checked_add(deadline) else {
            return false;
        };
        let mut state = self.state.lock();
        state.executions.retain(|_, (bound, _)| bound.scope_id != scope);
        while state.leases.contains_key(&scope) {
            if self.changed.wait_until(&mut state, until).timed_out() && state.leases.contains_key(&scope) {
                return false;
            }
        }
        true
    }
    /// Whether the owner's retention pass is due at `now`.
    pub fn gc_due(&self, workspace: &str, owner: &str, now: i64) -> bool {
        self.state
            .lock()
            .gc_at
            .get(&(workspace.to_owned(), owner.to_owned()))
            .is_none_or(|last| now.saturating_sub(*last) >= GC_INTERVAL_SECONDS)
    }
    /// Record a pass whose transaction committed.
    pub fn gc_done(&self, workspace: &str, owner: &str, now: i64) {
        self.state
            .lock()
            .gc_at
            .insert((workspace.to_owned(), owner.to_owned()), now);
    }
    /// Start an idle-scope sweep at `now` when one is due and say where it
    /// starts ([`SweepStart`]). Every start other than
    /// [`SweepStart::NotDue`] is followed by [`Self::sweep_finish`].
    pub fn sweep_start(&self, now: i64) -> SweepStart {
        let mut state = self.state.lock();
        let sweep = &mut state.sweep;
        if sweep.running {
            return SweepStart::NotDue;
        }
        if sweep.cursor.is_none() {
            if sweep
                .started_at
                .is_some_and(|last| now.saturating_sub(last) < GC_INTERVAL_SECONDS)
            {
                return SweepStart::NotDue;
            }
            sweep.started_at = Some(now);
        }
        sweep.running = true;
        sweep.cursor.clone().map_or(SweepStart::NewCycle, SweepStart::After)
    }
    /// End the running sweep; `next` is where the cycle continues, `None` when
    /// it finished.
    pub fn sweep_finish(&self, next: Option<String>) {
        let mut state = self.state.lock();
        state.sweep.running = false;
        state.sweep.cursor = next;
    }
}
