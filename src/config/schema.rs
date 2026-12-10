mod codex_effort;
pub use codex_effort::InvalidCodexReasoningEffort;

use crate::config::files::{build_split_tables, read_merged_toml_with_gate};
use crate::security::AutonomyLevel;
use anyhow::{Context, Result};
use parking_lot::RwLock;
use schemars::JsonSchema;
use serde::de::IntoDeserializer;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
#[cfg(unix)] // POSIX file permissions
use {std::fs::Permissions, std::os::unix::fs::PermissionsExt, tokio::fs::File};

/// Every set of duplicate `[[embedding_routes]]` hints already reported by
/// `validate`, so a configuration that is validated again warns once.
static REPORTED_DUPLICATE_EMBEDDING_HINTS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashSet<Vec<String>>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashSet::new()));

/// One sentence per `[[embedding_routes]]` entry whose hint an earlier entry
/// already uses, with the fix. Empty when every hint names one route.
#[must_use]
pub fn duplicate_embedding_route_hints(config: &Config) -> Vec<String> {
    config
        .embedding_routes
        .iter()
        .enumerate()
        .filter_map(|(i, route)| {
            config
                .embedding_routes
                .iter()
                .take(i)
                .position(|earlier| earlier.hint.trim() == route.hint.trim())
                .map(|first| {
                    format!(
                        "embedding_routes[{i}] and embedding_routes[{first}] both use hint '{}'; only the first is \
                         used. Give each route its own hint, or remove one",
                        route.hint.trim()
                    )
                })
        })
        .collect()
}

/// Whether the `[[providers.tool_dialects]]` deprecation was reported in
/// this process (once is enough; every load and reload validates).
static REPORTED_TOOL_DIALECTS_DEPRECATION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Every set of unused `[[providers.tool_dialects]]` entries (index and
/// redacted provider) already reported by `validate`, so a configuration that
/// is validated again warns once.
static REPORTED_UNUSED_TOOL_DIALECTS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashSet<Vec<(usize, String)>>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashSet::new()));

mod root_config {
    use super::{
        default_model_from_catalog, default_provider_from_catalog, default_temperature, preferred_user_config_dir,
        user_home_dir,
    };
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use std::collections::{BTreeMap, HashMap};
    use std::path::PathBuf as FsPath;

    type OptText = core::option::Option<std::string::String>;
    type TempVal = core::primitive::f64;

