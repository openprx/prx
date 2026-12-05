//! Visual DIY profile (`profile.json`) and declarative TOML patch
//! (`console.patch.toml`) endpoints.

use super::{
    MAX_TEXT_FILE_BYTES, acquire_write_lock, atomic_write_file, coded_error, console_root, is_safe_id,
    read_file_bounded, storage_error,
};
use crate::gateway::AppState;
use crate::gateway::api::{authorize_operator_mutation, prompts::ApiError};
use crate::security::policy::ResourceRiskLevel;
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

const MAX_PATCH_BYTES: usize = 256 * 1024;
const DEFAULT_PATCH_TOML: &str = "# Declarative console patch\n";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct DiyBrand {
    #[serde(default = "default_brand_title")]
    pub(super) title: String,
    #[serde(default = "default_brand_subtitle")]
    pub(super) subtitle: String,
    #[serde(default)]
    pub(super) welcome_hero: String,
}

fn default_brand_title() -> String {
    "PRX Console".to_string()
}

fn default_brand_subtitle() -> String {
    "Sovereign AI Studio".to_string()
}

impl Default for DiyBrand {
    fn default() -> Self {
        Self {
            title: default_brand_title(),
            subtitle: default_brand_subtitle(),
            welcome_hero: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct DiySidebar {
    #[serde(default)]
    pub(super) hidden: Vec<String>,
    #[serde(default = "default_pinned_routes")]
    pub(super) pinned: Vec<String>,
    #[serde(default)]
    pub(super) order: Vec<String>,
}

fn default_pinned_routes() -> Vec<String> {
    vec![
        "/chat".to_string(),
        "/overview".to_string(),
        "/market".to_string(),
        "/diy".to_string(),
    ]
}

impl Default for DiySidebar {
    fn default() -> Self {
        Self {
            hidden: Vec::new(),
            pinned: default_pinned_routes(),
            order: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct OverviewWidget {
    pub(super) id: String,
    #[serde(default = "default_true")]
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) order: u32,
    #[serde(default = "default_span")]
    pub(super) span: u8,
}

const fn default_true() -> bool {
    true
}

const fn default_span() -> u8 {
    1
}

fn default_overview_widgets() -> Vec<OverviewWidget> {
    vec![
        OverviewWidget {
            id: "builtin.status".to_string(),
            enabled: true,
            order: 0,
            span: 1,
        },
        OverviewWidget {
            id: "builtin.cost".to_string(),
            enabled: true,
            order: 1,
            span: 1,
        },
        OverviewWidget {
            id: "builtin.sessions".to_string(),
            enabled: true,
            order: 2,
            span: 2,
        },
    ]
}

fn default_active_skin() -> String {
    "jade".to_string()
}

fn default_density() -> String {
    "comfortable".to_string()
}

fn default_route() -> String {
    "/overview".to_string()
}

const fn default_revision() -> u64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct DiyProfile {
    #[serde(default = "default_revision")]
    pub(super) revision: u64,
    #[serde(default = "default_active_skin")]
    pub(super) active_skin: String,
    #[serde(default = "default_density")]
    pub(super) density: String,
    #[serde(default = "default_route")]
    pub(super) default_route: String,
    #[serde(default)]
    pub(super) brand: DiyBrand,
    #[serde(default)]
    pub(super) sidebar: DiySidebar,
    #[serde(default = "default_overview_widgets")]
    pub(super) overview_widgets: Vec<OverviewWidget>,
    #[serde(default)]
    pub(super) custom_tokens: BTreeMap<String, String>,
}

impl Default for DiyProfile {
    fn default() -> Self {
        Self {
            revision: default_revision(),
            active_skin: default_active_skin(),
            density: default_density(),
            default_route: default_route(),
            brand: DiyBrand::default(),
            sidebar: DiySidebar::default(),
            overview_widgets: default_overview_widgets(),
            custom_tokens: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct DiyProfileInput {
    #[serde(default = "default_active_skin")]
    pub(super) active_skin: String,
    #[serde(default = "default_density")]
    pub(super) density: String,
    #[serde(default = "default_route")]
    pub(super) default_route: String,
    #[serde(default)]
    pub(super) brand: DiyBrand,
    #[serde(default)]
    pub(super) sidebar: DiySidebar,
    #[serde(default = "default_overview_widgets")]
    pub(super) overview_widgets: Vec<OverviewWidget>,
    #[serde(default)]
    pub(super) custom_tokens: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct PatchResponse {
    pub(super) toml: String,
    pub(super) valid: bool,
    pub(super) parsed: Value,
    pub(super) has_backup: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct PatchPutInput {
    pub(super) toml: String,
}

fn is_valid_route(route: &str) -> bool {
    route.starts_with('/')
        && route.len() <= 128
        && !route.contains("..")
        && !route.contains("://")
        && !route.chars().any(char::is_control)
}

fn is_valid_widget_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn is_valid_custom_token_key(key: &str) -> bool {
    let allowed_prefix = key.starts_with("--color-")
        || key.starts_with("--radius-")
        || key.starts_with("--font-")
        || key.starts_with("--blur-");
    allowed_prefix
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_valid_custom_token_value(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return false;
    }
    if trimmed.chars().any(char::is_control) {
        return false;
    }
    if trimmed
        .bytes()
        .any(|b| matches!(b, b';' | b'{' | b'}' | b'<' | b'>' | b'\\'))
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !lower.contains("url(")
        && !lower.contains("@import")
        && !lower.contains('@')
        && !lower.contains("expression(")
        && !lower.contains("javascript:")
        && !lower.contains("/*")
        && !lower.contains("*/")
        && !lower.contains("behavior:")
        && !lower.contains("-moz-binding")
}

pub(super) fn validate_profile_fields(
    active_skin: &str,
    density: &str,
    default_route: &str,
    brand: &DiyBrand,
    sidebar: &DiySidebar,
    overview_widgets: &[OverviewWidget],
    custom_tokens: &BTreeMap<String, String>,
) -> Result<(), ApiError> {
    if !matches!(density, "compact" | "comfortable" | "zen") {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_density",
            "density must be one of compact, comfortable, or zen",
        ));
    }
    if !is_safe_id(active_skin) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_skin_id",
            "active_skin must be a safe lowercase identifier",
        ));
    }
    if !is_valid_route(default_route) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_route",
            "default_route must be a safe relative console route starting with '/'",
        ));
    }
    if brand.title.len() > 120 || brand.subtitle.len() > 240 || brand.welcome_hero.len() > 2000 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_brand",
            "Brand fields exceed maximum length",
        ));
    }
    for text in [&brand.title, &brand.subtitle, &brand.welcome_hero] {
        let lower = text.to_ascii_lowercase();
        if lower.contains("<script") || lower.contains("javascript:") {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "invalid_brand",
                "Brand fields must not contain script markup",
            ));
        }
    }
    for list in [&sidebar.hidden, &sidebar.pinned, &sidebar.order] {
        if list.len() > 64 || list.iter().any(|route| !is_valid_route(route)) {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "invalid_sidebar",
                "Sidebar route entries must be valid relative paths (max 64 items)",
            ));
        }
    }
    if overview_widgets.len() > 64 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_widgets",
            "Too many overview_widgets entries (max 64)",
        ));
    }
    for widget in overview_widgets {
        if !is_valid_widget_id(&widget.id) || widget.span == 0 || widget.span > 4 {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "invalid_widgets",
                "Widget id must be safe and span must be between 1 and 4",
            ));
        }
    }
    if custom_tokens.len() > 128 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_custom_token",
            "Too many custom_tokens entries (max 128)",
        ));
    }
    for (key, value) in custom_tokens {
        if !is_valid_custom_token_key(key) {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "invalid_custom_token",
                "custom_tokens keys must match --color-*, --radius-*, --font-*, or --blur-*",
            ));
        }
        if !is_valid_custom_token_value(value) {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "invalid_custom_token",
                "custom_tokens value contains disallowed CSS syntax",
            ));
        }
    }
    Ok(())
}

