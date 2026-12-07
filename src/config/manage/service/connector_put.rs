//! The [`ManagedChange::PutMcpServer`](super::ManagedChange::PutMcpServer),
//! [`ManagedChange::RemoveMcpServer`](super::ManagedChange::RemoveMcpServer), and
//! [`ManagedChange::PutComposio`](super::ManagedChange::PutComposio) apply logic
//! for MCP servers under `mcp.servers` and the `[composio]` integration.

use super::ManageError;
use crate::config::secret_paths::REDACTION_MASK;
use crate::config::{ComposioConfig, Config, McpServerConfig, McpTransport};

const MAX_SERVER_NAME_LEN: usize = 64;

/// Validate an MCP server identifier against `[a-zA-Z0-9_-]{1,64}`.
pub(super) fn validate_server_name(name: &str) -> Result<(), ManageError> {
    if name.is_empty() || name.len() > MAX_SERVER_NAME_LEN {
        return Err(ManageError::Invalid(format!(
            "mcp server name must be 1..={MAX_SERVER_NAME_LEN} ASCII characters matching [a-zA-Z0-9_-]"
        )));
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return Err(ManageError::Invalid(
            "mcp server name may contain only ASCII letters, digits, `_`, and `-`".into(),
        ));
    }
    Ok(())
}

fn validate_mcp_server(name: &str, config: &McpServerConfig) -> Result<(), ManageError> {
    match config.transport {
        McpTransport::Stdio => {
            let has_command = config.command.as_deref().is_some_and(|cmd| !cmd.trim().is_empty());
            if !has_command {
                return Err(ManageError::Invalid(format!(
                    "mcp.servers.{name}.command must not be empty for stdio transport"
                )));
            }
        }
        McpTransport::Http => {
            let raw_url = config
                .url
                .as_deref()
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .ok_or_else(|| {
                    ManageError::Invalid(format!("mcp.servers.{name}.url must not be empty for http transport"))
                })?;
            let parsed = reqwest::Url::parse(raw_url).map_err(|_| {
                ManageError::Invalid(format!(
                    "mcp.servers.{name}.url must be a valid http:// or https:// URL"
                ))
            })?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                return Err(ManageError::Invalid(format!(
                    "mcp.servers.{name}.url must be a valid http:// or https:// URL"
                )));
            }
        }
    }

    for (key, value) in &config.env {
        if value.trim() == REDACTION_MASK {
            return Err(ManageError::Invalid(format!(
                "mcp.servers.{name}.env.{key} must not be the redaction mask `{REDACTION_MASK}`"
            )));
        }
    }
    for (key, value) in &config.headers {
        if value.trim() == REDACTION_MASK {
            return Err(ManageError::Invalid(format!(
                "mcp.servers.{name}.headers.{key} must not be the redaction mask `{REDACTION_MASK}`"
            )));
        }
    }

    Ok(())
}

/// Apply `PutMcpServer` onto `next.mcp.servers` after validating the server
/// identifier and transport invariants.
pub(super) fn apply_put_mcp_server(next: &mut Config, name: &str, config: &McpServerConfig) -> Result<(), ManageError> {
    validate_server_name(name)?;
    validate_mcp_server(name, config)?;
    next.mcp.servers.insert(name.to_string(), config.clone());
    Ok(())
}

/// Apply `RemoveMcpServer` onto `next.mcp.servers`.
pub(super) fn apply_remove_mcp_server(next: &mut Config, name: &str) -> Result<(), ManageError> {
    validate_server_name(name)?;
    next.mcp.servers.remove(name);
    Ok(())
}

/// Apply `PutComposio` onto `next.composio` after normalizing and validating
/// the API key and entity identifier.
pub(super) fn apply_put_composio(next: &mut Config, config: &ComposioConfig) -> Result<(), ManageError> {
    if let Some(raw_key) = config.api_key.as_deref()
        && raw_key.trim() == REDACTION_MASK
    {
        return Err(ManageError::Invalid(format!(
            "composio.api_key must not be the redaction mask `{REDACTION_MASK}`"
        )));
    }
    let api_key = config
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let entity_id = {
        let trimmed = config.entity_id.trim();
        if trimmed.is_empty() {
            "default".to_string()
        } else {
            trimmed.to_string()
        }
    };
    next.composio = ComposioConfig { api_key, entity_id };
    Ok(())
}
