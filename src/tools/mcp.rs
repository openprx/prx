use super::traits::{Tool, ToolCategory, ToolResult, ToolSpec, ToolTier};
use crate::config::{McpConfig, McpServerConfig, McpTransport};
use crate::security::SecurityPolicy;
use crate::security::op_id;
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel, SideEffectGate};
use anyhow::bail;
use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use rmcp::transport::TokioChildProcess;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::process::Command;

use self::client::{McpToolDetail, discovered_tool_meta};
use self::http_session::HttpSessions;
pub(crate) use self::http_session::read_ca_cert_pem_bytes;
use self::lifecycle::McpEra;
use self::result::render_call_response;
#[cfg(test)]
use self::workspace_overlay::McpJsonServer;

const MCP_JSON_FILE: &str = "mcp.json";
const MCP_ROOT_NAME: &str = "mcp_call";
/// In-band tool name that makes `call_stdio` start the session and return
/// without calling a tool; only `resources::attach_peer` passes it. It cannot
/// come from model input: `validate_and_call` refuses an empty tool name
/// before any call reaches `call_stdio`.
const ATTACH_ONLY: &str = "";
const MCP_DISCOVERY_RETRY_BACKOFF: Duration = Duration::from_secs(30);
const MCP_STDIO_CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

/// Runs `future` under `limit` when the operator set one, and to completion
/// otherwise.
async fn within<F: std::future::Future>(
    limit: Option<Duration>,
    future: F,
) -> Result<F::Output, tokio::time::error::Elapsed> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, future).await,
        None => Ok(future.await),
    }
}

type McpClient = rmcp::service::RunningService<rmcp::RoleClient, rmcp::model::ClientConfig>;

/// The HTTP client of every MCP streamable-HTTP transport.
///
/// Built here rather than taken from rmcp's default so its properties are
/// PRX's decision, not a dependency's:
/// - TLS: rustls from the `reqwest013` dependency, so an `https://` server is
///   reachable in every feature set (the crypto provider is the process
///   default, `ring`, installed at startup);
/// - redirects are never followed: the SSRF check (`validate_http_url`)
///   judges the configured URL only, so a `30x` to a loopback or metadata
///   address must not be taken, and the auth header must not be replayed to
///   another host;
/// - no idle connection pooling, as in rmcp's default (avoids delayed-ACK
///   stalls on a reused connection whose body was not drained).
///
/// `full` is the registry's level: at Full the resolver refuses only
/// unspecified and multicast addresses. When `ca_cert_path` is provided,
/// every PEM root certificate in that bundle is trusted in addition to the
/// default roots.
fn mcp_http_client(full: bool, ca_cert_path: Option<&str>) -> anyhow::Result<reqwest013::Client> {
    let mut builder = reqwest013::Client::builder()
        .pool_max_idle_per_host(0)
        .redirect(reqwest013::redirect::Policy::none());
    if let Some(path) = ca_cert_path.map(str::trim).filter(|path| !path.is_empty()) {
        for cert in http_session::load_ca_certificates(path)? {
            builder = builder.add_root_certificate(cert);
        }
    }
    let builder = if full {
        builder.dns_resolver(FullLevelResolver)
    } else {
        builder.dns_resolver(GlobalOnlyResolver)
    };
    builder
        .build()
        .map_err(|error| anyhow::anyhow!("failed to build the MCP HTTP client: {error}"))
}
/// The resolver of the MCP HTTP client: a name that resolves to a private,
/// loopback or otherwise non-global address is refused at connect time, so
/// a name that passed the load-time check (`validate_http_url`) cannot be
/// re-pointed at an internal address afterwards (DNS rebinding, D-088 C-4).
/// An IP literal is not resolved; the load-time check refuses a non-global
/// one. Through an HTTP proxy the proxy resolves the target, which this
/// cannot see.
struct GlobalOnlyResolver;

impl reqwest013::dns::Resolve for GlobalOnlyResolver {
    fn resolve(&self, name: reqwest013::dns::Name) -> reqwest013::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addresses = super::http_request::lookup_host(&host, 0).await?;
            refuse_non_global(&host, addresses)
        })
    }
}

/// The MCP HTTP resolver at Full: private, loopback and link-local
/// addresses are allowed; unspecified and multicast addresses are refused.
struct FullLevelResolver;

impl reqwest013::dns::Resolve for FullLevelResolver {
    fn resolve(&self, name: reqwest013::dns::Name) -> reqwest013::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addresses = super::http_request::lookup_host(&host, 0).await?;
            if addresses.is_empty() {
                return Err(format!("MCP HTTP host {host} did not resolve").into());
            }
            if addresses
                .iter()
                .any(|address| super::http_request::is_unroutable_ip(address.ip()))
            {
                return Err(format!("MCP HTTP host {host} resolves to an unspecified or multicast address").into());
            }
            let addresses: reqwest013::dns::Addrs = Box::new(addresses.into_iter());
            Ok(addresses)
        })
    }
}

/// The addresses of `host` when every one is globally routable.
fn refuse_non_global(
    host: &str,
    addresses: Vec<std::net::SocketAddr>,
) -> Result<reqwest013::dns::Addrs, Box<dyn std::error::Error + Send + Sync>> {
    if addresses.is_empty() {
        return Err(format!("MCP HTTP host {host} did not resolve").into());
    }
    if addresses
        .iter()
        .any(|address| super::http_request::is_non_global_ip(address.ip()))
    {
        return Err(format!("SSRF blocked: MCP HTTP host {host} resolves to a private/local address").into());
    }
    Ok(Box::new(addresses.into_iter()))
}

type StdioSessionSlot = Arc<tokio::sync::Mutex<Option<StdioSession>>>;

// ── Security: command whitelist & env var blocklist ──────────────────

/// Commands allowed from workspace `mcp.json` without pre-registration in
/// the global `config.toml`. These are common MCP server launchers.
static ALLOWED_MCP_COMMANDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "npx", "node", "python", "python3", "uvx", "uv", "deno", "bun", "docker", "cargo", "go", "ruby", "php",
        "dotnet", "java",
    ])
});

#[derive(Debug, Clone, Default, PartialEq)]
struct DiscoveredToolMeta {
    description: Option<String>,
    input_schema: Option<serde_json::Value>,
    title: Option<String>,
    annotations: Option<serde_json::Value>,
    has_output_schema: bool,
    icon_count: usize,
}

#[derive(Debug, Clone, Default)]
struct RuntimeState {
    /// Invalidates pinned aliases across refreshes, including an ABA change
    /// back to an identical schema or destination after a session restart.
    mcp_state_epoch: u64,
    effective_config: McpConfig,
    mcp_json_mtime: Option<SystemTime>,
    /// Whether initial tool discovery has been performed at least once.
    initialized: bool,
    discovered_tools: HashMap<String, HashMap<String, DiscoveredToolMeta>>, // server -> tool -> meta
    /// Per-server freshness generation inside `mcp_state_epoch`; absent = 0;
    /// cleared whenever the epoch is bumped by a full path.
    server_generations: HashMap<String, u64>,
    /// Protocol era each server answered with, kept until the next refresh.
    server_eras: HashMap<String, McpEra>,
    discovery_errors: HashMap<String, String>,
    /// Resource count of each server from its last relist after a
    /// `resources/list_changed`, kept until the next full refresh.
    resource_counts: HashMap<String, usize>,
    config_error: Option<String>,
    last_refresh_attempt: Option<SystemTime>,
    /// Time of the last successful freshness relist of one server. Kept apart
    /// from `last_refresh_attempt`, which drives the discovery retry backoff.
    last_relist_at: Option<SystemTime>,
    catalog_snapshot: super::SharedToolCatalogSnapshot,
    capability_specs: Vec<McpCapabilitySpec>,
    /// The registry's held level is Full: per-server allow/deny lists are
    /// not applied to the published catalog.
    full_level: bool,
    /// A caller that can run at Full exists although the registry's level is
    /// below Full: tools its allow/deny lists remove stay in the catalog,
    /// tagged `full_only`.
    keep_full_only: bool,
    /// Servers the workspace `mcp.json` narrows, as a caller below Full sees
    /// them (filled only with `keep_full_only`; `effective_config` then holds
    /// the unnarrowed definition for Full callers).
    below_full: HashMap<String, McpServerConfig>,
    /// Process-binding provenance for each currently discovered server in this
    /// snapshot, re-recorded into the in-process provenance cache on
    /// `capability_snapshot()`.
    server_process_bindings: Vec<([u8; 32], process_binding::McpProcessBinding)>,
    /// One-shot baseline seeded from an authenticated parent catalog in a
    /// `session-worker` OS process; consumed on the worker's initial discovery.
    process_baseline: Option<process_binding::ProcessBaseline>,
}

