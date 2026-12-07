//! Process-wide set of the per-account bridge instances.
//!
//! An instance outlives the channels component that started it. Each start
//! of the component reconciles the set with its config: an instance whose
//! inputs (the [`Fingerprint`]) are unchanged is kept with its socket, its
//! connection and its running turns; one whose inputs changed, or whose
//! account no enabled agent carries any more, is stopped with
//! [`StopReason::AgentUpdated`] before anything binds its socket path again;
//! a wanted account without an instance gets a new one. Entries are keyed by
//! socket path, so workspaces (and tests) never see each other's instances.
//!
//! A bridge turn runs on a detached task under a cleanup owner held here
//! rather than by the component, so it finishes on the component generation
//! that admitted it even after that generation is replaced.

use super::accounts::Persona;
use super::instances::{self, Binding};
use super::{RamfluxChannel, StopReason, socket};
use crate::channels::ConversationHistoryMap;
use crate::channels::rich::RichChannel;
use crate::config::Config;
use crate::runtime::turn_cleanup::CleanupTracker;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Weak};
use tokio_util::sync::CancellationToken;

/// Everything an instance reads from the config. A kept instance serves its
/// turns from these values, so any change restarts it.
struct Fingerprint {
    agent: String,
    account_id: String,
    persona: Persona,
    agent_supervised: bool,
    /// The effective `[channels_config.ramflux]`; `None` when it could not
    /// be encoded, which never compares equal.
    bridge: Option<serde_json::Value>,
    workspace_dir: PathBuf,
    secrets_dir: PathBuf,
}

impl Fingerprint {
    fn of(binding: &Binding<'_>, bridge: Option<&serde_json::Value>, workspace_dir: &Path, secrets_dir: &Path) -> Self {
        Self {
            agent: binding.agent.to_owned(),
            account_id: binding.account_id.to_owned(),
            persona: binding.persona.clone(),
            agent_supervised: binding.agent_supervised,
            bridge: bridge.cloned(),
            workspace_dir: workspace_dir.to_path_buf(),
            secrets_dir: secrets_dir.to_path_buf(),
        }
    }

    fn same_inputs(&self, other: &Self) -> bool {
        self.bridge.is_some()
            && self.bridge == other.bridge
            && self.agent == other.agent
            && self.account_id == other.account_id
            && self.persona == other.persona
            && self.agent_supervised == other.agent_supervised
            && self.workspace_dir == other.workspace_dir
            && self.secrets_dir == other.secrets_dir
    }
}

struct Entry {
    fingerprint: Fingerprint,
    channel: RamfluxChannel,
}

/// Live instances by socket path.
static ENTRIES: LazyLock<Mutex<HashMap<PathBuf, Entry>>> = LazyLock::new(Mutex::default);
/// Stops in progress by socket path; each token is cancelled when its stop
/// has finished. A stop runs on its own task, so it completes even when the
/// reconcile that started it is aborted.
static STOPPING: LazyLock<Mutex<HashMap<PathBuf, CancellationToken>>> = LazyLock::new(Mutex::default);
/// Serializes reconciles.
static RECONCILE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Cleanup owners of bridge turns: the current one, and earlier ones that
/// still own a running turn. A fresh owner per reconcile keeps a failed
/// cleanup from refusing bridge turns for the rest of the process, as a
/// component-owned tracker is replaced with its generation.
struct Lane {
    current: Arc<CleanupTracker>,
    retired: Vec<Weak<CleanupTracker>>,
}

static LANE: LazyLock<Mutex<Lane>> = LazyLock::new(|| {
    Mutex::new(Lane {
        current: Arc::new(CleanupTracker::default()),
        retired: Vec::new(),
    })
});

/// The cleanup owner of a bridge turn admitted now.
pub(crate) fn turn_tracker() -> Arc<CleanupTracker> {
    Arc::clone(&LANE.lock().current)
}

fn rotate_lane() {
    let mut lane = LANE.lock();
    let fresh = Arc::new(CleanupTracker::default());
    let previous = std::mem::replace(&mut lane.current, fresh);
    lane.retired.retain(|tracker| tracker.strong_count() > 0);
    lane.retired.push(Arc::downgrade(&previous));
}