    /// Primary process configuration contract deserialized from `config.toml` and split tables.
    #[derive(Clone, Deserialize, JsonSchema, Serialize)]
    #[schemars(
        rename = "Config",
        description = "Top-level OpenPRX configuration, loaded from `config.toml`.\n\nResolution order: `OPENPRX_WORKSPACE` (legacy: `OPENPRX_WORKSPACE`) env\n→ `active_workspace.toml` marker\n→ `~/.openprx/config.toml` (fallback `~/.openprx/config.toml`)."
    )]
    pub struct RootConfig {
        /// Resolved runtime workspace directory (in-memory only).
        #[serde(skip, default)]
        pub workspace_dir: FsPath,

        /// Path-independent workspace identity stored in `<workspace_dir>/memory/workspace-id`.
        /// Computed on load, not serialized.
        #[serde(skip, default)]
        pub workspace_identity: OptText,

        /// Active project identity (`proj-<16hex>`) resolved for `effective_working_dir()`.
        /// Computed on load, not serialized.
        #[serde(skip, default)]
        pub active_project_id: OptText,

        /// Active runtime project session context selected by `prx chat` project trust gate
        /// or `/project switch`. In-memory only, not serialized.
        #[serde(skip, default)]
        pub runtime_project_context: Option<crate::config::project_identity::RuntimeProjectContext>,

        /// Resolved filesystem path to `config.toml` (in-memory only).
        #[serde(skip, default)]
        pub config_path: FsPath,

        /// Explicit credential override for the active provider.
        #[serde(default, rename = "api_key")]
        #[schemars(
            description = "API key for the selected provider. No environment variable sets or\noverrides it; when it is unset, the key stored for the provider with\n`prx auth paste-token --provider <name>` is used."
        )]
        pub api_key: OptText,

        /// Optional HTTP endpoint base URL override for the active provider.
        #[serde(default, rename = "api_url")]
        #[schemars(
            description = "Base URL override for provider API (e.g. \"http://10.0.0.1:11434\" for remote Ollama)"
        )]
        pub api_url: OptText,

        /// Selected default inference provider identifier or alias.
        #[schemars(
            description = "Default provider ID or alias (e.g. `\"openrouter\"`, `\"ollama\"`, `\"anthropic\"`).\n\n`None` when the file omits it: the release catalog stays the sole owner\nof the release default, so a save never pins today's catalog value into\nthe operator's file."
        )]
        pub default_provider: OptText,

        /// Selected default model identifier for the active provider.
        #[schemars(
            description = "Default model routed through the selected provider (e.g. `\"anthropic/claude-sonnet-4-6\"`).\n\n`None` when the file omits it; see `default_provider`."
        )]
        pub default_model: OptText,

        /// Sampling temperature applied when no per-model setting overrides it.
        #[serde(default = "default_temperature")]
        #[schemars(description = "Default model temperature (0.0–2.0). Default: `0.7`.")]
        pub default_temperature: TempVal,

        /// Catalog model levels and explicit parameters, keyed by canonical release ID.
        #[serde(default, rename = "model_settings")]
        pub model_settings: BTreeMap<String, crate::config::model_settings::ModelSettings>,

        /// Provider-specific runtime options (`[providers.<name>]`).
        #[serde(default, rename = "providers")]
        pub providers: super::ProvidersConfig,

        /// Telemetry and observer sink settings.
        #[serde(default, rename = "observability")]
        #[schemars(description = "Observability backend configuration (`[observability]`).")]
        pub observability: super::ObservabilityConfig,

        /// Default autonomy posture and workspace boundary policy.
        #[serde(default, rename = "autonomy")]
        #[schemars(description = "Autonomy and security policy configuration (`[autonomy]`).")]
        pub autonomy: super::AutonomyConfig,

        /// Execution environment adapter selection (native vs container).
        #[serde(default, rename = "runtime")]
        #[schemars(description = "Runtime adapter configuration (`[runtime]`). Controls native vs Docker execution.")]
        pub runtime: super::RuntimeConfig,

        /// Retry budgets, fallback chains, and channel backoff bounds.
        #[serde(default, rename = "reliability")]
        #[schemars(description = "Reliability settings: retries, fallback providers, backoff (`[reliability]`).")]
        pub reliability: super::ReliabilityConfig,

        /// Periodic background job polling settings.
        #[serde(default, rename = "scheduler")]
        #[schemars(description = "Scheduler configuration for periodic task execution (`[scheduler]`).")]
        pub scheduler: super::SchedulerConfig,

        /// Main agent turn loop and compaction controls.
        #[serde(default, rename = "agent")]
        #[schemars(description = "Agent orchestration settings (`[agent]`).")]
        pub agent: super::AgentConfig,

        /// Session spawning configuration (`[sessions_spawn]`).
        #[serde(default, rename = "sessions_spawn")]
        pub sessions_spawn: super::SessionsSpawnConfig,

        /// Interactive chat UI configuration (`[chat]`).
        #[serde(default, rename = "chat")]
        pub chat: super::ChatConfig,

        /// Self-system experimental automation controls (`[self_system]`).
        #[serde(default, rename = "self_system")]
        pub self_system: super::SelfSystemConfig,

        /// Workspace skill discovery and remote repository synchronization.
        #[serde(default, rename = "skills")]
        #[schemars(description = "Skills loading and community repository behavior (`[skills]`).")]
        pub skills: super::SkillsConfig,

        /// Dynamic skill retrieval settings (`[skill_rag]`).
        #[serde(default, rename = "skill_rag")]
        pub skill_rag: super::SkillRagConfig,

        /// WASM plugin runtime switch (`[plugins]`), off by default.
        #[serde(default, rename = "plugins")]
        pub plugins: crate::config::plugins::PluginsConfig,

        /// Skill lifecycle (`[skills_lifecycle]`), off by default.
        #[serde(default, rename = "skills_lifecycle")]
        pub skills_lifecycle: crate::config::skills_lifecycle::SkillsLifecycleConfig,

        /// Named hint-to-provider/model routing table for chat completions.
        #[serde(default, rename = "model_routes")]
        #[schemars(description = "Model routing rules — route `hint:<name>` to specific provider+model combos.")]
        pub model_routes: std::vec::Vec<super::ModelRouteConfig>,

        /// Named hint-to-provider/model routing table for vector embeddings.
        #[serde(default, rename = "embedding_routes")]
        #[schemars(description = "Embedding routing rules — route `hint:<name>` to specific provider+model combos.")]
        pub embedding_routes: std::vec::Vec<super::EmbeddingRouteConfig>,

        /// Rule-based message classifier mapping prompts onto model hints.
        #[serde(default, rename = "query_classification")]
        #[schemars(description = "Automatic query classification — maps user messages to model hints.")]
        pub query_classification: super::QueryClassificationConfig,

        /// Task routing configuration — classifies work by intent before the main agent loop.
        #[serde(default, rename = "task_routing")]
        pub task_routing: super::TaskRoutingConfig,

        /// Heuristic LLM router configuration (`[router]`).
        #[serde(default, rename = "router")]
        pub router: super::RouterConfig,

        /// Smart group-reply pre-gate configuration (`[smart_group]`).
        #[serde(default, rename = "smart_group")]
        pub smart_group: super::SmartGroupConfig,

        /// Periodic workspace heartbeat cadence settings.
        #[serde(default, rename = "heartbeat")]
        #[schemars(description = "Heartbeat configuration for periodic health pings (`[heartbeat]`).")]
        pub heartbeat: super::HeartbeatConfig,

        /// Xin autonomous task engine configuration (`[xin]`).
        #[serde(default, rename = "xin")]
        pub xin: crate::xin::XinConfig,

        /// Scheduled cron task execution settings.
        #[serde(default, rename = "cron")]
        #[schemars(description = "Cron job configuration (`[cron]`).")]
        pub cron: super::CronConfig,

        /// External messaging platform adapter configurations.
        #[serde(default, rename = "channels_config")]
        #[schemars(description = "Channel configurations: Telegram, Discord, Slack, etc. (`[channels_config]`).")]
        pub channels_config: super::ChannelsConfig,

        /// Durable memory store and vector recall configuration.
        #[serde(default, rename = "memory")]
        #[schemars(description = "Memory backend configuration: sqlite, markdown, embeddings (`[memory]`).")]
        pub memory: super::MemoryConfig,

        /// Static identity bindings loaded at startup (`[[identity_bindings]]`).
        #[serde(default, rename = "identity_bindings")]
        pub identity_bindings: std::vec::Vec<super::IdentityBindingConfig>,

        /// Static user policy records loaded at startup (`[[user_policies]]`).
        #[serde(default, rename = "user_policies")]
        pub user_policies: std::vec::Vec<super::UserPolicyConfig>,

        /// External/pluggable persistence provider settings.
        #[serde(default, rename = "storage")]
        #[schemars(description = "Persistent storage provider configuration (`[storage]`).")]
        pub storage: super::StorageConfig,

        /// Reverse-tunnel exposure settings for the HTTP gateway.
        #[serde(default, rename = "tunnel")]
        #[schemars(description = "Tunnel configuration for exposing the gateway publicly (`[tunnel]`).")]
        pub tunnel: super::TunnelConfig,

        /// HTTP gateway bind address, pairing, and rate-limiting settings.
        #[serde(default, rename = "gateway")]
        #[schemars(description = "Gateway server configuration: host, port, pairing, rate limits (`[gateway]`).")]
        pub gateway: super::GatewayConfig,

        /// Standalone webhook receiver for external event -> topic synchronization (`[webhook]`).
        #[serde(default, rename = "webhook")]
        pub webhook: super::MemoryWebhookConfig,

        /// Managed third-party OAuth tool integration via Composio.
        #[serde(default, rename = "composio")]
        #[schemars(description = "Composio managed OAuth tools integration (`[composio]`).")]
        pub composio: super::ComposioConfig,

        /// Model Context Protocol (MCP) client server connections (`[mcp]`).
        #[serde(default, rename = "mcp")]
        pub mcp: super::McpConfig,

        /// MCP server compatibility configuration (`[mcp_server]`).
        #[serde(default, rename = "mcp_server")]
        pub mcp_server: super::McpServerRuntimeConfig,

        /// Agent-to-Agent compatibility configuration (`[a2a]`).
        #[serde(default, rename = "a2a")]
        pub a2a: super::A2aConfig,

        /// Authentication settings (`[auth]`).
        #[serde(default, rename = "auth")]
        pub auth: super::AuthConfig,

        #[serde(default, rename = "secrets")]
        pub secrets: super::SecretsConfig,

        /// Headless/interactive browser automation tool configuration.
        #[serde(default, rename = "browser")]
        #[schemars(description = "Browser automation configuration (`[browser]`).")]
        pub browser: super::BrowserConfig,

        /// Outbound HTTP client tool policy and domain rules.
        #[serde(default, rename = "http_request")]
        #[schemars(description = "HTTP request tool configuration (`[http_request]`).")]
        pub http_request: super::HttpRequestConfig,

        /// Vision image attachment count, byte limits, and remote fetch policy.
        #[serde(default, rename = "multimodal")]
        #[schemars(description = "Multimodal (image) handling configuration (`[multimodal]`).")]
        pub multimodal: super::MultimodalConfig,

        /// Web search engine provider and result limits.
        #[serde(default, rename = "web_search")]
        #[schemars(description = "Web search tool configuration (`[web_search]`).")]
        pub web_search: super::WebSearchConfig,

        /// Outbound HTTP/HTTPS/SOCKS5 network proxy rules.
        #[serde(default, rename = "proxy")]
        #[schemars(description = "Proxy configuration for outbound HTTP/HTTPS/SOCKS5 traffic (`[proxy]`).")]
        pub proxy: super::ProxyConfig,

        /// Agent persona document format (`openclaw` markdown vs `aieos` JSON).
        #[serde(default, rename = "identity")]
        #[schemars(description = "Identity format configuration: OpenClaw or AIEOS (`[identity]`).")]
        pub identity: super::IdentityConfig,

        /// Token expenditure tracking and optional budget thresholds.
        #[serde(default, rename = "cost")]
        #[schemars(description = "Cost tracking and budget enforcement configuration (`[cost]`).")]
        pub cost: super::CostConfig,

        /// Remote node proxy configuration (`[nodes]`).
        #[serde(default, rename = "nodes")]
        pub nodes: super::NodesConfig,

        /// Named sub-agent roster profiles keyed by agent identifier.
        #[serde(default, rename = "agents")]
        #[schemars(description = "Delegate agent configurations for multi-agent workflows.")]
        pub agents: HashMap<String, super::DelegateAgentConfig>,

        /// Media understanding configuration (`[media]` section).
        /// Controls audio STT and video frame extraction for incoming attachments.
        #[serde(default, rename = "media")]
        pub media: super::MediaConfig,

        /// Optional advisory decision engine, disabled by default.
        #[serde(default, rename = "decision_engine")]
        pub decision_engine: crate::config::schema::decision_engine::DecisionEngineConfig,

        /// Security configuration: sandboxing, resource limits, audit, tool policy (`[security]`).
        #[serde(default, rename = "security")]
        pub security: super::SecurityConfig,

        /// Operator-owned compliance controls (`[compliance]`).
        #[serde(default, rename = "compliance")]
        pub compliance: super::ComplianceConfig,

        /// Tool tiering configuration — controls which tools are exposed based on intent (`[tool_tiering]`).
        #[serde(default, rename = "tool_tiering")]
        pub tool_tiering: super::ToolTieringConfig,
    }

    impl core::default::Default for RootConfig {
        fn default() -> Self {
            let home = user_home_dir().unwrap_or_else(|| FsPath::from("."));
            let state_root = preferred_user_config_dir(&home);

            Self {
                workspace_dir: state_root.join("workspace"),
                workspace_identity: OptText::None,
                active_project_id: OptText::None,
                runtime_project_context: Option::None,
                config_path: state_root.join("config.toml"),
                api_key: OptText::None,
                api_url: OptText::None,
                default_provider: default_provider_from_catalog(),
                default_model: default_model_from_catalog(),
                default_temperature: default_temperature(),
                model_settings: Default::default(),
                providers: Default::default(),
                observability: Default::default(),
                autonomy: Default::default(),
                runtime: Default::default(),
                reliability: Default::default(),
                scheduler: Default::default(),
                agent: Default::default(),
                sessions_spawn: Default::default(),
                chat: Default::default(),
                self_system: Default::default(),
                skills: Default::default(),
                skill_rag: Default::default(),
                plugins: Default::default(),
                skills_lifecycle: Default::default(),
                model_routes: Default::default(),
                embedding_routes: Default::default(),
                query_classification: Default::default(),
                task_routing: Default::default(),
                router: Default::default(),
                smart_group: Default::default(),
                heartbeat: Default::default(),
                xin: Default::default(),
                cron: Default::default(),
                channels_config: Default::default(),
                memory: Default::default(),
                identity_bindings: Default::default(),
                user_policies: Default::default(),
                storage: Default::default(),
                tunnel: Default::default(),
                gateway: Default::default(),
                webhook: Default::default(),
                composio: Default::default(),
                mcp: Default::default(),
                mcp_server: Default::default(),
                a2a: Default::default(),
                auth: Default::default(),
                secrets: Default::default(),
                browser: Default::default(),
                http_request: Default::default(),
                multimodal: Default::default(),
                web_search: Default::default(),
                proxy: Default::default(),
                identity: Default::default(),
                cost: Default::default(),
                nodes: Default::default(),
                agents: Default::default(),
                media: Default::default(),
                decision_engine: Default::default(),
                security: Default::default(),
                compliance: Default::default(),
                tool_tiering: Default::default(),
            }
        }
    }
}