struct StdioSession {
    // Actual launch inputs, never printed; session names alone do not bind a destination.
    launch: McpServerConfig,
    client: McpClient,
    registration: crate::runtime::registry::WorkGuard,
    /// The list listener (`listen.rs`) of this session, aborted with it.
    tools_listener: Option<tokio::task::AbortHandle>,
    // Identity of this session within the tool: a holder of an older
    // generation must not reset a newer session in the same slot.
    generation: u64,
}

impl StdioSession {
    async fn close(mut self) {
        if let Some(listener) = self.tools_listener.take() {
            listener.abort();
        }
        if matches!(
            self.client.close_with_timeout(MCP_STDIO_CLOSE_TIMEOUT).await,
            Ok(Some(_))
        ) {
            self.registration.mark_reaped();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerRuntimeInfo {
    pub name: String,
    pub transport: String,
    pub status: String,
    pub tool_count: usize,
    pub tools: Vec<String>,
    pub tool_details: Vec<McpToolDetail>,
    pub last_error: Option<String>,
    pub last_refresh_at: Option<String>,
    /// Resources the server listed in its last relist after a
    /// `resources/list_changed`; absent until such a relist ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_count: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRuntimeSnapshot {
    pub servers: Vec<McpServerRuntimeInfo>,
    pub config_error: Option<String>,
    pub initialized: bool,
    pub last_refresh_at: Option<String>,
}

/// One sentence per workspace `mcp.json` entry under `workspace_dir` that
/// did not start as written, with its remedy, for `prx doctor` (D-088 C-7).
/// Reads the file only; starts nothing.
#[must_use]
/// `level` is the configured autonomy level the registry would run at.
pub fn workspace_server_notes(
    base: &McpConfig,
    workspace_dir: &Path,
    level: crate::security::AutonomyLevel,
) -> Vec<String> {
    McpTool::new_detached(
        Arc::new(SecurityPolicy {
            autonomy: level,
            ..SecurityPolicy::default()
        }),
        base.clone(),
        workspace_dir.to_path_buf(),
    )
    .workspace_server_notes()
}

/// Generic MCP proxy tool.
///
/// Behavior:
/// - Loads base MCP config from `config.toml`.
/// - Applies live overrides from `<workspace>/mcp.json` when present.
/// - Auto-discovers remote tools via MCP `list_tools`.
/// - Exposes dynamic per-tool aliases: `<prefix>__<server>__<tool>`.
pub struct McpTool {
    security: Arc<SecurityPolicy>,
    base_config: McpConfig,
    mcp_json_path: PathBuf,
    /// Where each stdio server gets its dedicated working directory
    /// (`<launch_root>/<server>-<hash>`) unless config.toml sets
    /// `working_dir`. `None` (no configuration directory): a stdio server
    /// without `working_dir` is refused, never started in the workspace
    /// (D-095 N-4).
    launch_root: Option<PathBuf>,
    state: RwLock<RuntimeState>,
    stdio_sessions: Mutex<HashMap<String, StdioSessionSlot>>,
    /// Source of `StdioSession::generation`: identifies one stdio session.
    stdio_generation: AtomicU64,
    /// The persistent connection of each HTTP server (see `http_session`).
    http_sessions: HttpSessions,
    /// Servers a later configuration generation no longer runs: their
    /// sessions were stopped and this tool never starts them again
    /// (D-095 M-2).
    retired: Mutex<HashSet<String>>,
    /// Servers whose tool or resource list a listener reported changed (see `listen`).
    stale: listen::StaleSet,
    /// The `ttlMs` deadline of each server without a listener: rediscovery
    /// at the next refresh once it passes.
    ttl_due: Mutex<HashMap<String, Instant>>,
    lifecycle: tokio::sync::RwLock<()>,
}

pub struct McpStatusTool {
    mcp: Arc<McpTool>,
}

/// A currently discovered, allowed MCP capability with its exact schema.
/// Reading this snapshot does not refresh a server or start a process.
#[derive(Debug, Clone)]
pub(crate) struct McpCapabilitySpec {
    pub server: String,
    pub tool: String,
    pub spec: ToolSpec,
    /// Digest of the effective launch/routing config. Raw env values never
    /// leave the MCP tool or appear in catalog diagnostics.
    pub state_digest: [u8; 32],
    /// Hidden from and refused to callers below Full (see `level_view`).
    pub full_only: bool,
}

impl McpStatusTool {
    pub const fn new(mcp: Arc<McpTool>) -> Self {
        Self { mcp }
    }
}

/// Whether two definitions start the same process (or reach the same HTTP
/// endpoint): everything but the tool filters and the request timeout.
fn same_launch(a: &McpServerConfig, b: &McpServerConfig) -> bool {
    a.transport == b.transport
        && a.command == b.command
        && a.args == b.args
        && a.url == b.url
        && a.env == b.env
        && a.headers == b.headers
        && a.ca_cert_path == b.ca_cert_path
        && a.startup_timeout_ms == b.startup_timeout_ms
        && a.working_dir == b.working_dir
}

/// Put an MCP stdio server's child into the runtime work registry.
///
/// The transport owns the child, so the ledger row is bound to the returned
/// guard's scope instead of to a `Child` we hold. The pid doubles as the group
/// id because the command is spawned with `process_group(0)`.
fn register_mcp_child(server_name: &str, transport: &TokioChildProcess) -> crate::runtime::registry::WorkGuard {
    let pid = transport.id();
    let pgid = pid.and_then(|pid| i32::try_from(pid).ok()).filter(|pid| *pid > 0);
    crate::runtime::registry::register_process(&format!("mcp:{server_name}"), pid, pgid)
}

impl McpTool {
    pub fn new(security: Arc<SecurityPolicy>, base_config: McpConfig, workspace_dir: PathBuf) -> Self {
        usage::attach_workspace(&workspace_dir);
        Self::new_detached(security, base_config, workspace_dir)
    }

    fn new_detached(security: Arc<SecurityPolicy>, base_config: McpConfig, workspace_dir: PathBuf) -> Self {
        let state = RuntimeState {
            mcp_state_epoch: 0,
            effective_config: base_config.clone(),
            mcp_json_mtime: None,
            initialized: false,
            discovered_tools: HashMap::new(),
            server_generations: HashMap::new(),
            server_eras: HashMap::new(),
            discovery_errors: HashMap::new(),
            resource_counts: HashMap::new(),
            config_error: None,
            last_refresh_attempt: None,
            last_relist_at: None,
            catalog_snapshot: super::SharedToolCatalogSnapshot::default(),
            capability_specs: Vec::new(),
            full_level: security.autonomy == crate::security::AutonomyLevel::Full,
            keep_full_only: false,
            below_full: HashMap::new(),
            server_process_bindings: Vec::new(),
            process_baseline: None,
        };

        let tool = Self {
            security,
            base_config,
            mcp_json_path: workspace_dir.join(MCP_JSON_FILE),
            launch_root: None,
            state: RwLock::new(state),
            stdio_sessions: Mutex::new(HashMap::new()),
            stdio_generation: AtomicU64::new(0),
            http_sessions: Mutex::new(HashMap::new()),
            retired: Mutex::new(HashSet::new()),
            stale: Arc::new(Mutex::new(listen::StaleMarks::default())),
            ttl_due: Mutex::new(HashMap::new()),
            lifecycle: tokio::sync::RwLock::new(()),
        };
        tool.rebuild_catalog_snapshot();
        tool
    }

    /// Start stdio servers in dedicated directories under `launch_root`
    /// (production: `mcp/` beside `config.toml`, which the agent's workspace
    /// tools do not reach), never in the directory PRX was started from
    /// (D-088 C-3). Without it, only a server with an absolute `working_dir`
    /// starts (D-095 N-4).
    #[must_use]
    pub fn with_launch_root(mut self, launch_root: PathBuf) -> Self {
        self.launch_root = Some(launch_root);
        self
    }

    /// The servers this tool's configuration runs now, with their
    /// definitions: `config.toml` with the workspace `mcp.json` applied
    /// (`config.toml` alone when `mcp.json` is unreadable). Reads files
    /// only; starts nothing.
    fn effective_servers(&self) -> HashMap<String, McpServerConfig> {
        match self.load_workspace_overlay(&mut HashMap::new()) {
            Ok(Some((config, _))) => config.servers,
            Ok(None) | Err(_) => self.base_config.servers.clone(),
        }
    }

    /// The servers `next` runs exactly as this tool launches them: same
    /// transport, command, arguments, URL, environment, startup timeout,
    /// working directory and launch root. A server whose launch definition
    /// changed is not among them, so the process running the old
    /// definition is stopped when `next` replaces this tool (D-097 M-3).
    pub fn servers_launched_alike(&self, next: &Self) -> HashSet<String> {
        if self.launch_root != next.launch_root {
            return HashSet::new();
        }
        let ours = self.effective_servers();
        next.effective_servers()
            .into_iter()
            .filter(|(name, theirs)| ours.get(name).is_some_and(|mine| same_launch(mine, theirs)))
            .map(|(name, _)| name)
            .collect()
    }

    /// Stop every server of this tool that `keep` does not name, and never
    /// start it again from this tool (D-095 M-2). A configuration change
    /// that narrows `mcp.workspace_servers` or removes a server replaces this
    /// tool; turns pinned to the old generation may still hold it, so its
    /// sessions do not end on their own. Waits for calls in flight (they
    /// hold the lifecycle lock), then closes each session, which ends the
    /// child process. Returns how many running sessions were stopped.
    pub async fn retire_servers_except(&self, keep: &HashSet<String>) -> usize {
        let _lifecycle = self.lifecycle.write().await;
        let mut names = self
            .state
            .read()
            .effective_config
            .servers
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        names.extend(self.base_config.servers.keys().cloned());
        names.extend(self.stdio_sessions.lock().keys().cloned());
        names.extend(self.http_sessions.lock().keys().cloned());
        names.retain(|name| !keep.contains(name));
        names.sort();
        names.dedup();
        self.retired.lock().extend(names.iter().cloned());
        let slots = {
            let mut sessions = self.stdio_sessions.lock();
            names
                .iter()
                .filter_map(|name| sessions.remove(name))
                .collect::<Vec<_>>()
        };
        let mut stopped = 0;
        for slot in slots {
            let session = slot.lock().await.take();
            if let Some(session) = session {
                session.close().await;
                stopped += 1;
            }
        }
        stopped + http_session::close_sessions(&self.http_sessions, Some(names.as_slice())).await
    }

    /// Return runtime-discovered tools grouped by server name.
    /// Each entry is `(tool_name, description)`.
    pub fn list_discovered_tools(&self) -> HashMap<String, Vec<(String, Option<String>)>> {
        let state = self.state.read();
        let mut result = HashMap::new();
        for (server_name, tools) in &state.discovered_tools {
            let entries: Vec<(String, Option<String>)> = tools
                .iter()
                .map(|(name, meta)| (name.clone(), meta.description.clone()))
                .collect();
            result.insert(server_name.clone(), entries);
        }
        result
    }

    /// Publish fixture discovery through the real state/snapshot producer, with
    /// no transport configured and no remote discovery or process launch.
    #[cfg(test)]
    pub(crate) fn test_publish_inventory(&self, server: &str, count: usize) -> anyhow::Result<()> {
        anyhow::ensure!(
            [0, 1, 2, 16, 17, 64, 65, 256, 257, 512, 513].contains(&count),
            "unsupported fixture inventory"
        );
        let tools = (0..count)
            .map(|index| {
                (
                    format!("inventory_{index:04}"),
                    DiscoveredToolMeta {
                        description: Some("Read neutral fixture metadata".into()),
                        input_schema: Some(
                            json!({"type":"object","properties":{"ordinal":{"type":"integer","const":index}}}),
                        ),
                        ..Default::default()
                    },
                )
            })
            .collect();
        self.test_publish_discovery(server, tools)
    }

    /// Publish fixture discovery of the named tools on one server, through the
    /// same producer as [`Self::test_publish_inventory`].
    #[cfg(test)]
    pub(crate) fn test_publish_tools(&self, server: &str, names: &[&str]) -> anyhow::Result<()> {
        let tools = names
            .iter()
            .map(|name| {
                (
                    (*name).to_owned(),
                    DiscoveredToolMeta {
                        description: Some("Neutral fixture tool".into()),
                        input_schema: Some(json!({"type":"object","properties":{}})),
                        ..Default::default()
                    },
                )
            })
            .collect();
        self.test_publish_discovery(server, tools)
    }

    #[cfg(test)]
    fn test_publish_discovery(&self, server: &str, tools: HashMap<String, DiscoveredToolMeta>) -> anyhow::Result<()> {
        let mut state = self.state.write();
        let config = state
            .effective_config
            .servers
            .get(server)
            .ok_or_else(|| anyhow::anyhow!("fixture server missing"))?;
        anyhow::ensure!(
            config.command.is_none() && config.url.is_none(),
            "fixture transport must be absent"
        );
        state.discovered_tools.insert(server.to_owned(), tools);
        state.mcp_state_epoch = state
            .mcp_state_epoch
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("fixture epoch exhausted"))?;
        state.initialized = true;
        Self::publish_catalog_snapshot(&mut state, self.spec());
        Ok(())
    }

    pub(crate) fn capability_snapshot(&self) -> Vec<McpCapabilitySpec> {
        let state = self.state.read();
        for &(digest, binding) in &state.server_process_bindings {
            process_binding::record(digest, binding);
        }
        state.capability_specs.clone()
    }

    fn rebuild_catalog_snapshot(&self) {
        Self::publish_catalog_snapshot(&mut self.state.write(), self.spec());
    }

    fn publish_catalog_snapshot(state: &mut RuntimeState, root: ToolSpec) {
        let (capabilities, server_process_bindings) = Self::build_capability_specs_from_state(state);
        let mut specs = Vec::with_capacity(capabilities.len() + 1);
        specs.push((root, None));
        specs.extend(
            capabilities
                .iter()
                .map(|item| (item.spec.clone(), Some(item.state_digest))),
        );
        state.catalog_snapshot = super::SharedToolCatalogSnapshot::new(specs);
        state.capability_specs = capabilities;
        state.server_process_bindings = server_process_bindings;
    }

    #[cfg(test)]
    fn capability_specs_from_state(state: &RuntimeState) -> Vec<McpCapabilitySpec> {
        Self::build_capability_specs_from_state(state).0
    }

    fn build_capability_specs_from_state(
        state: &RuntimeState,
    ) -> (
        Vec<McpCapabilitySpec>,
        Vec<([u8; 32], process_binding::McpProcessBinding)>,
    ) {
        let mut snapshot = Vec::new();
        let mut server_bindings = Vec::new();
        // Epoch exhaustion cannot re-authorize an old reference.
        if state.mcp_state_epoch == u64::MAX {
            return (snapshot, server_bindings);
        }
        // One table over every server, so an alias is unique across servers as well.
        let aliases = alias::alias_table(state.discovered_tools.iter().filter_map(|(server, tools)| {
            let config = state.effective_config.servers.get(server)?;
            let names: Vec<&str> = tools.keys().map(String::as_str).collect();
            Some((server.as_str(), config.tool_name_prefix.as_str(), names))
        }));
        for (server, tools) in &state.discovered_tools {
            let Some(server_config) = state.effective_config.servers.get(server) else {
                continue;
            };
            let generation = state.server_generations.get(server).copied().unwrap_or(0);
            // Generation exhaustion fails closed for this server, like the epoch rule above.
            if generation == u64::MAX {
                continue;
            }
            let Some(config_bytes) = process_binding::canonical_server_config_bytes(server_config) else {
                continue;
            };
            let state_digest = process_binding::state_digest(state.mcp_state_epoch, generation, &config_bytes);
            let binding = process_binding::McpProcessBinding {
                config_digest: process_binding::config_digest(&config_bytes),
                state_epoch: state.mcp_state_epoch,
                server_generation: generation,
            };
            process_binding::record(state_digest, binding);
            server_bindings.push((state_digest, binding));
            for (tool, metadata) in tools {
                let Some(alias_name) = aliases.get(server).and_then(|names| names.get(tool)) else {
                    continue;
                };
                // At Full the per-server allow/deny lists are ignored. Below
                // Full a filtered tool is dropped, or kept for Full callers.
                let full_only = !state.full_level && state.tool_full_only(server, server_config, tool);
                if full_only && !state.keep_full_only {
                    continue;
                }
                snapshot.push(McpCapabilitySpec {
                    server: server.clone(),
                    tool: tool.clone(),
                    state_digest,
                    full_only,
                    spec: ToolSpec {
                        name: alias_name.clone(),
                        description: metadata
                            .description
                            .clone()
                            .or_else(|| metadata.title.clone())
                            .unwrap_or_else(|| format!("MCP tool '{tool}' from server '{server}'")),
                        parameters: metadata
                            .input_schema
                            .clone()
                            .unwrap_or_else(|| json!({"type":"object","properties":{}})),
                    },
                });
            }
        }
        snapshot.sort_by(|left, right| left.spec.name.cmp(&right.spec.name));
        (snapshot, server_bindings)
    }

    pub fn runtime_snapshot(&self) -> McpRuntimeSnapshot {
        let state = self.state.read();
        let last_refresh_at = state
            .last_refresh_attempt
            .max(state.last_relist_at)
            .map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339());
        let mut servers = state
            .effective_config
            .servers
            .iter()
            .map(|(name, config)| {
                let mut tools = state
                    .discovered_tools
                    .get(name)
                    .map(|entries| entries.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                tools.sort();
                let tool_details = state
                    .discovered_tools
                    .get(name)
                    .map(client::detail_list)
                    .unwrap_or_default();
                let last_error = state.discovery_errors.get(name).cloned();
                let status = if last_error.is_some() {
                    "error"
                } else if state.discovered_tools.contains_key(name) {
                    "healthy"
                } else if state.initialized {
                    "unavailable"
                } else {
                    "configured"
                };
                McpServerRuntimeInfo {
                    name: name.clone(),
                    transport: match config.transport {
                        McpTransport::Stdio => "stdio",
                        McpTransport::Http => "http",
                    }
                    .to_string(),
                    status: status.to_string(),
                    tool_count: tools.len(),
                    tools,
                    tool_details,
                    last_error,
                    last_refresh_at: last_refresh_at.clone(),
                    resource_count: state.resource_counts.get(name).copied(),
                }
            })
            .collect::<Vec<_>>();
        servers.sort_by(|left, right| left.name.cmp(&right.name));
        McpRuntimeSnapshot {
            servers,
            config_error: state.config_error.clone(),
            initialized: state.initialized,
            last_refresh_at,
        }
    }

    pub fn server_runtime_info(&self) -> Vec<McpServerRuntimeInfo> {
        self.runtime_snapshot().servers
    }

    pub fn config_error(&self) -> Option<String> {
        self.state.read().config_error.clone()
    }

    /// Strip PRX's runtime-only arguments off an argument object about to be
    /// forwarded to a third-party MCP server.
    ///
    /// The alias form of this tool forwards its whole root argument object, and
    /// by the time a tool runs the runtime has injected `_prx_scope` (workspace,
    /// owner and principal ids), `_prx_scope_vouched` and the approval grant. An
    /// external MCP server is an untrusted process: handing it PRX's internal
    /// identity leaks it, and handing it a grant hands over a replayable
    /// authorization token. `strip_runtime_only_args` is the single source of
    /// truth for which keys those are, so a runtime key added later is covered
    /// here for free.
    fn scrub_forwarded_arguments(
        arguments: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> Option<serde_json::Map<String, serde_json::Value>> {
        arguments.map(|mut arguments| {
            crate::tools::execution::strip_runtime_only_args(&mut arguments);
            arguments
        })
    }

    // ── Security helpers ────────────────────────────────────────────

    /// Validate that an HTTP/SSE URL does not target private or local addresses.
    ///
    /// Reuses the SSRF defense from [`super::http_request`]: extracts the host,
    /// then checks for loopback, RFC-1918 private ranges, link-local, multicast,
    /// and DNS-rebinding (resolved IPs).  Returns `Ok(())` when the host is
    /// globally routable, or an error describing the block reason.
    fn validate_http_url(url: &str) -> anyhow::Result<()> {
        let host = super::http_request::extract_host(url)?;
        if super::http_request::is_private_or_local_host(&host) {
            bail!("SSRF blocked: MCP HTTP URL resolves to a private/local address (host: {host})");
        }
        Ok(())
    }

    /// [`Self::validate_http_url`] below Full. At Full (`full`) private,
    /// loopback and link-local hosts are allowed; userinfo and unspecified or
    /// multicast hosts are refused at every level.
    fn validate_http_target(url: &str, full: bool) -> anyhow::Result<()> {
        if !full {
            return Self::validate_http_url(url);
        }
        let host = super::http_request::extract_host(url)?;
        if super::http_request::is_unroutable_host(&host) {
            bail!("MCP HTTP URL targets an unspecified or multicast address (host: {host})");
        }
        Ok(())
    }

    /// Whether this registry runs at Full (its held policy's level). Used
    /// for load-time decisions, which have no call.
    fn full(&self) -> bool {
        self.security.autonomy == crate::security::AutonomyLevel::Full
    }

    /// Whether the current call runs at Full: the per-call level the
    /// execution service set, else the held policy's level. Used for
    /// dispatch-time decisions.
    fn call_full(&self) -> bool {
        crate::tools::effective_autonomy::call_policy(&self.security).autonomy == crate::security::AutonomyLevel::Full
    }

    /// Validate that a stdio server's command is safe to execute.
    ///
    /// A command is allowed if:
    /// 1. The server is pre-registered in `base_config.servers` **AND** the
    ///    command matches the one in base_config (prevents same-name override), OR
    /// 2. The command is a bare name (no path separators) that appears in
    ///    `ALLOWED_MCP_COMMANDS` (common MCP launchers).
    ///
    /// Commands containing path separators (`/` or `\`) are **always rejected**
    /// for non-pre-registered servers, preventing basename whitelist bypass
    /// (e.g. `/tmp/node` would no longer match the "node" whitelist entry).
    ///
    /// Returns `true` if the command is allowed, `false` otherwise.
    fn is_command_allowed(&self, server_name: &str, command: &str) -> bool {
        // Check 1: server is pre-registered in the global config (config.toml).
        // Only allow if the command matches the base_config command exactly.
        if let Some(base_server) = self.base_config.servers.get(server_name) {
            return base_server.command.as_deref() == Some(command);
        }

        // Check 2: reject any command containing path separators.
        // This prevents basename whitelist bypass (e.g. "/tmp/node" matching "node").
        if command.contains('/') || command.contains('\\') {
            return false;
        }

        // Check 3: bare command name must be a well-known MCP launcher.
        ALLOWED_MCP_COMMANDS.contains(command)
    }

    /// Remove every variable a workspace may not set from a server config's
    /// env map: dynamic-loader variables (`LD_*`, `DYLD_*`, ...),
    /// interpreter start-up hooks and `PATH`, matched by name and by prefix
    /// in any case through the shared launch classifier
    /// (`config::mcp_launch::classify_variable`, D-049 E). Returns the
    /// removed names (for logging; never a value).
    fn sanitize_env_vars(env: &mut HashMap<String, String>) -> Vec<String> {
        let mut removed = Vec::new();
        env.retain(
            |key, _| match crate::config::mcp_launch::classify_variable(key).refusal() {
                Some(_) => {
                    removed.push(key.clone());
                    false
                }
                None => true,
            },
        );
        removed.sort();
        removed
    }

    // ── Config loading ──────────────────────────────────────────────

    #[cfg(test)]
    fn load_effective_config_from_json(&self) -> anyhow::Result<Option<McpConfig>> {
        Ok(self.load_effective_config_with_view()?.map(|(config, _)| config))
    }

    /// The effective config and, with `keep_full_only`, the narrowed view
    /// of the servers the workspace `mcp.json` narrows.
    fn load_effective_config_with_view(&self) -> anyhow::Result<Option<(McpConfig, HashMap<String, McpServerConfig>)>> {
        let mut below_full = HashMap::new();
        Ok(self
            .load_workspace_overlay(&mut below_full)?
            .map(|(config, _)| (config, below_full)))
    }

    /// One sentence per workspace `mcp.json` entry that did not start as
    /// written (blocked, disabled or trimmed), each with its remedy; empty
    /// without an `mcp.json`. Names and transports only, never a value
    /// (D-088 C-7). `mcp_status` and `prx doctor` report these.
    pub fn workspace_server_notes(&self) -> Vec<String> {
        match self.load_workspace_overlay(&mut HashMap::new()) {
            Ok(Some((_, notes))) => notes,
            Ok(None) => Vec::new(),
            Err(error) => vec![format!(
                "workspace mcp.json at {} could not be read ({error}); only the servers config.toml defines run",
                self.mcp_json_path.display()
            )],
        }
    }

    fn file_mtime(path: &Path) -> anyhow::Result<Option<SystemTime>> {
        if !path.exists() {
            return Ok(None);
        }
        let metadata = std::fs::metadata(path)?;
        Ok(metadata.modified().ok())
    }

    fn resolve_server<'a>(cfg: &'a McpConfig, name: &str) -> anyhow::Result<&'a McpServerConfig> {
        let Some(server) = cfg.servers.get(name) else {
            bail!("Unknown MCP server '{name}'");
        };

        Ok(server)
    }

    fn tool_allowed(server: &McpServerConfig, tool_name: &str) -> bool {
        if server.deny_tools.iter().any(|t| t == tool_name) {
            return false;
        }

        if server.allow_tools.is_empty() {
            return true;
        }

        server.allow_tools.iter().any(|t| t == tool_name)
    }

    /// The command of a stdio MCP server, for both of its launch paths
    /// (discovery and call sessions).
    ///
    /// The child starts from a cleared environment: it inherits only the
    /// launch allowlist of PRX's own environment (`PATH`, `HOME`, `LANG`,
    /// `LC_*`, `TMPDIR`) plus the server's configured `env`, never the rest
    /// (provider keys exported in PRX's shell, other tools' tokens) (D-045,
    /// `config::mcp_launch`). It runs in its own process group, matching
    /// every other child PRX spawns, so an MCP server that forks helpers of
    /// its own can be ended as a whole, and it is killed when its handle is
    /// dropped. It starts in `working_dir` (its dedicated or configured
    /// directory), never in PRX's own working directory (D-088 C-3).
    fn stdio_command(server: &McpServerConfig, command: &str, working_dir: &Path) -> Command {
        let mut cmd = Command::new(command);
        cmd.args(&server.args);
        cmd.current_dir(working_dir);
        cmd.env_clear();
        cmd.envs(crate::config::mcp_launch::launch_environment(
            std::env::vars_os(),
            &server.env,
        ));
        cmd.kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        cmd
    }

    /// The working directory of stdio server `server_name` (D-088 C-3,
    /// D-095 N-4): the operator's absolute `working_dir`, which must be an
    /// existing directory and not a symlink, or else its dedicated directory
    /// under `launch_root`, created owner-only. A symlink or a non-directory
    /// where the dedicated directory (or its root) should be is refused,
    /// never followed or `chmod`ed. Without a launch root, a server without
    /// `working_dir` is refused.
    async fn prepare_launch_directory(
        launch_root: Option<&Path>,
        server_name: &str,
        server: &McpServerConfig,
    ) -> anyhow::Result<PathBuf> {
        let refuse_link = |path: &Path, what: &str| -> anyhow::Result<bool> {
            crate::config::mcp_launch::existing_real_directory(path, what)
                .map_err(|error| anyhow::anyhow!("MCP server '{}': {error}", server_name.escape_default()))
        };
        if server.working_dir.is_some() {
            let dir =
                crate::config::mcp_launch::launch_directory(Path::new(""), server_name, server.working_dir.as_deref())
                    .map_err(|error| anyhow::anyhow!(error))?;
            if !refuse_link(&dir, "working_dir")? {
                bail!(
                    "MCP server '{}': its working_dir {} does not exist",
                    server_name.escape_default(),
                    dir.display()
                );
            }
            return Ok(dir);
        }
        let Some(root) = launch_root else {
            bail!(
                "MCP server '{}' has no launch directory: PRX starts a stdio server in `mcp/<server>` beside \
                 config.toml, and this process has no configuration directory; set an absolute `working_dir`",
                server_name.escape_default()
            );
        };
        let dir = crate::config::mcp_launch::launch_directory(root, server_name, None)
            .map_err(|error| anyhow::anyhow!(error))?;
        crate::config::mcp_launch::prepare_launch_directory(root, &dir)
            .await
            .map_err(|error| anyhow::anyhow!("MCP server '{}': {error}", server_name.escape_default()))?;
        Ok(dir)
    }

    async fn discover_server_tools_stdio(
        server_name: &str,
        server: &McpServerConfig,
        launch_root: Option<&Path>,
        era: Option<McpEra>,
    ) -> anyhow::Result<(HashMap<String, DiscoveredToolMeta>, McpEra, Option<u64>)> {
        let command = server
            .command
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| anyhow::anyhow!("MCP server '{server_name}' uses stdio but command is missing"))?;

        let working_dir = Self::prepare_launch_directory(launch_root, server_name, server).await?;
        let startup_timeout = Duration::from_millis(server.startup_timeout_ms);
        let mut era = era;
        let mut attempt: u8 = 0;
        let (client, learnt, _registration) = loop {
            let cmd = Self::stdio_command(server, command, &working_dir);

            // `TokioChildProcess::new` deliberately replaces the command's stderr
            // with `inherit`, even if callers configured it beforehand. Use the
            // builder override so package-manager notices cannot corrupt ratatui's
            // alternate screen. MCP/transport failures still surface structurally.
            let (transport, _stderr) = TokioChildProcess::builder(cmd).stderr(Stdio::null()).spawn()?;
            let registration = register_mcp_child(server_name, &transport);
            match lifecycle::start(server_name, transport, None, era, startup_timeout).await {
                Ok((client, learnt)) => break (client, learnt, registration),
                // At most three attempts, each in a freshly spawned process.
                Err(error) => {
                    let Some(next) = lifecycle::next_attempt_era(attempt, era, &error) else {
                        return Err(error);
                    };
                    lifecycle::note_retry(server_name, next);
                    attempt = attempt.saturating_add(1);
                    era = next;
                }
            }
        };

        // The listing runs under the lifecycle write lock, so a server that
        // never answers is bounded by its request timeout. On expiry the client
        // is dropped like on a failed listing: its service task closes the
        // child's stdin and kills the child if it does not exit.
        let request_timeout = Duration::from_millis(server.bounded_request_timeout_ms());
        let _trace = usage::scope_paginated_request(server_name, "tools/list");
        let list = tokio::time::timeout(request_timeout, client.peer().list_all_tools_with_cache_hint())
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "MCP tool listing timed out after {} ms",
                    server.bounded_request_timeout_ms()
                )
            })??;
        let _ = client.cancel().await;

        let tools = list
            .items
            .into_iter()
            .map(|tool| (tool.name.to_string(), discovered_tool_meta(tool)))
            .collect::<HashMap<_, _>>();

        Ok((tools, learnt, list.ttl_ms))
    }

    async fn discover_server_tools(
        server_name: &str,
        server: &McpServerConfig,
        launch_root: Option<&Path>,
        full: bool,
        era: Option<McpEra>,
        http_sessions: &HttpSessions,
        stale: &listen::StaleSet,
    ) -> anyhow::Result<(HashMap<String, DiscoveredToolMeta>, McpEra, Option<u64>)> {
        match server.transport {
            McpTransport::Stdio => Self::discover_server_tools_stdio(server_name, server, launch_root, era).await,
            McpTransport::Http => {
                Self::discover_server_tools_http(server_name, server, full, era, http_sessions, stale).await
            }
        }
    }

    /// Remember the era `server_name` answered with, or forget it when `era` is `None`.
    fn record_server_era(&self, server_name: &str, era: Option<McpEra>) {
        let mut state = self.state.write();
        match era {
            Some(era) => {
                state.server_eras.insert(server_name.to_string(), era);
            }
            None => {
                state.server_eras.remove(server_name);
            }
        }
    }

    async fn call_stdio(
        &self,
        server_name: &str,
        server: &McpServerConfig,
        tool_name: &str,
        arguments: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> anyhow::Result<(bool, String)> {
        let command = server
            .command
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| anyhow::anyhow!("MCP server '{server_name}' uses stdio but command is missing"))?;

        let startup_timeout = Duration::from_millis(server.startup_timeout_ms);
        let request_timeout = server.request_timeout_ms.map(Duration::from_millis);

        let slot = {
            let mut sessions = self.stdio_sessions.lock();
            Arc::clone(
                sessions
                    .entry(server_name.to_string())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None))),
            )
        };
        let mut session = slot.lock().await;
        if session
            .as_ref()
            .is_some_and(|active| !same_launch(&active.launch, server))
        {
            bail!("MCP stdio session launch differs from the captured configuration; refresh is required");
        }

        if session
            .as_ref()
            .is_some_and(|session| session.client.is_closed() || session.client.is_transport_closed())
        {
            if let Some(stale) = session.take() {
                stale.close().await;
            }
        }

        if session.is_none() {
            let working_dir = Self::prepare_launch_directory(self.launch_root.as_deref(), server_name, server).await?;
            let mut era = self.state.read().server_eras.get(server_name).copied();
            let mut attempt: u8 = 0;
            let (client, learnt, registration) = loop {
                let cmd = Self::stdio_command(server, command, &working_dir);

                // See `discover_stdio`: the builder override is required because
                // the convenience constructor always inherits stderr.
                let (transport, _stderr) = TokioChildProcess::builder(cmd).stderr(Stdio::null()).spawn()?;
                let registration = register_mcp_child(server_name, &transport);
                match lifecycle::start(server_name, transport, None, era, startup_timeout).await {
                    Ok((client, learnt)) => break (client, learnt, registration),
                    // At most three attempts, each in a freshly spawned process.
                    Err(error) => {
                        let Some(next) = lifecycle::next_attempt_era(attempt, era, &error) else {
                            return Err(error);
                        };
                        lifecycle::note_retry(server_name, next);
                        attempt = attempt.saturating_add(1);
                        era = next;
                        self.record_server_era(server_name, None);
                    }
                }
            };
            self.record_server_era(server_name, Some(learnt));
            let tools_listener = listen::spawn_list_listener(server_name, client.peer().clone(), learnt, &self.stale);
            *session = Some(StdioSession {
                launch: server.clone(),
                client,
                registration,
                tools_listener,
                generation: self.stdio_generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            });
        }

        let Some(active_session) = session.as_ref() else {
            bail!("MCP stdio session for '{server_name}' was not initialized");
        };
        if tool_name == ATTACH_ONLY {
            return Ok((true, String::new()));
        }
        let client = &active_session.client;

        let _trace = usage::scope_tool_call(server_name, tool_name);
        let result = match within(
            request_timeout,
            client.call_tool_once(Self::call_tool_params(tool_name, arguments)),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => {
                if let Some(failed) = session.take() {
                    failed.close().await;
                }
                return Err(anyhow::anyhow!(
                    "MCP call timed out after {} ms; stdio session was reset and the call was not replayed",
                    server.request_timeout_ms.unwrap_or_default()
                ));
            }
        };

        match result {
            Ok(response) => {
                let rendered = render_call_response(server_name, response)?;
                tracing::debug!(
                    server = server_name,
                    tool = tool_name,
                    result_bytes = rendered.1.len(),
                    "MCP call_stdio: result received"
                );
                Ok(rendered)
            }
            Err(e) => {
                tracing::warn!(server = server_name, tool = tool_name, error = %e, "MCP call_stdio: error");
                if matches!(
                    e,
                    rmcp::service::ServiceError::TransportSend(_)
                        | rmcp::service::ServiceError::TransportClosed
                        | rmcp::service::ServiceError::Cancelled { .. }
                        | rmcp::service::ServiceError::Timeout { .. }
                ) && let Some(failed) = session.take()
                {
                    failed.close().await;
                }
                Err(e.into())
            }
        }
    }

    async fn close_stdio_sessions(&self) {
        let sessions = {
            let mut sessions = self.stdio_sessions.lock();
            sessions.drain().map(|(_, slot)| slot).collect::<Vec<_>>()
        };

        for slot in sessions {
            let session = {
                let mut session = slot.lock().await;
                session.take()
            };
            if let Some(session) = session {
                session.close().await;
            }
        }
    }

    async fn refresh_runtime_state(&self, force: bool) {
        let _lifecycle = self.lifecycle.write().await;
        let file_mtime = Self::file_mtime(&self.mcp_json_path).ok().flatten();
        let (current_mtime, initialized, has_errors, last_refresh_attempt) = {
            let state = self.state.read();
            (
                state.mcp_json_mtime,
                state.initialized,
                !state.discovery_errors.is_empty(),
                state.last_refresh_attempt,
            )
        };

        // Skip if already initialized and config file hasn't changed.
        // Note: `None == None` when there is no mcp.json — we must NOT skip on the
        // very first call (before `initialized` is set to true), otherwise tools are
        // never discovered when the user relies purely on config.toml.
        if !force && initialized && file_mtime == current_mtime {
            if !has_errors
                || last_refresh_attempt
                    .and_then(|attempt| attempt.elapsed().ok())
                    .is_some_and(|elapsed| elapsed < MCP_DISCOVERY_RETRY_BACKOFF)
            {
                if self.freshness_due() {
                    self.refresh_stale_servers().await;
                }
                return;
            }
        }

        // A forced refresh or config change is an explicit lifecycle boundary:
        // close stateful stdio servers before rediscovery so calls cannot retain
        // stale configuration or browser/session state from the old generation.
        self.close_stdio_sessions().await;
        http_session::close_sessions(&self.http_sessions, None).await;

        let (new_config, below_full, config_error) = match self.load_effective_config_with_view() {
            Ok(Some((from_file, below_full))) => (from_file, below_full, None),
            Ok(None) => (self.base_config.clone(), HashMap::new(), None),
            Err(error) => {
                tracing::warn!(path = %self.mcp_json_path.display(), error = %error, "MCP config reload failed");
                (self.base_config.clone(), HashMap::new(), Some(error.to_string()))
            }
        };

        // Every server is listed again below through a fresh connection, so the
        // stale marks and deadlines of the previous generation are void. Marks
        // that arrive during this loop are kept and cost one extra list.
        self.stale.lock().clear();
        self.ttl_due.lock().clear();

        let mut discovered = HashMap::new();
        let mut eras = HashMap::new();
        let mut discovery_errors = HashMap::new();
        let mut ttl_deadlines = HashMap::new();
        let retired = self.retired.lock().clone();
        for (server_name, server) in new_config.servers.iter().filter(|(name, _)| !retired.contains(*name)) {
            match Self::discover_server_tools(
                server_name,
                server,
                self.launch_root.as_deref(),
                self.full(),
                None,
                &self.http_sessions,
                &self.stale,
            )
            .await
            {
                Ok((tools, era, ttl_ms)) => {
                    discovered.insert(server_name.clone(), tools);
                    eras.insert(server_name.clone(), era);
                    if let Some(deadline) = listen::ttl_deadline(ttl_ms) {
                        ttl_deadlines.insert(server_name.clone(), deadline);
                    }
                }
                Err(error) => {
                    // A transport error quotes the server URL, userinfo
                    // included; neither the log nor the status API shows it.
                    let error = crate::security::redaction::redact_provider_text(&error.to_string());
                    tracing::warn!(server = server_name, error = %error, "MCP tool discovery failed");
                    discovery_errors.insert(server_name.clone(), error);
                }
            }
        }

        // Seed the `ttlMs` deadlines of the servers just listed.
        *self.ttl_due.lock() = ttl_deadlines;

        let mut state = self.state.write();
        let baseline = state.process_baseline.take();
        if !force && let Some(baseline) = baseline {
            process_binding::apply_baseline(baseline, &new_config, &mut state);
        } else {
            state.mcp_state_epoch = state.mcp_state_epoch.saturating_add(1);
            state.server_generations.clear();
        }
        state.effective_config = new_config;
        state.below_full = below_full;
        state.discovered_tools = discovered;
        // The eras learnt here are the only ones kept: a refresh is the end of
        // their lifetime, so the next connection to any server probes again.
        state.server_eras = eras;
        state.discovery_errors = discovery_errors;
        state.resource_counts.clear();
        state.config_error = config_error;
        state.mcp_json_mtime = file_mtime;
        state.initialized = true;
        state.last_refresh_attempt = Some(SystemTime::now());
        Self::publish_catalog_snapshot(&mut state, self.spec());
    }

    /// Synchronize local metadata before catalog publication, without remote
    /// discovery or starting an MCP process. Root specs remain pure.
    pub(crate) fn refresh_catalog_config(&self) {
        self.refresh_state_from_file_only();
    }

    fn refresh_state_from_file_only(&self) {
        let file_mtime = Self::file_mtime(&self.mcp_json_path).ok().flatten();
        let current_mtime = self.state.read().mcp_json_mtime;
        if file_mtime == current_mtime {
            return;
        }

        let (new_config, below_full, config_error) = match self.load_effective_config_with_view() {
            Ok(Some((from_file, below_full))) => (from_file, below_full, None),
            Ok(None) => (self.base_config.clone(), HashMap::new(), None),
            Err(error) => (self.base_config.clone(), HashMap::new(), Some(error.to_string())),
        };

        let mut state = self.state.write();
        state.mcp_state_epoch = state.mcp_state_epoch.saturating_add(1);
        state.server_generations.clear();
        state.effective_config = new_config;
        state.below_full = below_full;
        state.discovered_tools.clear();
        state.server_eras.clear();
        state.discovery_errors.clear();
        state.config_error = config_error;
        state.mcp_json_mtime = file_mtime;
        state.initialized = false;
        state.last_refresh_attempt = None;
        Self::publish_catalog_snapshot(&mut state, self.spec());
    }

    async fn validate_and_call(
        &self,
        public_name: &str,
        server_name: String,
        tool_name: String,
        arguments: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> anyhow::Result<(bool, String)> {
        // No MCP tool can have an empty name. Refusing it here keeps an empty
        // name from reaching a server or the stdio session start.
        if tool_name.trim().is_empty() {
            bail!("tool name must not be empty");
        }
        let _lifecycle = self.lifecycle.read().await;
        if self.retired.lock().contains(&server_name) {
            bail!(
                "MCP server '{}' was removed or narrowed by a configuration change; it is no longer started",
                server_name.escape_default()
            );
        }
        // The backend may have refreshed after the executor's final parity check.
        // Verify the pinned selection against the same publication from which
        // this call captures its actual destination, while lifecycle read
        // ownership prevents asynchronous refresh/retirement through transport.
        // A synchronous file-only update cannot change this captured config;
        // stdio separately checks its actual launched-session inputs.
        let (server, cached_era) = {
            let state = self.state.read();
            let published = state.catalog_snapshot.entry(public_name);
            crate::tools::capability::execution_binding::verify_current_dispatch(
                MCP_ROOT_NAME,
                public_name,
                published.map(|entry| crate::tools::capability::contract::SchemaFingerprint(entry.fingerprint())),
                published.and_then(|entry| entry.binding_digest()),
            )?;
            let server = Self::resolve_server(&state.effective_config, &server_name)?;
            if !self.call_full() && state.tool_full_only(&server_name, server, &tool_name) {
                bail!("Tool '{tool_name}' is blocked by allow/deny rules for MCP server '{server_name}'");
            }
            if let Some(discovered) = state.discovered_tools.get(&server_name)
                && !discovered.is_empty()
                && !discovered.contains_key(&tool_name)
            {
                let available = discovered.keys().cloned().collect::<Vec<_>>().join(", ");
                bail!("Tool '{tool_name}' not found on MCP server '{server_name}'. Available: [{available}]");
            }
            (server.clone(), state.server_eras.get(&server_name).copied())
        };

        let started = std::time::Instant::now();
        let result = match server.transport {
            McpTransport::Stdio => self.call_stdio(&server_name, &server, &tool_name, arguments).await,
            McpTransport::Http => {
                let slot = http_session::slot_for(&self.http_sessions, &server_name);
                let mut era = cached_era;
                let result = Self::call_http(
                    &server_name,
                    &server,
                    &slot,
                    &tool_name,
                    arguments,
                    self.call_full(),
                    &mut era,
                    &self.stale,
                )
                .await;
                self.record_server_era(&server_name, era);
                result
            }
        };
        usage::log_call(&server_name, &tool_name, started.elapsed(), usage::call_class(&result));
        result
    }
}

