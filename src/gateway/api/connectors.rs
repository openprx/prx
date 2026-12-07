//! Guided App & OAuth Connectors API (`/api/connectors`).
//!
//! Exposes a curated catalog of 14 popular app/developer connectors (Composio
//! OAuth Hub plus 13 MCP connectors) alongside any user-configured custom MCP
//! servers:
//!
//! - `GET /api/connectors`: returns the current config revision, Composio
//!   summary, and full connector list merged with live MCP runtime status and
//!   discovered tool counts. Secret values (`api_key`, `env.*`, `headers.*`)
//!   are NEVER returned — only boolean presence in `secrets_set`.
//! - `PUT /api/connectors/{id}`: validates and atomically commits a connector
//!   configuration via [`manage::commit_as_owner`], encrypting secrets at rest
//!   as `enc2:` in `integrations.toml`, rejecting `REDACTION_MASK` (`"***"`),
//!   and preserving existing stored secrets when omitted or empty. Requires
//!   `If-Match: <revision>`.
//! - `DELETE /api/connectors/{id}`: removes an MCP connector or clears the
//!   Composio API key through [`manage::commit_as_owner`]. Requires
//!   `If-Match: <revision>`.
//! - `POST /api/connectors/composio/accounts`: live read-only probe of
//!   Composio v3 connected OAuth accounts using the stored encrypted API key.

use super::AppState;
use super::capabilities::confirms_high_risk;
use super::manage::{self, Write, WriteQuery};
use crate::config::files::ConfigRevisionConflict;
use crate::config::manage::{ConfigTransactionError, ConfigTransactions, ManageError, ManagedChange};
use crate::config::secret_paths::REDACTION_MASK;
use crate::config::{ComposioConfig, Config, McpServerConfig, McpTransport};
use crate::security::redaction::{redact_secrets, redact_url_components, redact_url_value};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const MAX_CONNECTOR_ID_LEN: usize = 64;
const COMPOSIO_PROBE_TIMEOUT_SECS: u64 = 8;
const COMPOSIO_PROBE_CONNECT_TIMEOUT_SECS: u64 = 5;
const MAX_ERROR_MESSAGE_CHARS: usize = 240;

#[cfg(not(test))]
const fn composio_api_origin() -> &'static str {
    "https://backend.composio.dev"
}

#[cfg(test)]
const fn composio_api_origin() -> &'static str {
    "https://127.0.0.1:9"
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/connectors", get(get_connectors))
        .route("/connectors/composio/accounts", post(post_composio_accounts))
        .route("/connectors/{id}", put(put_connector).delete(delete_connector))
}

// ── Static curated catalog ───────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum CatalogTransport {
    Composio,
    Stdio,
    Http,
}

impl CatalogTransport {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Composio => "composio",
            Self::Stdio => "stdio",
            Self::Http => "http",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldTarget {
    ComposioKey,
    ComposioEntity,
    Env,
    Header,
    Url,
    Arg,
}

impl FieldTarget {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ComposioKey => "composio_key",
            Self::ComposioEntity => "composio_entity",
            Self::Env => "env",
            Self::Header => "header",
            Self::Url => "url",
            Self::Arg => "arg",
        }
    }
}

struct CatalogFieldDef {
    key: &'static str,
    label: &'static str,
    field_type: &'static str,
    target: FieldTarget,
    required: bool,
    secret: bool,
    placeholder: Option<&'static str>,
    default_value: Option<&'static str>,
}

struct CatalogConnectorDef {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    category: &'static str,
    transport: CatalogTransport,
    oauth_supported: bool,
    command: Option<&'static str>,
    base_args: &'static [&'static str],
    default_url: Option<&'static str>,
    fields: &'static [CatalogFieldDef],
}

const COMPOSIO_FIELDS: &[CatalogFieldDef] = &[
    CatalogFieldDef {
        key: "api_key",
        label: "Composio API Key",
        field_type: "password",
        target: FieldTarget::ComposioKey,
        required: true,
        secret: true,
        placeholder: Some("ak_..."),
        default_value: None,
    },
    CatalogFieldDef {
        key: "entity_id",
        label: "Entity ID",
        field_type: "text",
        target: FieldTarget::ComposioEntity,
        required: false,
        secret: false,
        placeholder: Some("default"),
        default_value: Some("default"),
    },
];

const GITHUB_FIELDS: &[CatalogFieldDef] = &[CatalogFieldDef {
    key: "GITHUB_PERSONAL_ACCESS_TOKEN",
    label: "GitHub Personal Access Token",
    field_type: "password",
    target: FieldTarget::Env,
    required: true,
    secret: true,
    placeholder: Some("ghp_..."),
    default_value: None,
}];

const SLACK_FIELDS: &[CatalogFieldDef] = &[
    CatalogFieldDef {
        key: "SLACK_BOT_TOKEN",
        label: "Slack Bot Token",
        field_type: "password",
        target: FieldTarget::Env,
        required: true,
        secret: true,
        placeholder: Some("xoxb-..."),
        default_value: None,
    },
    CatalogFieldDef {
        key: "SLACK_TEAM_ID",
        label: "Slack Team ID",
        field_type: "text",
        target: FieldTarget::Env,
        required: false,
        secret: false,
        placeholder: Some("T01234567"),
        default_value: None,
    },
];

const NOTION_FIELDS: &[CatalogFieldDef] = &[CatalogFieldDef {
    key: "NOTION_TOKEN",
    label: "Notion Integration Token",
    field_type: "password",
    target: FieldTarget::Env,
    required: true,
    secret: true,
    placeholder: Some("ntn_..."),
    default_value: None,
}];

const LINEAR_FIELDS: &[CatalogFieldDef] = &[
    CatalogFieldDef {
        key: "url",
        label: "MCP Endpoint URL",
        field_type: "url",
        target: FieldTarget::Url,
        required: true,
        secret: false,
        placeholder: Some("https://mcp.linear.app/mcp"),
        default_value: Some("https://mcp.linear.app/mcp"),
    },
    CatalogFieldDef {
        key: "Authorization",
        label: "Authorization Header",
        field_type: "password",
        target: FieldTarget::Header,
        required: false,
        secret: true,
        placeholder: Some("Bearer lin_api_..."),
        default_value: None,
    },
];