/// Result of one reconcile.
pub(crate) struct Reconciled {
    /// The live instances of the workspace, in agent order, attached to the
    /// caller's stores.
    pub channels: Vec<RamfluxChannel>,
    /// Bindings that can get a socket.
    pub wanted: usize,
    /// Instances this reconcile stopped.
    pub stopped: usize,
}

/// Whether any bridge instance of `workspace_dir` is live.
#[must_use]
pub(crate) fn any_live(workspace_dir: &Path) -> bool {
    let run_dir = instances::run_dir(workspace_dir);
    ENTRIES.lock().keys().any(|path| path.starts_with(&run_dir))
}

/// The live instance of `workspace_dir` whose routing name is `name`
/// (`ramflux:<id_hash(account)>`), if any.
#[must_use]
pub(crate) fn live_channel(workspace_dir: &Path, name: &str) -> Option<RamfluxChannel> {
    let run_dir = instances::run_dir(workspace_dir);
    ENTRIES
        .lock()
        .iter()
        .find(|(path, entry)| path.starts_with(&run_dir) && entry.channel.inner.name == name)
        .map(|(_, entry)| entry.channel.clone())
}

/// The live instance whose routing name is `name`, in any workspace. Names
/// carry the account hash, so two live instances share one only when two
/// workspaces of this process bind the same account.
#[must_use]
pub(crate) fn live_channel_named(name: &str) -> Option<RamfluxChannel> {
    ENTRIES
        .lock()
        .values()
        .find(|entry| entry.channel.inner.name == name)
        .map(|entry| entry.channel.clone())
}

/// Look up a live bridge instance of `workspace_dir` by either exact routing
/// name (`ramflux:<hash>`) or named agent key (`[agents.<name>]`).
#[must_use]
pub(crate) fn live_channel_for_target(workspace_dir: &Path, target: &str) -> Option<RamfluxChannel> {
    let run_dir = instances::run_dir(workspace_dir);
    ENTRIES
        .lock()
        .iter()
        .find(|(path, entry)| {
            path.starts_with(&run_dir) && (entry.channel.inner.name == target || entry.fingerprint.agent == target)
        })
        .map(|(_, entry)| entry.channel.clone())
}

/// All live bridge instances of `workspace_dir`, sorted deterministically by agent name.
#[must_use]
pub(crate) fn live_channels_in_workspace(workspace_dir: &Path) -> Vec<RamfluxChannel> {
    let run_dir = instances::run_dir(workspace_dir);
    let mut live: Vec<(String, RamfluxChannel)> = ENTRIES
        .lock()
        .iter()
        .filter(|(path, _)| path.starts_with(&run_dir))
        .map(|(_, entry)| (entry.fingerprint.agent.clone(), entry.channel.clone()))
        .collect();
    live.sort_by(|left, right| left.0.cmp(&right.0));
    live.into_iter().map(|(_, channel)| channel).collect()
}

