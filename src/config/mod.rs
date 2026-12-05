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

pub use generation::{
    ConfigApplyReport, ConfigGeneration, ConfigGenerationAuditEvent, ConfigGenerationAuditSink, ConfigGenerationId,
    ConfigGenerationManager, ConfigGenerationParticipant, ConfigGenerationStatus, ConfigReloadFailure,
    ConfigReloadTrigger, ConfigSourceRevision, DeferredConfigChange, DesiredConfigState, PreparedConfigGeneration,
};
pub use hotreload::{HotReloadManager, SharedConfig, new_shared};
pub(crate) use schema::set_runtime_proxy_config;

pub use schema::{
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
    WhatsAppConfig, WorkdirError, WorkspaceHooks, WorkspaceMcpServers, apply_runtime_proxy_to_builder,
    bootstrap_max_blocking_threads, build_runtime_proxy_client, build_runtime_proxy_client_with_connect_timeout,
    build_runtime_proxy_client_with_timeouts, default_openprx_dir, expand_home, init_workspace_dir,
    platform_config_dir, process_config_dir, resolve_init_target_dir, runtime_proxy_config, runtime_proxy_generation,
    set_process_config_dir, user_home_dir,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reexported_config_default_is_constructible() {
        let config = Config::default();

        assert!(config.default_provider.is_some());
        assert!(config.default_model.is_some());
        assert!(config.default_temperature > 0.0);
    }

    #[test]
    fn reexported_channel_configs_are_constructible() {
        let telegram = TelegramConfig {
            bot_token: "token".into(),
            allowed_users: vec!["alice".into()],
            stream_mode: StreamMode::default(),
            draft_update_interval_ms: 1000,
            interrupt_on_new_message: false,
            mention_only: false,
            group_reply_mode: None,
        };

        let discord = DiscordConfig {
            bot_token: "token".into(),
            guild_id: Some("123".into()),
            allowed_users: vec![],
            listen_to_bots: false,
            mention_only: false,
            group_reply_mode: None,
        };

        let lark = LarkConfig {
            app_id: "app-id".into(),
            app_secret: "app-secret".into(),
            encrypt_key: None,
            verification_token: None,
            allowed_users: vec![],
            use_feishu: false,
            receive_mode: crate::config::schema::LarkReceiveMode::Websocket,
            port: None,
            mention_only: false,
        };

        let nextcloud_talk = NextcloudTalkConfig {
            base_url: "https://cloud.example.com".into(),
            app_token: "app-token".into(),
            webhook_secret: None,
            allowed_users: vec!["*".into()],
            mention_only: false,
        };

        assert_eq!(telegram.allowed_users.len(), 1);
        assert_eq!(discord.guild_id.as_deref(), Some("123"));
        assert!(!lark.use_feishu);
        assert_eq!(nextcloud_talk.allowed_users, vec!["*"]);
    }
}