pub(super) fn load_profile_from_disk(console_root: &Path) -> Result<DiyProfile, ApiError> {
    let path = console_root.join("diy/profile.json");
    let Some(bytes) = read_file_bounded(&path, MAX_TEXT_FILE_BYTES)? else {
        return Ok(DiyProfile::default());
    };
    serde_json::from_slice(&bytes).map_err(|_| storage_error("Corrupt console DIY profile JSON"))
}

pub(super) fn save_profile_locked(console_root: &Path, input: DiyProfileInput) -> Result<DiyProfile, ApiError> {
    validate_profile_fields(
        &input.active_skin,
        &input.density,
        &input.default_route,
        &input.brand,
        &input.sidebar,
        &input.overview_widgets,
        &input.custom_tokens,
    )?;
    let existing = load_profile_from_disk(console_root).unwrap_or_default();
    let profile = DiyProfile {
        revision: existing.revision.saturating_add(1),
        active_skin: input.active_skin,
        density: input.density,
        default_route: input.default_route,
        brand: input.brand,
        sidebar: input.sidebar,
        overview_widgets: input.overview_widgets,
        custom_tokens: input.custom_tokens,
    };
    let bytes = serde_json::to_vec_pretty(&profile).map_err(|_| storage_error("Failed to serialize DIY profile"))?;
    atomic_write_file(&console_root.join("diy/profile.json"), &bytes)?;
    Ok(profile)
}

/// `GET /api/console/diy/profile`
pub(super) async fn get_profile(State(state): State<AppState>) -> Result<Json<DiyProfile>, ApiError> {
    let profile = load_profile_from_disk(&console_root(&state))?;
    Ok(Json(profile))
}