pub use root_config::RootConfig as Config;

// Every serialized field is rendered, masked, under `settings`; the lint
// cannot see through the serde rendering.
#[allow(clippy::missing_fields_in_debug)]
impl std::fmt::Debug for Config {
    /// The serialized settings with every secret path of the registry masked
    /// (`crate::config::secret_paths`), plus the two path fields that are not
    /// serialized.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("Config");
        debug
            .field("workspace_dir", &self.workspace_dir)
            .field("config_path", &self.config_path);
        match serde_json::to_value(self) {
            Ok(mut settings) => {
                crate::config::secret_paths::redact(&mut settings);
                debug.field("settings", &settings);
            }
            // Never fall back to the derived field output: it would print
            // secrets.
            Err(_) => {
                debug.field("settings", &"<unserializable>");
            }
        }
        debug.finish()
    }
}

/// `Debug` for configuration sub-structs that hold a secret or an endpoint
/// URL: the serialized settings with every secret and URL userinfo masked
/// (`secret_paths::debug_redacted`), never the derived field output. The
/// path is where the struct sits in the configuration.
macro_rules! redacted_debug {
    ($($ty:ident => $path:literal),* $(,)?) => {
        $(
            impl std::fmt::Debug for $ty {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    crate::config::secret_paths::debug_redacted(f, stringify!($ty), self, $path)
                }
            }
        )*
    };
}

