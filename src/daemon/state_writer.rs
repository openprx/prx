//! Daemon state file flushing, single-instance lock helpers, and system awareness producer.

use super::{STATUS_FLUSH_SECONDS, systemd_notify};
use crate::config::{Config, SharedConfig};
use crate::observability::awareness::{
    AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, RedactedOperationalState, SystemStateSnapshot,
};
use anyhow::{Context, Result};
use chrono::Utc;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio::time::Duration;

pub fn state_file_path(config: &Config) -> PathBuf {
    config
        .config_path
        .parent()
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
        .join("daemon_state.json")
}

/// Publish current daemon configuration generation, reload status, and readiness into `hub`.
///
/// Uses replaceable status coalescing so unchanged 5-second ticks update `observed_at_ms`
/// in place without burning event-ring slots unless `active_config_generation`,
/// `reload_status`, `reload_in_progress`, `restart_required`, or `health_ready` changes.
pub(crate) fn publish_daemon_system_state(hub: &AwarenessHub, shared_config: &SharedConfig) {
    let health_snap = crate::health::snapshot();
    let readiness = crate::health::readiness_from_snapshot(&health_snap);
    let generation = shared_config.pin();
    let generation_status = shared_config.status();
    let workspace_id: Arc<str> = Arc::from(generation.effective.workspace_id().into_owned());
    let global_scope = AwarenessEntityScope::system_global(Some(workspace_id));

    let reload_status = generation_status.last_failure.as_ref().map_or_else(
        || {
            generation_status
                .last_report
                .as_ref()
                .map_or("idle", crate::config::ConfigApplyReport::status)
                .to_owned()
        },
        |_| "failed".to_owned(),
    );
    let restart_required = generation_status
        .last_report
        .as_ref()
        .map_or_else(Vec::new, |report| report.restart_required.clone());
    let revision_prefix: String = generation.source_revision.fingerprint_sha256.chars().take(12).collect();

    let mut component_summaries: Vec<String> = health_snap
        .components
        .iter()
        .map(|(name, comp)| format!("{name}={}", comp.status))
        .collect();
    component_summaries.sort();
    let detail = (!component_summaries.is_empty()).then(|| format!("components: {}", component_summaries.join(", ")));

    let sys_snap = SystemStateSnapshot {
        prx_version: Arc::from(env!("CARGO_PKG_VERSION")),
        pid: health_snap.pid,
        active_config_generation: generation.id.0,
        config_revision_sha256_prefix: revision_prefix,
        reload_status,
        reload_in_progress: generation_status.reload_in_progress,
        restart_required,
        uptime_seconds: health_snap.uptime_seconds,
        health_ready: readiness.ready,
        detail,
    };

    hub.publish(AwarenessPublishInput::new(
        "daemon",
        "system:instance",
        global_scope,
        RedactedOperationalState::System(sys_snap),
    ));
}

pub(super) fn spawn_state_writer(config: Config, shared_config: SharedConfig) -> JoinHandle<()> {
    tokio::spawn(async move {
        let path = state_file_path(&config);
        if let Some(parent) = path.parent() {
            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                tracing::warn!("Failed to create daemon state directory: {e}");
            }
        }

        let mut interval = tokio::time::interval(Duration::from_secs(STATUS_FLUSH_SECONDS));
        loop {
            interval.tick().await;
            crate::health::touch_component("daemon");
            crate::messaging::runtime::MessagingRuntime::spawn_idle_gc(&shared_config.load_full());
            publish_daemon_system_state(AwarenessHub::global(), &shared_config);
            let mut json = crate::health::snapshot_json();
            if let Some(obj) = json.as_object_mut() {
                obj.insert("written_at".into(), serde_json::json!(Utc::now().to_rfc3339()));
                // The daemon's own binary, so `prx doctor` can judge the daemon
                // PATH against the directory the *daemon* runs from instead of
                // guessing from wherever the doctor process happens to live.
                if let Ok(binary) = std::env::current_exe() {
                    obj.insert("binary_path".into(), serde_json::json!(binary.display().to_string()));
                }
                match serde_json::to_value(shared_config.status()) {
                    Ok(status) => {
                        obj.insert("config_generation".into(), status);
                    }
                    Err(error) => {
                        tracing::warn!("Failed to serialize config generation status: {error}");
                    }
                }
            }
            let data = serde_json::to_vec_pretty(&json).unwrap_or_else(|_| b"{}".to_vec());
            if let Err(e) = tokio::fs::write(&path, &data).await {
                tracing::warn!("Failed to write daemon state file: {e}");
            }
            systemd_notify::watchdog();
        }
    })
}

/// Path of the advisory lock that guarantees a single live `prx daemon` per
/// runtime directory. It sits next to `daemon_state.json` so all daemon runtime
/// artefacts stay in one directory.
pub fn lock_file_path(config: &Config) -> PathBuf {
    config
        .config_path
        .parent()
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
        .join("daemon.lock")
}

