//! Execution JSON schema, argument parsers, and redacted JSON views for `proxy_config`.

use crate::config::{Config, ProxyConfig, ProxyScope, SharedConfig, runtime_proxy_config};
use crate::tools::traits::ToolResult;
use crate::util::MaybeSet;
use serde_json::{Value, json};
use std::fs;
use std::sync::{Arc, LazyLock};

/// Typed refusal reasons for unsupported runtime environment-mutation requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProxyEnvError {
    #[error(
        "'{action}' is not supported: PRX does not modify the process environment at runtime. \
         Use action 'set' with scope 'prx' or 'services' to route PRX traffic through the proxy"
    )]
    RuntimeMutationUnsupported { action: &'static str },
    #[error(
        "scope 'environment' is refused and nothing was changed: {}",
        ProxyConfig::ENVIRONMENT_SCOPE_INACTIVE
    )]
    EnvironmentScopeUnsupported,
}

static EXECUTION_SCHEMA: LazyLock<Arc<Value>> = LazyLock::new(|| {
    Arc::new(json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "action": {
                "type": "string",
                "enum": ["get", "set", "list_services", "apply_env", "clear_env"],
                "default": "get",
                "description": "Action to perform: 'get' reads the effective proxy settings, 'set' writes them, 'list_services' lists the routable service selectors. 'apply_env' and 'clear_env' are always refused: PRX never modifies the process environment. Defaults to 'get'."
            },
            "scope": {
                "type": "string",
                "enum": ["environment", "env", "prx", "internal", "core", "services", "service"],
                "description": "Proxy scope. Canonical values: prx, services. 'environment' (alias 'env') is refused by 'set': it is inactive because PRX never modifies the process environment."
            },
            "http_proxy": {
                "type": ["string", "null"],
                "description": "HTTP proxy URL. Empty string or null clears it"
            },
            "https_proxy": {
                "type": ["string", "null"],
                "description": "HTTPS proxy URL. Empty string or null clears it"
            },
            "all_proxy": {
                "type": ["string", "null"],
                "description": "Fallback proxy URL for all protocols. Empty string or null clears it"
            },
            "no_proxy": {
                "description": "Comma-separated string or array of NO_PROXY entries",
                "oneOf": [
                    {"type": "string"},
                    {"type": "array", "items": {"type": "string"}}
                ]
            },
            "services": {
                "description": "Comma-separated string or array of service selectors; required when 'set' targets scope=services",
                "oneOf": [
                    {"type": "string", "minLength": 1},
                    {"type": "array", "items": {"type": "string"}, "minItems": 1}
                ]
            }
        },
        "allOf": [{
            "if": {
                "properties": {
                    "action": {"const": "set"},
                    "scope": {"enum": ["services", "service"]}
                },
                "required": ["action", "scope"]
            },
            "then": {"required": ["services"]}
        }]
    }))
});

/// Canonical execution JSON schema enforcing conditional `services` requirements.
pub(super) fn execution_contract() -> &'static Arc<Value> {
    &EXECUTION_SCHEMA
}

/// Map a user-provided scope string or alias to [`ProxyScope`].
pub(super) fn decode_proxy_scope(token: &str) -> Option<ProxyScope> {
    match token.trim().to_ascii_lowercase().as_str() {
        "environment" | "env" => Some(ProxyScope::Environment),
        "prx" | "internal" | "core" => Some(ProxyScope::Prx),
        "services" | "service" => Some(ProxyScope::Services),
        _ => None,
    }
}

/// Decode a comma-delimited string or string array into trimmed, non-empty items.
pub(super) fn decode_string_items(raw_val: &Value, key_name: &str) -> anyhow::Result<Vec<String>> {
    if let Some(csv) = raw_val.as_str() {
        return Ok(csv
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect());
    }
    if let Some(items) = raw_val.as_array() {
        let mut collected = Vec::with_capacity(items.len());
        for entry in items {
            let text = entry
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("'{key_name}' array must only contain strings"))?
                .trim();
            if !text.is_empty() {
                collected.push(text.to_owned());
            }
        }
        return Ok(collected);
    }
    anyhow::bail!("'{key_name}' must be a string or string[]")
}

