//! This process's row in `xin_workers`: its heartbeat, the decision whether it
//! dispatches, the release of dead workers' work and its own exit release.
//!
//! There is no elected dispatcher. Every live scheduler process may claim; the
//! claim CAS and the lease epochs make each claim exclusive. A daemon always
//! dispatches. A chat dispatches only while no live daemon is registered, so a
//! closing terminal never aborts work a daemon could have run; it refuses
//! nothing, it simply does not claim.
use super::worker_id;
use crate::config::Config;
use crate::xin::store::{self, WorkerKind, WorkerRelease};
use tokio::time::Duration;

/// How often the heartbeat of this process is renewed. A row is live while its
/// heartbeat is less than 20 s old (`store::live_daemon`).
pub(super) const HEARTBEAT_EVERY: Duration = Duration::from_secs(5);

/// The registration of the dispatcher of this process for one store. Dropping
/// it without [`Registration::release`] (the dispatcher's future was dropped)
/// still releases the work and deletes the row.
pub(super) struct Registration {
    config: Config,
    worker_id: String,
    kind: WorkerKind,
    released: bool,
}

impl Registration {
    /// Insert this process's row.
    pub(super) fn register(config: &Config, kind: WorkerKind) -> Self {
        let registration = Self {
            config: config.clone(),
            worker_id: worker_id(),
            kind,
            released: false,
        };
        registration.renew();
        registration
    }

    /// Renew the heartbeat (re-inserting the row if it was removed as dead).
    pub(super) fn renew(&self) {
        if let Err(error) = store::upsert_worker(&self.config, &self.worker_id, self.kind) {
            tracing::warn!(
                target: "xin",
                error = %crate::agent::diagnostics::error_class(&error),
                "xin worker heartbeat failed"
            );
        }
    }

    /// Whether this process claims work in the coming pass: always for a
    /// daemon, for a chat while no live daemon is registered. A failed read
    /// dispatches (the claim CAS keeps every claim exclusive anyway).
    pub(super) fn dispatches(&self) -> bool {
        match self.kind {
            WorkerKind::Daemon => true,
            WorkerKind::Chat => match store::live_daemon(&self.config, &self.worker_id) {
                Ok(daemon_live) => !daemon_live,
                Err(error) => {
                    tracing::warn!(
                        target: "xin",
                        error = %crate::agent::diagnostics::error_class(&error),
                        "xin daemon liveness check failed"
                    );
                    true
                }
            },
        }
    }

    /// Release the work of workers whose heartbeat lapsed.
    pub(super) fn release_dead(&self) {
        match store::release_dead_workers(&self.config) {
            Ok(released) if released != WorkerRelease::default() => tracing::info!(
                target: "xin",
                steps = released.steps,
                tasks = released.tasks,
                "released the work of dead xin workers"
            ),
            Ok(_) => {}
            Err(error) => tracing::warn!(
                target: "xin",
                error = %crate::agent::diagnostics::error_class(&error),
                "dead xin worker release failed"
            ),
        }
    }

    /// The exit sequence after the runs were aborted: put this process's
    /// claimed and running work back for the next process and delete its row.
    pub(super) fn release(mut self) -> WorkerRelease {
        self.release_now()
    }

    fn release_now(&mut self) -> WorkerRelease {
        self.released = true;
        match store::release_worker(&self.config, &self.worker_id) {
            Ok(released) => {
                tracing::info!(
                    target: "xin",
                    steps = released.steps,
                    tasks = released.tasks,
                    "released this process's xin work"
                );
                released
            }
            Err(error) => {
                tracing::warn!(
                    target: "xin",
                    error = %crate::agent::diagnostics::error_class(&error),
                    "xin worker release failed; its leases lapse instead"
                );
                WorkerRelease::default()
            }
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if !self.released {
            self.release_now();
        }
    }
}
