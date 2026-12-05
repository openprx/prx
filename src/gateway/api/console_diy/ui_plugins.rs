//! Tier A sandboxed UI plugins (`$PRX_STATE/console/plugins/<id>/`) and
//! isolated per-plugin KV storage (`$PRX_STATE/console/plugin-kv/<id>.json`).

use super::{
    MAX_TEXT_FILE_BYTES, acquire_write_lock, atomic_write_file, coded_error, console_root, is_safe_id,
    read_file_bounded, safe_remove_dir, sha256_hex, storage_error, verify_sha256,
};
use crate::gateway::AppState;
use crate::gateway::api::{authorize_operator_mutation, prompts::ApiError};
use crate::security::policy::ResourceRiskLevel;
use axum::{
    Json,
    extract::{Path as AxumPath, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{collections::HashSet, fs, path::Path};

pub(super) const MAX_PLUGIN_HTML_BYTES: usize = 512 * 1024;
pub(super) const MAX_PLUGIN_KV_BYTES: usize = 1024 * 1024;

const ALLOWED_SLOTS: [&str; 8] = [
    "sidebar.nav",
    "overview.widget",
    "chat.rightPanel",
    "chat.toolbar",
    "chat.messageAction",
    "session.dashboard",
    "commandPalette",
    "statusBar",
];

const ALLOWED_STATIC_PERMISSIONS: [&str; 12] = [
    "ui:theme",
    "ui:i18n",
    "ui:toast",
    "ui:navigate",
    "read:status",
    "read:cost",
    "read:sessions",
    "read:agents",
    "read:tasks",
    "read:xin",
    "chat:insertDraft",
    "storage:plugin",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredUiPluginManifest {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: String,
    pub(super) version: String,
    #[serde(default = "default_author")]
    pub(super) author: String,
    #[serde(default = "default_tier")]
    pub(super) tier: String,
    #[serde(default = "default_true")]
    pub(super) enabled: bool,
    pub(super) slots: Vec<String>,
    #[serde(default)]
    pub(super) permissions: Vec<String>,
    pub(super) sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct UiPluginSummary {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) description: String,
    pub(super) version: String,
    pub(super) author: String,
    pub(super) tier: String,
    pub(super) enabled: bool,
    pub(super) slots: Vec<String>,
    pub(super) permissions: Vec<String>,
    pub(super) entry_url: String,
    pub(super) sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct UiPluginInstallInput {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: String,
    #[serde(default = "default_version")]
    pub(super) version: String,
    #[serde(default = "default_author")]
    pub(super) author: String,
    #[serde(default = "default_tier")]
    pub(super) tier: String,
    pub(super) slots: Vec<String>,
    #[serde(default)]
    pub(super) permissions: Vec<String>,
    pub(super) entry_html: String,
    #[serde(default)]
    pub(super) expected_sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct UiPluginToggleInput {
    pub(super) enabled: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct UiPluginKvInput {
    pub(super) entries: Map<String, Value>,
}

fn default_author() -> String {
    "Community".to_string()
}

fn default_version() -> String {
    "1.0.0".to_string()
}

fn default_tier() -> String {
    "sandbox".to_string()
}

const fn default_true() -> bool {
    true
}

pub(super) fn is_allowed_slot(slot: &str) -> bool {
    ALLOWED_SLOTS.contains(&slot)
}

pub(super) fn is_allowed_permission(permission: &str) -> bool {
    if ALLOWED_STATIC_PERMISSIONS.contains(&permission) {
        return true;
    }
    permission.strip_prefix("proxy:wasm:").is_some_and(is_safe_id)
}

fn manifest_to_summary(manifest: StoredUiPluginManifest) -> UiPluginSummary {
    let entry_url = format!("/console-assets/ui-plugins/{}/index.html", manifest.id);
    UiPluginSummary {
        id: manifest.id,
        name: manifest.name,
        description: manifest.description,
        version: manifest.version,
        author: manifest.author,
        tier: manifest.tier,
        enabled: manifest.enabled,
        slots: manifest.slots,
        permissions: manifest.permissions,
        entry_url,
        sha256: manifest.sha256,
    }
}

fn dedup_preserve_order(items: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.as_str()) {
            out.push(item.clone());
        }
    }
    out
}

pub(super) fn validate_plugin_install(input: &UiPluginInstallInput) -> Result<String, ApiError> {
    if !is_safe_id(&input.id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_id",
            "Plugin id must match [a-z0-9][a-z0-9_-]{0,63}",
        ));
    }
    if input.name.trim().is_empty() || input.name.len() > 120 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_metadata",
            "Plugin name must be 1..=120 characters",
        ));
    }
    if input.description.len() > 500
        || input.version.trim().is_empty()
        || input.version.len() > 32
        || input.author.len() > 120
    {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_metadata",
            "Plugin metadata fields exceed allowed bounds",
        ));
    }
    if input.tier != "sandbox" {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "unsupported_plugin_tier",
            "Only Tier A 'sandbox' UI plugins can be installed via API",
        ));
    }
    if input.slots.is_empty() || input.slots.len() > ALLOWED_SLOTS.len() {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_slots",
            "Plugin must declare between 1 and 8 allowed mount slots",
        ));
    }
    for slot in &input.slots {
        if !is_allowed_slot(slot) {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "invalid_plugin_slots",
                &format!("Unsupported UI plugin mount slot: {slot}"),
            ));
        }
    }
    if input.permissions.len() > 32 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_permissions",
            "Too many permissions declared (max 32)",
        ));
    }
    for perm in &input.permissions {
        if !is_allowed_permission(perm) {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "invalid_plugin_permissions",
                &format!("Unsupported UI plugin permission: {perm}"),
            ));
        }
    }
    if input.entry_html.trim().is_empty() {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "empty_entry_html",
            "entry_html must not be empty",
        ));
    }
    if input.entry_html.len() > MAX_PLUGIN_HTML_BYTES {
        return Err(coded_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "plugin_html_too_large",
            "UI plugin entry_html exceeds 512 KiB limit",
        ));
    }
    let sha = sha256_hex(input.entry_html.as_bytes());
    verify_sha256(input.expected_sha256.as_deref(), &sha)?;
    Ok(sha)
}

