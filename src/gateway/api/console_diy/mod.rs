//! Web Console v2 DIY, pure-asset skins, sandboxed UI plugins, unified
//! marketplace, and credential-free portable bundles.

use super::{AppState, authorize_operator_mutation, prompts::ApiError};
use crate::security::policy::ResourceRiskLevel;
use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header},
    response::{
        IntoResponse,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{delete, get, patch, post},
};
use fs2::FileExt as _;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::broadcast;
use tokio_stream::{StreamExt as _, wrappers::BroadcastStream};

pub(super) mod bundle;
pub(super) mod market;
pub(super) mod profile;
pub(super) mod skins;
pub(super) mod ui_plugins;

#[cfg(test)]
mod tests;

/// Process-wide serializer paired with an `fs2` file lock for atomic console
/// DIY persistence under `$PRX_STATE/console/`.
static STORAGE_LOCK: Mutex<()> = Mutex::new(());

/// Maximum bytes read for a single console DIY JSON/TOML/CSS metadata file.
pub(super) const MAX_TEXT_FILE_BYTES: usize = 2 * 1024 * 1024;

/// Payload emitted over `/api/console/diy/events` whenever console DIY state
/// reloads or mutates.
#[derive(Debug, Clone, Serialize)]
pub struct ConsoleDiyReloadEvent {
    pub generation: u64,
    pub reloaded_at: String,
}

/// Lightweight broadcast hub stored on [`AppState`] to coordinate hot-reload
/// notifications across connected Web Console clients.
#[derive(Debug)]
pub struct ConsoleDiyHub {
    generation: AtomicU64,
    tx: broadcast::Sender<ConsoleDiyReloadEvent>,
}

impl Default for ConsoleDiyHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsoleDiyHub {
    /// Create a new hub starting at generation `0`.
    pub fn new() -> Self {
        let (tx, _rx) = broadcast::channel(64);
        Self {
            generation: AtomicU64::new(0),
            tx,
        }
    }

    /// Increment the reload generation and notify all connected SSE listeners.
    pub fn notify_reload(&self) -> ConsoleDiyReloadEvent {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        let event = ConsoleDiyReloadEvent {
            generation,
            reloaded_at: chrono::Utc::now().to_rfc3339(),
        };
        let _ = self.tx.send(event.clone());
        event
    }

    /// Current reload generation.
    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Subscribe to reload notifications.
    pub fn subscribe(&self) -> broadcast::Receiver<ConsoleDiyReloadEvent> {
        self.tx.subscribe()
    }
}

/// Sub-router mounted under `protected_routes` in [`crate::gateway::api::router`].
pub(in crate::gateway::api) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/console/diy/profile",
            get(profile::get_profile).put(profile::put_profile),
        )
        .route("/console/diy/patch", get(profile::get_patch).put(profile::put_patch))
        .route("/console/diy/patch/revert", post(profile::revert_patch))
        .route("/console/diy/reload", post(reload))
        .route("/console/diy/events", get(events))
        .route("/console/diy/bundle/export", post(bundle::export_bundle))
        .route(
            "/console/diy/bundle/import",
            post(bundle::import_bundle).layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route("/console/skins", get(skins::list_skins))
        .route("/console/skins/install", post(skins::install_skin))
        .route("/console/skins/{id}", delete(skins::delete_skin))
        .route("/console/ui-plugins", get(ui_plugins::list_plugins))
        .route("/console/ui-plugins/install", post(ui_plugins::install_plugin))
        .route("/console/ui-plugins/{id}/toggle", patch(ui_plugins::toggle_plugin))
        .route("/console/ui-plugins/{id}", delete(ui_plugins::delete_plugin))
        .route(
            "/console/ui-plugins/{id}/kv",
            get(ui_plugins::get_plugin_kv)
                .put(ui_plugins::put_plugin_kv)
                .layer(axum::extract::DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route("/console/market/index", get(market::get_index))
        .route(
            "/console/market/sources",
            get(market::get_sources).post(market::post_source),
        )
}

/// Read-only console foundation metadata (`GET /api/console/bootstrap`).
///
/// The exact 7-field JSON contract is frozen for backward compatibility.
pub(super) async fn bootstrap(State(state): State<AppState>) -> impl IntoResponse {
    let config = state.config.load_full();
    let root = crate::auth::state_dir_from_config(&config);
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "default_skin": crate::ui_theme::ThemeId::Jade.name(),
            "skins": crate::ui_theme::ThemeId::ALL.map(crate::ui_theme::ThemeId::name),
            "locales": crate::i18n::SHIPPED.map(|locale| locale.tag),
            "autonomy": config.autonomy.level,
            "diy_enabled": true,
            "override_active": crate::gateway::ui::override_active(&root),
        })),
    )
}

/// `POST /api/console/diy/reload` — re-scans `$PRX_STATE/console/` assets,
/// increments the reload generation, and broadcasts `console_diy_reloaded`.
pub(super) async fn reload(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    authorize_operator_mutation(&state, "gateway_api:console_diy:reload", ResourceRiskLevel::Low)?;
    let root = console_root(&state);
    let _ = profile::load_profile_from_disk(&root)?;
    let _ = profile::load_patch_from_disk(&root)?;
    let skins_count = skins::collect_all_skins(&root)?.len();
    let ui_plugins_count = ui_plugins::collect_installed_plugins(&root)?.len();
    let event = state.console_diy.notify_reload();
    Ok(Json(json!({
        "generation": event.generation,
        "reloaded_at": event.reloaded_at,
        "skins_count": skins_count,
        "ui_plugins_count": ui_plugins_count,
    })))
}

