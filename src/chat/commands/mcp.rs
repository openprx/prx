//! Read-only `/mcp` status snapshot and formatter for `prx chat`.
//!
//! Inspects configured and cached MCP runtime state without starting external
//! MCP servers, issuing network requests, or exposing credentials.

use crate::i18n::{LocaleId, catalog};
use crate::tools::Tool;

/// Pure read-only status row for one MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerStatusEntry {
    pub name: String,
    pub transport: String,
    pub status: String,
    pub tool_count: usize,
    pub last_error: Option<String>,
}

/// Pure read-only snapshot rendered by `/mcp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpStatusSnapshot {
    Available {
        servers: Vec<McpServerStatusEntry>,
        config_error: Option<String>,
    },
    Unavailable {
        reason: String,
    },
}

/// Sanitize diagnostic text before terminal rendering: collapse whitespace and
/// redact secrets, URL query/path tokens, and URL userinfo.
#[must_use]
fn sanitize_mcp_text(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let redacted = crate::security::redaction::redact_provider_text(&collapsed);
    crate::providers::redact_endpoint_userinfo(&redacted).into_owned()
}

/// Capture a read-only snapshot from an attached [`crate::tools::McpTool`].
///
/// Reads in-memory state only; never calls `refresh_runtime_state` or spawns
/// external server processes.
#[must_use]
pub fn snapshot_from_mcp_tool(mcp_tool: Option<&crate::tools::McpTool>) -> McpStatusSnapshot {
    snapshot_from_mcp_tool_in(mcp_tool, crate::i18n::active_locale())
}

#[must_use]
pub fn snapshot_from_mcp_tool_in(mcp_tool: Option<&crate::tools::McpTool>, locale: LocaleId) -> McpStatusSnapshot {
    let Some(mcp) = mcp_tool else {
        return McpStatusSnapshot::Unavailable {
            reason: catalog::lookup(locale, "chat.cmd.mcp_runtime_unavailable"),
        };
    };

    let servers = mcp
        .server_runtime_info()
        .into_iter()
        .map(|info| McpServerStatusEntry {
            name: info.name,
            transport: info.transport,
            status: info.status,
            tool_count: info.tool_count,
            last_error: info
                .last_error
                .map(|err| sanitize_mcp_text(&err))
                .filter(|err| !err.is_empty()),
        })
        .collect();

    let config_error = mcp
        .config_error()
        .map(|err| sanitize_mcp_text(&err))
        .filter(|err| !err.is_empty());

    McpStatusSnapshot::Available { servers, config_error }
}

/// Read-only `/mcp` fallback when dispatched without a direct `McpTool` handle
/// (for example in child-focus or pure `commands::dispatch` fixtures).
#[must_use]
pub fn format_mcp_from_tools_registry(tools_registry: &[Box<dyn Tool>]) -> String {
    format_mcp_from_tools_registry_in(tools_registry, crate::i18n::active_locale())
}

#[must_use]
pub fn format_mcp_from_tools_registry_in(tools_registry: &[Box<dyn Tool>], locale: LocaleId) -> String {
    let Some(mcp_tool) = tools_registry.iter().find(|tool| tool.name() == "mcp_call") else {
        let snapshot = McpStatusSnapshot::Unavailable {
            reason: catalog::lookup(locale, "chat.cmd.mcp_runtime_unavailable"),
        };
        return format_mcp_status_in(&snapshot, locale);
    };

    let availability = mcp_tool.availability();
    let reason = sanitize_mcp_text(&availability.reason);
    if reason == "no MCP servers are configured" {
        let snapshot = McpStatusSnapshot::Available {
            servers: Vec::new(),
            config_error: None,
        };
        return format_mcp_status_in(&snapshot, locale);
    }
    if reason.contains("configuration is invalid") {
        let snapshot = McpStatusSnapshot::Available {
            servers: Vec::new(),
            config_error: Some(reason),
        };
        return format_mcp_status_in(&snapshot, locale);
    }

    let snapshot = McpStatusSnapshot::Unavailable {
        reason: if reason.is_empty() {
            catalog::lookup(locale, "chat.cmd.mcp_runtime_unavailable")
        } else {
            reason
        },
    };
    format_mcp_status_in(&snapshot, locale)
}

/// Format an MCP status snapshot in the currently active locale.
#[must_use]
pub fn format_mcp_status(snapshot: &McpStatusSnapshot) -> String {
    format_mcp_status_in(snapshot, crate::i18n::active_locale())
}