pub(super) fn collect_installed_plugins(console_root: &Path) -> Result<Vec<UiPluginSummary>, ApiError> {
    let plugins_dir = console_root.join("plugins");
    let entries = match fs::read_dir(&plugins_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(storage_error("Failed to list UI plugins")),
    };
    let mut plugins = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_safe_id(&name) {
            continue;
        }
        let manifest_path = entry.path().join("prx-ui-plugin.json");
        let Ok(Some(bytes)) = read_file_bounded(&manifest_path, MAX_TEXT_FILE_BYTES) else {
            continue;
        };
        if let Ok(manifest) = serde_json::from_slice::<StoredUiPluginManifest>(&bytes) {
            if manifest.id == name {
                plugins.push(manifest_to_summary(manifest));
            }
        }
    }
    plugins.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(plugins)
}

fn read_plugin_manifest(console_root: &Path, id: &str) -> Result<Option<StoredUiPluginManifest>, ApiError> {
    let path = console_root.join("plugins").join(id).join("prx-ui-plugin.json");
    let Some(bytes) = read_file_bounded(&path, MAX_TEXT_FILE_BYTES)? else {
        return Ok(None);
    };
    let manifest: StoredUiPluginManifest =
        serde_json::from_slice(&bytes).map_err(|_| storage_error("Corrupt UI plugin manifest"))?;
    Ok(Some(manifest))
}

pub(super) fn set_plugin_enabled_locked(
    console_root: &Path,
    id: &str,
    enabled: bool,
) -> Result<Option<UiPluginSummary>, ApiError> {
    let Some(mut manifest) = read_plugin_manifest(console_root, id)? else {
        return Ok(None);
    };
    manifest.enabled = enabled;
    let bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|_| storage_error("Failed to serialize UI plugin manifest"))?;
    atomic_write_file(
        &console_root.join("plugins").join(id).join("prx-ui-plugin.json"),
        &bytes,
    )?;
    Ok(Some(manifest_to_summary(manifest)))
}

/// `GET /api/console/ui-plugins`
pub(super) async fn list_plugins(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let plugins = collect_installed_plugins(&console_root(&state))?;
    Ok(Json(json!({ "plugins": plugins })))
}

/// `POST /api/console/ui-plugins/install`
pub(super) async fn install_plugin(
    State(state): State<AppState>,
    Json(input): Json<UiPluginInstallInput>,
) -> Result<Json<UiPluginSummary>, ApiError> {
    authorize_operator_mutation(
        &state,
        "gateway_api:console_diy:ui_plugin_install",
        ResourceRiskLevel::Low,
    )?;
    let sha = validate_plugin_install(&input)?;
    let root = console_root(&state);
    let _guard = acquire_write_lock(&root)?;
    let plugin_dir = root.join("plugins").join(&input.id);
    fs::create_dir_all(&plugin_dir).map_err(|_| storage_error("Failed to create UI plugin directory"))?;
    atomic_write_file(&plugin_dir.join("index.html"), input.entry_html.as_bytes())?;
    let manifest = StoredUiPluginManifest {
        id: input.id.clone(),
        name: input.name,
        description: input.description,
        version: input.version,
        author: input.author,
        tier: input.tier,
        enabled: true,
        slots: dedup_preserve_order(&input.slots),
        permissions: dedup_preserve_order(&input.permissions),
        sha256: sha,
    };
    let manifest_bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|_| storage_error("Failed to serialize UI plugin manifest"))?;
    atomic_write_file(&plugin_dir.join("prx-ui-plugin.json"), &manifest_bytes)?;
    state.console_diy.notify_reload();
    Ok(Json(manifest_to_summary(manifest)))
}

