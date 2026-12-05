//! Pure-asset skin packs (`$PRX_STATE/console/skins/<id>/`).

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
use serde_json::{Value, json};
use std::{fs, path::Path};

const MAX_SKIN_CSS_BYTES: usize = 256 * 1024;
const BUILTIN_SKIN_IDS: [&str; 5] = ["jade", "cyber", "amber", "crimson", "mono"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SkinSummary {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) author: String,
    pub(super) version: String,
    pub(super) mode: String,
    pub(super) builtin: bool,
    pub(super) extends: Option<String>,
    pub(super) tokens_css_url: Option<String>,
    pub(super) overrides_css_url: Option<String>,
    pub(super) preview_colors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredSkinManifest {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default = "default_community_author")]
    pub(super) author: String,
    #[serde(default = "default_version")]
    pub(super) version: String,
    #[serde(default = "default_mode")]
    pub(super) mode: String,
    #[serde(default)]
    pub(super) extends: Option<String>,
    #[serde(default)]
    pub(super) preview_colors: Vec<String>,
    #[serde(default)]
    pub(super) has_overrides: bool,
    #[serde(default)]
    pub(super) sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SkinInstallInput {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default = "default_community_author")]
    pub(super) author: String,
    #[serde(default = "default_version")]
    pub(super) version: String,
    #[serde(default = "default_mode")]
    pub(super) mode: String,
    #[serde(default)]
    pub(super) extends: Option<String>,
    pub(super) tokens_css: String,
    #[serde(default)]
    pub(super) overrides_css: String,
    #[serde(default)]
    pub(super) preview_colors: Vec<String>,
    #[serde(default)]
    pub(super) expected_sha256: Option<String>,
}

/// Exportable skin representation (no secrets, pure CSS + metadata).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ExportedSkin {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default = "default_community_author")]
    pub(super) author: String,
    #[serde(default = "default_version")]
    pub(super) version: String,
    #[serde(default = "default_mode")]
    pub(super) mode: String,
    #[serde(default)]
    pub(super) extends: Option<String>,
    #[serde(default)]
    pub(super) preview_colors: Vec<String>,
    pub(super) tokens_css: String,
    #[serde(default)]
    pub(super) overrides_css: String,
}

fn default_community_author() -> String {
    "Community".to_string()
}

fn default_version() -> String {
    "1.0.0".to_string()
}

fn default_mode() -> String {
    "dark".to_string()
}

pub(super) fn is_builtin_skin(id: &str) -> bool {
    BUILTIN_SKIN_IDS.contains(&id)
}

pub(super) fn skin_content_sha256(tokens_css: &str, overrides_css: &str) -> String {
    let mut combined = Vec::with_capacity(tokens_css.len().saturating_add(overrides_css.len()));
    combined.extend_from_slice(tokens_css.as_bytes());
    combined.extend_from_slice(overrides_css.as_bytes());
    sha256_hex(&combined)
}

pub(super) fn builtin_skins() -> Vec<SkinSummary> {
    vec![
        SkinSummary {
            id: "jade".to_string(),
            name: "Jade".to_string(),
            author: "OpenPRX".to_string(),
            version: "1.0.0".to_string(),
            mode: "both".to_string(),
            builtin: true,
            extends: None,
            tokens_css_url: None,
            overrides_css_url: None,
            preview_colors: vec![
                "#0E1513".to_string(),
                "#1A2924".to_string(),
                "#2EE6A6".to_string(),
                "#E8F5F0".to_string(),
            ],
        },
        SkinSummary {
            id: "cyber".to_string(),
            name: "Cyber".to_string(),
            author: "OpenPRX".to_string(),
            version: "1.0.0".to_string(),
            mode: "both".to_string(),
            builtin: true,
            extends: None,
            tokens_css_url: None,
            overrides_css_url: None,
            preview_colors: vec![
                "#0A1622".to_string(),
                "#153959".to_string(),
                "#4CE5FF".to_string(),
                "#ECF5FF".to_string(),
            ],
        },
        SkinSummary {
            id: "amber".to_string(),
            name: "Amber".to_string(),
            author: "OpenPRX".to_string(),
            version: "1.0.0".to_string(),
            mode: "both".to_string(),
            builtin: true,
            extends: None,
            tokens_css_url: None,
            overrides_css_url: None,
            preview_colors: vec![
                "#1E1408".to_string(),
                "#4A3314".to_string(),
                "#F5B951".to_string(),
                "#FAF3E8".to_string(),
            ],
        },
        SkinSummary {
            id: "crimson".to_string(),
            name: "Crimson".to_string(),
            author: "OpenPRX".to_string(),
            version: "1.0.0".to_string(),
            mode: "both".to_string(),
            builtin: true,
            extends: None,
            tokens_css_url: None,
            overrides_css_url: None,
            preview_colors: vec![
                "#1C0A0E".to_string(),
                "#4A1824".to_string(),
                "#F26D7D".to_string(),
                "#FAF0F2".to_string(),
            ],
        },
        SkinSummary {
            id: "mono".to_string(),
            name: "Mono".to_string(),
            author: "OpenPRX".to_string(),
            version: "1.0.0".to_string(),
            mode: "both".to_string(),
            builtin: true,
            extends: None,
            tokens_css_url: None,
            overrides_css_url: None,
            preview_colors: vec![
                "#101216".to_string(),
                "#2E343B".to_string(),
                "#E0E6EC".to_string(),
                "#F4F7FA".to_string(),
            ],
        },
    ]
}

