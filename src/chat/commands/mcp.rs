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
        initialized: bool,
        last_refresh_at: Option<String>,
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

/// Convert a read-only [`crate::tools::mcp::McpRuntimeSnapshot`] into a
/// sanitized [`McpStatusSnapshot`].
#[must_use]
pub fn snapshot_from_runtime_snapshot(snap: crate::tools::mcp::McpRuntimeSnapshot) -> McpStatusSnapshot {
    let servers = snap
        .servers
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

    let config_error = snap
        .config_error
        .map(|err| sanitize_mcp_text(&err))
        .filter(|err| !err.is_empty());

    let last_refresh_at = snap
        .last_refresh_at
        .map(|ts| sanitize_mcp_text(&ts))
        .filter(|ts| !ts.is_empty());

    McpStatusSnapshot::Available {
        servers,
        config_error,
        initialized: snap.initialized,
        last_refresh_at,
    }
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

    snapshot_from_runtime_snapshot(mcp.runtime_snapshot())
}

/// Capture a read-only MCP snapshot from a tool registry slice (used during
/// active provider turns, child-session focus, and `commands::dispatch`).
#[must_use]
pub fn snapshot_from_tools_registry_in(tools_registry: &[Box<dyn Tool>], locale: LocaleId) -> McpStatusSnapshot {
    let Some(mcp_tool) = tools_registry.iter().find(|tool| tool.name() == "mcp_call") else {
        return McpStatusSnapshot::Unavailable {
            reason: catalog::lookup(locale, "chat.cmd.mcp_runtime_unavailable"),
        };
    };

    if let Some(runtime_snap) = mcp_tool.mcp_runtime_snapshot() {
        return snapshot_from_runtime_snapshot(runtime_snap);
    }

    let availability = mcp_tool.availability();
    let reason = sanitize_mcp_text(&availability.reason);
    if reason == "no MCP servers are configured" {
        return McpStatusSnapshot::Available {
            servers: Vec::new(),
            config_error: None,
            initialized: false,
            last_refresh_at: None,
        };
    }
    if reason.contains("configuration is invalid") {
        return McpStatusSnapshot::Available {
            servers: Vec::new(),
            config_error: Some(reason),
            initialized: false,
            last_refresh_at: None,
        };
    }

    McpStatusSnapshot::Unavailable {
        reason: if reason.is_empty() {
            catalog::lookup(locale, "chat.cmd.mcp_runtime_unavailable")
        } else {
            reason
        },
    }
}

/// Read-only `/mcp` fallback when dispatched without a direct `McpTool` handle
/// (for example in active turns, child-focus, or `commands::dispatch` fixtures).
#[must_use]
pub fn format_mcp_from_tools_registry(tools_registry: &[Box<dyn Tool>]) -> String {
    format_mcp_from_tools_registry_in(tools_registry, crate::i18n::active_locale())
}