/// `PUT /api/console/diy/profile`
pub(super) async fn put_profile(
    State(state): State<AppState>,
    Json(input): Json<DiyProfileInput>,
) -> Result<Json<DiyProfile>, ApiError> {
    authorize_operator_mutation(&state, "gateway_api:console_diy:profile_write", ResourceRiskLevel::Low)?;
    let root = console_root(&state);
    let _guard = acquire_write_lock(&root)?;
    let saved = save_profile_locked(&root, input)?;
    state.console_diy.notify_reload();
    Ok(Json(saved))
}

pub(super) fn parse_patch_toml(raw: &str) -> Result<Value, ApiError> {
    if raw.len() > MAX_PATCH_BYTES {
        return Err(coded_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "patch_too_large",
            "console.patch.toml exceeds 256 KiB limit",
        ));
    }
    let parsed: toml::Value = toml::from_str(raw).map_err(|err| {
        coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_toml",
            &format!("Invalid TOML syntax: {err}"),
        )
    })?;
    serde_json::to_value(parsed).map_err(|_| storage_error("Failed to convert parsed TOML to JSON"))
}

pub(super) fn load_patch_from_disk(console_root: &Path) -> Result<PatchResponse, ApiError> {
    let patch_path = console_root.join("console.patch.toml");
    let backup_path = console_root.join("console.patch.toml.bak");
    let has_backup = backup_path.exists();
    let Some(bytes) = read_file_bounded(&patch_path, MAX_PATCH_BYTES)? else {
        return Ok(PatchResponse {
            toml: DEFAULT_PATCH_TOML.to_string(),
            valid: true,
            parsed: json!({}),
            has_backup,
        });
    };
    let text = String::from_utf8(bytes).map_err(|_| storage_error("console.patch.toml is not valid UTF-8"))?;
    match parse_patch_toml(&text) {
        Ok(parsed) => Ok(PatchResponse {
            toml: text,
            valid: true,
            parsed,
            has_backup,
        }),
        Err(_) => Ok(PatchResponse {
            toml: text,
            valid: false,
            parsed: json!({}),
            has_backup,
        }),
    }
}

pub(super) fn save_patch_locked(console_root: &Path, raw_toml: &str) -> Result<PatchResponse, ApiError> {
    let parsed = parse_patch_toml(raw_toml)?;
    let patch_path = console_root.join("console.patch.toml");
    let backup_path = console_root.join("console.patch.toml.bak");
    if let Some(previous) = read_file_bounded(&patch_path, MAX_PATCH_BYTES)? {
        atomic_write_file(&backup_path, &previous)?;
    }
    atomic_write_file(&patch_path, raw_toml.as_bytes())?;
    let has_backup = backup_path.exists();
    Ok(PatchResponse {
        toml: raw_toml.to_string(),
        valid: true,
        parsed,
        has_backup,
    })
}

/// `GET /api/console/diy/patch`
pub(super) async fn get_patch(State(state): State<AppState>) -> Result<Json<PatchResponse>, ApiError> {
    let patch = load_patch_from_disk(&console_root(&state))?;
    Ok(Json(patch))
}

/// `PUT /api/console/diy/patch`
pub(super) async fn put_patch(
    State(state): State<AppState>,
    Json(input): Json<PatchPutInput>,
) -> Result<Json<PatchResponse>, ApiError> {
    authorize_operator_mutation(&state, "gateway_api:console_diy:patch_write", ResourceRiskLevel::Low)?;
    let root = console_root(&state);
    let _guard = acquire_write_lock(&root)?;
    let saved = save_patch_locked(&root, &input.toml)?;
    state.console_diy.notify_reload();
    Ok(Json(saved))
}

/// `POST /api/console/diy/patch/revert`
pub(super) async fn revert_patch(State(state): State<AppState>) -> Result<Json<PatchResponse>, ApiError> {
    authorize_operator_mutation(&state, "gateway_api:console_diy:patch_revert", ResourceRiskLevel::Low)?;
    let root = console_root(&state);
    let _guard = acquire_write_lock(&root)?;
    let patch_path = root.join("console.patch.toml");
    let backup_path = root.join("console.patch.toml.bak");
    let Some(bytes) = read_file_bounded(&backup_path, MAX_PATCH_BYTES)? else {
        return Err(coded_error(
            StatusCode::NOT_FOUND,
            "no_backup",
            "No console patch backup available to revert",
        ));
    };
    let text = String::from_utf8(bytes).map_err(|_| storage_error("Backup console patch is not valid UTF-8"))?;
    let parsed = parse_patch_toml(&text)?;
    atomic_write_file(&patch_path, text.as_bytes())?;
    let _ = fs::remove_file(&backup_path);
    state.console_diy.notify_reload();
    Ok(Json(PatchResponse {
        toml: text,
        valid: true,
        parsed,
        has_backup: false,
    }))
}