redacted_debug! {
    DelegateAgentConfig => "agents.<name>",
    ModelRouteConfig => "model_routes[]",
    EmbeddingRouteConfig => "embedding_routes[]",
    ReliabilityConfig => "reliability",
    ComposioConfig => "composio",
    BrowserComputerUseConfig => "browser.computer_use",
    WebSearchConfig => "web_search",
    StorageProviderConfig => "storage.provider.config",
    GatewayConfig => "gateway",
    McpServerConfig => "mcp.servers.<name>",
    TelegramConfig => "channels_config.telegram",
    DiscordConfig => "channels_config.discord",
    SlackConfig => "channels_config.slack",
    MattermostConfig => "channels_config.mattermost",
    DingTalkConfig => "channels_config.dingtalk",
    IrcConfig => "channels_config.irc",
    LarkConfig => "channels_config.lark",
    LinqConfig => "channels_config.linq",
    NextcloudTalkConfig => "channels_config.nextcloud_talk",
    QQConfig => "channels_config.qq",
    WacliConfig => "channels_config.wacli",
    WebhookConfig => "channels_config.webhook",
    WhatsAppConfig => "channels_config.whatsapp",
    SignalConfig => "channels_config.signal",
    MemoryWebhookConfig => "webhook",
    SylvodeConnectorConfig => "webhook.sylvode",
    CloudflareTunnelConfig => "tunnel.cloudflare",
    NgrokTunnelConfig => "tunnel.ngrok",
    CustomTunnelConfig => "tunnel.custom",
    ChatDaemonConfig => "chat.daemon",
    RemoteNodeConfig => "nodes.nodes[]",
    NodeServerConfig => "nodes.server",
    ProxyConfig => "proxy",
    ObservabilityConfig => "observability",
    MediaConfig => "media",
    McpServerRuntimeConfig => "mcp_server",
    A2aConfig => "a2a",
    RouterModelConfig => "router.models[]",
    ProviderModelConfig => "providers.models[]",
    ProviderToolDialectConfig => "providers.tool_dialects[]",
    MemoryConfig => "memory",
    SmartGroupConfig => "smart_group",
    CostConfig => "cost",
    SkillsConfig => "skills",
}