/// How recently `daemon_state.json` must have been written for the daemon that
/// owns a config directory to count as live. The daemon rewrites it every
/// `STATUS_FLUSH_SECONDS`; allowing four flushes tolerates a loaded host
/// without reporting a daemon that exited minutes ago.
const LIVE_DAEMON_STATE_MAX_AGE_SECONDS: u64 = STATUS_FLUSH_SECONDS * 4;

/// Whether a live `prx daemon` is currently running out of `config_dir`.
///
/// Two independent signals, either of which is sufficient: the advisory lock in
/// `daemon.lock` is still held by another process, or `daemon_state.json` was
/// refreshed within the last few status flushes. Purely advisory — callers use
/// this to warn, never to block, so every failure to read a signal is simply
/// "no evidence of a live daemon".
#[must_use]
pub fn live_daemon_uses_config_dir(config_dir: &Path) -> bool {
    daemon_lock_is_held(&config_dir.join("daemon.lock"))
        || daemon_state_file_is_fresh(&config_dir.join("daemon_state.json"))
}

fn daemon_lock_is_held(path: &Path) -> bool {
    let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(path) else {
        return false;
    };
    // Taking the lock proves nobody else holds it; release it immediately so
    // this probe never competes with a daemon that is starting concurrently.
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => {
            let _ = fs2::FileExt::unlock(&file);
            false
        }
        Err(_) => true,
    }
}

fn daemon_state_file_is_fresh(path: &Path) -> bool {
    let Ok(modified) = std::fs::metadata(path).and_then(|metadata| metadata.modified()) else {
        return false;
    };
    // A stamp in the future (clock skew) counts as fresh rather than stale.
    std::time::SystemTime::now()
        .duration_since(modified)
        .map_or(true, |age| age.as_secs() <= LIVE_DAEMON_STATE_MAX_AGE_SECONDS)
}

/// Exclusive `flock` held for the entire lifetime of the daemon process.
///
/// The kernel drops the lock when the descriptor is closed, which happens on a
/// clean exit *and* when the process is killed, so a crashed daemon never
/// leaves a stale lock that would block the next start.
#[derive(Debug)]
pub(super) struct DaemonInstanceLock {
    _file: std::fs::File,
}

/// Take the process-wide single-instance lock, creating the runtime directory
/// when it does not exist yet.
pub(super) fn acquire_single_instance_lock(config: &Config) -> Result<DaemonInstanceLock> {
    let path = lock_file_path(config);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create daemon runtime directory {}", parent.display()))?;
        }
    }
    lock_daemon_instance_at(&path)
}

pub(super) fn lock_daemon_instance_at(path: &Path) -> Result<DaemonInstanceLock> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("Failed to open daemon lock file {}", path.display()))?;

    // Non-blocking: a second daemon must fail loudly instead of queueing behind
    // the live one.
    if let Err(error) = fs2::FileExt::try_lock_exclusive(&file) {
        anyhow::bail!(busy_daemon_message(path, lock_holder_pid(path), &error));
    }

    // The lock is ours now; publish the owning pid so operators can identify the
    // holder from the outside. A failure here is not fatal for mutual exclusion,
    // it only degrades the diagnostics of the *next* start attempt.
    if let Err(error) = write_lock_owner_pid(&mut file, std::process::id()) {
        tracing::warn!("failed to record daemon lock owner pid in {}: {error}", path.display());
    }

    Ok(DaemonInstanceLock { _file: file })
}

fn write_lock_owner_pid(file: &mut std::fs::File, pid: u32) -> std::io::Result<()> {
    file.set_len(0)?;
    std::io::Seek::seek(file, std::io::SeekFrom::Start(0))?;
    std::io::Write::write_all(file, format!("{pid}\n").as_bytes())?;
    std::io::Write::flush(file)
}

/// Best-effort read of the pid recorded by the daemon that owns the lock.
pub(super) fn lock_holder_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

pub(super) fn busy_daemon_message(path: &Path, holder_pid: Option<u32>, error: &std::io::Error) -> String {
    let holder = holder_pid.map_or_else(
        || "another prx daemon".to_string(),
        |pid| format!("another prx daemon (pid {pid})"),
    );
    let inspect = holder_pid.map_or_else(
        || "systemctl --user status prx.service".to_string(),
        |pid| format!("ps -p {pid} -o pid,lstart,cmd"),
    );
    format!(
        "Refusing to start: {holder} already holds the single-instance lock {lock}. \
         One runtime directory runs exactly one daemon. Inspect the running one with `{inspect}`, \
         and restart it with `systemctl --user restart prx.service` instead of starting a second \
         process (flock: {error})",
        lock = path.display(),
    )
}