const GOOGLE_WORKSPACE_FIELDS: &[CatalogFieldDef] = &[
    CatalogFieldDef {
        key: "url",
        label: "MCP Endpoint URL",
        field_type: "url",
        target: FieldTarget::Url,
        required: true,
        secret: false,
        placeholder: Some("https://..."),
        default_value: None,
    },
    CatalogFieldDef {
        key: "Authorization",
        label: "Authorization Header",
        field_type: "password",
        target: FieldTarget::Header,
        required: false,
        secret: true,
        placeholder: Some("Bearer ..."),
        default_value: None,
    },
];

const JIRA_FIELDS: &[CatalogFieldDef] = &[
    CatalogFieldDef {
        key: "url",
        label: "MCP Endpoint URL",
        field_type: "url",
        target: FieldTarget::Url,
        required: true,
        secret: false,
        placeholder: Some("https://mcp.atlassian.com/v1/sse"),
        default_value: None,
    },
    CatalogFieldDef {
        key: "Authorization",
        label: "Authorization Header",
        field_type: "password",
        target: FieldTarget::Header,
        required: false,
        secret: true,
        placeholder: Some("Bearer ..."),
        default_value: None,
    },
];

const FIGMA_FIELDS: &[CatalogFieldDef] = &[CatalogFieldDef {
    key: "FIGMA_API_KEY",
    label: "Figma API Key",
    field_type: "password",
    target: FieldTarget::Env,
    required: true,
    secret: true,
    placeholder: Some("figd_..."),
    default_value: None,
}];

const STRIPE_FIELDS: &[CatalogFieldDef] = &[CatalogFieldDef {
    key: "STRIPE_SECRET_KEY",
    label: "Stripe Secret Key",
    field_type: "password",
    target: FieldTarget::Env,
    required: true,
    secret: true,
    placeholder: Some("rk_live_..."),
    default_value: None,
}];

const SENTRY_FIELDS: &[CatalogFieldDef] = &[
    CatalogFieldDef {
        key: "url",
        label: "MCP Endpoint URL",
        field_type: "url",
        target: FieldTarget::Url,
        required: true,
        secret: false,
        placeholder: Some("https://mcp.sentry.dev/mcp"),
        default_value: Some("https://mcp.sentry.dev/mcp"),
    },
    CatalogFieldDef {
        key: "Authorization",
        label: "Authorization Header",
        field_type: "password",
        target: FieldTarget::Header,
        required: false,
        secret: true,
        placeholder: Some("Bearer ..."),
        default_value: None,
    },
];

const POSTGRES_FIELDS: &[CatalogFieldDef] = &[CatalogFieldDef {
    key: "POSTGRES_URL",
    label: "PostgreSQL Connection URL",
    field_type: "password",
    target: FieldTarget::Env,
    required: true,
    secret: true,
    placeholder: Some("postgresql://user:pass@localhost:5432/db"),
    default_value: None,
}];

const SQLITE_FIELDS: &[CatalogFieldDef] = &[CatalogFieldDef {
    key: "db_path",
    label: "SQLite Database Path",
    field_type: "text",
    target: FieldTarget::Arg,
    required: true,
    secret: false,
    placeholder: Some("/path/to/database.db"),
    default_value: None,
}];

const FILESYSTEM_FIELDS: &[CatalogFieldDef] = &[CatalogFieldDef {
    key: "root_path",
    label: "Root Directory Path",
    field_type: "text",
    target: FieldTarget::Arg,
    required: true,
    secret: false,
    placeholder: Some("/path/to/workspace"),
    default_value: None,
}];

const BRAVE_SEARCH_FIELDS: &[CatalogFieldDef] = &[CatalogFieldDef {
    key: "BRAVE_API_KEY",
    label: "Brave Search API Key",
    field_type: "password",
    target: FieldTarget::Env,
    required: true,
    secret: true,
    placeholder: Some("BSA..."),
    default_value: None,
}];