fn manifest_to_summary(manifest: StoredSkinManifest) -> SkinSummary {
    let tokens_url = format!("/console-assets/skins/{}/tokens.css", manifest.id);
    let overrides_url = manifest
        .has_overrides
        .then(|| format!("/console-assets/skins/{}/overrides.css", manifest.id));
    SkinSummary {
        id: manifest.id,
        name: manifest.name,
        author: manifest.author,
        version: manifest.version,
        mode: manifest.mode,
        builtin: false,
        extends: manifest.extends,
        tokens_css_url: Some(tokens_url),
        overrides_css_url: overrides_url,
        preview_colors: manifest.preview_colors,
    }
}

pub(super) fn validate_skin_input(input: &SkinInstallInput) -> Result<String, ApiError> {
    if !is_safe_id(&input.id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_skin_id",
            "Skin id must match [a-z0-9][a-z0-9_-]{0,63}",
        ));
    }
    if is_builtin_skin(&input.id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "builtin_skin_protected",
            "Cannot overwrite a built-in skin id",
        ));
    }
    if input.name.trim().is_empty() || input.name.len() > 120 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_skin_metadata",
            "Skin name must be 1..=120 characters",
        ));
    }
    if input.author.len() > 120 || input.version.trim().is_empty() || input.version.len() > 32 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_skin_metadata",
            "Skin author or version is invalid",
        ));
    }
    if !matches!(input.mode.as_str(), "dark" | "light" | "both") {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_skin_mode",
            "Skin mode must be dark, light, or both",
        ));
    }
    if let Some(extends) = &input.extends {
        if !is_safe_id(extends) {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "invalid_skin_extends",
                "Skin extends field must be a safe identifier",
            ));
        }
    }
    if input.preview_colors.len() > 8
        || input.preview_colors.iter().any(|c| {
            c.trim().is_empty()
                || c.len() > 32
                || !c
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'#' | b'(' | b')' | b',' | b' ' | b'%' | b'.'))
        })
    {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_preview_colors",
            "preview_colors must contain at most 8 safe color strings",
        ));
    }
    if input.tokens_css.trim().is_empty() {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "empty_tokens_css",
            "tokens_css must not be empty",
        ));
    }
    if input.tokens_css.len() > MAX_SKIN_CSS_BYTES || input.overrides_css.len() > MAX_SKIN_CSS_BYTES {
        return Err(coded_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "skin_css_too_large",
            "Skin CSS exceeds 256 KiB limit",
        ));
    }
    if !crate::gateway::ui::safe_skin_css(input.tokens_css.as_bytes()) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "unsafe_skin_css",
            "tokens_css contains disallowed CSS constructs (@import, url(), quotes, comments, or script directives)",
        ));
    }
    if !input.overrides_css.trim().is_empty() && !crate::gateway::ui::safe_skin_css(input.overrides_css.as_bytes()) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "unsafe_skin_css",
            "overrides_css contains disallowed CSS constructs (@import, url(), quotes, comments, or script directives)",
        ));
    }
    let sha = skin_content_sha256(&input.tokens_css, &input.overrides_css);
    verify_sha256(input.expected_sha256.as_deref(), &sha)?;
    Ok(sha)
}