/// Format an MCP status snapshot in an explicit locale.
#[must_use]
pub fn format_mcp_status_in(snapshot: &McpStatusSnapshot, locale: LocaleId) -> String {
    match snapshot {
        McpStatusSnapshot::Unavailable { reason } => {
            let clean = sanitize_mcp_text(reason);
            let display_reason = if clean.is_empty() {
                catalog::lookup(locale, "chat.cmd.mcp_runtime_unavailable")
            } else {
                clean
            };
            catalog::lookup_args(locale, "chat.cmd.mcp_unavailable", &[("reason", &display_reason)])
        }
        McpStatusSnapshot::Available { servers, config_error } => {
            let clean_config_error = config_error
                .as_deref()
                .map(sanitize_mcp_text)
                .filter(|err| !err.is_empty());

            if servers.is_empty() {
                return clean_config_error.map_or_else(
                    || catalog::lookup(locale, "chat.cmd.mcp_empty"),
                    |error| catalog::lookup_args(locale, "chat.cmd.mcp_config_error", &[("error", &error)]),
                );
            }

            let mut sorted: Vec<&McpServerStatusEntry> = servers.iter().collect();
            sorted.sort_by(|left, right| left.name.cmp(&right.name));

            let mut lines = Vec::new();
            if let Some(error) = clean_config_error {
                lines.push(catalog::lookup_args(
                    locale,
                    "chat.cmd.mcp_config_error",
                    &[("error", &error)],
                ));
            }

            let count = sorted.len().to_string();
            lines.push(catalog::lookup_args(
                locale,
                "chat.cmd.mcp_header",
                &[("count", &count)],
            ));

            for server in sorted {
                let tools_label = if server.tool_count == 1 {
                    catalog::lookup(locale, "chat.cmd.mcp_tools_one")
                } else {
                    let count_str = server.tool_count.to_string();
                    catalog::lookup_args(locale, "chat.cmd.mcp_tools_other", &[("count", &count_str)])
                };
                lines.push(format!(
                    "  {} ({}, {}, {})",
                    server.name, server.transport, server.status, tools_label
                ));
                if let Some(error) = server
                    .last_error
                    .as_deref()
                    .map(sanitize_mcp_text)
                    .filter(|err| !err.is_empty())
                {
                    let err_line = catalog::lookup_args(locale, "chat.cmd.mcp_server_error", &[("error", &error)]);
                    lines.push(format!("    {err_line}"));
                }
            }

            lines.join("\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{McpConfig, McpServerConfig, McpTransport};
    use crate::security::SecurityPolicy;
    use crate::tools::McpTool;
    use std::sync::Arc;

    #[test]
    fn mcp_status_empty_state_en_and_zh_cn() {
        let snapshot = McpStatusSnapshot::Available {
            servers: Vec::new(),
            config_error: None,
        };
        assert_eq!(
            format_mcp_status_in(&snapshot, LocaleId::En),
            "No MCP servers configured."
        );
        let zh_empty = format_mcp_status_in(&snapshot, LocaleId::ZhCn);
        assert_eq!(zh_empty, catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_empty"));
        assert_ne!(zh_empty, format_mcp_status_in(&snapshot, LocaleId::En));
    }

    #[test]
    fn mcp_status_single_mock_server_and_redaction() {
        let snapshot = McpStatusSnapshot::Available {
            servers: vec![McpServerStatusEntry {
                name: "docs".to_string(),
                transport: "http".to_string(),
                status: "error".to_string(),
                tool_count: 1,
                last_error: Some(
                    "connect failed for https://mcp:SECRET-PASS@127.0.0.1:9000/mcp?token=ghp_123456789012345678901234567890123456"
                        .to_string(),
                ),
            }],
            config_error: None,
        };

        let en = format_mcp_status_in(&snapshot, LocaleId::En);
        assert!(en.contains("MCP servers (1):"), "{en}");
        assert!(en.contains("docs (http, error, 1 tool)"), "{en}");
        assert!(en.contains("error:"), "{en}");
        assert!(!en.contains("SECRET-PASS"), "must redact URL userinfo: {en}");
        assert!(
            !en.contains("ghp_123456789012345678901234567890123456"),
            "must redact bearer/token secrets: {en}"
        );

        let zh = format_mcp_status_in(&snapshot, LocaleId::ZhCn);
        assert!(
            zh.contains(&catalog::lookup_args(
                LocaleId::ZhCn,
                "chat.cmd.mcp_header",
                &[("count", "1")]
            )),
            "{zh}"
        );
        let zh_one_tool = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_tools_one");
        assert!(zh.contains(&format!("docs (http, error, {zh_one_tool})")), "{zh}");
        let zh_err_prefix = catalog::lookup_args(LocaleId::ZhCn, "chat.cmd.mcp_server_error", &[("error", "")]);
        assert!(zh.contains(&zh_err_prefix), "{zh}");
        assert!(!zh.contains("SECRET-PASS"), "{zh}");
    }

    #[test]
    fn mcp_status_multiple_servers_sorted_and_concise() {
        let snapshot = McpStatusSnapshot::Available {
            servers: vec![
                McpServerStatusEntry {
                    name: "zeta".to_string(),
                    transport: "stdio".to_string(),
                    status: "disabled".to_string(),
                    tool_count: 0,
                    last_error: None,
                },
                McpServerStatusEntry {
                    name: "alpha".to_string(),
                    transport: "http".to_string(),
                    status: "connected".to_string(),
                    tool_count: 4,
                    last_error: None,
                },
                McpServerStatusEntry {
                    name: "beta".to_string(),
                    transport: "stdio".to_string(),
                    status: "configured".to_string(),
                    tool_count: 0,
                    last_error: None,
                },
            ],
            config_error: None,
        };

        let en = format_mcp_status_in(&snapshot, LocaleId::En);
        let alpha_pos = en.find("alpha (http, connected, 4 tools)").expect("alpha row");
        let beta_pos = en.find("beta (stdio, configured, 0 tools)").expect("beta row");
        let zeta_pos = en.find("zeta (stdio, disabled, 0 tools)").expect("zeta row");
        assert!(alpha_pos < beta_pos && beta_pos < zeta_pos, "must sort by name: {en}");
    }

    #[test]
    fn mcp_status_distinguishes_diagnostics_unavailable_and_config_error_from_empty() {
        let unavailable = McpStatusSnapshot::Unavailable {
            reason: "runtime handle not attached".to_string(),
        };
        let en_unavail = format_mcp_status_in(&unavailable, LocaleId::En);
        assert!(
            en_unavail.contains("MCP diagnostics unavailable: runtime handle not attached"),
            "{en_unavail}"
        );
        assert!(!en_unavail.contains("No MCP servers configured."), "{en_unavail}");

        let zh_empty_msg = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_empty");
        let zh_unavail = format_mcp_status_in(&unavailable, LocaleId::ZhCn);
        assert_eq!(
            zh_unavail,
            catalog::lookup_args(
                LocaleId::ZhCn,
                "chat.cmd.mcp_unavailable",
                &[("reason", "runtime handle not attached")]
            )
        );
        assert!(!zh_unavail.contains(&zh_empty_msg), "{zh_unavail}");

        let cfg_err = McpStatusSnapshot::Available {
            servers: Vec::new(),
            config_error: Some("invalid mcp.json syntax".to_string()),
        };
        let en_err = format_mcp_status_in(&cfg_err, LocaleId::En);
        assert!(
            en_err.contains("MCP configuration error: invalid mcp.json syntax"),
            "{en_err}"
        );
        assert!(!en_err.contains("No MCP servers configured."), "{en_err}");

        let zh_err = format_mcp_status_in(&cfg_err, LocaleId::ZhCn);
        assert_eq!(
            zh_err,
            catalog::lookup_args(
                LocaleId::ZhCn,
                "chat.cmd.mcp_config_error",
                &[("error", "invalid mcp.json syntax")]
            )
        );
        assert!(!zh_err.contains(&zh_empty_msg), "{zh_err}");
    }

    #[test]
    fn snapshot_from_in_memory_mcp_tool_starts_no_servers() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let security = Arc::new(SecurityPolicy::default());

        // Zero configured servers
        let empty_tool = McpTool::new(Arc::clone(&security), McpConfig::default(), tmp.path().to_path_buf());
        let empty_snap = snapshot_from_mcp_tool_in(Some(&empty_tool), LocaleId::En);
        assert_eq!(
            format_mcp_status_in(&empty_snap, LocaleId::En),
            "No MCP servers configured."
        );

        // Fixture server with published in-memory tools (no command/url, zero external process)
        let mut cfg = McpConfig::default();
        cfg.servers.insert(
            "fixture".to_string(),
            McpServerConfig {
                transport: McpTransport::Stdio,
                command: None,
                args: Vec::new(),
                url: None,
                env: std::collections::HashMap::new(),
                startup_timeout_ms: 10_000,
                request_timeout_ms: None,
                tool_name_prefix: "mcp".to_string(),
                allow_tools: Vec::new(),
                deny_tools: Vec::new(),
                working_dir: None,
                headers: std::collections::BTreeMap::new(),
                ca_cert_path: None,
            },
        );
        let mock_tool = McpTool::new(security, cfg, tmp.path().to_path_buf());
        mock_tool
            .test_publish_tools("fixture", &["read_doc", "search_doc"])
            .expect("publish fixture tools");
        let populated = snapshot_from_mcp_tool_in(Some(&mock_tool), LocaleId::En);
        let rendered = format_mcp_status_in(&populated, LocaleId::En);
        assert!(rendered.contains("MCP servers (1):"), "{rendered}");
        assert!(rendered.contains("fixture (stdio, healthy, 2 tools)"), "{rendered}");

        // None handle -> Unavailable
        let missing = snapshot_from_mcp_tool_in(None, LocaleId::En);
        assert!(
            format_mcp_status_in(&missing, LocaleId::En).contains("MCP diagnostics unavailable:"),
            "{missing:?}"
        );
    }
}