/// `PATCH /api/console/ui-plugins/{id}/toggle`
pub(super) async fn toggle_plugin(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(input): Json<UiPluginToggleInput>,
) -> Result<Json<UiPluginSummary>, ApiError> {
    authorize_operator_mutation(
        &state,
        "gateway_api:console_diy:ui_plugin_toggle",
        ResourceRiskLevel::Low,
    )?;
    if !is_safe_id(&id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_id",
            "Plugin id must match [a-z0-9][a-z0-9_-]{0,63}",
        ));
    }
    let root = console_root(&state);
    let _guard = acquire_write_lock(&root)?;
    let Some(summary) = set_plugin_enabled_locked(&root, &id, input.enabled)? else {
        return Err(coded_error(
            StatusCode::NOT_FOUND,
            "plugin_not_found",
            "UI plugin not found",
        ));
    };
    state.console_diy.notify_reload();
    Ok(Json(summary))
}

/// `DELETE /api/console/ui-plugins/{id}`
pub(super) async fn delete_plugin(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    authorize_operator_mutation(
        &state,
        "gateway_api:console_diy:ui_plugin_delete",
        ResourceRiskLevel::Low,
    )?;
    if !is_safe_id(&id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_id",
            "Plugin id must match [a-z0-9][a-z0-9_-]{0,63}",
        ));
    }
    let root = console_root(&state);
    let _guard = acquire_write_lock(&root)?;
    let plugin_dir = root.join("plugins").join(&id);
    if !safe_remove_dir(&plugin_dir)? {
        return Err(coded_error(
            StatusCode::NOT_FOUND,
            "plugin_not_found",
            "UI plugin not found",
        ));
    }
    let kv_path = root.join("plugin-kv").join(format!("{id}.json"));
    if let Ok(meta) = fs::symlink_metadata(&kv_path) {
        if meta.file_type().is_file() {
            let _ = fs::remove_file(&kv_path);
        }
    }
    state.console_diy.notify_reload();
    Ok(Json(json!({ "deleted": id })))
}

/// `GET /api/console/ui-plugins/{id}/kv`
pub(super) async fn get_plugin_kv(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    if !is_safe_id(&id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_id",
            "Plugin id must match [a-z0-9][a-z0-9_-]{0,63}",
        ));
    }
    let root = console_root(&state);
    if read_plugin_manifest(&root, &id)?.is_none() {
        return Err(coded_error(
            StatusCode::NOT_FOUND,
            "plugin_not_found",
            "UI plugin not found",
        ));
    }
    let kv_path = root.join("plugin-kv").join(format!("{id}.json"));
    let Some(bytes) = read_file_bounded(&kv_path, MAX_PLUGIN_KV_BYTES)? else {
        return Ok(Json(json!({
            "entries": {},
            "bytes": 2,
            "limit_bytes": MAX_PLUGIN_KV_BYTES,
        })));
    };
    let entries: Map<String, Value> =
        serde_json::from_slice(&bytes).map_err(|_| storage_error("Corrupt plugin KV JSON"))?;
    Ok(Json(json!({
        "entries": entries,
        "bytes": bytes.len(),
        "limit_bytes": MAX_PLUGIN_KV_BYTES,
    })))
}

/// `PUT /api/console/ui-plugins/{id}/kv`
pub(super) async fn put_plugin_kv(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(input): Json<UiPluginKvInput>,
) -> Result<Json<Value>, ApiError> {
    authorize_operator_mutation(
        &state,
        "gateway_api:console_diy:ui_plugin_kv_write",
        ResourceRiskLevel::Low,
    )?;
    if !is_safe_id(&id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_id",
            "Plugin id must match [a-z0-9][a-z0-9_-]{0,63}",
        ));
    }
    let root = console_root(&state);
    let _guard = acquire_write_lock(&root)?;
    if read_plugin_manifest(&root, &id)?.is_none() {
        return Err(coded_error(
            StatusCode::NOT_FOUND,
            "plugin_not_found",
            "UI plugin not found",
        ));
    }
    let bytes = serde_json::to_vec(&input.entries).map_err(|_| storage_error("Failed to serialize plugin KV"))?;
    if bytes.len() > MAX_PLUGIN_KV_BYTES {
        return Err(coded_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "plugin_kv_limit_exceeded",
            "Plugin KV payload exceeds 1 MiB limit",
        ));
    }
    let kv_path = root.join("plugin-kv").join(format!("{id}.json"));
    atomic_write_file(&kv_path, &bytes)?;
    Ok(Json(json!({
        "entries": input.entries,
        "bytes": bytes.len(),
        "limit_bytes": MAX_PLUGIN_KV_BYTES,
    })))
}
