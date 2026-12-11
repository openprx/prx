//! Credential-free portable Console bundles (`prx.console.bundle.v1`).

use super::{acquire_write_lock, coded_error, console_root, is_safe_id, profile, skins, ui_plugins};
use crate::gateway::AppState;
use crate::gateway::api::{
    authorize_operator_mutation,
    prompts::{self, ApiError, PromptInput},
};
use crate::security::policy::ResourceRiskLevel;
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(super) const BUNDLE_SCHEMA: &str = "prx.console.bundle.v1";

const FORBIDDEN_SECRET_KEYS: [&str; 22] = [
    "api_key",
    "apikey",
    "secret",
    "secrets",
    "token",
    "password",
    "passwd",
    "private_key",
    "oauth",
    "oauth_token",
    "credential",
    "credentials",
    "auth_token",
    "access_token",
    "refresh_token",
    "bearer",
    "cookie",
    "pairing_token",
    "client_secret",
    "signing_secret",
    "webhook_secret",
    "session_key",
];

const FORBIDDEN_SECRET_PREFIXES: [&str; 10] = [
    "sk-",
    "sk_live_",
    "ghp_",
    "gho_",
    "xoxb-",
    "xoxp-",
    "AIza",
    "-----BEGIN ",
    "prx_tok_",
    "prx_",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct BundleUiPluginMeta {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) version: String,
    #[serde(default = "default_true")]
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct BundlePrompt {
    #[serde(default)]
    pub(super) id: String,
    #[serde(default)]
    pub(super) slug: String,
    pub(super) title: String,
    #[serde(default)]
    pub(super) command: String,
    #[serde(default)]
    pub(super) description: String,
    #[serde(default)]
    pub(super) body: String,
    #[serde(default)]
    pub(super) content: String,
    #[serde(default)]
    pub(super) tags: Vec<String>,
    #[serde(default)]
    pub(super) variables: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ConsoleBundle {
    pub(super) schema: String,
    pub(super) exported_at: String,
    #[serde(default)]
    pub(super) profile: Option<profile::DiyProfile>,
    #[serde(default)]
    pub(super) patch_toml: String,
    #[serde(default)]
    pub(super) installed_skins: Vec<skins::ExportedSkin>,
    #[serde(default)]
    pub(super) installed_ui_plugins: Vec<BundleUiPluginMeta>,
    #[serde(default)]
    pub(super) prompts: Vec<BundlePrompt>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BundleImportRequest {
    pub(super) bundle: Value,
    #[serde(default)]
    pub(super) dry_run: bool,
}

const fn default_true() -> bool {
    true
}

fn is_forbidden_secret_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    if FORBIDDEN_SECRET_KEYS.contains(&lower.as_str()) {
        return true;
    }
    lower.ends_with("_api_key")
        || lower.ends_with("_secret")
        || lower.ends_with("_token")
        || lower.ends_with("_password")
        || lower.ends_with("_private_key")
        || lower.ends_with("_credential")
        || lower.ends_with("_credentials")
}

fn looks_like_secret_value(value: &str) -> bool {
    let trimmed = value.trim();
    FORBIDDEN_SECRET_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

fn scan_bundle_value_for_secrets(value: &Value, depth: usize) -> Result<(), ApiError> {
    if depth > 16 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "bundle_too_deep",
            "Bundle JSON nesting exceeds maximum depth",
        ));
    }
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if is_forbidden_secret_key(k) {
                    return Err(coded_error(
                        StatusCode::BAD_REQUEST,
                        "bundle_secret_rejected",
                        &format!("Credential-like key '{k}' is forbidden in portable console bundles"),
                    ));
                }
                scan_bundle_value_for_secrets(v, depth + 1)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                scan_bundle_value_for_secrets(item, depth + 1)?;
            }
        }
        Value::String(s) => {
            if looks_like_secret_value(s) {
                return Err(coded_error(
                    StatusCode::BAD_REQUEST,
                    "bundle_secret_rejected",
                    "Credential-like secret token value is forbidden in portable console bundles",
                ));
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
    Ok(())
}

fn prompt_to_input(prompt: &BundlePrompt) -> Result<PromptInput, ApiError> {
    let raw_slug = if !prompt.slug.trim().is_empty() {
        prompt.slug.trim()
    } else if !prompt.id.trim().is_empty() {
        prompt.id.trim()
    } else {
        prompt.command.trim().trim_start_matches('/')
    };
    if raw_slug.contains("..") || raw_slug.contains('/') || raw_slug.contains('\\') {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "bundle_path_traversal",
            "Prompt identifier must not contain path traversal characters",
        ));
    }
    let content = if !prompt.body.is_empty() {
        prompt.body.clone()
    } else {
        prompt.content.clone()
    };
    let input = PromptInput {
        slug: raw_slug.to_string(),
        title: prompt.title.clone(),
        description: prompt.description.clone(),
        content,
        tags: prompt.tags.clone(),
    };
    prompts::validate_input(&input)?;
    Ok(input)
}