pub(super) fn install_skin_locked(console_root: &Path, input: &SkinInstallInput) -> Result<SkinSummary, ApiError> {
    let sha = validate_skin_input(input)?;
    let skin_dir = console_root.join("skins").join(&input.id);
    fs::create_dir_all(&skin_dir).map_err(|_| storage_error("Failed to create skin directory"))?;
    atomic_write_file(&skin_dir.join("tokens.css"), input.tokens_css.as_bytes())?;
    let overrides_path = skin_dir.join("overrides.css");
    let has_overrides = !input.overrides_css.trim().is_empty();
    if has_overrides {
        atomic_write_file(&overrides_path, input.overrides_css.as_bytes())?;
    } else if overrides_path.exists() {
        let _ = fs::remove_file(&overrides_path);
    }
    let manifest = StoredSkinManifest {
        id: input.id.clone(),
        name: input.name.clone(),
        author: input.author.clone(),
        version: input.version.clone(),
        mode: input.mode.clone(),
        extends: input.extends.clone(),
        preview_colors: input.preview_colors.clone(),
        has_overrides,
        sha256: sha,
    };
    let manifest_bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|_| storage_error("Failed to serialize skin manifest"))?;
    atomic_write_file(&skin_dir.join("skin.json"), &manifest_bytes)?;
    Ok(manifest_to_summary(manifest))
}

pub(super) fn collect_installed_manifests(console_root: &Path) -> Result<Vec<StoredSkinManifest>, ApiError> {
    let skins_dir = console_root.join("skins");
    let entries = match fs::read_dir(&skins_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(storage_error("Failed to list installed skins")),
    };
    let mut manifests = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_safe_id(&name) || is_builtin_skin(&name) {
            continue;
        }
        let manifest_path = entry.path().join("skin.json");
        let Ok(Some(bytes)) = read_file_bounded(&manifest_path, MAX_TEXT_FILE_BYTES) else {
            continue;
        };
        if let Ok(mut manifest) = serde_json::from_slice::<StoredSkinManifest>(&bytes) {
            if manifest.id == name {
                manifest.has_overrides = entry.path().join("overrides.css").is_file();
                manifests.push(manifest);
            }
        }
    }
    manifests.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(manifests)
}

pub(super) fn collect_all_skins(console_root: &Path) -> Result<Vec<SkinSummary>, ApiError> {
    let mut all = builtin_skins();
    for manifest in collect_installed_manifests(console_root)? {
        all.push(manifest_to_summary(manifest));
    }
    Ok(all)
}

pub(super) fn export_installed_skins(console_root: &Path) -> Result<Vec<ExportedSkin>, ApiError> {
    let mut exported = Vec::new();
    for manifest in collect_installed_manifests(console_root)? {
        let skin_dir = console_root.join("skins").join(&manifest.id);
        let Some(tokens_bytes) = read_file_bounded(&skin_dir.join("tokens.css"), MAX_SKIN_CSS_BYTES)? else {
            continue;
        };
        let Ok(tokens_css) = String::from_utf8(tokens_bytes) else {
            continue;
        };
        let overrides_css = read_file_bounded(&skin_dir.join("overrides.css"), MAX_SKIN_CSS_BYTES)?
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_default();
        exported.push(ExportedSkin {
            id: manifest.id,
            name: manifest.name,
            author: manifest.author,
            version: manifest.version,
            mode: manifest.mode,
            extends: manifest.extends,
            preview_colors: manifest.preview_colors,
            tokens_css,
            overrides_css,
        });
    }
    Ok(exported)
}

/// `GET /api/console/skins`
pub(super) async fn list_skins(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let skins = collect_all_skins(&console_root(&state))?;
    Ok(Json(json!({ "skins": skins })))
}

/// `POST /api/console/skins/install`
pub(super) async fn install_skin(
    State(state): State<AppState>,
    Json(input): Json<SkinInstallInput>,
) -> Result<(StatusCode, Json<SkinSummary>), ApiError> {
    authorize_operator_mutation(&state, "gateway_api:console_diy:skin_install", ResourceRiskLevel::Low)?;
    let root = console_root(&state);
    let _guard = acquire_write_lock(&root)?;
    let summary = install_skin_locked(&root, &input)?;
    state.console_diy.notify_reload();
    Ok((StatusCode::CREATED, Json(summary)))
}

/// `DELETE /api/console/skins/{id}`
pub(super) async fn delete_skin(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    authorize_operator_mutation(&state, "gateway_api:console_diy:skin_delete", ResourceRiskLevel::Low)?;
    if is_builtin_skin(&id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "builtin_skin_protected",
            "Built-in skins cannot be deleted",
        ));
    }
    if !is_safe_id(&id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_skin_id",
            "Skin id must match [a-z0-9][a-z0-9_-]{0,63}",
        ));
    }
    let root = console_root(&state);
    let _guard = acquire_write_lock(&root)?;
    let skin_dir = root.join("skins").join(&id);
    if !safe_remove_dir(&skin_dir)? {
        return Err(coded_error(
            StatusCode::NOT_FOUND,
            "skin_not_found",
            "Installed skin not found",
        ));
    }
    state.console_diy.notify_reload();
    Ok(Json(json!({ "deleted": id })))
}