#[must_use]
pub fn format_mcp_from_tools_registry_in(tools_registry: &[Box<dyn Tool>], locale: LocaleId) -> String {
    let snapshot = snapshot_from_tools_registry_in(tools_registry, locale);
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
        McpStatusSnapshot::Available {
            servers,
            config_error,
            initialized,
            last_refresh_at,
        } => {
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

            let clean_refresh_at = last_refresh_at
                .as_deref()
                .map(sanitize_mcp_text)
                .filter(|ts| !ts.is_empty());
            let cache_line = clean_refresh_at.map_or_else(
                || {
                    if *initialized {
                        catalog::lookup(locale, "chat.cmd.mcp_cache_ready")
                    } else {
                        catalog::lookup(locale, "chat.cmd.mcp_cache_unprobed")
                    }
                },
                |ts| catalog::lookup_args(locale, "chat.cmd.mcp_cache_updated", &[("updated_at", &ts)]),
            );
            lines.push(format!("  {cache_line}"));

            for server in sorted {
                let clean_name = sanitize_mcp_text(&server.name);
                let clean_transport = sanitize_mcp_text(&server.transport);
                let raw_status = sanitize_mcp_text(&server.status);
                let status_label = match raw_status.as_str() {
                    "healthy" => catalog::lookup(locale, "chat.cmd.mcp_status_healthy"),
                    "configured" => catalog::lookup(locale, "chat.cmd.mcp_status_configured"),
                    "discovering" | "loading" | "pending" => catalog::lookup(locale, "chat.cmd.mcp_status_discovering"),
                    "unavailable" => catalog::lookup(locale, "chat.cmd.mcp_status_unavailable"),
                    "error" => catalog::lookup(locale, "chat.cmd.mcp_status_error"),
                    _ => raw_status.clone(),
                };
                let tools_label = if matches!(
                    raw_status.as_str(),
                    "configured" | "discovering" | "loading" | "pending"
                ) && server.tool_count == 0
                {
                    catalog::lookup(locale, "chat.cmd.mcp_tools_unprobed")
                } else if server.tool_count == 1 {
                    catalog::lookup(locale, "chat.cmd.mcp_tools_one")
                } else {
                    let count_str = server.tool_count.to_string();
                    catalog::lookup_args(locale, "chat.cmd.mcp_tools_other", &[("count", &count_str)])
                };
                lines.push(format!(
                    "  {clean_name} ({clean_transport}, {status_label}, {tools_label})"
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

/// Format a concise single-line read-only MCP status summary for `/status`.
#[must_use]
pub fn format_mcp_inline_summary_in(snapshot: &McpStatusSnapshot, locale: LocaleId) -> String {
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
        McpStatusSnapshot::Available {
            servers, config_error, ..
        } => {
            let clean_err = config_error
                .as_deref()
                .map(sanitize_mcp_text)
                .filter(|err| !err.is_empty());
            if servers.is_empty() {
                return clean_err.map_or_else(
                    || format!("0 configured ({})", catalog::lookup(locale, "chat.cmd.mcp_empty")),
                    |error| {
                        format!(
                            "0 configured ({})",
                            catalog::lookup_args(locale, "chat.cmd.mcp_config_error", &[("error", &error)])
                        )
                    },
                );
            }
            let mut sorted: Vec<&McpServerStatusEntry> = servers.iter().collect();
            sorted.sort_by(|left, right| left.name.cmp(&right.name));
            let healthy = sorted.iter().filter(|s| s.status == "healthy").count();
            let errored = sorted
                .iter()
                .filter(|s| matches!(s.status.as_str(), "error" | "unavailable"))
                .count();
            let total_tools: usize = sorted.iter().map(|s| s.tool_count).sum();
            let names = sorted
                .iter()
                .map(|s| sanitize_mcp_text(&s.name))
                .collect::<Vec<_>>()
                .join(", ");
            let base = format!(
                "{} configured ({healthy} healthy, {errored} error/unavailable; {total_tools} tools) [{names}]",
                sorted.len()
            );
            match clean_err {
                Some(error) => format!("{base} | {error}"),
                None => base,
            }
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
            initialized: false,
            last_refresh_at: None,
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
            initialized: true,
            last_refresh_at: Some("2026-12-08T09:00:00Z".to_string()),
        };

        let en = format_mcp_status_in(&snapshot, LocaleId::En);
        assert!(en.contains("MCP servers (1):"), "{en}");
        assert!(
            en.contains("cache: read-only snapshot, last updated 2026-12-08T09:00:00Z"),
            "{en}"
        );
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
        assert!(
            zh.contains(&catalog::lookup_args(
                LocaleId::ZhCn,
                "chat.cmd.mcp_cache_updated",
                &[("updated_at", "2026-12-08T09:00:00Z")]
            )),
            "{zh}"
        );
        let zh_error_status = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_status_error");
        let zh_one_tool = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_tools_one");
        assert!(
            zh.contains(&format!("docs (http, {zh_error_status}, {zh_one_tool})")),
            "{zh}"
        );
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
            initialized: false,
            last_refresh_at: None,
        };

        let en = format_mcp_status_in(&snapshot, LocaleId::En);
        assert!(
            en.contains("  cache: read-only snapshot, discovery not run yet"),
            "{en}"
        );
        let alpha_pos = en.find("alpha (http, connected, 4 tools)").expect("alpha row");
        let beta_pos = en
            .find("beta (stdio, not discovered, tools unprobed)")
            .expect("beta row");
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
            initialized: false,
            last_refresh_at: None,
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
    fn mcp_status_localizes_all_known_states_and_retains_config_error_with_servers() {
        let snapshot = McpStatusSnapshot::Available {
            servers: vec![
                McpServerStatusEntry {
                    name: "s1-unprobed".to_string(),
                    transport: "stdio".to_string(),
                    status: "configured".to_string(),
                    tool_count: 0,
                    last_error: None,
                },
                McpServerStatusEntry {
                    name: "s2-healthy-zero".to_string(),
                    transport: "http".to_string(),
                    status: "healthy".to_string(),
                    tool_count: 0,
                    last_error: None,
                },
                McpServerStatusEntry {
                    name: "s3-healthy-many".to_string(),
                    transport: "stdio".to_string(),
                    status: "healthy".to_string(),
                    tool_count: 3,
                    last_error: None,
                },
                McpServerStatusEntry {
                    name: "s4-discovering".to_string(),
                    transport: "http".to_string(),
                    status: "discovering".to_string(),
                    tool_count: 0,
                    last_error: None,
                },
                McpServerStatusEntry {
                    name: "s5-unavailable".to_string(),
                    transport: "stdio".to_string(),
                    status: "unavailable".to_string(),
                    tool_count: 0,
                    last_error: None,
                },
                McpServerStatusEntry {
                    name: "s6-error".to_string(),
                    transport: "http".to_string(),
                    status: "error".to_string(),
                    tool_count: 0,
                    last_error: Some("handshake refused".to_string()),
                },
            ],
            config_error: Some("overlay mcp.json parse failed; keeping prior config".to_string()),
            initialized: true,
            last_refresh_at: None,
        };

        let en = format_mcp_status_in(&snapshot, LocaleId::En);
        assert!(
            en.contains("MCP configuration error: overlay mcp.json parse failed; keeping prior config"),
            "must retain config_error alongside cached servers: {en}"
        );
        assert!(en.contains("MCP servers (6):"), "{en}");
        assert!(en.contains("  cache: read-only snapshot\n"), "{en}");
        assert!(
            en.contains("  s1-unprobed (stdio, not discovered, tools unprobed)"),
            "{en}"
        );
        assert!(en.contains("  s2-healthy-zero (http, healthy, 0 tools)"), "{en}");
        assert!(en.contains("  s3-healthy-many (stdio, healthy, 3 tools)"), "{en}");
        assert!(
            en.contains("  s4-discovering (http, discovering, tools unprobed)"),
            "{en}"
        );
        assert!(en.contains("  s5-unavailable (stdio, unavailable, 0 tools)"), "{en}");
        assert!(en.contains("  s6-error (http, error, 0 tools)"), "{en}");
        assert!(en.contains("    error: handshake refused"), "{en}");

        let zh = format_mcp_status_in(&snapshot, LocaleId::ZhCn);
        let zh_cfg_err = catalog::lookup_args(
            LocaleId::ZhCn,
            "chat.cmd.mcp_config_error",
            &[("error", "overlay mcp.json parse failed; keeping prior config")],
        );
        let zh_header = catalog::lookup_args(LocaleId::ZhCn, "chat.cmd.mcp_header", &[("count", "6")]);
        let zh_cache_ready = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_cache_ready");
        let zh_configured = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_status_configured");
        let zh_healthy = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_status_healthy");
        let zh_discovering = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_status_discovering");
        let zh_unavailable = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_status_unavailable");
        let zh_error = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_status_error");
        let zh_unprobed = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_tools_unprobed");
        let zh_zero_tools = catalog::lookup_args(LocaleId::ZhCn, "chat.cmd.mcp_tools_other", &[("count", "0")]);
        let zh_three_tools = catalog::lookup_args(LocaleId::ZhCn, "chat.cmd.mcp_tools_other", &[("count", "3")]);
        let zh_srv_err = catalog::lookup_args(
            LocaleId::ZhCn,
            "chat.cmd.mcp_server_error",
            &[("error", "handshake refused")],
        );
        assert_ne!(zh_configured, "not discovered");
        assert_ne!(zh_healthy, "healthy");
        assert_ne!(zh_discovering, "discovering");
        assert_ne!(zh_unavailable, "unavailable");
        assert_ne!(zh_error, "error");
        assert_ne!(zh_unprobed, "tools unprobed");
        assert!(zh.contains(&zh_cfg_err), "{zh}");
        assert!(zh.contains(&zh_header), "{zh}");
        assert!(zh.contains(&format!("  {zh_cache_ready}\n")), "{zh}");
        assert!(
            zh.contains(&format!("  s1-unprobed (stdio, {zh_configured}, {zh_unprobed})")),
            "{zh}"
        );
        assert!(
            zh.contains(&format!("  s2-healthy-zero (http, {zh_healthy}, {zh_zero_tools})")),
            "{zh}"
        );
        assert!(
            zh.contains(&format!("  s3-healthy-many (stdio, {zh_healthy}, {zh_three_tools})")),
            "{zh}"
        );
        assert!(
            zh.contains(&format!("  s4-discovering (http, {zh_discovering}, {zh_unprobed})")),
            "{zh}"
        );
        assert!(
            zh.contains(&format!("  s5-unavailable (stdio, {zh_unavailable}, {zh_zero_tools})")),
            "{zh}"
        );
        assert!(
            zh.contains(&format!("  s6-error (http, {zh_error}, {zh_zero_tools})")),
            "{zh}"
        );
        assert!(zh.contains(&format!("    {zh_srv_err}")), "{zh}");
    }

    #[test]
    fn snapshot_from_in_memory_mcp_tool_and_tools_registry_tracks_discovery_transition() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let security = Arc::new(SecurityPolicy::default());

        // Zero configured servers
        let empty_tool = McpTool::new(Arc::clone(&security), McpConfig::default(), tmp.path().to_path_buf());
        let empty_snap = snapshot_from_mcp_tool_in(Some(&empty_tool), LocaleId::En);
        assert_eq!(
            format_mcp_status_in(&empty_snap, LocaleId::En),
            "No MCP servers configured."
        );

        // Fixture server before and after in-memory discovery publication (A08, A12)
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

        let pre_discovery = snapshot_from_mcp_tool_in(Some(&mock_tool), LocaleId::En);
        let pre_rendered = format_mcp_status_in(&pre_discovery, LocaleId::En);
        assert!(
            pre_rendered.contains("cache: read-only snapshot, discovery not run yet"),
            "{pre_rendered}"
        );
        assert!(
            pre_rendered.contains("fixture (stdio, not discovered, tools unprobed)"),
            "{pre_rendered}"
        );

        mock_tool
            .test_publish_tools("fixture", &["read_doc", "search_doc"])
            .expect("publish fixture tools");
        let populated = snapshot_from_mcp_tool_in(Some(&mock_tool), LocaleId::En);
        let rendered = format_mcp_status_in(&populated, LocaleId::En);
        assert!(rendered.contains("MCP servers (1):"), "{rendered}");
        assert!(rendered.contains("  cache: read-only snapshot\n"), "{rendered}");
        assert!(rendered.contains("fixture (stdio, healthy, 2 tools)"), "{rendered}");

        // Tools registry path must render the exact same server rows, NOT "MCP diagnostics unavailable"
        let registry: Vec<Box<dyn Tool>> = vec![Box::new(mock_tool)];
        let from_registry_en = format_mcp_from_tools_registry_in(&registry, LocaleId::En);
        assert_eq!(from_registry_en, rendered);
        assert!(
            !from_registry_en.contains("MCP diagnostics unavailable"),
            "populated McpTool in tools_registry must not fall back to Unavailable: {from_registry_en}"
        );
        let from_registry_zh = format_mcp_from_tools_registry_in(&registry, LocaleId::ZhCn);
        let zh_healthy = catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_status_healthy");
        let zh_two_tools = catalog::lookup_args(LocaleId::ZhCn, "chat.cmd.mcp_tools_other", &[("count", "2")]);
        assert!(
            from_registry_zh.contains(&format!("fixture (stdio, {zh_healthy}, {zh_two_tools})")),
            "{from_registry_zh}"
        );

        // None handle -> Unavailable
        let missing = snapshot_from_mcp_tool_in(None, LocaleId::En);
        assert!(
            format_mcp_status_in(&missing, LocaleId::En).contains("MCP diagnostics unavailable:"),
            "{missing:?}"
        );
    }

    #[test]
    fn format_mcp_from_tools_registry_forwards_through_arc_delegating_and_proxy_wrappers() {
        use crate::tools::mcp::{McpRuntimeSnapshot, McpServerRuntimeInfo};
        use crate::tools::traits::ToolResult;

        struct StubMcpSnapshotTool;

        #[async_trait::async_trait]
        impl Tool for StubMcpSnapshotTool {
            fn name(&self) -> &str {
                "mcp_call"
            }

            fn description(&self) -> &str {
                "stub mcp_call"
            }

            fn parameters_schema(&self) -> serde_json::Value {
                serde_json::json!({ "type": "object" })
            }

            async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolResult> {
                Ok(ToolResult {
                    success: true,
                    output: String::new(),
                    error: None,
                })
            }

            fn availability(&self) -> crate::capability::CapabilityAvailability {
                crate::capability::CapabilityAvailability::ready("2 MCP server(s) discovered successfully")
            }

            fn mcp_runtime_snapshot(&self) -> Option<McpRuntimeSnapshot> {
                Some(McpRuntimeSnapshot {
                    servers: vec![
                        McpServerRuntimeInfo {
                            name: "qa-echo".to_string(),
                            transport: "stdio".to_string(),
                            status: "healthy".to_string(),
                            tool_count: 1,
                            tools: vec!["mcp__qa_echo__ping".to_string()],
                            tool_details: Vec::new(),
                            last_error: None,
                            last_refresh_at: None,
                            resource_count: None,
                        },
                        McpServerRuntimeInfo {
                            name: "qa-empty".to_string(),
                            transport: "http".to_string(),
                            status: "healthy".to_string(),
                            tool_count: 0,
                            tools: Vec::new(),
                            tool_details: Vec::new(),
                            last_error: None,
                            last_refresh_at: None,
                            resource_count: None,
                        },
                    ],
                    config_error: None,
                    initialized: true,
                    last_refresh_at: None,
                })
            }
        }

        let arc_tool: Arc<dyn Tool> = Arc::new(StubMcpSnapshotTool);
        let arc_registry: Vec<Box<dyn Tool>> = vec![crate::tools::ArcDelegatingTool::boxed(arc_tool)];
        let rendered_arc = format_mcp_from_tools_registry_in(&arc_registry, LocaleId::En);
        assert!(rendered_arc.contains("MCP servers (2):"), "{rendered_arc}");
        assert!(
            rendered_arc.contains("qa-echo (stdio, healthy, 1 tool)"),
            "{rendered_arc}"
        );
        assert!(
            rendered_arc.contains("qa-empty (http, healthy, 0 tools)"),
            "{rendered_arc}"
        );
        assert!(
            !rendered_arc.contains("MCP diagnostics unavailable"),
            "ArcDelegatingTool must forward mcp_runtime_snapshot: {rendered_arc}"
        );

        let proxied_registry = crate::tools::sessions_spawn::resolve_tools_for_agent(
            Arc::new(arc_registry),
            "worker",
            crate::tools::sessions_spawn::MemoryScope::Shared,
            None,
            &[],
        );
        let rendered_proxy = format_mcp_from_tools_registry_in(&proxied_registry, LocaleId::En);
        assert_eq!(rendered_proxy, rendered_arc);
    }
}