/// `GET /api/console/diy/events` — authenticated SSE stream emitting
/// `console_diy_reloaded` events and 20-second keep-alive comments.
pub(super) async fn events(
    State(state): State<AppState>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let rx = state.console_diy.subscribe();
    let hub = Arc::clone(&state.console_diy);
    let stream = BroadcastStream::new(rx).filter_map(move |item| {
        let payload = item.unwrap_or_else(|_| ConsoleDiyReloadEvent {
            generation: hub.current_generation(),
            reloaded_at: chrono::Utc::now().to_rfc3339(),
        });
        serde_json::to_string(&payload)
            .ok()
            .map(|data| Ok(Event::default().event("console_diy_reloaded").data(data)))
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)).text("keep-alive"))
}

/// Root directory `$PRX_STATE/console`.
pub(super) fn console_root(state: &AppState) -> PathBuf {
    crate::auth::state_dir_from_config(&state.config.load_full()).join("console")
}

/// Build a coded JSON error tuple `{ "error": { "code", "message" } }`.
pub(super) fn coded_error(status: StatusCode, code: &str, message: &str) -> ApiError {
    (
        status,
        Json(json!({
            "error": {
                "code": code,
                "message": message,
            }
        })),
    )
}

/// Internal storage error helper.
pub(super) fn storage_error(message: &str) -> ApiError {
    coded_error(StatusCode::INTERNAL_SERVER_ERROR, "storage_error", message)
}

/// Validate a safe lower-case identifier (`[a-z0-9][a-z0-9_-]{0,63}`).
pub(super) fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// Lowercase hex SHA-256 digest.
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Verify an optional caller-provided `expected_sha256` against an actual hex digest.
pub(super) fn verify_sha256(expected: Option<&str>, actual: &str) -> Result<(), ApiError> {
    let Some(raw) = expected else {
        return Ok(());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_sha256",
            "expected_sha256 must be a 64-character hex SHA-256 digest",
        ));
    }
    if !trimmed.eq_ignore_ascii_case(actual) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "sha256_mismatch",
            "Artifact SHA-256 checksum does not match expected_sha256",
        ));
    }
    Ok(())
}

/// Guard holding both the in-process mutex and an exclusive `fs2` lock file on
/// `$PRX_STATE/console/.console_diy.lock`.
pub(super) struct StorageGuard {
    lock_file: Option<fs::File>,
    _mem_guard: parking_lot::MutexGuard<'static, ()>,
}

impl Drop for StorageGuard {
    fn drop(&mut self) {
        if let Some(file) = self.lock_file.take() {
            let _ = file.unlock();
        }
    }
}

/// Acquire the exclusive storage lock for mutations under `$PRX_STATE/console`.
pub(super) fn acquire_write_lock(console_root: &Path) -> Result<StorageGuard, ApiError> {
    let mem_guard = STORAGE_LOCK.lock();
    fs::create_dir_all(console_root).map_err(|_| storage_error("Failed to create console directory"))?;
    let lock_path = console_root.join(".console_diy.lock");
    let mut options = fs::OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
        options.mode(0o600);
    }
    let file = options
        .open(&lock_path)
        .map_err(|_| storage_error("Failed to open console storage lock"))?;
    file.lock_exclusive()
        .map_err(|_| storage_error("Failed to lock console storage"))?;
    Ok(StorageGuard {
        lock_file: Some(file),
        _mem_guard: mem_guard,
    })
}

/// Read a regular, non-symlink file safely with an explicit byte limit.
/// Returns `Ok(None)` when the file does not exist.
pub(super) fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<Option<Vec<u8>>, ApiError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(storage_error("Failed to open console storage file")),
    };
    let metadata = file
        .metadata()
        .map_err(|_| storage_error("Failed to stat console storage file"))?;
    if !metadata.is_file() {
        return Err(storage_error("Console storage entry is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.nlink() != 1 {
            return Err(storage_error("Console storage file must not be hard-linked"));
        }
    }
    let mut buf = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|_| storage_error("Failed to read console storage file"))?;
    if buf.len() > max_bytes {
        return Err(coded_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            "Console storage file exceeds size limit",
        ));
    }
    Ok(Some(buf))
}

/// Atomically write `bytes` to `path` using a sibling `NamedTempFile`,
/// `sync_all()`, and `persist()`.
pub(super) fn atomic_write_file(path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
    let parent = path
        .parent()
        .ok_or_else(|| storage_error("Invalid console storage path"))?;
    fs::create_dir_all(parent).map_err(|_| storage_error("Failed to create console storage directory"))?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(storage_error("Refusing to write through a symlink"));
        }
    }
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|_| storage_error("Failed to create temporary console file"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| storage_error("Failed to set permissions on console file"))?;
    }
    temp.write_all(bytes)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|_| storage_error("Failed to flush console file"))?;
    temp.persist(path)
        .map_err(|_| storage_error("Failed to persist console file"))?;
    Ok(())
}

/// Safely remove a direct child directory (never following a symlink).
pub(super) fn safe_remove_dir(dir: &Path) -> Result<bool, ApiError> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(storage_error("Failed to inspect directory for removal")),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(storage_error("Refusing to remove non-directory or symlink target"));
    }
    fs::remove_dir_all(dir).map_err(|_| storage_error("Failed to remove directory"))?;
    Ok(true)
}