impl McpTool {
    fn execution_schema(&self) -> &'static std::sync::Arc<serde_json::Value> {
        static SCHEMA: std::sync::LazyLock<std::sync::Arc<serde_json::Value>> = std::sync::LazyLock::new(|| {
            std::sync::Arc::new({
                // The root schema is independent of catalog size. Exact remote names
                // and schemas are supplied only by turn-scoped capability discovery.
                let server_schema = json!({
                    "type": "string",
                    "description": "Configured MCP server name; required for 'call', 'resources', 'read', 'subscribe', 'unsubscribe' and 'task'"
                });
                let tool_schema = json!({
                    "type": "string",
                    "description": "Remote MCP tool name to invoke; required for 'call'"
                });
                let uri_schema = json!({
                    "type": "string",
                    "description": "Resource URI for 'read', 'subscribe' and 'unsubscribe'"
                });
                let handle_schema = json!({
                    "type": "string",
                    "description": "Input handle from an 'input required' result; required for 'respond'"
                });
                let responses_schema = json!({
                    "type": "object",
                    "description": "Answers for 'respond', keyed by the request keys of the 'input required' result; each value is {\"action\":\"accept\",\"content\":{...}}, {\"action\":\"decline\"} or {\"action\":\"cancel\"}"
                });
                let task_schema =
                    json!({"type": "string", "description": "Task id from a task result; required for 'task'"});

                crate::tools::schema::with_default_action_requirements(
                    json!({
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["call", "list", "status", "refresh", "resources", "read", "subscribe", "unsubscribe", "respond", "task"],
                                "default": "call",
                                "description": "'call' invokes a remote tool; 'list' and 'status' inspect discovery state and errors; 'refresh' forces rediscovery; 'resources' lists a server's resources and templates; 'read' returns one resource by uri; 'subscribe' and 'unsubscribe' change this session's update subscription to a resource; 'respond' answers a server's input request by its handle and retries the original call or read; 'task' checks ('op' get) or cancels ('op' cancel) a server task by its task_id"
                            },
                            "server": server_schema,
                            "tool": tool_schema,
                            "uri": uri_schema,
                            "handle": handle_schema,
                            "responses": responses_schema,
                            "task_id": task_schema,
                            "op": {"type": "string", "enum": ["get", "cancel"], "default": "get", "description": "For 'task': 'get' returns the task's state or final result, 'cancel' asks the server to cancel it"},
                            "background": {"type": "boolean", "default": false, "description": "For 'call': when the server starts a task, return its task_id at once instead of waiting for the result"},
                            "arguments": {
                                "type": "object",
                                "description": "Arguments object forwarded to MCP call_tool for 'call'",
                                "default": {}
                            }
                        },
                        "required": ["action"],
                        "additionalProperties": false
                    }),
                    "action",
                    "call",
                    &[
                        crate::tools::schema::ActionRequirement {
                            action: "call",
                            required: &["server", "tool"],
                        },
                        crate::tools::schema::ActionRequirement {
                            action: "resources",
                            required: &["server"],
                        },
                        crate::tools::schema::ActionRequirement {
                            action: "read",
                            required: &["server", "uri"],
                        },
                        crate::tools::schema::ActionRequirement {
                            action: "subscribe",
                            required: &["server", "uri"],
                        },
                        crate::tools::schema::ActionRequirement {
                            action: "unsubscribe",
                            required: &["server", "uri"],
                        },
                        crate::tools::schema::ActionRequirement {
                            action: "respond",
                            required: &["handle", "responses"],
                        },
                        crate::tools::schema::ActionRequirement {
                            action: "task",
                            required: &["server", "task_id"],
                        },
                    ],
                )
            })
        });
        &SCHEMA
    }
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        MCP_ROOT_NAME
    }

    fn description(&self) -> &str {
        "Call tools exposed by configured MCP servers: 'call' invokes a remote tool, \
         'list' and 'status' report discovery results and errors, 'refresh' forces rediscovery, \
         and 'resources' and 'read' list a server's resources or read one by uri, \
         and 'subscribe' and 'unsubscribe' follow updates of one resource. \
         When a server asks for input, the result names a handle; 'respond' answers it. \
         A server task is awaited, or with 'background' returned as a task_id that 'task' checks or cancels. \
         Supports hot config reload from workspace/mcp.json and dynamic aliases."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        crate::tools::schema::publish_flat_schema(self.execution_schema())
    }

    fn execution_parameters_schema(&self) -> Option<std::sync::Arc<serde_json::Value>> {
        Some(std::sync::Arc::clone(self.execution_schema()))
    }

    fn specs(&self) -> Vec<ToolSpec> {
        vec![self.spec()]
    }

    fn catalog_specs(&self) -> Vec<ToolSpec> {
        let state = self.state.read();
        let mut specs = Vec::with_capacity(state.capability_specs.len() + 1);
        specs.push(self.spec());
        specs.extend(state.capability_specs.iter().map(|item| item.spec.clone()));
        specs
    }

    fn shared_catalog_snapshot(&self) -> Option<super::SharedToolCatalogSnapshot> {
        Some(self.state.read().catalog_snapshot.clone())
    }

    fn catalog_availability_is_configured(&self) -> bool {
        let state = self.state.read();
        state.config_error.is_some() || !state.effective_config.servers.is_empty()
    }

    fn catalog_binding_snapshot(&self) -> std::collections::BTreeMap<String, [u8; 32]> {
        self.state
            .read()
            .catalog_snapshot
            .entries()
            .iter()
            .filter_map(|entry| entry.binding_digest().map(|digest| (entry.spec().name.clone(), digest)))
            .collect()
    }

    fn spec_for_name(&self, name: &str) -> Option<ToolSpec> {
        self.state
            .read()
            .catalog_snapshot
            .entry(name)
            .map(|entry| entry.spec().clone())
    }

    fn supports_name(&self, name: &str) -> bool {
        if name == MCP_ROOT_NAME {
            return true;
        }

        let state = self.state.read();
        alias::resolve(&state, name).is_some()
    }

    async fn refresh(&self) -> anyhow::Result<()> {
        self.refresh_runtime_state(false).await;
        Ok(())
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        self.execute_named(MCP_ROOT_NAME, args).await
    }

    async fn execute_named(&self, name: &str, mut args: serde_json::Value) -> anyhow::Result<ToolResult> {
        if name == MCP_ROOT_NAME {
            crate::tools::schema::validate_execution_contract(self.name(), self.execution_schema(), &mut args)?;
        }
        let action = if name == MCP_ROOT_NAME {
            args.get("action").and_then(serde_json::Value::as_str).unwrap_or("call")
        } else {
            "call"
        };
        if name == MCP_ROOT_NAME && matches!(action, "list" | "status" | "refresh") {
            self.refresh_runtime_state(action == "refresh").await;
            let mut output = json!({
                "initialized": self.state.read().initialized,
                "config_error": self.config_error(),
                "servers": self.server_runtime_info(),
            });
            if let (Some(subscriptions), Some(object)) = (self.subscriptions_view(), output.as_object_mut()) {
                object.insert("subscriptions".to_owned(), subscriptions);
            }
            if let (true, Some(object)) = (action == "status", output.as_object_mut()) {
                object.insert("usage".to_owned(), usage::snapshot());
            }
            return Ok(ToolResult {
                success: true,
                output: serde_json::to_string_pretty(&output)?,
                error: None,
            });
        }
        if name == MCP_ROOT_NAME && matches!(action, "resources" | "read") {
            return self.execute_resource_action(action, &args).await;
        }
        if name == MCP_ROOT_NAME && matches!(action, "subscribe" | "unsubscribe") {
            return self.execute_subscription_action(action, &args).await;
        }
        if name == MCP_ROOT_NAME && action == "respond" {
            return self.execute_respond_action(&args).await;
        }
        if name == MCP_ROOT_NAME && action == "task" {
            return self.execute_task_action(&args).await;
        }
        if action != "call" {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Unknown MCP action '{action}'")),
            });
        }
        if !crate::tools::effective_autonomy::call_policy(&self.security).can_act() {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("Action blocked: autonomy is read-only".into()),
            });
        }

        self.refresh_runtime_state(false).await;

        let (server_name, tool_name, arguments) = if name == MCP_ROOT_NAME {
            let server_name = args
                .get("server")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("Missing 'server' parameter"))?
                .to_string();
            let tool_name = args
                .get("tool")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("Missing 'tool' parameter"))?
                .to_string();
            let arguments = args.get("arguments").and_then(serde_json::Value::as_object).cloned();
            (server_name, tool_name, arguments)
        } else {
            let state = self.state.read();
            let (server_name, tool_name) =
                alias::resolve(&state, name).ok_or_else(|| anyhow::anyhow!("Unknown MCP alias tool '{name}'"))?;
            drop(state);

            let arguments = args
                .as_object()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("MCP alias tool '{name}' expects object arguments"))?;
            (server_name, tool_name, Some(arguments))
        };

        // `args` itself is left intact — the SideEffectGate below still reads
        // the runtime approval grant out of it.
        let arguments = Self::scrub_forwarded_arguments(arguments);

        // SideEffectGate: forwarding a tool call to an external MCP server runs
        // arbitrary, potentially irreversible side effects on an untrusted
        // process/endpoint — the largest un-gated surface (reaudit P0-C). Gate it
        // as a High-risk resource operation bound to the exact `{server}:{tool}`
        // target so an approval for server-A can never authorize server-B
        // (op naming per design d03).
        let operation_name = op_id::op_id(self.name(), "call", &[&server_name, &tool_name]);
        // The grant names the capability that was approved: the alias public
        // name for a discovered tool, the root name for a root call. The
        // operation id stays root-based so one approval never crosses targets.
        let approval_grant = ApprovalGrant::from_runtime_args(name, &args);
        if let Err(error) = SideEffectGate::new(&crate::tools::effective_autonomy::call_policy(&self.security))
            .authorize_resource_operation(name, &operation_name, ResourceRiskLevel::High, approval_grant.as_ref())
        {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(error),
            });
        }

        // An `input_required` answer becomes a handle; its retry must repeat
        // exactly this server, tool and these arguments.
        let retry_server = server_name.clone();
        let retry_tool = tool_name.clone();
        let retry_arguments = arguments.clone();
        let background =
            name == MCP_ROOT_NAME && args.get("background").and_then(serde_json::Value::as_bool) == Some(true);
        let call_result = self.validate_and_call(name, server_name, tool_name, arguments).await;
        // A task is waited for (or handed over) after the call released its locks.
        let call_result = self.settle_task(call_result, &retry_server, background).await;
        let call_result = input_required::settle_call(call_result, &retry_server, retry_tool, retry_arguments);

        match call_result {
            Ok((success, output)) => Ok(ToolResult {
                success,
                output,
                error: None,
            }),
            // A transport error can quote the server URL; the model never
            // sees its userinfo (D-050).
            Err(err) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(crate::security::redaction::redact_provider_text(&format!("{err:#}"))),
            }),
        }
    }
    fn tier(&self) -> ToolTier {
        ToolTier::Extended
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Automation]
    }

    fn availability(&self) -> crate::capability::CapabilityAvailability {
        let state = self.state.read();
        if state.config_error.is_some() {
            return crate::capability::CapabilityAvailability::configured("workspace MCP configuration is invalid");
        }
        if state.effective_config.servers.is_empty() {
            return crate::capability::CapabilityAvailability::declared("no MCP servers are configured");
        }
        if !state.discovery_errors.is_empty() {
            return crate::capability::CapabilityAvailability::configured(format!(
                "MCP configuration/discovery degraded: {} server error(s)",
                state.discovery_errors.len(),
            ));
        }
        if state.initialized {
            crate::capability::CapabilityAvailability::healthy(format!(
                "{} MCP server(s) discovered successfully",
                state.discovered_tools.len()
            ))
        } else {
            crate::capability::CapabilityAvailability::configured(format!(
                "{} MCP server(s) configured; discovery pending",
                state.effective_config.servers.len()
            ))
        }
    }

    fn mcp_runtime_snapshot(&self) -> Option<McpRuntimeSnapshot> {
        Some(self.runtime_snapshot())
    }
}

