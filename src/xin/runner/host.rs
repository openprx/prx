//! The Xin dispatcher hosted by a `prx chat` process.
//!
//! An interactive or one-shot chat starts [`XinChatHost`] beside its session.
//! The host runs the same dispatcher as the daemon, as a `chat` worker: it
//! claims work while no live daemon serves the store, and on [`XinChatHost::stop`]
//! it stops dispatching, aborts its runs and releases what it still held, so
//! the next process continues at once. While a host is registered for a store,
//! the chat's event pump wakes its inbox on every tick (results delivered by
//! another process) and shows the host's notices ([`chat_host_notices`]).
use crate::config::Config;
use crate::xin::store::{self, WorkerKind};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// What a stopped host gave back to the next process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XinHostReport {
    /// Claimed or running goal steps released when the host stopped.
    pub released_steps: usize,
    /// Running tasks released when the host stopped.
    pub released_tasks: usize,
}

/// A host's registration: its number, so a stopping host removes only its own
/// entry, and the notices not yet shown by the chat.
struct HostEntry {
    id: u64,
    notices: Vec<String>,
}

static HOSTS: OnceLock<Mutex<HashMap<PathBuf, HostEntry>>> = OnceLock::new();
static NEXT_HOST: AtomicU64 = AtomicU64::new(1);

fn hosts() -> &'static Mutex<HashMap<PathBuf, HostEntry>> {
    HOSTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The Xin dispatcher running inside this chat process.
pub struct XinChatHost {
    key: PathBuf,
    id: u64,
    shutdown: CancellationToken,
    task: Option<JoinHandle<anyhow::Result<store::WorkerRelease>>>,
}

impl XinChatHost {
    /// Start the dispatcher for `config`'s workspace, unless `[xin]
    /// in_process_scheduler = false`. `announce` makes the dispatcher publish
    /// its notices for the chat to show (off for `--message`, which prints
    /// none). Must be called inside a tokio runtime.
    #[must_use]
    pub fn start(config: &Config, announce: bool) -> Option<Self> {
        if !config.xin.in_process_scheduler {
            return None;
        }
        let key = store::xin_db_path(config);
        let id = NEXT_HOST.fetch_add(1, Ordering::Relaxed);
        hosts().lock().insert(
            key.clone(),
            HostEntry {
                id,
                notices: Vec::new(),
            },
        );
        let shutdown = CancellationToken::new();
        let run = super::run_dispatcher(config.clone(), WorkerKind::Chat, announce, shutdown.clone());
        let owner = key.clone();
        let task = tokio::spawn(async move {
            let result = run.await;
            if result.is_err() {
                // A dispatcher that could not start serves nothing: nobody may
                // wait on it or treat this process as a scheduler.
                unregister(&owner, id);
            }
            result
        });
        Some(Self {
            key,
            id,
            shutdown,
            task: Some(task),
        })
    }

    /// Stop dispatching, abort the runs this host started and release the
    /// work it held. There is no wait for running work and no deadline.
    pub async fn stop(mut self) -> XinHostReport {
        self.shutdown.cancel();
        let Some(task) = self.task.take() else {
            return XinHostReport::default();
        };
        match task.await {
            Ok(Ok(released)) => XinHostReport {
                released_steps: released.steps,
                released_tasks: released.tasks,
            },
            Ok(Err(error)) => {
                tracing::warn!(
                    target: "xin",
                    error = %crate::agent::diagnostics::error_class(&error),
                    "in-process xin dispatcher failed"
                );
                XinHostReport::default()
            }
            Err(error) => {
                tracing::warn!(
                    target: "xin",
                    error = %crate::agent::diagnostics::error_class(&error),
                    "in-process xin dispatcher ended abnormally"
                );
                XinHostReport::default()
            }
        }
    }
}

impl Drop for XinChatHost {
    fn drop(&mut self) {
        // A host dropped without `stop` (an early error return) still stops
        // its dispatcher; the dispatcher's own exit releases the work.
        self.shutdown.cancel();
        unregister(&self.key, self.id);
    }
}

/// Remove the registration `id` of the store at `key`, if it is still the
/// current one.
fn unregister(key: &Path, id: u64) {
    let mut map = hosts().lock();
    if map.get(key).is_some_and(|entry| entry.id == id) {
        map.remove(key);
    }
}

/// Publish a notice of the host running for `config`'s store.
pub(super) fn push_notice(config: &Config, text: &str) {
    if let Some(entry) = hosts().lock().get_mut(&store::xin_db_path(config)) {
        entry.notices.push(text.to_owned());
    }
}

/// Whether this process hosts a dispatcher for `config`'s store.
pub(super) fn hosting(config: &Config) -> bool {
    hosts().lock().contains_key(&store::xin_db_path(config))
}

/// For the chat's event pump: `None` when this process hosts no dispatcher
/// for `config`'s store; otherwise the host's notices not shown yet (often
/// none).
pub(crate) fn chat_host_notices(config: &Config) -> Option<Vec<String>> {
    hosts()
        .lock()
        .get_mut(&store::xin_db_path(config))
        .map(|entry| std::mem::take(&mut entry.notices))
}
