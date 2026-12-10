//! In-process wake signal of the Xin store.
//!
//! Every store call that commits a write wakes the notifier of its database,
//! so a dispatcher waiting on [`notifier`] starts ready work as soon as it
//! exists instead of at its next periodic pass. Writes made by another
//! process are not seen here; a waiter keeps its own periodic fallback.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tokio::sync::Notify;

static NOTIFIERS: OnceLock<Mutex<HashMap<PathBuf, Arc<Notify>>>> = OnceLock::new();

/// The notifier of the Xin database at `db_path`, keyed by its canonical path
/// (the given path when it cannot be resolved yet, for example before the
/// first open created the file).
pub(crate) fn notifier(db_path: &Path) -> Arc<Notify> {
    let key = std::fs::canonicalize(db_path).unwrap_or_else(|_| db_path.to_path_buf());
    let notifiers = NOTIFIERS.get_or_init(|| Mutex::new(HashMap::new()));
    Arc::clone(notifiers.lock().entry(key).or_insert_with(|| Arc::new(Notify::new())))
}

/// Wake the waiter of the Xin database at `db_path`. A wake that arrives while
/// nobody waits is kept and consumed by the next wait, so a write committed
/// during a dispatch pass is never lost.
pub(crate) fn notify(db_path: &Path) {
    notifier(db_path).notify_one();
}