/// Bring the workspace's instances in line with `config` and attach every
/// live one to `memory` and `histories` (see the module docs). An instance
/// that fails to build is skipped with a warning that names no account; the
/// next reconcile tries again.
pub(crate) async fn reconcile(
    config: &Config,
    memory: &Arc<dyn crate::memory::Memory>,
    histories: &ConversationHistoryMap,
) -> Reconciled {
    let _serial = RECONCILE.lock().await;
    let workspace_dir = config.workspace_dir.as_path();
    let run_dir = instances::run_dir(workspace_dir);
    // A stop of an aborted earlier reconcile finishes before its path binds again.
    await_stops(&run_dir).await;
    rotate_lane();
    let bridge = config.channels_config.ramflux.clone().unwrap_or_default();
    let bridge_value = serde_json::to_value(&bridge).ok();
    let secrets = instances::secrets_dir(config);
    let mut bindings: Vec<Binding<'_>> = config
        .agents
        .iter()
        .filter_map(|(name, agent)| instances::binding(config, name, agent))
        .collect();
    bindings.sort_by(|left, right| left.agent.cmp(right.agent));
    if bindings.is_empty() {
        tracing::info!("no enabled agent carries an rf_account_id; no ramflux socket is opened");
    }
    let wanted: Vec<(PathBuf, Fingerprint, Binding<'_>)> = instances::startable(bindings, workspace_dir)
        .into_iter()
        .map(|binding| {
            let path = instances::account_socket_path(workspace_dir, binding.account_id);
            let fingerprint = Fingerprint::of(&binding, bridge_value.as_ref(), workspace_dir, &secrets);
            (path, fingerprint, binding)
        })
        .collect();
    let leaving: Vec<(PathBuf, RamfluxChannel)> = {
        let mut entries = ENTRIES.lock();
        entries
            .extract_if(|path, entry| {
                path.starts_with(&run_dir)
                    && !wanted.iter().any(|(wanted_path, fingerprint, _)| {
                        wanted_path == path && fingerprint.same_inputs(&entry.fingerprint)
                    })
            })
            .map(|(path, entry)| (path, entry.channel))
            .collect()
    };
    let stopped = leaving.len();
    for (path, channel) in leaving {
        stop_detached(path, channel, StopReason::AgentUpdated).await;
    }
    let keep: Vec<PathBuf> = wanted.iter().map(|(path, _, _)| path.clone()).collect();
    // The sweep also removes sockets of the earlier 64-hex naming.
    socket::remove_stale_sockets(&run_dir, &keep);
    let wanted_count = wanted.len();
    for (path, fingerprint, binding) in wanted {
        if ENTRIES.lock().contains_key(&path) {
            continue;
        }
        match instances::build(
            bridge.clone(),
            workspace_dir,
            &secrets,
            Some(binding),
            Some(&config.workspace_id()),
        ) {
            Ok(channel) => {
                ENTRIES.lock().insert(path, Entry { fingerprint, channel });
            }
            Err(error) => tracing::warn!(error = %error, "ramflux account channel was not started"),
        }
    }
    let mut live: Vec<(String, RamfluxChannel)> = ENTRIES
        .lock()
        .iter()
        .filter(|(path, _)| path.starts_with(&run_dir))
        .map(|(_, entry)| (entry.fingerprint.agent.clone(), entry.channel.clone()))
        .collect();
    live.sort_by(|left, right| left.0.cmp(&right.0));
    let channels: Vec<RamfluxChannel> = live.into_iter().map(|(_, channel)| channel).collect();
    for channel in &channels {
        channel.attach_stores(Arc::clone(memory), Arc::clone(histories));
    }
    Reconciled {
        channels,
        wanted: wanted_count,
        stopped,
    }
}

/// Stop the workspace's instances because prx exits: their turns are
/// cancelled with their usual codes, their sockets close, and the bridge
/// turns' cleanup is drained for at most 15 s, as a component drains its own.
pub(crate) async fn stop_all(workspace_dir: &Path) {
    let run_dir = instances::run_dir(workspace_dir);
    let channels: Vec<RamfluxChannel> = {
        let mut entries = ENTRIES.lock();
        entries
            .extract_if(|path, _| path.starts_with(&run_dir))
            .map(|(_, entry)| entry.channel)
            .collect()
    };
    for channel in &channels {
        channel.stop(StopReason::Shutdown).await;
    }
    let owners: Vec<Arc<CleanupTracker>> = {
        let mut lane = LANE.lock();
        let fresh = Arc::new(CleanupTracker::default());
        let previous = std::mem::replace(&mut lane.current, fresh);
        std::iter::once(previous)
            .chain(lane.retired.drain(..).filter_map(|tracker| tracker.upgrade()))
            .collect()
    };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    for owner in owners {
        if let Err(error) = owner.drain(deadline).await {
            tracing::warn!(%error, "ramflux turn cleanup did not complete at shutdown");
        }
    }
}

/// Run `channel`'s stop on its own task and wait for it.
async fn stop_detached(path: PathBuf, channel: RamfluxChannel, reason: StopReason) {
    let done = CancellationToken::new();
    STOPPING.lock().insert(path.clone(), done.clone());
    let finished = done.clone();
    tokio::spawn(async move {
        channel.stop(reason).await;
        STOPPING.lock().remove(&path);
        finished.cancel();
    });
    done.cancelled().await;
}

async fn await_stops(run_dir: &Path) {
    let pending: Vec<CancellationToken> = STOPPING
        .lock()
        .iter()
        .filter(|(path, _)| path.starts_with(run_dir))
        .map(|(_, done)| done.clone())
        .collect();
    for done in pending {
        done.cancelled().await;
    }
}