fn validate_bundle(raw: &Value) -> Result<(ConsoleBundle, Vec<skins::SkinInstallInput>, Vec<PromptInput>), ApiError> {
    scan_bundle_value_for_secrets(raw, 0)?;
    let bundle: ConsoleBundle = serde_json::from_value(raw.clone()).map_err(|err| {
        coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_bundle_format",
            &format!("Invalid bundle payload: {err}"),
        )
    })?;
    if bundle.schema != BUNDLE_SCHEMA {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "unsupported_bundle_schema",
            "Bundle schema must be 'prx.console.bundle.v1'",
        ));
    }
    if let Some(prof) = &bundle.profile {
        profile::validate_profile_fields(
            &prof.active_skin,
            &prof.density,
            &prof.default_route,
            &prof.brand,
            &prof.sidebar,
            &prof.overview_widgets,
            &prof.custom_tokens,
        )?;
    }
    if !bundle.patch_toml.trim().is_empty() {
        let _ = profile::parse_patch_toml(&bundle.patch_toml)?;
    }
    if bundle.installed_skins.len() > 64 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "bundle_too_many_skins",
            "Bundle contains too many skins (max 64)",
        ));
    }
    let mut validated_skins = Vec::with_capacity(bundle.installed_skins.len());
    for skin in &bundle.installed_skins {
        if skin.id.contains("..") || skin.id.contains('/') || skin.id.contains('\\') {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "bundle_path_traversal",
                "Skin id must not contain path traversal characters",
            ));
        }
        let install_input = skins::SkinInstallInput {
            id: skin.id.clone(),
            name: skin.name.clone(),
            author: skin.author.clone(),
            version: skin.version.clone(),
            mode: skin.mode.clone(),
            extends: skin.extends.clone(),
            tokens_css: skin.tokens_css.clone(),
            overrides_css: skin.overrides_css.clone(),
            preview_colors: skin.preview_colors.clone(),
            expected_sha256: None,
        };
        let _ = skins::validate_skin_input(&install_input)?;
        validated_skins.push(install_input);
    }
    if bundle.installed_ui_plugins.len() > 64 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "bundle_too_many_plugins",
            "Bundle contains too many UI plugin records (max 64)",
        ));
    }
    for plugin in &bundle.installed_ui_plugins {
        if plugin.id.contains("..") || plugin.id.contains('/') || plugin.id.contains('\\') {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "bundle_path_traversal",
                "UI plugin id must not contain path traversal characters",
            ));
        }
        if !is_safe_id(&plugin.id) || plugin.name.trim().is_empty() || plugin.name.len() > 120 {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "invalid_bundle_plugin",
                "Invalid UI plugin metadata inside bundle",
            ));
        }
    }
    if bundle.prompts.len() > 256 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "bundle_too_many_prompts",
            "Bundle contains too many prompts (max 256)",
        ));
    }
    let mut validated_prompts = Vec::with_capacity(bundle.prompts.len());
    for prompt in &bundle.prompts {
        validated_prompts.push(prompt_to_input(prompt)?);
    }
    Ok((bundle, validated_skins, validated_prompts))
}