const CONNECTOR_CATALOG: &[CatalogConnectorDef] = &[
    CatalogConnectorDef {
        id: "composio",
        name: "Composio OAuth Hub (250+ Apps)",
        description: "Managed OAuth hub connecting Gmail, Calendar, GitHub, Slack, Notion, and 250+ apps.",
        category: "oauth_hub",
        transport: CatalogTransport::Composio,
        oauth_supported: true,
        command: None,
        base_args: &[],
        default_url: None,
        fields: COMPOSIO_FIELDS,
    },
    CatalogConnectorDef {
        id: "github",
        name: "GitHub",
        description: "Manage repositories, issues, pull requests, and code search via MCP.",
        category: "dev",
        transport: CatalogTransport::Stdio,
        oauth_supported: false,
        command: Some("npx"),
        base_args: &["-y", "@modelcontextprotocol/server-github"],
        default_url: None,
        fields: GITHUB_FIELDS,
    },
    CatalogConnectorDef {
        id: "slack",
        name: "Slack",
        description: "Read channels, post messages, and search workspace threads via MCP.",
        category: "communication",
        transport: CatalogTransport::Stdio,
        oauth_supported: false,
        command: Some("npx"),
        base_args: &["-y", "@modelcontextprotocol/server-slack"],
        default_url: None,
        fields: SLACK_FIELDS,
    },
    CatalogConnectorDef {
        id: "notion",
        name: "Notion",
        description: "Search, read, and update Notion pages and databases via MCP.",
        category: "productivity",
        transport: CatalogTransport::Stdio,
        oauth_supported: false,
        command: Some("npx"),
        base_args: &["-y", "@notionhq/notion-mcp-server"],
        default_url: None,
        fields: NOTION_FIELDS,
    },
    CatalogConnectorDef {
        id: "linear",
        name: "Linear",
        description: "Track issues, projects, and cycles through Linear's hosted MCP server.",
        category: "dev",
        transport: CatalogTransport::Http,
        oauth_supported: true,
        command: None,
        base_args: &[],
        default_url: Some("https://mcp.linear.app/mcp"),
        fields: LINEAR_FIELDS,
    },
    CatalogConnectorDef {
        id: "google-workspace",
        name: "Google Workspace (Gmail / Drive / Calendar)",
        description: "Connect Gmail, Google Drive, and Calendar through a hosted MCP endpoint.",
        category: "productivity",
        transport: CatalogTransport::Http,
        oauth_supported: true,
        command: None,
        base_args: &[],
        default_url: None,
        fields: GOOGLE_WORKSPACE_FIELDS,
    },
    CatalogConnectorDef {
        id: "jira",
        name: "Jira / Confluence",
        description: "Query Jira issues and Confluence pages through an Atlassian MCP endpoint.",
        category: "productivity",
        transport: CatalogTransport::Http,
        oauth_supported: true,
        command: None,
        base_args: &[],
        default_url: None,
        fields: JIRA_FIELDS,
    },
    CatalogConnectorDef {
        id: "figma",
        name: "Figma",
        description: "Inspect Figma files, components, and design tokens via MCP.",
        category: "productivity",
        transport: CatalogTransport::Stdio,
        oauth_supported: false,
        command: Some("npx"),
        base_args: &["-y", "figma-developer-mcp"],
        default_url: None,
        fields: FIGMA_FIELDS,
    },
    CatalogConnectorDef {
        id: "stripe",
        name: "Stripe",
        description: "Inspect customers, invoices, subscriptions, and payments via Stripe MCP.",
        category: "data",
        transport: CatalogTransport::Stdio,
        oauth_supported: false,
        command: Some("npx"),
        base_args: &["-y", "@stripe/mcp"],
        default_url: None,
        fields: STRIPE_FIELDS,
    },
    CatalogConnectorDef {
        id: "sentry",
        name: "Sentry",
        description: "Inspect issues, traces, and releases through Sentry's hosted MCP server.",
        category: "dev",
        transport: CatalogTransport::Http,
        oauth_supported: true,
        command: None,
        base_args: &[],
        default_url: Some("https://mcp.sentry.dev/mcp"),
        fields: SENTRY_FIELDS,
    },
    CatalogConnectorDef {
        id: "postgres",
        name: "PostgreSQL",
        description: "Inspect schemas and run queries against a PostgreSQL database via MCP.",
        category: "data",
        transport: CatalogTransport::Stdio,
        oauth_supported: false,
        command: Some("npx"),
        base_args: &["-y", "@modelcontextprotocol/server-postgres"],
        default_url: None,
        fields: POSTGRES_FIELDS,
    },
    CatalogConnectorDef {
        id: "sqlite",
        name: "SQLite",
        description: "Query and inspect a local SQLite database via MCP.",
        category: "data",
        transport: CatalogTransport::Stdio,
        oauth_supported: false,
        command: Some("npx"),
        base_args: &["-y", "mcp-sqlite"],
        default_url: None,
        fields: SQLITE_FIELDS,
    },
    CatalogConnectorDef {
        id: "filesystem",
        name: "Local Filesystem",
        description: "Expose a scoped local directory to MCP tools.",
        category: "productivity",
        transport: CatalogTransport::Stdio,
        oauth_supported: false,
        command: Some("npx"),
        base_args: &["-y", "@modelcontextprotocol/server-filesystem"],
        default_url: None,
        fields: FILESYSTEM_FIELDS,
    },
    CatalogConnectorDef {
        id: "brave-search",
        name: "Brave Search",
        description: "Search the web and local results via the Brave Search MCP server.",
        category: "data",
        transport: CatalogTransport::Stdio,
        oauth_supported: false,
        command: Some("npx"),
        base_args: &["-y", "@modelcontextprotocol/server-brave-search"],
        default_url: None,
        fields: BRAVE_SEARCH_FIELDS,
    },
];

fn find_catalog(id: &str) -> Option<&'static CatalogConnectorDef> {
    CONNECTOR_CATALOG.iter().find(|entry| entry.id == id)
}

fn is_catalog_mcp_id(id: &str) -> bool {
    find_catalog(id).is_some_and(|entry| entry.transport != CatalogTransport::Composio)
}

// ── Wire types ───────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct ConnectorFieldSpec {
    key: String,
    label: String,
    #[serde(rename = "type")]
    field_type: &'static str,
    target: &'static str,
    required: bool,
    secret: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_value: Option<String>,
}

#[derive(Debug, Serialize)]
struct ConnectorSpecSummary {
    id: String,
    name: String,
    description: String,
    category: String,
    transport: String,
    oauth_supported: bool,
    is_custom: bool,
    configured: bool,
    restart_required: bool,
    runtime_status: String,
    tool_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_refresh_at: Option<String>,
    fields: Vec<ConnectorFieldSpec>,
    values: BTreeMap<String, String>,
    secrets_set: BTreeMap<String, bool>,
}

#[derive(Debug, Serialize)]
struct ComposioSummary {
    configured: bool,
    entity_id: String,
    api_key_set: bool,
}

#[derive(Debug, Serialize)]
struct ConnectorsListResponse {
    revision: String,
    restart_required: bool,
    composio: ComposioSummary,
    connectors: Vec<ConnectorSpecSummary>,
}

#[derive(Debug, Serialize)]
struct PutConnectorResponse {
    revision: String,
    restart_required: bool,
    connector: ConnectorSpecSummary,
}

#[derive(Debug, Serialize)]
struct DeleteConnectorResponse {
    revision: String,
    restart_required: bool,
    deleted: bool,
}

#[derive(Debug, Default, Deserialize)]
struct PutConnectorBody {
    #[serde(default)]
    values: BTreeMap<String, String>,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
    #[serde(default)]
    custom: Option<CustomConnectorPayload>,
}

#[derive(Debug, Deserialize)]
struct CustomConnectorPayload {
    transport: McpTransport,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Debug, Serialize)]
struct ComposioAccountSummary {
    id: String,
    app: String,
    status: String,
}