/// Decode an optional nullable URL field where `null` or `""` clears the setting.
pub(super) fn decode_nullable_url_field(args: &Value, key_name: &str) -> anyhow::Result<MaybeSet<String>> {
    let Some(field_val) = args.get(key_name) else {
        return Ok(MaybeSet::Unset);
    };
    if field_val.is_null() {
        return Ok(MaybeSet::Null);
    }
    let trimmed = field_val
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("'{key_name}' must be a string or null"))?
        .trim();
    if trimmed.is_empty() {
        Ok(MaybeSet::Null)
    } else {
        Ok(MaybeSet::Set(trimmed.to_owned()))
    }
}

fn redact_proxy_url(endpoint: Option<&str>) -> Option<String> {
    endpoint.map(|raw| crate::providers::redact_endpoint_userinfo(raw).into_owned())
}

pub(super) const fn ok_json_result(payload: String) -> ToolResult {
    ToolResult {
        success: true,
        output: payload,
        error: None,
    }
}

/// Read-only snapshot of inherited proxy environment variables with credentials masked.
pub(super) fn snapshot_process_proxy_env() -> Value {
    let read_redacted = |var_name: &str| redact_proxy_url(std::env::var(var_name).ok().as_deref());
    json!({
        "HTTP_PROXY": read_redacted("HTTP_PROXY"),
        "HTTPS_PROXY": read_redacted("HTTPS_PROXY"),
        "ALL_PROXY": read_redacted("ALL_PROXY"),
        "NO_PROXY": std::env::var("NO_PROXY").ok(),
    })
}

/// Render a [`ProxyConfig`] as JSON with embedded URL credentials masked.
pub(super) fn serialize_proxy_view(cfg: &ProxyConfig) -> Value {
    json!({
        "configured": cfg.has_any_proxy_url(),
        "scope": cfg.scope,
        "http_proxy": redact_proxy_url(cfg.http_proxy.as_deref()),
        "https_proxy": redact_proxy_url(cfg.https_proxy.as_deref()),
        "all_proxy": redact_proxy_url(cfg.all_proxy.as_deref()),
        "no_proxy": cfg.normalized_no_proxy(),
        "services": cfg.normalized_services(),
    })
}

fn load_disk_config_without_env(shared: &SharedConfig) -> anyhow::Result<Config> {
    let snapshot = shared.load_full();
    let raw_toml = fs::read_to_string(&snapshot.config_path)
        .map_err(|err| anyhow::anyhow!("Failed to read config file {}: {err}", snapshot.config_path.display()))?;
    let mut decoded: Config = toml::from_str(&raw_toml)
        .map_err(|err| anyhow::anyhow!("Failed to parse config file {}: {err}", snapshot.config_path.display()))?;
    decoded.config_path.clone_from(&snapshot.config_path);
    decoded.workspace_dir.clone_from(&snapshot.workspace_dir);
    Ok(decoded)
}

/// Build the JSON `ToolResult` for `action = "get"`.
pub(super) fn render_get_response(shared: &SharedConfig) -> anyhow::Result<ToolResult> {
    let disk_proxy = load_disk_config_without_env(shared)?.proxy;
    let active_proxy = runtime_proxy_config();
    let payload = serde_json::to_string_pretty(&json!({
        "proxy": serialize_proxy_view(&disk_proxy),
        "runtime_proxy": serialize_proxy_view(&active_proxy),
        "environment": snapshot_process_proxy_env(),
    }))?;
    Ok(ToolResult {
        success: true,
        output: payload,
        error: None,
    })
}

/// Build the JSON `ToolResult` for `action = "list_services"`.
pub(super) fn render_service_selectors_response() -> anyhow::Result<ToolResult> {
    let payload = serde_json::to_string_pretty(&json!({
        "supported_service_keys": ProxyConfig::supported_service_keys(),
        "supported_selectors": ProxyConfig::supported_service_selectors(),
        "usage_example": {
            "action": "set",
            "scope": "services",
            "services": ["provider.openai", "tool.http_request", "channel.telegram"]
        }
    }))?;
    Ok(ToolResult {
        success: true,
        output: payload,
        error: None,
    })
}