/// The catalog's default provider, or `None` when the embedded catalog cannot
/// be read.
fn default_provider_from_catalog() -> Option<String> {
    crate::providers::catalog::ReleaseCatalog::embedded_ref()
        .ok()
        .map(|catalog| catalog.default_provider().to_string())
}

/// The catalog's global default model, or `None` when the embedded catalog
/// cannot be read.
fn default_model_from_catalog() -> Option<String> {
    crate::providers::catalog::ReleaseCatalog::embedded_ref()
        .ok()
        .and_then(crate::providers::catalog::ReleaseCatalog::global_default_model)
        .map(str::to_string)
}

/// The default sampling temperature.
const fn default_temperature() -> f64 {
    0.7
}

mod legacy;
#[cfg(test)]
use legacy::insert_toml_path_if_absent;
use legacy::migrate_legacy_config_keys;

mod providers;
pub use providers::*;

mod nodes;
pub use nodes::*;

mod agent;
pub use agent::*;

mod agent_roster;
pub use agent_roster::*;

mod compaction_mode;

mod media;
pub use media::*;

mod cost;
pub use cost::*;

mod gateway;
pub use gateway::*;

mod integrations;
pub use integrations::*;

mod secrets;
pub use secrets::*;

mod tools;
pub use tools::*;

mod proxy;
pub use proxy::*;

mod memory;
pub use memory::*;

mod observability;
pub use observability::*;

mod autonomy;
pub use autonomy::*;

pub(crate) const fn default_approval_wait_secs() -> u64 {
    600
}
fn deserialize_approval_wait_secs<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let value = <u64 as serde::Deserialize>::deserialize(deserializer)?;
    if (1..=86400).contains(&value) {
        Ok(value)
    } else {
        Err(serde::de::Error::custom("approval_wait_secs must be within 1..=86400"))
    }
}
mod runtime;
pub use runtime::*;

mod routing;
pub use routing::*;

mod messaging;
pub use messaging::*;

mod tunnel;
pub use tunnel::*;

mod channels;
pub use channels::*;

mod ramflux_channel;
pub use ramflux_channel::*;

mod security;
pub use security::*;

mod chat;
pub use chat::*;

mod paths;
pub use paths::*;

mod credentials;
pub use credentials::*;

mod lifecycle;

pub mod decision_engine;

mod atomic;
pub(crate) use atomic::*;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod decision_engine_config_tests;