/// `POST /api/console/diy/bundle/export`
pub(super) async fn export_bundle(State(state): State<AppState>) -> Result<Json<ConsoleBundle>, ApiError> {
    let root = console_root(&state);
    let prof = profile::load_profile_from_disk(&root)?;
    let patch = profile::load_patch_from_disk(&root)?;
    let exported_skins = skins::export_installed_skins(&root)?;
    let exported_plugins = ui_plugins::collect_installed_plugins(&root)?
        .into_iter()
        .map(|plugin| BundleUiPluginMeta {
            id: plugin.id,
            name: plugin.name,
            version: plugin.version,
            enabled: plugin.enabled,
            sha256: plugin.sha256,
        })
        .collect();
    let exported_prompts = prompts::read_all(&state)?
        .into_iter()
        .map(|prompt| BundlePrompt {
            id: prompt.input.slug.clone(),
            slug: prompt.input.slug.clone(),
            title: prompt.input.title,
            command: format!("/{}", prompt.input.slug),
            description: prompt.input.description,
            body: prompt.input.content.clone(),
            content: prompt.input.content,
            tags: prompt.input.tags,
            variables: Vec::new(),
        })
        .collect();

    Ok(Json(ConsoleBundle {
        schema: BUNDLE_SCHEMA.to_string(),
        exported_at: chrono::Utc::now().to_rfc3339(),
        profile: Some(prof),
        patch_toml: patch.toml,
        installed_skins: exported_skins,
        installed_ui_plugins: exported_plugins,
        prompts: exported_prompts,
    }))
}

/// `POST /api/console/diy/bundle/import`
pub(super) async fn import_bundle(
    State(state): State<AppState>,
    Json(req): Json<BundleImportRequest>,
) -> Result<Json<Value>, ApiError> {
    if !req.dry_run {
        authorize_operator_mutation(&state, "gateway_api:console_diy:bundle_import", ResourceRiskLevel::Low)?;
    }
    let (bundle, skin_inputs, prompt_inputs) = validate_bundle(&req.bundle)?;
    let summary = json!({
        "skins": skin_inputs.len(),
        "plugins": bundle.installed_ui_plugins.len(),
        "prompts": prompt_inputs.len(),
        "has_patch": !bundle.patch_toml.trim().is_empty(),
    });
    if req.dry_run {
        return Ok(Json(json!({
            "valid": true,
            "dry_run": true,
            "summary": summary,
        })));
    }

    let root = console_root(&state);
    {
        let _guard = acquire_write_lock(&root)?;
        if let Some(prof) = bundle.profile {
            let input = profile::DiyProfileInput {
                active_skin: prof.active_skin,
                density: prof.density,
                default_route: prof.default_route,
                brand: prof.brand,
                sidebar: prof.sidebar,
                overview_widgets: prof.overview_widgets,
                custom_tokens: prof.custom_tokens,
            };
            let _ = profile::save_profile_locked(&root, input)?;
        }
        if !bundle.patch_toml.trim().is_empty() {
            let _ = profile::save_patch_locked(&root, &bundle.patch_toml)?;
        }
        for skin in &skin_inputs {
            let _ = skins::install_skin_locked(&root, skin)?;
        }
        for plugin in &bundle.installed_ui_plugins {
            let _ = ui_plugins::set_plugin_enabled_locked(&root, &plugin.id, plugin.enabled)?;
        }
    }

    if !prompt_inputs.is_empty() {
        let _ = prompts::upsert_many(&state, prompt_inputs)?;
    }

    state.console_diy.notify_reload();
    Ok(Json(json!({
        "valid": true,
        "applied": true,
        "summary": summary,
    })))
}
