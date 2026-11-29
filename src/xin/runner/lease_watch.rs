//! The heartbeat and authority-poll loop shared by task and step runs.
//!
//! While a run executes, a background task renews its lease every `ttl/3`
//! (at least every 5 s) and checks once a second that the lease is still the
//! current one. When the lease deadline passes, a renewal reports the lease
//! gone, or the poll sees it revoked (cancel, retry, skip, remove; a pause is
//! not a revocation), the watch fires its `lost` token and the run is dropped. Dropping the watch stops the background task, so an aborted
//! run never keeps renewing a lease nobody uses.
use crate::config::Config;
use crate::xin::store::{self, XinStepLease, XinTaskLease};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

/// Floor for the heartbeat interval so very short leases still renew sanely.
const MIN_HEARTBEAT_SECS: u64 = 5;
const AUTHORITY_POLL_SECS: u64 = 1;

/// A lease whose generation a run holds: a task lease or a step lease.
pub(super) trait WatchedLease: Clone + Send + 'static {
    fn expires_at(&self) -> DateTime<Utc>;
    /// The renewed lease, or `None` when this generation lost its authority.
    fn renew(&self, config: &Config, id: &str, ttl_secs: u64) -> anyhow::Result<Option<Self>>;
    fn is_current(&self, config: &Config, id: &str) -> anyhow::Result<bool>;
}

impl WatchedLease for XinTaskLease {
    fn expires_at(&self) -> DateTime<Utc> {
        self.expires_at
    }

    fn renew(&self, config: &Config, id: &str, ttl_secs: u64) -> anyhow::Result<Option<Self>> {
        store::renew_task_lease_generation(config, id, self, ttl_secs)
    }

    fn is_current(&self, config: &Config, id: &str) -> anyhow::Result<bool> {
        store::task_lease_is_current(config, id, self, Utc::now())
    }
}

impl WatchedLease for XinStepLease {
    fn expires_at(&self) -> DateTime<Utc> {
        self.expires_at
    }

    fn renew(&self, config: &Config, id: &str, ttl_secs: u64) -> anyhow::Result<Option<Self>> {
        store::renew_step_lease_generation(config, id, self, ttl_secs)
    }

    fn is_current(&self, config: &Config, id: &str) -> anyhow::Result<bool> {
        store::step_lease_is_current(config, id, self, Utc::now())
    }
}

/// The running heartbeat of one lease.
pub(super) struct LeaseWatch<L: WatchedLease> {
    stop: CancellationToken,
    lost: CancellationToken,
    lease: Arc<Mutex<L>>,
    handle: Option<JoinHandle<bool>>,
    id: String,
}

impl<L: WatchedLease> LeaseWatch<L> {
    /// Start renewing `lease` of task or step `id`.
    pub(super) fn start(config: &Config, id: &str, lease: L, ttl_secs: u64) -> Self {
        let stop = CancellationToken::new();
        let lost = CancellationToken::new();
        let shared = Arc::new(Mutex::new(lease.clone()));
        let handle = tokio::spawn(watch(
            config.clone(),
            id.to_owned(),
            lease,
            Arc::clone(&shared),
            ttl_secs,
            stop.clone(),
            lost.clone(),
        ));
        Self {
            stop,
            lost,
            lease: shared,
            handle: Some(handle),
            id: id.to_owned(),
        }
    }

    /// Fires when the run lost its authority.
    pub(super) fn lost(&self) -> CancellationToken {
        self.lost.clone()
    }

    /// Stop the heartbeat. Returns whether authority was lost during the run,
    /// and the newest renewed lease generation.
    pub(super) async fn finish(mut self) -> (bool, L) {
        self.stop.cancel();
        let authority_lost = match self.handle.take() {
            Some(handle) => match handle.await {
                Ok(lost) => lost,
                Err(error) => {
                    tracing::warn!(target: "xin", id = %self.id, "lease heartbeat join failed: {error}");
                    true
                }
            },
            None => true,
        };
        let lease = self.lease.lock().clone();
        (authority_lost, lease)
    }
}

impl<L: WatchedLease> Drop for LeaseWatch<L> {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// The heartbeat loop. Returns `true` when authority was lost, `false` when
/// stopped by its owner.
async fn watch<L: WatchedLease>(
    config: Config,
    id: String,
    initial: L,
    shared: Arc<Mutex<L>>,
    ttl_secs: u64,
    stop: CancellationToken,
    lost: CancellationToken,
) -> bool {
    let heartbeat_secs = (ttl_secs / 3).max(MIN_HEARTBEAT_SECS);
    let mut current = initial;
    let mut ticker = time::interval(Duration::from_secs(heartbeat_secs));
    let mut authority_poll = time::interval(Duration::from_secs(AUTHORITY_POLL_SECS));
    // Skip the immediate first tick: the lease was just set by the claim.
    ticker.tick().await;
    let initial_deadline = (current.expires_at() - Utc::now()).to_std().unwrap_or(Duration::ZERO);
    let lease_deadline = time::sleep(initial_deadline);
    tokio::pin!(lease_deadline);
    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => return false,
            () = &mut lease_deadline => {
                tracing::warn!(target: "xin", id = %id, "lease deadline elapsed; cancelling execution");
                lost.cancel();
                return true;
            }
            _ = ticker.tick() => match current.renew(&config, &id, ttl_secs) {
                Ok(Some(renewed)) => {
                    tracing::debug!(target: "xin", id = %id, "lease renewed");
                    let remaining = (renewed.expires_at() - Utc::now()).to_std().unwrap_or(Duration::ZERO);
                    current = renewed.clone();
                    *shared.lock() = renewed;
                    lease_deadline.as_mut().reset(time::Instant::now() + remaining);
                }
                Ok(None) => {
                    tracing::warn!(target: "xin", id = %id, "lease lost; stopping heartbeat");
                    lost.cancel();
                    return true;
                }
                Err(e) => tracing::warn!(target: "xin", id = %id, "heartbeat renewal failed: {e}"),
            },
            _ = authority_poll.tick() => match current.is_current(&config, &id) {
                Ok(true) => {}
                Ok(false) => {
                    tracing::info!(target: "xin", id = %id, "cancellation observed");
                    lost.cancel();
                    return true;
                }
                Err(error) => tracing::warn!(target: "xin", id = %id, "authority poll failed: {error}"),
            },
        }
    }
}
