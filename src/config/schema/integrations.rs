use super::{Deserialize, HashMap, JsonSchema, Serialize, default_true};
use std::collections::BTreeMap;

// ── Composio (managed tool surface) ─────────────────────────────

/// Composio managed OAuth tools integration (`[composio]` section).
///
/// Provides access to 1000+ OAuth-connected tools via the Composio platform.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct ComposioConfig {
    /// Composio API key (stored encrypted when secrets.encrypt = true)
    #[serde(default)]
    pub api_key: Option<String>,
    /// Default entity ID for multi-user setups
    #[serde(default = "default_entity_id")]
    pub entity_id: String,
}

pub(super) fn default_entity_id() -> String {
    "default".into()
}

impl Default for ComposioConfig {
    fn default() -> Self {
        Self {
            api_key: None,
            entity_id: default_entity_id(),
        }
    }
}

impl ComposioConfig {
    pub fn configured(&self) -> bool {
        self.api_key.as_deref().is_some_and(|value| !value.trim().is_empty())
    }
}

// ── MCP (Model Context Protocol) ─────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpConfig {
    /// Named MCP server definitions
    #[serde(default)]
    pub servers: HashMap<String, McpServerConfig>,
    /// Which new servers a workspace `mcp.json` may add (D-085 F-1). A
    /// workspace file may always narrow a server defined here (leave it out,
    /// or expose fewer of its tools); anything else it says about such a
    /// server is ignored. `off` (the default) adds nothing, `http_only` adds
    /// HTTP servers, `stdio` adds HTTP and stdio servers (a stdio server is a
    /// program run as PRX's user). Widening this is a high-risk change.
    #[serde(default, skip_serializing_if = "WorkspaceMcpServers::is_off")]
    pub workspace_servers: WorkspaceMcpServers,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            servers: HashMap::new(),
            workspace_servers: WorkspaceMcpServers::Off,
        }
    }
}

/// Which new MCP servers a workspace `mcp.json` may add
/// (`mcp.workspace_servers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMcpServers {
    /// None: a workspace file may only narrow the servers defined in
    /// `config.toml`.
    #[default]
    Off,
    /// HTTP servers (still refused when they target a private address).
    HttpOnly,
    /// HTTP servers and stdio servers started with a bare launcher from the
    /// fixed list, in the cleared launch environment.
    Stdio,
}

impl WorkspaceMcpServers {
    /// Whether this is the default (`off`).
    #[must_use]
    pub fn is_off(&self) -> bool {
        *self == Self::Off
    }
}

