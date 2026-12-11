pub mod agent_name;
pub(crate) mod agent_revision;
pub mod credential_slots;
pub(crate) mod defaults_migration;
pub(crate) mod deprecations;
pub mod files;
pub mod generation;
pub mod hotreload;
pub mod init;
pub mod manage;
pub mod mcp_launch;
pub mod model_settings;
pub mod plugins;
pub mod project_identity;
pub mod schema;
pub mod secret_paths;
pub mod skills_lifecycle;
pub mod workspace_identity;

pub use self::generation::{
    ConfigApplyReport, ConfigGeneration, ConfigGenerationAuditEvent, ConfigGenerationAuditSink, ConfigGenerationId,
    ConfigGenerationManager, ConfigGenerationParticipant, ConfigGenerationStatus, ConfigReloadFailure,
    ConfigReloadTrigger, ConfigSourceRevision, DeferredConfigChange, DesiredConfigState, PreparedConfigGeneration,
};
pub use self::hotreload::{HotReloadManager, SharedConfig, new_shared};
pub(crate) use self::schema::set_runtime_proxy_config;

pub use self::schema::{
    A2aConfig, A2aPeer, AgentCompactionConfig, AgentCompactionMode, AgentConfig, AgentLimits, AuditConfig, AuthConfig,
    AutonomyConfig, BrowserComputerUseConfig, BrowserConfig, ChannelsConfig, ChatConfig, ClassificationRule,
    ComposioConfig, Config, CostConfig, CronConfig, DelegateAgentConfig, DiscordConfig, DmPolicy, DockerRuntimeConfig,
    EMBEDDING_DEFAULT_UPGRADE_NOTICE, EmbeddingRouteConfig, FitnessConfig, GatewayConfig, GroupPolicy, GroupReplyMode,
    HYBRID_PROCESS_MEMORY_UNAVAILABLE, HeartbeatConfig, HttpRequestConfig, IMessageConfig, IdentityBindingConfig,
    IdentityConfig, LarkConfig, McpConfig, McpServerConfig, McpServerRuntimeConfig, McpTransport, MediaConfig,
    MemoryConfig, MemoryEventsConfig, MemorySemanticConfig, MemoryWebhookConfig, ModelRouteConfig, MultimodalConfig,
    NextcloudTalkConfig, NodeServerConfig, NodesConfig, ObservabilityConfig, OllamaProviderConfig, ProvidersConfig,
    ProxyConfig, ProxyScope, QueryClassificationConfig, RamfluxAttachmentFetch, RamfluxAuthorizationMode,
    RamfluxConfig, RamfluxOnNewMessage, RamfluxSurfaceLimits, ReliabilityCircuitBreakerConfig, ReliabilityConfig,
    RemoteNodeConfig, RemoteTreeLimits, RouterConfig, RouterModelConfig, RuntimeConfig, SchedulerConfig, ScopeConfig,
    ScopeDefault, ScopeRule, SecretsConfig, SecurityConfig, SelfSystemConfig, SessionsSpawnConfig, SkillsConfig,
    SlackConfig, SmartGroupConfig, StorageConfig, StorageProviderConfig, StorageProviderSection, StreamMode,
    SylvodeConnectorConfig, SylvodeStreamMode, TaskRoutingConfig, TaskRoutingIntentConfig, TaskRoutingRule,
    TelegramConfig, ToolTieringConfig, TunnelConfig, UserPolicyConfig, WacliConfig, WebSearchConfig, WebhookConfig,
    WhatsAppConfig, WorkdirError, WorkspaceHooks, WorkspaceMcpServers, active_workspace_init_redirect,
    apply_runtime_proxy_to_builder, bootstrap_max_blocking_threads, build_runtime_proxy_client,
    build_runtime_proxy_client_with_connect_timeout, build_runtime_proxy_client_with_timeouts, default_openprx_dir,
    expand_home, init_workspace_dir, platform_config_dir, process_config_dir, resolve_init_target_dir,
    runtime_proxy_config, runtime_proxy_generation, set_process_config_dir, user_home_dir,
};

#[cfg(test)] // unit-test module
mod tests {
    use super::*;

    #[cfg_attr(test, test)]
    fn default_root_config_populates_catalog_and_sampling_defaults() {
        let defaults = Config::default();
        assert!(defaults.default_provider.is_some(), "catalog provider default expected");
        assert!(defaults.default_model.is_some(), "catalog model default expected");
        assert!(
            defaults.default_temperature > 0.0,
            "positive sampling temperature expected"
        );
    }

    #[cfg_attr(test, test)]
    fn channel_adapter_configs_construct_through_root_reexports() {
        let disabled = false;
        let default_stream = StreamMode::Off;
        let unset_text: Option<String> = Option::None;
        let unset_port: Option<u16> = Option::None;
        let ws_mode = super::schema::LarkReceiveMode::Websocket;

        let tg = TelegramConfig {
            bot_token: "prx_tg_secret".to_owned(),
            allowed_users: vec!["prx_user".to_owned()],
            stream_mode: default_stream,
            draft_update_interval_ms: 750,
            interrupt_on_new_message: disabled,
            mention_only: true,
            group_reply_mode: None,
        };
        let dc = DiscordConfig {
            bot_token: "prx_dc_secret".to_owned(),
            guild_id: Some("987654".to_owned()),
            allowed_users: Vec::new(),
            listen_to_bots: disabled,
            mention_only: true,
            group_reply_mode: None,
        };
        let lk = LarkConfig {
            app_id: "prx_lark_id".to_owned(),
            app_secret: "prx_lark_secret".to_owned(),
            encrypt_key: unset_text.clone(),
            verification_token: unset_text.clone(),
            allowed_users: Vec::new(),
            use_feishu: true,
            receive_mode: ws_mode,
            port: unset_port,
            mention_only: true,
        };
        let nc = NextcloudTalkConfig {
            base_url: "https://talk.example.org".to_owned(),
            app_token: "prx_nc_secret".to_owned(),
            webhook_secret: unset_text,
            allowed_users: vec!["prx_user".to_owned()],
            mention_only: true,
        };

        assert_eq!(tg.allowed_users, vec!["prx_user"]);
        assert_eq!(dc.guild_id.as_deref(), Some("987654"));
        assert!(lk.use_feishu);
        assert_eq!(nc.base_url, "https://talk.example.org");
    }
}