#[async_trait]
impl Tool for McpStatusTool {
    fn name(&self) -> &str {
        "mcp_status"
    }

    fn description(&self) -> &str {
        "Discover configured MCP servers and report tools, transport, health, and the latest error without invoking a remote tool."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {"refresh": {"type": "boolean", "default": false}},
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let force = args
            .get("refresh")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        self.mcp.refresh_runtime_state(force).await;
        Ok(ToolResult {
            success: true,
            output: serde_json::to_string_pretty(&json!({
                "config_error": self.mcp.config_error(),
                "servers": self.mcp.server_runtime_info(),
                "workspace_servers": self.mcp.workspace_server_notes(),
                "alias_exposure": "turn_scoped",
            }))?,
            error: None,
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Extended
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Automation]
    }

    fn availability(&self) -> crate::capability::CapabilityAvailability {
        crate::capability::CapabilityAvailability::ready(
            "local MCP diagnostics are executable even when no remote server is configured",
        )
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod alias_tests;

pub(crate) mod alias;
mod client;
mod http_session;
mod input_required;
pub(super) mod level_view;
mod lifecycle;
mod listen;
mod notify;
mod process_binding;
pub(crate) use process_binding::{McpProcessBinding, lookup as process_binding_for_digest};
mod resources;
mod result;
pub(super) mod subscription_stream;
pub(super) mod subscriptions;
mod task_watch;
pub(crate) use task_watch::watched_total as live_background_task_count;
mod tasks;
mod usage;
mod usage_persist;
mod usage_transport;
mod workspace_overlay;

#[cfg(test)]
mod dispatch_binding_tests;