#[derive(Debug, Serialize)]
struct ComposioAccountsResponse {
    ok: bool,
    accounts: Vec<ComposioAccountSummary>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ComposioAccountsApiResponse {
    #[serde(default)]
    items: Vec<ComposioAccountApiItem>,
}

#[derive(Debug, Deserialize)]
struct ComposioAccountApiItem {
    #[serde(default)]
    id: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    toolkit: Option<ComposioToolkitApiRef>,
    #[serde(rename = "appName", default)]
    app_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ComposioToolkitApiRef {
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

// ── Live MCP runtime snapshot ────────────────────────────────────────────────

struct McpRuntimeSnapshot {
    tool_counts: HashMap<String, usize>,
    status_by_name: HashMap<String, McpServerRuntimeSummary>,
}

struct McpServerRuntimeSummary {
    status: String,
    last_error: Option<String>,
    last_refresh_at: Option<String>,
}

fn load_mcp_runtime_snapshot(state: &AppState) -> McpRuntimeSnapshot {
    let runtime = state.pin_turn_state();
    let Some(mcp_tool) = runtime.mcp_tool() else {
        return McpRuntimeSnapshot {
            tool_counts: HashMap::new(),
            status_by_name: HashMap::new(),
        };
    };

    let tool_counts = mcp_tool
        .list_discovered_tools()
        .into_iter()
        .map(|(name, tools)| (name, tools.len()))
        .collect();
    let status_by_name = mcp_tool
        .server_runtime_info()
        .into_iter()
        .map(|info| {
            let last_error = info.last_error.as_deref().map(|raw| sanitize_runtime_error(raw));
            (
                info.name,
                McpServerRuntimeSummary {
                    status: info.status,
                    last_error,
                    last_refresh_at: info.last_refresh_at,
                },
            )
        })
        .collect();

    McpRuntimeSnapshot {
        tool_counts,
        status_by_name,
    }
}

fn sanitize_runtime_error(raw: &str) -> String {
    let url_redacted = redact_url_components(raw);
    redact_secrets(&url_redacted)
}

// ── Helpers & summaries ──────────────────────────────────────────────────────

fn error_response(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn bad_request(message: impl Into<String>) -> Response {
    error_response(StatusCode::BAD_REQUEST, message)
}

fn validate_connector_id(id: &str) -> Result<(), Box<Response>> {
    if id.is_empty()
        || id.len() > MAX_CONNECTOR_ID_LEN
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return Err(Box::new(bad_request(format!(
            "Connector id must be 1..={MAX_CONNECTOR_ID_LEN} ASCII characters matching [a-zA-Z0-9_-]"
        ))));
    }
    Ok(())
}

fn write_of(uri: &Uri, headers: &HeaderMap) -> Result<Write, Box<Response>> {
    let raw = headers.get(header::IF_MATCH).ok_or_else(|| {
        Box::new(bad_request(
            "If-Match is required: pass the config revision from GET /api/connectors",
        ))
    })?;
    if raw.to_str().is_ok_and(|value| value.trim() == "*") {
        return Err(Box::new(bad_request(
            "If-Match must name the config revision; `*` is refused",
        )));
    }
    Write::of(&WriteQuery::confirming(confirms_high_risk(uri)), headers)
}

fn check_revision_conflict(write: &Write, current_revision: &str) -> Option<Response> {
    let expected = write.if_match()?;
    if expected == current_revision {
        return None;
    }
    Some(manage::manage_error_response(
        ManageError::Transaction(ConfigTransactionError::Conflict(ConfigRevisionConflict {
            expected: expected.to_string(),
            actual: current_revision.to_string(),
        })),
        None,
        &manage::verbatim,
    ))
}

fn opt_differs<T: Serialize>(desired: Option<&T>, running: Option<&T>) -> bool {
    match (desired, running) {
        (None, None) => false,
        (Some(_), None) | (None, Some(_)) => true,
        (Some(d), Some(r)) => serde_json::to_value(d).ok() != serde_json::to_value(r).ok(),
    }
}

fn composio_differs(desired: &ComposioConfig, running: &ComposioConfig) -> bool {
    desired.api_key != running.api_key || desired.entity_id != running.entity_id
}

fn any_connector_differs(desired: &Config, running: &Config) -> bool {
    if composio_differs(&desired.composio, &running.composio) {
        return true;
    }
    if desired.mcp.servers.len() != running.mcp.servers.len() {
        return true;
    }
    desired
        .mcp
        .servers
        .iter()
        .any(|(name, server)| opt_differs(Some(server), running.mcp.servers.get(name)))
}

fn field_specs(fields: &[CatalogFieldDef]) -> Vec<ConnectorFieldSpec> {
    fields
        .iter()
        .map(|field| ConnectorFieldSpec {
            key: field.key.to_string(),
            label: field.label.to_string(),
            field_type: field.field_type,
            target: field.target.as_str(),
            required: field.required,
            secret: field.secret,
            placeholder: field.placeholder.map(str::to_string),
            default_value: field.default_value.map(str::to_string),
        })
        .collect()
}

fn build_composio_summary(desired: &Config, running: &Config, def: &CatalogConnectorDef) -> ConnectorSpecSummary {
    let configured = desired.composio.configured();
    let mut values = BTreeMap::new();
    let entity_id = if desired.composio.entity_id.trim().is_empty() {
        "default".to_string()
    } else {
        desired.composio.entity_id.clone()
    };
    values.insert("entity_id".to_string(), entity_id);

    let mut secrets_set = BTreeMap::new();
    secrets_set.insert("api_key".to_string(), configured);

    ConnectorSpecSummary {
        id: def.id.to_string(),
        name: def.name.to_string(),
        description: def.description.to_string(),
        category: def.category.to_string(),
        transport: def.transport.as_str().to_string(),
        oauth_supported: def.oauth_supported,
        is_custom: false,
        configured,
        restart_required: composio_differs(&desired.composio, &running.composio),
        runtime_status: if configured {
            "configured".to_string()
        } else {
            "not_configured".to_string()
        },
        tool_count: 0,
        last_error: None,
        last_refresh_at: None,
        fields: field_specs(def.fields),
        values,
        secrets_set,
    }
}

fn build_catalog_mcp_summary(
    def: &CatalogConnectorDef,
    desired: &Config,
    running: &Config,
    runtime: &McpRuntimeSnapshot,
) -> ConnectorSpecSummary {
    let desired_server = desired.mcp.servers.get(def.id);
    let running_server = running.mcp.servers.get(def.id);
    let configured = desired_server.is_some();

    let mut values = BTreeMap::new();
    let mut secrets_set = BTreeMap::new();

    for field in def.fields {
        match field.target {
            FieldTarget::Env => {
                let present = desired_server
                    .and_then(|server| server.env.get(field.key))
                    .is_some_and(|value| !value.trim().is_empty());
                secrets_set.insert(field.key.to_string(), present);
            }
            FieldTarget::Header => {
                let present = desired_server
                    .and_then(|server| server.headers.get(field.key))
                    .is_some_and(|value| !value.trim().is_empty());
                secrets_set.insert(field.key.to_string(), present);
            }
            FieldTarget::Url => {
                if let Some(url) = desired_server.and_then(|server| server.url.as_deref()) {
                    values.insert(field.key.to_string(), redact_url_value(url).into_owned());
                } else if let Some(default_url) = field.default_value.or(def.default_url) {
                    values.insert(field.key.to_string(), default_url.to_string());
                }
            }
            FieldTarget::Arg => {
                if let Some(arg) = desired_server.and_then(|server| server.args.get(def.base_args.len())) {
                    values.insert(field.key.to_string(), arg.clone());
                }
            }
            FieldTarget::ComposioKey | FieldTarget::ComposioEntity => {}
        }
    }

    if let Some(server) = desired_server {
        for (key, value) in &server.env {
            secrets_set
                .entry(key.clone())
                .or_insert_with(|| !value.trim().is_empty());
        }
        for (key, value) in &server.headers {
            secrets_set
                .entry(key.clone())
                .or_insert_with(|| !value.trim().is_empty());
        }
    }

    let info = runtime.status_by_name.get(def.id);
    let runtime_status = if !configured {
        "not_configured".to_string()
    } else {
        info.map_or_else(|| "configured".to_string(), |entry| entry.status.clone())
    };
    let tool_count = if configured {
        runtime.tool_counts.get(def.id).copied().unwrap_or(0)
    } else {
        0
    };

    ConnectorSpecSummary {
        id: def.id.to_string(),
        name: def.name.to_string(),
        description: def.description.to_string(),
        category: def.category.to_string(),
        transport: def.transport.as_str().to_string(),
        oauth_supported: def.oauth_supported,
        is_custom: false,
        configured,
        restart_required: opt_differs(desired_server, running_server),
        runtime_status,
        tool_count,
        last_error: if configured {
            info.and_then(|entry| entry.last_error.clone())
        } else {
            None
        },
        last_refresh_at: if configured {
            info.and_then(|entry| entry.last_refresh_at.clone())
        } else {
            None
        },
        fields: field_specs(def.fields),
        values,
        secrets_set,
    }
}

fn build_custom_mcp_summary(
    name: &str,
    desired_server: &McpServerConfig,
    running_server: Option<&McpServerConfig>,
    runtime: &McpRuntimeSnapshot,
) -> ConnectorSpecSummary {
    let transport = match desired_server.transport {
        McpTransport::Stdio => "stdio",
        McpTransport::Http => "http",
    };

    let mut values = BTreeMap::new();
    values.insert("transport".to_string(), transport.to_string());
    if let Some(command) = desired_server.command.as_deref().filter(|cmd| !cmd.trim().is_empty()) {
        values.insert("command".to_string(), command.to_string());
    }
    if !desired_server.args.is_empty() {
        values.insert("args".to_string(), desired_server.args.join(" "));
    }
    if let Some(url) = desired_server.url.as_deref().filter(|raw| !raw.trim().is_empty()) {
        values.insert("url".to_string(), redact_url_value(url).into_owned());
    }

    let mut secrets_set = BTreeMap::new();
    for (key, value) in &desired_server.env {
        secrets_set.insert(key.clone(), !value.trim().is_empty());
    }
    for (key, value) in &desired_server.headers {
        secrets_set.insert(key.clone(), !value.trim().is_empty());
    }

    let info = runtime.status_by_name.get(name);
    let runtime_status = info.map_or_else(|| "configured".to_string(), |entry| entry.status.clone());
    let tool_count = runtime.tool_counts.get(name).copied().unwrap_or(0);

    ConnectorSpecSummary {
        id: name.to_string(),
        name: name.to_string(),
        description: "Custom user-configured MCP server.".to_string(),
        category: "custom".to_string(),
        transport: transport.to_string(),
        oauth_supported: false,
        is_custom: true,
        configured: true,
        restart_required: opt_differs(Some(desired_server), running_server),
        runtime_status,
        tool_count,
        last_error: info.and_then(|entry| entry.last_error.clone()),
        last_refresh_at: info.and_then(|entry| entry.last_refresh_at.clone()),
        fields: Vec::new(),
        values,
        secrets_set,
    }
}

fn build_connector_summary(
    id: &str,
    desired: &Config,
    running: &Config,
    runtime: &McpRuntimeSnapshot,
) -> Option<ConnectorSpecSummary> {
    if let Some(def) = find_catalog(id) {
        return Some(match def.transport {
            CatalogTransport::Composio => build_composio_summary(desired, running, def),
            CatalogTransport::Stdio | CatalogTransport::Http => {
                build_catalog_mcp_summary(def, desired, running, runtime)
            }
        });
    }
    desired
        .mcp
        .servers
        .get(id)
        .map(|server| build_custom_mcp_summary(id, server, running.mcp.servers.get(id), runtime))
}

// ── Secret resolution & mutation builders ────────────────────────────────────

fn reject_redaction_masks(body: &PutConnectorBody) -> Result<(), Box<Response>> {
    for (key, value) in &body.secrets {
        if value.trim() == REDACTION_MASK {
            return Err(Box::new(bad_request(format!(
                "{key} must not be the redaction mask `{REDACTION_MASK}`"
            ))));
        }
    }
    for (key, value) in &body.values {
        if value.trim() == REDACTION_MASK {
            return Err(Box::new(bad_request(format!(
                "{key} must not be the redaction mask `{REDACTION_MASK}`"
            ))));
        }
    }
    Ok(())
}

fn collect_sensitive_values(body: &PutConnectorBody) -> Vec<String> {
    let mut values: Vec<String> = body
        .secrets
        .values()
        .map(|raw| raw.trim())
        .filter(|trimmed| !trimmed.is_empty() && *trimmed != REDACTION_MASK)
        .map(str::to_string)
        .collect();
    values.sort_by_key(|item| std::cmp::Reverse(item.len()));
    values.dedup();
    values
}

fn scrub_message(message: &str, scan: &crate::config::secret_paths::SecretScan, extra_secrets: &[String]) -> String {
    let mut scrubbed = scan.scrub(message);
    for secret in extra_secrets {
        if !secret.is_empty() {
            scrubbed = scrubbed.replace(secret, REDACTION_MASK);
        }
    }
    let url_redacted = redact_url_components(&scrubbed);
    redact_secrets(&url_redacted)
}

fn validate_http_url(raw: &str, field_name: &str) -> Result<String, Box<Response>> {
    let trimmed = raw.trim();
    let parsed = reqwest::Url::parse(trimmed).map_err(|_| {
        Box::new(bad_request(format!(
            "{field_name} must be a valid http:// or https:// URL"
        )))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(Box::new(bad_request(format!(
            "{field_name} must be a valid http:// or https:// URL"
        ))));
    }
    Ok(trimmed.to_string())
}

fn build_composio_change(body: &PutConnectorBody, existing: &ComposioConfig) -> Result<ManagedChange, Box<Response>> {
    let incoming_key = body
        .secrets
        .get("api_key")
        .map(|raw| raw.trim())
        .filter(|trimmed| !trimmed.is_empty());
    let api_key = match incoming_key {
        Some(value) => value.to_string(),
        None => existing
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|stored| !stored.is_empty())
            .map(str::to_string)
            .ok_or_else(|| Box::new(bad_request("api_key is required")))?,
    };

    let entity_id = body
        .values
        .get("entity_id")
        .map(|raw| raw.trim())
        .filter(|trimmed| !trimmed.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if existing.entity_id.trim().is_empty() {
                "default".to_string()
            } else {
                existing.entity_id.clone()
            }
        });

    Ok(ManagedChange::PutComposio {
        config: ComposioConfig {
            api_key: Some(api_key),
            entity_id,
        },
    })
}

fn build_catalog_mcp_change(
    def: &CatalogConnectorDef,
    body: &PutConnectorBody,
    existing: Option<&McpServerConfig>,
) -> Result<ManagedChange, Box<Response>> {
    let mut server = existing.cloned().unwrap_or_default();

    match def.transport {
        CatalogTransport::Stdio => {
            server.transport = McpTransport::Stdio;
            server.command = def.command.map(str::to_string);
            server.url = None;

            let mut args: Vec<String> = def.base_args.iter().map(|arg| (*arg).to_string()).collect();
            for field in def.fields {
                match field.target {
                    FieldTarget::Arg => {
                        let incoming = body
                            .values
                            .get(field.key)
                            .map(|raw| raw.trim())
                            .filter(|trimmed| !trimmed.is_empty());
                        let resolved = match incoming {
                            Some(value) => value.to_string(),
                            None => existing
                                .and_then(|stored| stored.args.get(def.base_args.len()))
                                .map(|stored| stored.trim())
                                .filter(|stored| !stored.is_empty())
                                .map(str::to_string)
                                .ok_or_else(|| Box::new(bad_request(format!("{} is required", field.key))))?,
                        };
                        args.push(resolved);
                    }
                    FieldTarget::Env => {
                        let incoming = if field.secret {
                            body.secrets
                                .get(field.key)
                                .map(|raw| raw.trim())
                                .filter(|trimmed| !trimmed.is_empty())
                        } else {
                            body.values
                                .get(field.key)
                                .or_else(|| body.secrets.get(field.key))
                                .map(|raw| raw.trim())
                                .filter(|trimmed| !trimmed.is_empty())
                        };
                        if let Some(value) = incoming {
                            server.env.insert(field.key.to_string(), value.to_string());
                        } else {
                            let has_existing = server
                                .env
                                .get(field.key)
                                .is_some_and(|stored| !stored.trim().is_empty());
                            let notion_alt_present = def.id == "notion"
                                && (body
                                    .secrets
                                    .get("OPENAPI_MCP_HEADERS")
                                    .is_some_and(|raw| !raw.trim().is_empty())
                                    || server
                                        .env
                                        .get("OPENAPI_MCP_HEADERS")
                                        .is_some_and(|stored| !stored.trim().is_empty()));
                            if field.required && !has_existing && !notion_alt_present {
                                return Err(Box::new(bad_request(format!("{} is required", field.key))));
                            }
                        }
                    }
                    FieldTarget::Header | FieldTarget::Url | FieldTarget::ComposioKey | FieldTarget::ComposioEntity => {
                    }
                }
            }
            server.args = args;

            for (key, value) in &body.secrets {
                let trimmed_key = key.trim();
                let trimmed_val = value.trim();
                if !trimmed_key.is_empty() && !trimmed_val.is_empty() {
                    server.env.insert(trimmed_key.to_string(), trimmed_val.to_string());
                }
            }
        }
        CatalogTransport::Http => {
            server.transport = McpTransport::Http;
            server.command = None;
            server.args.clear();

            for field in def.fields {
                match field.target {
                    FieldTarget::Url => {
                        let incoming = body
                            .values
                            .get(field.key)
                            .map(|raw| raw.trim())
                            .filter(|trimmed| !trimmed.is_empty());
                        let raw_url = match incoming {
                            Some(value) => value.to_string(),
                            None => existing
                                .and_then(|stored| stored.url.as_deref())
                                .map(str::trim)
                                .filter(|stored| !stored.is_empty())
                                .or(field.default_value)
                                .or(def.default_url)
                                .map(str::to_string)
                                .ok_or_else(|| Box::new(bad_request(format!("{} is required", field.key))))?,
                        };
                        server.url = Some(validate_http_url(&raw_url, field.key)?);
                    }
                    FieldTarget::Header => {
                        let incoming = body
                            .secrets
                            .get(field.key)
                            .map(|raw| raw.trim())
                            .filter(|trimmed| !trimmed.is_empty());
                        if let Some(value) = incoming {
                            server.headers.insert(field.key.to_string(), value.to_string());
                        } else if field.required
                            && server
                                .headers
                                .get(field.key)
                                .is_none_or(|stored| stored.trim().is_empty())
                        {
                            return Err(Box::new(bad_request(format!("{} is required", field.key))));
                        }
                    }
                    FieldTarget::Env | FieldTarget::Arg | FieldTarget::ComposioKey | FieldTarget::ComposioEntity => {}
                }
            }

            for (key, value) in &body.secrets {
                let trimmed_key = key.trim();
                let trimmed_val = value.trim();
                if !trimmed_key.is_empty() && !trimmed_val.is_empty() {
                    server.headers.insert(trimmed_key.to_string(), trimmed_val.to_string());
                }
            }
        }
        CatalogTransport::Composio => {
            return Err(Box::new(bad_request("Composio must use PutComposio")));
        }
    }

    Ok(ManagedChange::PutMcpServer {
        name: def.id.to_string(),
        config: server,
    })
}

fn build_custom_mcp_change(
    id: &str,
    body: &PutConnectorBody,
    existing: Option<&McpServerConfig>,
) -> Result<ManagedChange, Box<Response>> {
    let mut server = existing.cloned().unwrap_or_default();

    if let Some(custom) = &body.custom {
        server.transport = custom.transport.clone();
        match server.transport {
            McpTransport::Stdio => {
                let command = custom
                    .command
                    .as_deref()
                    .map(str::trim)
                    .filter(|cmd| !cmd.is_empty())
                    .map(str::to_string)
                    .or_else(|| server.command.clone())
                    .ok_or_else(|| Box::new(bad_request("custom.command is required for stdio transport")))?;
                server.command = Some(command);
                server.args = custom.args.clone();
                server.url = None;
            }
            McpTransport::Http => {
                let raw_url = custom
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                    .map(str::to_string)
                    .or_else(|| server.url.clone())
                    .ok_or_else(|| Box::new(bad_request("custom.url is required for http transport")))?;
                server.url = Some(validate_http_url(&raw_url, "custom.url")?);
                server.command = None;
                server.args.clear();
            }
        }
    } else if existing.is_none() {
        return Err(Box::new(bad_request(
            "Custom connector requires a `custom` transport configuration",
        )));
    }

    for (key, value) in &body.secrets {
        let trimmed_key = key.trim();
        let trimmed_val = value.trim();
        if trimmed_key.is_empty() || trimmed_val.is_empty() {
            continue;
        }
        match server.transport {
            McpTransport::Stdio => {
                server.env.insert(trimmed_key.to_string(), trimmed_val.to_string());
            }
            McpTransport::Http => {
                server.headers.insert(trimmed_key.to_string(), trimmed_val.to_string());
            }
        }
    }

    Ok(ManagedChange::PutMcpServer {
        name: id.to_string(),
        config: server,
    })
}

// ── Route handlers ───────────────────────────────────────────────────────────

/// `GET /api/connectors`
async fn get_connectors(State(state): State<AppState>) -> Response {
    let desired = state.config.desired();
    let running = state.config.load_full();
    let revision = ConfigTransactions::base_revision(&desired).unwrap_or_default();
    let runtime = load_mcp_runtime_snapshot(&state);

    let mut connectors = Vec::with_capacity(CONNECTOR_CATALOG.len() + desired.config.mcp.servers.len());
    for def in CONNECTOR_CATALOG {
        let summary = match def.transport {
            CatalogTransport::Composio => build_composio_summary(&desired.config, &running, def),
            CatalogTransport::Stdio | CatalogTransport::Http => {
                build_catalog_mcp_summary(def, &desired.config, &running, &runtime)
            }
        };
        connectors.push(summary);
    }

    let mut custom_names: Vec<&str> = desired
        .config
        .mcp
        .servers
        .keys()
        .map(String::as_str)
        .filter(|name| *name != "composio" && !is_catalog_mcp_id(name))
        .collect();
    custom_names.sort_unstable();
    for name in custom_names {
        if let Some(server) = desired.config.mcp.servers.get(name) {
            connectors.push(build_custom_mcp_summary(
                name,
                server,
                running.mcp.servers.get(name),
                &runtime,
            ));
        }
    }

    let composio_configured = desired.config.composio.configured();
    let entity_id = if desired.config.composio.entity_id.trim().is_empty() {
        "default".to_string()
    } else {
        desired.config.composio.entity_id.clone()
    };

    Json(ConnectorsListResponse {
        revision,
        restart_required: any_connector_differs(&desired.config, &running),
        composio: ComposioSummary {
            configured: composio_configured,
            entity_id,
            api_key_set: composio_configured,
        },
        connectors,
    })
    .into_response()
}

/// `PUT /api/connectors/{id}`
async fn put_connector(
    State(state): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Response {
    if let Err(refused) = validate_connector_id(&id) {
        return *refused;
    }
    let write = match write_of(&uri, &headers) {
        Ok(write) => write,
        Err(refused) => return *refused,
    };

    let desired = state.config.desired();
    let current_revision = ConfigTransactions::base_revision(&desired).unwrap_or_default();
    if let Some(conflict) = check_revision_conflict(&write, &current_revision) {
        return conflict;
    }

    let raw_json = match serde_json::from_slice::<Value>(&raw_body) {
        Ok(value) if value.is_object() => value,
        _ => return bad_request("Request body must be a valid JSON object"),
    };
    let incoming_scan = crate::config::secret_paths::scan(&raw_json);
    let body: PutConnectorBody = match serde_json::from_value(raw_json) {
        Ok(parsed) => parsed,
        Err(err) => {
            return bad_request(scrub_message(
                &format!("Invalid request body: {err}"),
                &incoming_scan,
                &[],
            ));
        }
    };
    if let Err(refused) = reject_redaction_masks(&body) {
        return *refused;
    }
    let extra_secrets = collect_sensitive_values(&body);

    let change = if id == "composio" {
        match build_composio_change(&body, &desired.config.composio) {
            Ok(change) => change,
            Err(refused) => return *refused,
        }
    } else if let Some(def) = find_catalog(&id) {
        match build_catalog_mcp_change(def, &body, desired.config.mcp.servers.get(&id)) {
            Ok(change) => change,
            Err(refused) => return *refused,
        }
    } else {
        match build_custom_mcp_change(&id, &body, desired.config.mcp.servers.get(&id)) {
            Ok(change) => change,
            Err(refused) => return *refused,
        }
    };

    if let Err(error) = manage::commit_as_owner(&state, &change, &write).await {
        return manage::manage_error_response(error, None, &|message: &str| {
            scrub_message(message, &incoming_scan, &extra_secrets)
        });
    }

    let updated = state.config.desired();
    let running = state.config.load_full();
    let revision = ConfigTransactions::base_revision(&updated).unwrap_or_default();
    let runtime = load_mcp_runtime_snapshot(&state);
    let Some(connector) = build_connector_summary(&id, &updated.config, &running, &runtime) else {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Saved connector could not be loaded from desired configuration",
        );
    };
    let restart_required = connector.restart_required;

    (
        StatusCode::OK,
        Json(PutConnectorResponse {
            revision,
            restart_required,
            connector,
        }),
    )
        .into_response()
}

/// `DELETE /api/connectors/{id}`
async fn delete_connector(
    State(state): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if let Err(refused) = validate_connector_id(&id) {
        return *refused;
    }
    let write = match write_of(&uri, &headers) {
        Ok(write) => write,
        Err(refused) => return *refused,
    };

    let desired = state.config.desired();
    let current_revision = ConfigTransactions::base_revision(&desired).unwrap_or_default();
    if let Some(conflict) = check_revision_conflict(&write, &current_revision) {
        return conflict;
    }

    let change = if id == "composio" {
        ManagedChange::PutComposio {
            config: ComposioConfig {
                api_key: None,
                entity_id: desired.config.composio.entity_id.clone(),
            },
        }
    } else {
        if !is_catalog_mcp_id(&id) && !desired.config.mcp.servers.contains_key(&id) {
            return error_response(StatusCode::NOT_FOUND, "Unknown connector");
        }
        ManagedChange::RemoveMcpServer { name: id }
    };

    if let Err(error) = manage::commit_as_owner(&state, &change, &write).await {
        return manage::manage_error_response(error, None, &manage::verbatim);
    }

    let updated = state.config.desired();
    let running = state.config.load_full();
    let revision = ConfigTransactions::base_revision(&updated).unwrap_or_default();
    let restart_required = any_connector_differs(&updated.config, &running);

    (
        StatusCode::OK,
        Json(DeleteConnectorResponse {
            revision,
            restart_required,
            deleted: true,
        }),
    )
        .into_response()
}

fn scrub_composio_error(raw: &str, api_key: &str) -> String {
    let without_key = if api_key.is_empty() {
        raw.to_string()
    } else {
        raw.replace(api_key, REDACTION_MASK)
    };
    let single_line = without_key.replace(['\r', '\n'], " ");
    let url_redacted = redact_url_components(&single_line);
    let redacted = redact_secrets(&url_redacted);

    if redacted.chars().count() <= MAX_ERROR_MESSAGE_CHARS {
        redacted
    } else {
        let truncated: String = redacted.chars().take(MAX_ERROR_MESSAGE_CHARS).collect();
        format!("{truncated}...")
    }
}

fn extract_composio_api_error(body: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    parsed
        .get("error")
        .and_then(|err| err.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| parsed.get("message").and_then(Value::as_str).map(str::to_string))
}

/// `POST /api/connectors/composio/accounts`
async fn post_composio_accounts(State(state): State<AppState>) -> Json<ComposioAccountsResponse> {
    let desired = state.config.desired();
    let Some(api_key) = desired
        .config
        .composio
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
    else {
        return Json(ComposioAccountsResponse {
            ok: false,
            accounts: Vec::new(),
            error: Some("Composio API key is not configured yet".to_string()),
        });
    };

    let entity_id = desired.config.composio.entity_id.trim();
    let client = match crate::config::build_runtime_proxy_client_with_timeouts(
        "gateway.connectors.composio",
        COMPOSIO_PROBE_TIMEOUT_SECS,
        COMPOSIO_PROBE_CONNECT_TIMEOUT_SECS,
    ) {
        Ok(client) => client,
        Err(err) => {
            return Json(ComposioAccountsResponse {
                ok: false,
                accounts: Vec::new(),
                error: Some(scrub_composio_error(
                    &format!("Failed to initialize HTTP client: {err}"),
                    api_key,
                )),
            });
        }
    };

    let url = format!("{origin}/api/v3/connected_accounts", origin = composio_api_origin());
    let mut request = client.get(&url).header("x-api-key", api_key).query(&[
        ("limit", "50"),
        ("order_by", "updated_at"),
        ("order_direction", "desc"),
        ("statuses", "INITIALIZING"),
        ("statuses", "ACTIVE"),
        ("statuses", "INITIATED"),
    ]);
    if !entity_id.is_empty() {
        request = request.query(&[("user_ids", entity_id)]);
    }

    let response = match request.send().await.map_err(reqwest::Error::without_url) {
        Ok(response) => response,
        Err(err) => {
            return Json(ComposioAccountsResponse {
                ok: false,
                accounts: Vec::new(),
                error: Some(scrub_composio_error(&format!("Composio probe failed: {err}"), api_key)),
            });
        }
    };

    if !response.status().is_success() {
        let status = response.status().as_u16();
        let body = response.text().await.unwrap_or_default();
        let detail = extract_composio_api_error(&body).map_or_else(
            || format!("Composio API returned HTTP {status}"),
            |msg| format!("Composio API returned HTTP {status}: {msg}"),
        );
        return Json(ComposioAccountsResponse {
            ok: false,
            accounts: Vec::new(),
            error: Some(scrub_composio_error(&detail, api_key)),
        });
    }

    let payload: ComposioAccountsApiResponse = match response.json().await.map_err(reqwest::Error::without_url) {
        Ok(parsed) => parsed,
        Err(err) => {
            return Json(ComposioAccountsResponse {
                ok: false,
                accounts: Vec::new(),
                error: Some(scrub_composio_error(
                    &format!("Failed to decode Composio response: {err}"),
                    api_key,
                )),
            });
        }
    };

    let accounts = payload
        .items
        .into_iter()
        .map(|item| {
            let app = item
                .toolkit
                .as_ref()
                .and_then(|toolkit| toolkit.name.as_deref().or(toolkit.slug.as_deref()))
                .or(item.app_name.as_deref())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or("unknown")
                .to_string();
            ComposioAccountSummary {
                id: item.id,
                app,
                status: item.status,
            }
        })
        .collect();

    Json(ComposioAccountsResponse {
        ok: true,
        accounts,
        error: None,
    })
}