impl McpConfig {
    pub fn configured(&self) -> bool {
        !self.servers.is_empty()
    }
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpServerRuntimeConfig {
    /// Advertised bind address. The gateway may still be started with a CLI port override.
    #[serde(default = "default_mcp_server_bind")]
    pub bind: String,
    /// Require an authenticated external identity for mutating calls.
    #[serde(default = "default_true")]
    pub require_auth: bool,
    /// Tools exposed to external MCP callers.
    ///
    /// The defaults are all read-only. Every external MCP caller runs
    /// owner-isolated, so only names on the owner-isolation-aware list
    /// (`crate::tools::capability::policy::OWNER_ISOLATION_AWARE_TOOLS`) can run; any
    /// other name is not advertised, is refused with HTTP 403, and is warned
    /// about at config load. An admissible tool with side effects
    /// (`memory_forget`, `memory_store`, `document_ingest`) is advertised with its real effect by
    /// `GET /mcp/v1/tools/list`, and a retry-safe call of it needs an
    /// `Idempotency-Key`.
    #[serde(default = "default_mcp_server_exposed_tools")]
    pub exposed_tools: Vec<String>,
    /// Allowed browser origins for future streamable HTTP clients.
    #[serde(default = "default_mcp_allowed_origins")]
    pub allowed_origins: Vec<String>,
    /// Per-caller request budget, in requests per second, enforced on
    /// `POST /mcp/v1/tools/call` and keyed by the authenticated owner id. It
    /// applies only when `rate_limit_authenticated` is true. `0` disables the
    /// budget.
    #[serde(default = "default_mcp_server_rate_limit_rps")]
    pub rate_limit_rps: u32,
    /// Apply `rate_limit_rps` to authenticated callers. Default false:
    /// authenticated MCP callers (and the anonymous caller when `require_auth`
    /// is false) are not limited; a call without a valid identity gets 401
    /// before the budget.
    #[serde(default)]
    pub rate_limit_authenticated: bool,
    /// Expected `iss` claim for inbound bearer JWTs. When unset, bearer JWT
    /// verification is disabled and bearer tokens are rejected.
    #[serde(default)]
    pub jwt_issuer: Option<String>,
    /// Expected `aud` claim for inbound bearer JWTs. When set, the token must
    /// carry a matching audience.
    #[serde(default)]
    pub jwt_audience: Option<String>,
    /// Inline JWKS document (RFC 7517 JSON) used to resolve signing keys by
    /// `kid`. Takes precedence over `jwt_jwks_uri` and `jwt_public_key_pem`.
    #[serde(default)]
    pub jwt_jwks: Option<String>,
    /// Remote JWKS endpoint (HTTPS URL) whose document is fetched and cached to
    /// resolve signing keys by `kid`. Used when no inline `jwt_jwks` is set.
    /// Fetching is fail-closed: a network failure with no still-valid cached
    /// copy rejects the token rather than accepting it.
    #[serde(default)]
    pub jwt_jwks_uri: Option<String>,
    /// Cache lifetime (seconds) for a fetched remote JWKS document. After this
    /// the document is refreshed on the next verification. Defaults to 300s.
    #[serde(default = "default_mcp_jwks_cache_ttl_secs")]
    pub jwt_jwks_cache_ttl_secs: u64,
    /// PEM-encoded public key (RSA/EC/Ed) used when no JWKS is configured.
    #[serde(default)]
    pub jwt_public_key_pem: Option<String>,
    /// Allowed JWT signing algorithms. Symmetric (`HS*`) and `none` are never
    /// accepted; only asymmetric algorithms in this list pass verification.
    #[serde(default = "default_mcp_jwt_algorithms")]
    pub jwt_algorithms: Vec<String>,
}

pub(super) fn default_mcp_jwt_algorithms() -> Vec<String> {
    vec!["RS256".to_string()]
}

pub(super) const fn default_mcp_jwks_cache_ttl_secs() -> u64 {
    300
}

pub(super) fn default_mcp_server_bind() -> String {
    "127.0.0.1:16831".into()
}

pub(super) fn default_mcp_server_exposed_tools() -> Vec<String> {
    [
        "memory_search",
        "memory_recall",
        "memory_get",
        "document_search",
        "document_get_chunk",
        "sessions_list",
        "sessions_history",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

pub(super) fn default_mcp_allowed_origins() -> Vec<String> {
    ["claude.ai", "openai.com", "localhost"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

pub(super) const fn default_mcp_server_rate_limit_rps() -> u32 {
    10
}

impl McpServerRuntimeConfig {
    /// Exposed tools that are not read-only.
    ///
    /// Exposing one is a deliberate operator action rather than a config error:
    /// the gateway MCP endpoint drives every call through the shared execution
    /// service, so such a tool is still policy-gated and, with an
    /// `Idempotency-Key`, ledger-protected. Approval is consulted only at
    /// `AutonomyLevel::Supervised` (and is then fail-closed, since a remote
    /// client cannot answer a prompt); at the default `Full` it is not, so for
    /// external callers the boundary is the owner-isolation-aware list — see
    /// [`Self::refused_exposed_tools`].
    #[must_use]
    pub fn side_effecting_exposed_tools(&self) -> Vec<&str> {
        self.exposed_tools
            .iter()
            .map(String::as_str)
            .filter(|name| !crate::security::policy::is_read_only_tool(name))
            .collect()
    }

    /// Exposed tools an external MCP caller can run: those on the
    /// owner-isolation-aware list, in configured order.
    #[must_use]
    pub fn admissible_exposed_tools(&self) -> Vec<&str> {
        self.exposed_tools
            .iter()
            .map(String::as_str)
            .filter(|name| crate::tools::execution::is_owner_isolation_aware_tool(name))
            .collect()
    }

    /// Exposed tools every external MCP caller is refused because they do not
    /// enforce per-owner isolation (V02-R9 / OQ-21). Such an entry is inert: it
    /// is not advertised and a call of it answers 403.
    #[must_use]
    pub fn refused_exposed_tools(&self) -> Vec<&str> {
        self.exposed_tools
            .iter()
            .map(String::as_str)
            .filter(|name| !crate::tools::execution::is_owner_isolation_aware_tool(name))
            .collect()
    }
}

impl Default for McpServerRuntimeConfig {
    fn default() -> Self {
        Self {
            bind: default_mcp_server_bind(),
            require_auth: true,
            exposed_tools: default_mcp_server_exposed_tools(),
            allowed_origins: default_mcp_allowed_origins(),
            rate_limit_rps: default_mcp_server_rate_limit_rps(),
            rate_limit_authenticated: false,
            jwt_issuer: None,
            jwt_audience: None,
            jwt_jwks: None,
            jwt_jwks_uri: None,
            jwt_jwks_cache_ttl_secs: default_mcp_jwks_cache_ttl_secs(),
            jwt_public_key_pem: None,
            jwt_algorithms: default_mcp_jwt_algorithms(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct A2aConfig {
    /// Advertised bind address.
    #[serde(default = "default_a2a_bind")]
    pub bind: String,
    /// Stable PRX agent identifier advertised to peers.
    #[serde(default = "default_a2a_agent_id")]
    pub agent_id: String,
    /// Local SPIFFE-style identifier placeholder.
    #[serde(default = "default_a2a_spiffe_id")]
    pub spiffe_id: String,
    /// Whether to advertise into an external A2A registry.
    #[serde(default)]
    pub discovery_advertised: bool,
    /// Accepted external peer issuers.
    #[serde(default)]
    pub allowed_peer_issuers: Vec<String>,
    /// Replay window for future handoff delegation tokens.
    #[serde(default = "default_a2a_handoff_nonce_ttl_seconds")]
    pub handoff_nonce_ttl_seconds: u64,
    /// On-disk Ed25519 signing key for the published Agent Card (JWS). When set,
    /// the `/.well-known/agent.json` card is signed and verifiable via the JWKS
    /// endpoint. When unset, an ephemeral per-process key is used (card is still
    /// signed, but the public key only lives for the lifetime of the process).
    #[serde(default)]
    pub card_signing_key_path: Option<String>,
    /// Validity window of a published Agent Card, in seconds. Reflected in the
    /// card's `expires_at` and the response `Cache-Control: max-age`.
    #[serde(default = "default_a2a_card_ttl_seconds")]
    pub card_ttl_seconds: u64,
    /// Public JWKS URI advertised in the card signature block so peers know where
    /// to fetch the verification key. Defaults to the local JWKS endpoint.
    #[serde(default)]
    pub card_jwks_uri: Option<String>,
    /// Trust domains accepted when verifying a peer SPIFFE SVID. Empty means the
    /// `allowed_peer_issuers` allow-list is the sole gate (backward compatible).
    #[serde(default)]
    pub trusted_trust_domains: Vec<String>,
    /// Trust bundle CA certificate(s) in PEM, used to verify the signature chain
    /// of a peer-presented X.509 SVID. When unset, SVID chain verification is not
    /// performed (only header-asserted issuer allow-listing applies).
    #[serde(default)]
    pub spiffe_trust_bundle_pem: Option<String>,
    /// When true, a peer that presents an X.509 SVID header but fails chain /
    /// validity / trust-domain verification is rejected. When false (default),
    /// verification failures are logged but fall back to header-asserted trust
    /// (suitable for a trusted front proxy terminating mTLS).
    ///
    /// For MCP tool calls, SPIFFE headers (and the fall-back) are considered
    /// only when `gateway.trust_forwarded_headers` is true; otherwise they are
    /// ignored and the caller must authenticate with a bearer JWT.
    #[serde(default)]
    pub spiffe_strict_validation: bool,
    /// Enable the dedicated pinned mTLS messaging listener.
    #[serde(default)]
    pub messaging_enabled: bool,
    /// SPIFFE trust domain for new instance identities.
    #[serde(default = "default_a2a_trust_domain")]
    pub trust_domain: String,
    #[serde(default)]
    pub peers: HashMap<String, A2aPeer>,
}

/// Caps for one remote causal tree (`[a2a.remote_tree]`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct RemoteTreeLimits {
    /// Cumulative spawned descendants.
    #[serde(default = "default_remote_tree_max_spawned")]
    pub max_spawned: u32,
    /// Live scheduled occupancy.
    #[serde(default = "default_remote_tree_max_scheduled")]
    pub max_scheduled: u32,
    /// Live connection occupancy.
    #[serde(default = "default_remote_tree_max_connections")]
    pub max_connections: u32,
    /// Cumulative outbound sends.
    #[serde(default = "default_remote_tree_max_sends")]
    pub max_sends: u32,
}

pub(super) const fn default_remote_tree_max_spawned() -> u32 {
    16
}

pub(super) const fn default_remote_tree_max_scheduled() -> u32 {
    4
}

pub(super) const fn default_remote_tree_max_connections() -> u32 {
    4
}

pub(super) const fn default_remote_tree_max_sends() -> u32 {
    4
}

impl Default for RemoteTreeLimits {
    fn default() -> Self {
        Self {
            max_spawned: default_remote_tree_max_spawned(),
            max_scheduled: default_remote_tree_max_scheduled(),
            max_connections: default_remote_tree_max_connections(),
            max_sends: default_remote_tree_max_sends(),
        }
    }
}

/// Explicit pinned identity and local recipient grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct A2aPeer {
    pub spiffe_id: String,
    pub fingerprints: Vec<String>,
    pub address: String,
    pub owner: String,
    #[serde(default = "default_star_list")]
    pub sessions: Vec<String>,
    #[serde(default = "default_star_list")]
    pub agents: Vec<String>,
}
fn default_star_list() -> Vec<String> {
    vec!["*".into()]
}
fn default_a2a_trust_domain() -> String {
    "prx.local".into()
}

pub(super) fn default_a2a_bind() -> String {
    "127.0.0.1:16832".into()
}

pub(super) fn default_a2a_agent_id() -> String {
    "prx-default".into()
}

pub(super) fn default_a2a_spiffe_id() -> String {
    "spiffe://prx-local/agent/prx-default".into()
}

pub(super) const fn default_a2a_handoff_nonce_ttl_seconds() -> u64 {
    3_600
}

pub(super) const fn default_a2a_card_ttl_seconds() -> u64 {
    3_600
}

impl Default for A2aConfig {
    fn default() -> Self {
        Self {
            bind: default_a2a_bind(),
            agent_id: default_a2a_agent_id(),
            spiffe_id: default_a2a_spiffe_id(),
            discovery_advertised: false,
            allowed_peer_issuers: Vec::new(),
            handoff_nonce_ttl_seconds: default_a2a_handoff_nonce_ttl_seconds(),
            card_signing_key_path: None,
            card_ttl_seconds: default_a2a_card_ttl_seconds(),
            card_jwks_uri: None,
            trusted_trust_domains: Vec::new(),
            spiffe_trust_bundle_pem: None,
            spiffe_strict_validation: false,
            messaging_enabled: false,
            peers: HashMap::new(),
            trust_domain: default_a2a_trust_domain(),
        }
    }
}

impl A2aConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.bind.trim().is_empty(), "a2a.bind must not be empty");
        crate::messaging::a2a::peers::validate(self)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    Stdio,
    Http,
}

impl Default for McpTransport {
    fn default() -> Self {
        Self::Stdio
    }
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpServerConfig {
    /// Transport type: stdio or http
    #[serde(default)]
    pub transport: McpTransport,
    /// Command for stdio mode
    #[serde(default)]
    pub command: Option<String>,
    /// Command args for stdio mode
    #[serde(default)]
    pub args: Vec<String>,
    /// URL for HTTP mode (streamable HTTP endpoint)
    #[serde(default)]
    pub url: Option<String>,
    /// Environment variables for stdio mode
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Startup timeout in milliseconds
    #[serde(default = "default_mcp_startup_timeout_ms")]
    pub startup_timeout_ms: u64,
    /// Optional total deadline of an MCP tool call in milliseconds. Unset by
    /// default: a call runs until it returns, fails or the turn is cancelled.
    /// A set value also bounds tool listing, resource and subscription
    /// requests; when unset those use a 30 s deadline.
    #[serde(default)]
    pub request_timeout_ms: Option<u64>,
    /// Prefix used in tool naming and routing
    #[serde(default = "default_mcp_tool_name_prefix")]
    pub tool_name_prefix: String,
    /// Optional allow-list of exposed tools (empty = all)
    #[serde(default)]
    pub allow_tools: Vec<String>,
    /// Optional deny-list of exposed tools
    #[serde(default)]
    pub deny_tools: Vec<String>,
    /// Working directory of a stdio server (absolute). Unset: a dedicated
    /// empty directory `mcp/<server>` beside `config.toml`, never the
    /// directory PRX was started from (D-088 C-3). Changing it is a launch
    /// change (high risk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// HTTP request headers sent to this server, e.g. `Authorization`; values are secrets, encrypted at rest
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Optional path to a PEM-encoded CA certificate bundle trusted in addition to
    /// the default root store when connecting to an HTTP MCP server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_path: Option<String>,
}

pub(super) const fn default_mcp_startup_timeout_ms() -> u64 {
    10_000
}

/// Deadline of the MCP requests that are not tool calls (tool listing,
/// resources, subscriptions) while `request_timeout_ms` is unset.
const MCP_BOUNDED_REQUEST_TIMEOUT_MS: u64 = 30_000;

impl McpServerConfig {
    /// Deadline in milliseconds of a tool listing, resource or subscription
    /// request: the configured value, or 30 s when unset.
    #[must_use]
    pub fn bounded_request_timeout_ms(&self) -> u64 {
        self.request_timeout_ms.unwrap_or(MCP_BOUNDED_REQUEST_TIMEOUT_MS)
    }
}

pub(super) fn default_mcp_tool_name_prefix() -> String {
    "mcp".into()
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            transport: McpTransport::Stdio,
            command: None,
            args: Vec::new(),
            url: None,
            env: HashMap::new(),
            startup_timeout_ms: default_mcp_startup_timeout_ms(),
            request_timeout_ms: None,
            tool_name_prefix: default_mcp_tool_name_prefix(),
            allow_tools: Vec::new(),
            deny_tools: Vec::new(),
            working_dir: None,
            headers: BTreeMap::new(),
            ca_cert_path: None,
        }
    }
}

// ── Native Sylvode SSE Connector ─────────────────────────────────

/// Stream endpoint mode for the native Sylvode SSE connector (`[webhook.sylvode]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SylvodeStreamMode {
    /// Bot SSE stream (`GET /api/v1/bot/events/stream`, `sylvode.bot_event.v1`).
    #[default]
    Bot,
    /// User OAuth delegated stream (`GET /api/v1/oauth/events/stream?spec=v2`, `sylvode.delegated_event.v2`).
    #[serde(rename = "oauth")]
    OAuth,
}

/// Native Sylvode SSE connector configuration (`[webhook.sylvode]` section).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SylvodeConnectorConfig {
    /// Enable the native Sylvode SSE stream connector (default: false).
    #[serde(default)]
    pub enabled: bool,
    /// Stable connector identifier used to namespace durable cursor and dedup state.
    #[serde(default = "default_sylvode_connector_id")]
    pub connector_id: String,
    /// Base URL of the Sylvode server (for example `https://sylvode.example.com`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Bearer token for authenticating to Sylvode (`svb_...` in bot mode or `sva_...` in oauth mode).
    /// Encrypted at rest when stored in `config.toml`; falls back to `OPENPRX_SYLVODE_TOKEN` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Optional OAuth 2.1 refresh token for automatic silent renewal on `reauth` / HTTP 401 in `oauth` mode.
    /// Encrypted at rest when stored in `config.toml`; falls back to `OPENPRX_SYLVODE_REFRESH_TOKEN` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// OAuth 2.1 `client_id` sent during silent `refresh_token` exchanges (defaults to `"ramflux"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,
    /// RFC 8707 OAuth 2.1 `resource` indicator sent during silent `refresh_token` exchanges
    /// (defaults to `<base_url>/api`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_resource: Option<String>,
    /// Stream mode: `bot` (`/api/v1/bot/events/stream`) or `oauth` (`/api/v1/oauth/events/stream?spec=v2`).
    #[serde(default)]
    pub mode: SylvodeStreamMode,
    /// Surface header value sent in `X-Sylvode-Mcp-Surface` (default: `"mcp_http"`).
    #[serde(default = "default_sylvode_mcp_surface")]
    pub mcp_surface: String,
    /// Optional path to a PEM-encoded CA certificate bundle trusted for TLS connections to Sylvode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_path: Option<String>,
    /// Optional event types filter sent as `types=<csv>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// Optional Sylvode project UUID filter sent as `project_id=<uuid>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Optional Sylvode project key filter sent as `project_key=<KEY>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_key: Option<String>,
    /// Map from Sylvode `project.key` (for example `"PRX"`) to local PRX `project_id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_routes: BTreeMap<String, String>,
    /// Optional Ramflux bridge target (routing name `ramflux:<hash>` or named agent key) for interactive approval cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramflux_channel: Option<String>,
    /// Optional Ramflux conversation ID where incoming Sylvode `approval.requested` cards are delivered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramflux_conversation_id: Option<String>,
}

pub(super) fn default_sylvode_connector_id() -> String {
    "default".into()
}

pub(super) fn default_sylvode_mcp_surface() -> String {
    "mcp_http".into()
}

impl Default for SylvodeConnectorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            connector_id: default_sylvode_connector_id(),
            base_url: None,
            token: None,
            refresh_token: None,
            oauth_client_id: None,
            oauth_resource: None,
            mode: SylvodeStreamMode::Bot,
            mcp_surface: default_sylvode_mcp_surface(),
            ca_cert_path: None,
            types: Vec::new(),
            project_id: None,
            project_key: None,
            project_routes: BTreeMap::new(),
            ramflux_channel: None,
            ramflux_conversation_id: None,
        }
    }
}

impl SylvodeConnectorConfig {
    /// Whether this configuration equals [`Self::default`].
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the daemon should supervise the native Sylvode SSE connector.
    #[must_use]
    pub fn configured(&self) -> bool {
        self.enabled && self.base_url.as_deref().is_some_and(|value| !value.trim().is_empty())
    }
}

#[cfg(test)]
mod a2a_foundation_tests {
    use super::*;
    use crate::config::Config;

    fn parse_a2a(toml: &str) -> anyhow::Result<A2aConfig> {
        let config: Config = toml::from_str(toml)?;
        config.a2a.validate()?;
        Ok(config.a2a)
    }

    #[test]
    fn a2a_defaults_keep_messaging_disabled() {
        let config = Config::default();
        config.a2a.validate().expect("test: default a2a");
        assert!(!config.a2a.messaging_enabled);
        assert!(config.a2a.peers.is_empty());
    }

    #[test]
    fn a2a_disabled_messaging_keeps_advertised_non_loopback_bind() {
        parse_a2a("[a2a]\nbind = \"0.0.0.0:16832\"\n").expect("advertised address needs no listener TLS");
    }
}
