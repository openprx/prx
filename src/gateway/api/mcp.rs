use super::AppState;
use axum::{Json, extract::State};
use serde::Serialize;

#[derive(Serialize)]
struct McpToolInfo {
    name: String,
    description: String,
    title: Option<String>,
    annotations: Option<serde_json::Value>,
    has_output_schema: bool,
}

#[derive(Serialize)]
struct McpServerInfo {
    name: String,
    url: String,
    status: String,
    tools: Vec<McpToolInfo>,
    last_error: Option<String>,
    last_refresh_at: Option<String>,
    /// In-memory usage counters since the process started; absent until the
    /// server's first connection. Payload-free: ids, names, counts, durations.
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<serde_json::Value>,
}

#[derive(Serialize)]
pub(super) struct McpServersResponse {
    servers: Vec<McpServerInfo>,
    config_error: Option<String>,
}

pub async fn get_mcp_servers(State(state): State<AppState>) -> Json<McpServersResponse> {
    let config = state.config.load_full();
    let mcp = &config.mcp;

    // Collect runtime-discovered tools if available.
    let runtime = state.pin_turn_state();
    let discovered = runtime
        .mcp_tool()
        .map(|t| t.list_discovered_tools())
        .unwrap_or_default();
    let runtime_info = runtime
        .mcp_tool()
        .map(|tool| {
            tool.server_runtime_info()
                .into_iter()
                .map(|server| (server.name.clone(), server))
                .collect::<std::collections::HashMap<_, _>>()
        })
        .unwrap_or_default();

    let mut servers = Vec::new();
    for (name, server_config) in &mcp.servers {
        // `mcp.servers.<name>.url` is a URL-userinfo path of the secret
        // registry: shown without `user:password@`, like every other
        // configuration read surface.
        let url = server_config.url.as_ref().map_or_else(
            || server_config.command.clone().unwrap_or_else(|| "stdio".to_string()),
            |url| crate::security::redaction::redact_url_value(url).into_owned(),
        );

        let info = runtime_info.get(name);
        let status = info.map_or("configured", |info| info.status.as_str());

        let tools: Vec<McpToolInfo> = discovered
            .get(name)
            .map(|entries| {
                entries
                    .iter()
                    .map(|(tool_name, desc)| {
                        let detail = info.and_then(|info| info.tool_details.iter().find(|d| &d.name == tool_name));
                        McpToolInfo {
                            name: tool_name.clone(),
                            description: desc.clone().unwrap_or_default(),
                            title: detail.and_then(|d| d.title.clone()),
                            annotations: detail.and_then(|d| d.annotations.clone()),
                            has_output_schema: detail.is_some_and(|d| d.has_output_schema),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        servers.push(McpServerInfo {
            name: name.clone(),
            url,
            status: status.to_string(),
            tools,
            // A discovery error can quote the server URL.
            last_error: info.and_then(|info| {
                info.last_error
                    .as_deref()
                    .map(|error| crate::security::redaction::redact_url_components(error).into_owned())
            }),
            last_refresh_at: info.and_then(|info| info.last_refresh_at.clone()),
            usage: crate::tools::mcp::McpTool::server_usage(name),
        });
    }

    servers.sort_by(|a, b| a.name.cmp(&b.name));

    let config_error = runtime
        .mcp_tool()
        .and_then(|tool| tool.config_error())
        .map(|error| crate::security::redaction::redact_url_components(&error).into_owned());
    Json(McpServersResponse { servers, config_error })
}
