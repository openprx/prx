//! Tool subsystem for agent-callable capabilities.
//!
//! This module implements the tool execution surface exposed to the LLM during
//! agentic loops. Each tool implements the [`Tool`] trait defined in [`traits`],
//! which requires a name, description, JSON parameter schema, and an async
//! `execute` method returning a structured [`ToolResult`].
//!
//! Tools are assembled into registries by [`default_tools`] (shell, file read/write)
//! and [`all_tools`] (full set including memory, cron, HTTP, delegation,
//! and optional integrations). Security policy enforcement is injected via
//! [`SecurityPolicy`](crate::security::SecurityPolicy) at construction time.
//!
//! # Extension
//!
//! To add a new tool, implement [`Tool`] in a new submodule and register it in
//! [`all_tools_with_runtime`]. See `AGENTS.md` §7.3 for the full change playbook.

mod catalog_snapshot;
mod child_hooks;
pub use catalog_snapshot::{SharedToolCatalogEntry, SharedToolCatalogSnapshot};

pub mod a2ui;
pub mod agents_list;
pub mod atomic_file_cas;
pub mod browser_takeover;
pub(crate) mod capability;
pub(crate) mod chat_assignment;
pub mod chat_profile_update;
pub mod composio;
pub mod config_reload;
pub mod cron;
pub mod delegate;
pub mod document_get_chunk;
pub mod document_ingest;
pub mod document_search;
pub(crate) mod effective_autonomy;
pub mod error_hints;
pub mod execution;
pub mod file_edit;
pub mod file_read;
pub mod file_write;
pub mod gateway;
pub mod http_request;
pub mod image;
pub mod image_info;
pub mod instance_awareness;
mod limits;
pub(crate) mod owner_filesystem;
mod owner_filesystem_dispatch;
pub(crate) mod surface_owner;
// Historical selectors remain test-only until their positive coverage has
// migrated to decision-scoped discovery. Production must not expose them.
#[cfg(test)]
#[path = "../../tests/support/legacy_tool_intent.rs"]
pub(crate) mod legacy_intent_tests;
#[cfg(test)]
#[path = "../../tests/support/legacy_tool_surface_budget.rs"]
mod legacy_tool_surface_budget;
pub mod mcp;
pub mod memory_forget;
pub mod memory_get;
pub mod memory_recall;
pub mod memory_reindex;
pub mod memory_search;
pub mod memory_store;
pub mod message_send;
pub mod nodes;
pub mod os_permissions;
pub mod project_coord;
pub mod prompt;
pub mod proxy_config;
pub mod pushover;
pub mod reply_attach;
pub mod schema;
pub mod session_status;
pub mod sessions_history;
pub mod sessions_list;
pub(crate) mod sessions_read_model;
pub mod sessions_send;
pub mod sessions_spawn;
pub mod shell;
pub mod skills;
pub mod stay_silent;
pub mod subagents;
pub(crate) mod tool_diff;
pub mod traits;
pub mod transcript_history_lookup;
pub mod transcript_search;
pub mod web_fetch;
pub mod web_search_tool;
pub mod xin;

pub use a2ui::{RENDER_UI_TOOL_NAME, RenderUiTool, UI_ACTION_TOOL_NAME, UiActionTool};
pub use agents_list::AgentsListTool;
pub use browser_takeover::{
    BROWSER_REQUEST_TAKEOVER_TOOL_NAME, BROWSER_SESSION_STATUS_TOOL_NAME, BrowserRequestTakeoverTool,
    BrowserSessionStatusTool,
};
pub use chat_profile_update::ChatProfileUpdateTool;
pub use composio::ComposioTool;
pub use config_reload::ConfigReloadTool;
pub use cron::CronTool;
pub use delegate::DelegateTool;
pub use document_get_chunk::DocumentGetChunkTool;
pub use document_ingest::{DocumentIngestTool, DocumentSyncTool};
pub use document_search::DocumentSearchTool;
pub use execution::{
    APPROVAL_DENIED_CHANNEL, APPROVAL_DENIED_CONCURRENT_PENDING, APPROVAL_DENIED_NO_ANSWER,
    APPROVAL_DENIED_NO_APPROVAL_SURFACE, APPROVAL_DENIED_NO_RESOLVER, APPROVAL_DENIED_NO_TERMINAL,
    APPROVAL_DENIED_PROMPT_UNAVAILABLE, APPROVAL_DENIED_SESSION_SWITCHED, APPROVAL_DENIED_USER_REJECTED,
    AdapterOwnedPreparation, ApprovalDenialCause, ApprovalStrategy, ApprovalVerdict, DenyApprovalStrategy,
    DispatchOrigin, EffectPolicy, LegacyToolAdapter, SecurityEffectPolicy, ToolAdapterKind, ToolApprovalDecision,
    ToolApprovalRequest, ToolBackend, ToolCatalog, ToolDescriptor, ToolEffect, ToolExecutionAuditRecord,
    ToolExecutionAuditSink, ToolExecutionCommand, ToolExecutionContext, ToolExecutionDecision, ToolExecutionOutcome,
    ToolExecutionPermit, ToolExecutionPreparation, ToolExecutionService, ToolExecutionStatus,
    TracingToolExecutionAudit, decide_tool_execution,
};
pub use file_edit::FileEditTool;
pub use file_read::FileReadTool;
pub use file_write::FileWriteTool;
pub use gateway::GatewayTool;
pub use http_request::HttpRequestTool;
pub use image::ImageTool;
pub use image_info::ImageInfoTool;
pub use instance_awareness::{INSTANCE_AWARENESS_TOOL_NAME, InstanceAwarenessTool};
pub use mcp::{McpStatusTool, McpTool};
pub use memory_forget::MemoryForgetTool;
pub use memory_get::MemoryGetTool;
pub use memory_recall::MemoryRecallTool;
pub use memory_reindex::MemoryReindexTool;
pub use memory_search::MemorySearchTool;
pub use memory_store::MemoryStoreTool;
pub use message_send::{DaemonMessageSendTool, MessageSendTool};
pub use nodes::NodesTool;
pub use os_permissions::{OS_PERMISSIONS_STATUS_TOOL_NAME, OsPermissionsStatusTool};
pub use project_coord::ProjectCoordTool;
pub use proxy_config::ProxyConfigTool;
pub use pushover::PushoverTool;
pub use reply_attach::{REPLY_ATTACH_TOOL_NAME, ReplyAttachTool};
pub use schema::{ToolSchemaDialect, ToolSchemaRefusals};
pub use session_status::SessionStatusTool;
pub use sessions_history::SessionsHistoryTool;
pub use sessions_list::SessionsListTool;
pub use sessions_send::SessionsSendTool;
pub use sessions_spawn::{ParentToolRegistry, SessionsSpawnTool};
pub use shell::ShellTool;
pub use skills::{SkillExecuteTool, SkillReadTool, SkillsListTool, SkillsManageTool};
pub use stay_silent::{STAY_SILENT_TOOL_NAME, StaySilentTool};
pub use subagents::SubagentsTool;
pub use traits::Tool;
pub use traits::{ToolCategory, ToolResult, ToolSpec, ToolTier};
pub use transcript_history_lookup::{TRANSCRIPT_HISTORY_LOOKUP_TOOL_NAME, TranscriptHistoryLookupTool};
pub use web_fetch::WebFetchTool;
pub use web_search_tool::WebSearchTool;
pub use xin::XinTool;

/// Complete set of statically defined public tool names before runtime
/// eligibility filtering. Dynamic Skill, MCP, and WASM aliases are intentionally
/// excluded because their names come from the active runtime generation.
pub const STATIC_PUBLIC_TOOL_NAMES: &[&str] = &[
    "capability_search",
    "shell",
    "file_read",
    "file_write",
    "file_edit",
    "web_search_tool",
    "web_fetch",
    "http_request",
    "memory_store",
    "memory_recall",
    "memory_search",
    "memory_get",
    "transcript_history_lookup",
    "transcript_search",
    "memory_forget",
    "memory_reindex",
    "project_coord",
    "chat_profile_update",
    "document_search",
    "document_get_chunk",
    "document_ingest",
    "document_sync",
    "skills_list",
    "skill_read",
    "skills_manage",
    "skill_execute",
    "message_send",
    "reply_attach",
    "stay_silent",
    "sessions_spawn",
    "sessions_send",
    "sessions_list",
    "sessions_history",
    "session_status",
    "subagents",
    "delegate",
    "managed_session",
    "cron",
    "xin",
    "chat_schedule",
    "image",
    "image_info",
    "mcp_call",
    "mcp_status",
    "wasm_plugin_call",
    "wasm_plugins_status",
    "wasm_plugins_manage",
    "wasm_plugin_reload",
    "hooks_status",
    "hooks_manage",
    "nodes",
    "gateway",
    "config_reload",
    "proxy_config",
    "agents_list",
    "os_permissions_status",
    "instance_awareness",
    "render_ui",
    "ui_action",
    "browser_session_status",
    "browser_request_takeover",
    "composio",
    "pushover",
];

use crate::config::{Config, DelegateAgentConfig};
use crate::memory::Memory;
use crate::runtime::{NativeRuntime, RuntimeAdapter};
use crate::security::SecurityPolicy;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;

/// Single, authoritative gate for advertising the smart group-reply `stay_silent`
/// tool to the model. `stay_silent` is registered globally (so the tool loop can
/// always resolve a call), but its *spec* must only ever be advertised on smart
/// group-reply turns. Every tool-spec / prompt-instruction construction path
/// (native specs, prompt-guided text, skill-RAG rebuilds, the TUI/Redux
/// dispatcher, gateway sessions) funnels through this helper so that DMs and any
/// non-smart turn — on *any* provider type and *any* path — can never see, and
/// thus never call, `stay_silent`.
///
/// `expose_stay_silent` is `true` only for a smart group-reply turn; otherwise
/// the `stay_silent` spec is removed in place.
pub fn filter_tool_specs_for_exposure(specs: &mut Vec<ToolSpec>, expose_stay_silent: bool) {
    if !expose_stay_silent {
        specs.retain(|spec| spec.name != STAY_SILENT_TOOL_NAME);
    }
}

/// Whether a tool should be advertised to the model given the current exposure
/// context. Mirrors [`filter_tool_specs_for_exposure`] for callers that iterate
/// the registry directly (e.g. the prompt-guided `build_tool_instructions`),
/// keeping a single rule for which tools are exposure-gated.
#[must_use]
pub fn tool_name_is_exposed(name: &str, expose_stay_silent: bool) -> bool {
    expose_stay_silent || name != STAY_SILENT_TOOL_NAME
}

#[derive(Clone)]
pub(crate) struct ArcDelegatingTool {
    inner: Arc<dyn Tool>,
}

impl ArcDelegatingTool {
    pub(crate) fn boxed(inner: Arc<dyn Tool>) -> Box<dyn Tool> {
        Box::new(Self { inner })
    }
}

#[async_trait]
impl Tool for ArcDelegatingTool {
    async fn execute_named_observed(
        &self,
        name: &str,
        args: serde_json::Value,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> anyhow::Result<crate::tools::traits::ToolInvocationResult> {
        self.inner.execute_named_observed(name, args, cancellation).await
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn live_hook_manager(&self) -> Option<Arc<crate::hooks::HookManager>> {
        self.inner.live_hook_manager()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.inner.parameters_schema()
    }

    fn execution_parameters_schema(&self) -> Option<Arc<serde_json::Value>> {
        self.inner.execution_parameters_schema()
    }

    fn normalize_arguments(&self, arguments: &mut serde_json::Value) {
        self.inner.normalize_arguments(arguments);
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        self.inner.execute(args).await
    }

    async fn execute_with_cancellation(
        &self,
        args: serde_json::Value,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        self.inner.execute_with_cancellation(args, cancellation).await
    }

    async fn path_precheck(&self, args: &serde_json::Value) -> Result<(), crate::security::PathRefusal> {
        self.inner.path_precheck(args).await
    }

    async fn refresh(&self) -> anyhow::Result<()> {
        self.inner.refresh().await
    }

    fn supports_name(&self, name: &str) -> bool {
        self.inner.supports_name(name)
    }

    async fn set_active_recipient(&self, recipient: &str) {
        self.inner.set_active_recipient(recipient).await;
    }

    async fn set_active_channel(&self, channel: Arc<dyn crate::channels::traits::Channel>) {
        self.inner.set_active_channel(channel).await;
    }

    fn specs(&self) -> Vec<ToolSpec> {
        self.inner.specs()
    }

    fn spec_for_name(&self, name: &str) -> Option<ToolSpec> {
        self.inner.spec_for_name(name)
    }

    fn catalog_specs(&self) -> Vec<ToolSpec> {
        self.inner.catalog_specs()
    }

    fn immutable_catalog_specs(&self) -> Option<&[ToolSpec]> {
        self.inner.immutable_catalog_specs()
    }

    fn shared_catalog_snapshot(&self) -> Option<SharedToolCatalogSnapshot> {
        self.inner.shared_catalog_snapshot()
    }

    fn catalog_binding_snapshot(&self) -> std::collections::BTreeMap<String, [u8; 32]> {
        self.inner.catalog_binding_snapshot()
    }

    async fn execute_named(&self, name: &str, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        self.inner.execute_named(name, args).await
    }

    async fn execute_named_with_cancellation(
        &self,
        name: &str,
        args: serde_json::Value,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        self.inner
            .execute_named_with_cancellation(name, args, cancellation)
            .await
    }

    fn tier(&self) -> ToolTier {
        self.inner.tier()
    }

    fn categories(&self) -> &'static [ToolCategory] {
        self.inner.categories()
    }

    fn availability(&self) -> crate::capability::CapabilityAvailability {
        self.inner.availability()
    }

    fn mcp_runtime_snapshot(&self) -> Option<crate::tools::mcp::McpRuntimeSnapshot> {
        self.inner.mcp_runtime_snapshot()
    }

    fn catalog_availability_is_configured(&self) -> bool {
        self.inner.catalog_availability_is_configured()
    }
}

fn boxed_registry_from_arcs(tools: Vec<Arc<dyn Tool>>) -> Vec<Box<dyn Tool>> {
    tools.into_iter().map(ArcDelegatingTool::boxed).collect()
}

/// Create the default tool registry
pub fn default_tools(security: Arc<SecurityPolicy>) -> Vec<Box<dyn Tool>> {
    default_tools_with_runtime(security, Arc::new(NativeRuntime::new()))
}

/// Create the default tool registry with explicit runtime adapter.
pub fn default_tools_with_runtime(
    security: Arc<SecurityPolicy>,
    runtime: Arc<dyn RuntimeAdapter>,
) -> Vec<Box<dyn Tool>> {
    let workspace_dir = crate::security::path_policy::effective_root(None, &security).to_path_buf();
    vec![
        Box::new(capability::search_tool::CapabilitySearchTool),
        Box::new(ShellTool::new(runtime, workspace_dir).with_path_policy(security.clone())),
        Box::new(FileReadTool::new(security.clone(), false)),
        Box::new(FileWriteTool::new(security.clone())),
        Box::new(FileEditTool::new(security)),
    ]
}

/// Create full tool registry including memory tools and optional Composio
#[allow(clippy::implicit_hasher, clippy::too_many_arguments)]
pub fn all_tools(
    config: Arc<Config>,
    security: &Arc<SecurityPolicy>,
    memory: Arc<dyn Memory>,
    composio_key: Option<&str>,
    composio_entity_id: Option<&str>,
    browser_config: &crate::config::BrowserConfig,
    http_config: &crate::config::HttpRequestConfig,
    workspace_dir: &std::path::Path,
    agents: &HashMap<String, DelegateAgentConfig>,
    fallback_api_key: Option<&str>,
    root_config: &crate::config::Config,
) -> Vec<Box<dyn Tool>> {
    let shared_config = crate::config::new_shared(config.as_ref().clone());
    all_tools_with_runtime(
        config,
        shared_config,
        security,
        Arc::new(NativeRuntime::new()),
        memory,
        composio_key,
        composio_entity_id,
        browser_config,
        http_config,
        workspace_dir,
        agents,
        fallback_api_key,
        root_config,
    )
}

/// Result of building the full tool registry, including optional side-channel
/// references to specific tool instances that the gateway needs direct access to.
pub struct ToolsRegistryResult {
    pub tools: Vec<Box<dyn Tool>>,
    /// If MCP is enabled, holds a shared reference to the `McpTool` so the
    /// gateway can query runtime-discovered tools without downcasting.
    pub mcp_tool: Option<Arc<McpTool>>,
}

/// Create full tool registry including memory tools and optional Composio.
#[allow(clippy::implicit_hasher, clippy::too_many_arguments)]
pub fn all_tools_with_runtime(
    config: Arc<Config>,
    shared_config: crate::config::SharedConfig,
    security: &Arc<SecurityPolicy>,
    runtime: Arc<dyn RuntimeAdapter>,
    memory: Arc<dyn Memory>,
    composio_key: Option<&str>,
    composio_entity_id: Option<&str>,
    browser_config: &crate::config::BrowserConfig,
    http_config: &crate::config::HttpRequestConfig,
    workspace_dir: &std::path::Path,
    agents: &HashMap<String, DelegateAgentConfig>,
    fallback_api_key: Option<&str>,
    root_config: &crate::config::Config,
) -> Vec<Box<dyn Tool>> {
    let result = all_tools_with_runtime_ext(
        config,
        shared_config,
        security,
        runtime,
        memory,
        composio_key,
        composio_entity_id,
        browser_config,
        http_config,
        workspace_dir,
        agents,
        fallback_api_key,
        root_config,
    );
    result.tools
}

/// Like [`all_tools_with_runtime`] but also returns side-channel references
/// (e.g. `Arc<McpTool>`) for gateway introspection.
#[allow(clippy::implicit_hasher, clippy::too_many_arguments)]
pub fn all_tools_with_runtime_ext(
    config: Arc<Config>,
    shared_config: crate::config::SharedConfig,
    security: &Arc<SecurityPolicy>,
    runtime: Arc<dyn RuntimeAdapter>,
    memory: Arc<dyn Memory>,
    composio_key: Option<&str>,
    composio_entity_id: Option<&str>,
    browser_config: &crate::config::BrowserConfig,
    http_config: &crate::config::HttpRequestConfig,
    workspace_dir: &std::path::Path,
    agents: &HashMap<String, DelegateAgentConfig>,
    fallback_api_key: Option<&str>,
    root_config: &crate::config::Config,
) -> ToolsRegistryResult {
    all_tools_with_runtime_ext_and_extensions(
        config,
        shared_config,
        security,
        runtime,
        memory,
        composio_key,
        composio_entity_id,
        browser_config,
        http_config,
        workspace_dir,
        agents,
        fallback_api_key,
        root_config,
        Vec::new(),
        None,
    )
}

/// Build the full registry and expose additional live capabilities to both the
/// owning entrypoint and its agentic delegates.
#[allow(clippy::implicit_hasher, clippy::too_many_arguments)]
pub fn all_tools_with_runtime_ext_and_extensions(
    config: Arc<Config>,
    shared_config: crate::config::SharedConfig,
    security: &Arc<SecurityPolicy>,
    runtime: Arc<dyn RuntimeAdapter>,
    memory: Arc<dyn Memory>,
    composio_key: Option<&str>,
    composio_entity_id: Option<&str>,
    browser_config: &crate::config::BrowserConfig,
    http_config: &crate::config::HttpRequestConfig,
    workspace_dir: &std::path::Path,
    agents: &HashMap<String, DelegateAgentConfig>,
    fallback_api_key: Option<&str>,
    root_config: &crate::config::Config,
    extensions: Vec<Arc<dyn Tool>>,
    parent_hooks: Option<Arc<crate::hooks::HookManager>>,
) -> ToolsRegistryResult {
    let working_root = crate::security::path_policy::effective_root(config.runtime.workdir.as_deref(), security);
    // Core tools — always registered regardless of module flags.
    let mut tool_arcs: Vec<Arc<dyn Tool>> = vec![
        Arc::new(
            ShellTool::new(runtime.clone(), working_root.to_path_buf())
                .with_env_allowlist(config.runtime.shell_env_allowlist.clone())
                .with_path_policy(security.clone()),
        ),
        Arc::new(
            FileReadTool::new(security.clone(), config.memory.acl_enabled)
                .with_workdir(Some(working_root.to_path_buf())),
        ),
        Arc::new(FileWriteTool::new(security.clone()).with_workdir(Some(working_root.to_path_buf()))),
        Arc::new(FileEditTool::new(security.clone()).with_workdir(Some(working_root.to_path_buf()))),
        // reply_attach hands a file to the current turn's reply where the
        // surface takes attachments, and answers one sentence elsewhere.
        Arc::new(ReplyAttachTool::new(security.clone()).with_workdir(Some(working_root.to_path_buf()))),
        Arc::new(ProxyConfigTool::new(shared_config.clone(), security.clone())),
        Arc::new(PushoverTool::new(security.clone(), workspace_dir.to_path_buf())),
        Arc::new(SkillsListTool::new(workspace_dir.to_path_buf(), root_config.clone())),
        Arc::new(SkillReadTool::new(workspace_dir.to_path_buf(), root_config.clone())),
        Arc::new(SkillsManageTool::from_config(
            workspace_dir.to_path_buf(),
            root_config.clone(),
            security.clone(),
        )),
        Arc::new(SkillExecuteTool::new(
            workspace_dir.to_path_buf(),
            root_config.clone(),
            runtime,
            security.clone(),
            browser_config,
            http_config,
        )),
        // stay_silent lets the model decline to reply in smart group-reply mode.
        // Always registered so the loop can resolve the call; its spec is only
        // advertised to the model on smart group turns (loop-side `expose_stay_silent`
        // gate). A defensive `execute` makes any out-of-loop call a no-op.
        Arc::new(StaySilentTool::new()),
        Arc::new(capability::search_tool::CapabilitySearchTool),
    ];

    // The delegate snapshot is built later from this same Arc collection, so
    // live managers and dynamic routers remain identical at every depth.
    tool_arcs.extend(extensions);

    // Vision tools are always available
    tool_arcs.push(Arc::new(ImageInfoTool::new(security.clone())));
    tool_arcs.push(Arc::new(OsPermissionsStatusTool::new()));
    tool_arcs.push(Arc::new(InstanceAwarenessTool::new(shared_config.clone())));
    tool_arcs.push(Arc::new(RenderUiTool::new()));
    tool_arcs.push(Arc::new(UiActionTool::new()));
    tool_arcs.push(Arc::new(BrowserSessionStatusTool::new()));
    tool_arcs.push(Arc::new(BrowserRequestTakeoverTool::new()));

    // ── Scheduler tools ──
    // The unified `cron` tool is ALWAYS registered (matching the legacy `schedule`
    // tool's always-on availability). The background scheduler is also always
    // started; concrete jobs determine whether any work fires.
    tool_arcs.push(Arc::new(CronTool::new(shared_config.clone(), security.clone())));
    tool_arcs.push(Arc::new(XinTool::new(shared_config.clone(), security.clone())));

    // ── Memory tools ──
    {
        tool_arcs.push(Arc::new(ChatProfileUpdateTool::new(memory.clone(), security.clone())));
        tool_arcs.push(Arc::new(MemoryStoreTool::new(memory.clone(), security.clone())));
        tool_arcs.push(Arc::new(
            MemoryForgetTool::new(memory.clone(), security.clone()).with_acl(config.memory.acl_enabled),
        ));
        tool_arcs.push(Arc::new(MemorySearchTool::new(
            workspace_dir.to_path_buf(),
            memory.clone(),
            config.memory.acl_enabled,
        )));
        tool_arcs.push(Arc::new(MemoryGetTool::new(
            workspace_dir.to_path_buf(),
            memory.clone(),
            config.memory.acl_enabled,
        )));
        tool_arcs.push(Arc::new(TranscriptHistoryLookupTool::new(memory.clone())));
        tool_arcs.push(Arc::new(transcript_search::TranscriptSearchTool::new(memory.clone())));
        transcript_search::warm_index_in_background(memory.clone());
        let doc_workspace_id = config.workspace_id().into_owned();
        tool_arcs.push(Arc::new(
            DocumentSearchTool::new(workspace_dir.to_path_buf(), memory.clone())
                .with_workspace_id(doc_workspace_id.clone()),
        ));
        tool_arcs.push(Arc::new(
            DocumentGetChunkTool::new(workspace_dir.to_path_buf(), memory.clone()).with_workspace_id(doc_workspace_id),
        ));
        tool_arcs.push(Arc::new(DocumentIngestTool::new(
            workspace_dir.to_path_buf(),
            memory.clone(),
            security.clone(),
        )));
        tool_arcs.push(Arc::new(DocumentSyncTool::new(
            workspace_dir.to_path_buf(),
            memory.clone(),
            security.clone(),
        )));
        tool_arcs.push(Arc::new(MemoryReindexTool::new(memory.clone(), security.clone())));

        tool_arcs.push(Arc::new(MemoryRecallTool::new(
            memory.clone(),
            config.memory.acl_enabled,
        )));
        tool_arcs.push(Arc::new(ProjectCoordTool::new(
            shared_config.clone(),
            memory.clone(),
            security.clone(),
        )));
    }

    tool_arcs.push(Arc::new(
        NodesTool::new(shared_config, security.clone())
            .with_shared_memory(memory.clone())
            .with_event_recording(root_config.memory.event_recording_config()),
    ));

    // MCP is always registered. An empty server catalog is a configured-state
    // fact exposed by the tool, not a module-disable switch.
    // Stdio MCP servers start in dedicated directories beside config.toml,
    // outside the agent's workspace (D-088 C-3).
    // Never inside the workspace: without a configuration directory, only a
    // server with an absolute `working_dir` starts (D-095 N-4).
    let mut mcp_tool = McpTool::new(security.clone(), config.mcp.clone(), workspace_dir.to_path_buf())
        .with_full_caller(mcp::level_view::has_full_agent(agents));
    if let Some(config_dir) = root_config
        .config_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
    {
        mcp_tool = mcp_tool.with_launch_root(config_dir.join("mcp"));
    }
    let mcp = Arc::new(mcp_tool);
    tool_arcs.push(mcp.clone());
    tool_arcs.push(Arc::new(McpStatusTool::new(mcp.clone())));
    mcp::subscriptions::adopt(&mcp, workspace_dir, root_config);
    let mcp_tool_ref = Some(mcp);

    if let Some(key) = composio_key {
        if !key.is_empty() {
            tool_arcs.push(Arc::new(ComposioTool::new(key, composio_entity_id, security.clone())));
        }
    }

    // Network tool surfaces are always registered. Both HTTP tools enforce the
    // configured public-domain boundary and block local/private targets.
    tool_arcs.push(Arc::new(HttpRequestTool::new(
        security.clone(),
        browser_config.allowed_domains.clone(),
        http_config.max_response_size,
        http_config.timeout_secs,
    )));

    tool_arcs.push(Arc::new(WebSearchTool::new(
        root_config.web_search.provider.clone(),
        root_config.web_search.brave_api_key.clone(),
        root_config.web_search.max_results,
        root_config.web_search.timeout_secs,
    )));
    tool_arcs.push(Arc::new(WebFetchTool::new(
        browser_config.allowed_domains.clone(),
        root_config.web_search.fetch_max_chars,
        root_config.web_search.timeout_secs,
    )));

    // Always register agents_list (shows what agents are available for delegation)
    if !agents.is_empty() {
        tool_arcs.push(Arc::new(AgentsListTool::new(
            agents.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        )));
    }

    // Add delegation tool when agents are configured
    if !agents.is_empty() {
        let delegate_agents: HashMap<String, DelegateAgentConfig> =
            agents.iter().map(|(name, cfg)| (name.clone(), cfg.clone())).collect();
        // The fallback is the root credential, and it travels only together
        // with the root base URL it was configured with. A fallback that is not
        // the root key has no known endpoint, so it is not used at all.
        let root_api_key = root_config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let delegate_fallback_credential = fallback_api_key
            .map(str::trim)
            .filter(|value| !value.is_empty() && Some(*value) == root_api_key)
            .map(str::to_owned);
        let parent_tools = Arc::new(tool_arcs.clone());
        let delegate_tool = DelegateTool::new(delegate_agents, security.clone())
            .with_root_connection(delegate::RootConnection {
                provider: root_config.default_provider.clone(),
                key: delegate_fallback_credential,
                api_url: root_config.api_url.clone(),
            })
            .with_configured_providers(&crate::providers::ConfiguredProviders::from_config(root_config))
            .with_model_catalog(crate::providers::selection::catalog_for(root_config))
            .with_hint_config(root_config)
            .with_parent_tools(parent_tools)
            .with_reliability(root_config.reliability.clone())
            .with_multimodal_config(root_config.multimodal.clone())
            .with_shared_memory(Arc::clone(&memory))
            .with_event_recording(root_config.memory.event_recording_config());
        let delegate_tool = if let Some(hooks) = parent_hooks {
            delegate_tool.with_parent_hooks(hooks)
        } else {
            delegate_tool
        };
        tool_arcs.push(Arc::new(delegate_tool));
    }

    ToolsRegistryResult {
        tools: boxed_registry_from_arcs(tool_arcs),
        mcp_tool: mcp_tool_ref,
    }
}

#[cfg(test)]
mod mcp_publication_tests;

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::print_stdout,
        clippy::print_stderr,
        clippy::disallowed_types,
        clippy::disallowed_methods,
        clippy::needless_collect,
        clippy::unreadable_literal
    )]
    use super::*;
    use crate::config::{BrowserConfig, Config, MemoryConfig};
    use std::collections::HashSet;
    use tempfile::TempDir;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_string(),
            description: String::new(),
            parameters: serde_json::json!({}),
        }
    }

    #[test]
    fn static_public_tool_inventory_is_complete_unique_and_documented() {
        // 63 since `instance_awareness`.
        assert_eq!(STATIC_PUBLIC_TOOL_NAMES.len(), 63);
        let unique = STATIC_PUBLIC_TOOL_NAMES.iter().copied().collect::<HashSet<_>>();
        assert_eq!(unique.len(), STATIC_PUBLIC_TOOL_NAMES.len());

        let documentation = include_str!("../../docs/tools.md");
        for name in STATIC_PUBLIC_TOOL_NAMES {
            assert!(
                documentation.contains(&format!("`{name}`")),
                "static public tool `{name}` is missing from docs/tools.md"
            );
        }
    }

    struct DynamicDeclaredTool(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait]
    impl Tool for DynamicDeclaredTool {
        fn name(&self) -> &str {
            "dynamic_root"
        }

        fn description(&self) -> &str {
            "test dynamic adapter"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }

        async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolResult> {
            Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("not executable".to_string()),
            })
        }

        fn specs(&self) -> Vec<ToolSpec> {
            vec![self.spec(), spec("dynamic_alias")]
        }

        fn catalog_specs(&self) -> Vec<ToolSpec> {
            vec![self.spec(), spec("catalog_alias")]
        }

        fn immutable_catalog_specs(&self) -> Option<&[ToolSpec]> {
            static SPECS: std::sync::OnceLock<Vec<ToolSpec>> = std::sync::OnceLock::new();
            Some(SPECS.get_or_init(|| self.catalog_specs()))
        }

        fn shared_catalog_snapshot(&self) -> Option<SharedToolCatalogSnapshot> {
            Some(SharedToolCatalogSnapshot::new(vec![(
                spec("catalog_alias"),
                Some([7; 32]),
            )]))
        }

        fn catalog_binding_snapshot(&self) -> std::collections::BTreeMap<String, [u8; 32]> {
            std::collections::BTreeMap::from([("catalog_alias".to_string(), [7; 32])])
        }

        fn supports_name(&self, name: &str) -> bool {
            matches!(name, "dynamic_root" | "dynamic_alias")
        }

        fn availability(&self) -> crate::capability::CapabilityAvailability {
            crate::capability::CapabilityAvailability::declared("test backend unavailable")
        }

        fn catalog_availability_is_configured(&self) -> bool {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            false
        }
    }

    #[test]
    fn arc_registry_adapter_preserves_dynamic_contract() {
        let fact_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tools = boxed_registry_from_arcs(vec![Arc::new(DynamicDeclaredTool(Arc::clone(&fact_calls)))]);
        assert_eq!(tools[0].specs().len(), 2);
        assert!(tools[0].supports_name("dynamic_alias"));
        assert_eq!(
            tools[0].availability().level,
            crate::capability::CapabilityAvailabilityLevel::Declared
        );
        assert_eq!(tools[0].catalog_specs().get(1).unwrap().name, "catalog_alias");
        assert_eq!(
            tools[0].immutable_catalog_specs().unwrap().get(1).unwrap().name,
            "catalog_alias"
        );
        assert_eq!(tools[0].catalog_binding_snapshot().get("catalog_alias"), Some(&[7; 32]));
        let shared = tools[0].shared_catalog_snapshot().unwrap();
        assert_eq!(shared.entry("catalog_alias").unwrap().binding_digest(), Some([7; 32]));
        assert!(shared.entry("dynamic_alias").is_none());
        assert!(!tools[0].catalog_availability_is_configured());
        assert_eq!(fact_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    struct CatalogAliasTool;

    #[async_trait]
    impl Tool for CatalogAliasTool {
        fn name(&self) -> &str {
            "prx_catalog_root"
        }

        fn description(&self) -> &str {
            "PRX executable catalog alias fixture"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type":"object","properties":{}})
        }

        fn catalog_specs(&self) -> Vec<ToolSpec> {
            vec![self.spec(), spec("prx_catalog_alias")]
        }

        fn spec_for_name(&self, name: &str) -> Option<ToolSpec> {
            self.catalog_specs().into_iter().find(|entry| entry.name == name)
        }

        fn supports_name(&self, name: &str) -> bool {
            matches!(name, "prx_catalog_root" | "prx_catalog_alias")
        }

        async fn execute(&self, _: serde_json::Value) -> anyhow::Result<ToolResult> {
            anyhow::bail!("catalog alias fixture requires named dispatch")
        }

        async fn execute_named(&self, name: &str, _: serde_json::Value) -> anyhow::Result<ToolResult> {
            if !self.supports_name(name) {
                anyhow::bail!("unsupported PRX fixture alias");
            }
            Ok(ToolResult {
                success: true,
                output: format!("executed:{name}"),
                error: None,
            })
        }
    }

    #[tokio::test]
    async fn arc_registry_adapter_resolves_and_executes_catalog_only_alias() {
        let tools = boxed_registry_from_arcs(vec![Arc::new(CatalogAliasTool)]);
        let tool = tools.first().expect("wrapped fixture");
        assert!(tool.specs().iter().all(|entry| entry.name != "prx_catalog_alias"));
        let catalog_spec = tool
            .catalog_specs()
            .into_iter()
            .find(|entry| entry.name == "prx_catalog_alias")
            .expect("catalog-only alias");
        let exact = tool.spec_for_name("prx_catalog_alias").expect("exact catalog alias");
        assert_eq!(exact.name, catalog_spec.name);
        assert_eq!(exact.description, catalog_spec.description);
        assert_eq!(exact.parameters, catalog_spec.parameters);
        assert!(tool.spec_for_name("prx_unknown_alias").is_none());
        assert!(!tool.supports_name("prx_unknown_alias"));
        let result = tool
            .execute_named("prx_catalog_alias", serde_json::json!({}))
            .await
            .expect("named alias dispatch");
        assert!(result.success);
        assert_eq!(result.output, "executed:prx_catalog_alias");
        assert!(
            tool.execute_named("prx_unknown_alias", serde_json::json!({}))
                .await
                .is_err()
        );
        let service = crate::tools::execution::ToolExecutionService::with_security_policy(
            tools,
            Arc::new(SecurityPolicy::default()),
        );
        let descriptor = service
            .current_descriptor("prx_catalog_alias")
            .expect("executor exact alias resolution");
        assert_eq!(descriptor.backend_name, "prx_catalog_root");
        assert_eq!(descriptor.public_name, "prx_catalog_alias");
        assert!(service.current_descriptor("prx_unknown_alias").is_none());
    }

    #[test]
    fn filter_tool_specs_for_exposure_removes_stay_silent_when_not_exposed() {
        let mut specs = vec![spec("shell"), spec(STAY_SILENT_TOOL_NAME), spec("file_read")];
        filter_tool_specs_for_exposure(&mut specs, false);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["shell", "file_read"]);
        assert!(!names.contains(&STAY_SILENT_TOOL_NAME));
    }

    #[test]
    fn filter_tool_specs_for_exposure_keeps_stay_silent_when_exposed() {
        let mut specs = vec![spec("shell"), spec(STAY_SILENT_TOOL_NAME)];
        filter_tool_specs_for_exposure(&mut specs, true);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&STAY_SILENT_TOOL_NAME));
        assert_eq!(names.len(), 2);
    }

    #[test]
    fn tool_name_is_exposed_gates_only_stay_silent() {
        // Non-stay_silent tools are always exposed regardless of the flag.
        assert!(tool_name_is_exposed("shell", false));
        assert!(tool_name_is_exposed("shell", true));
        // stay_silent is gated on the flag.
        assert!(!tool_name_is_exposed(STAY_SILENT_TOOL_NAME, false));
        assert!(tool_name_is_exposed(STAY_SILENT_TOOL_NAME, true));
    }

    fn test_config(tmp: &TempDir) -> Config {
        Config {
            workspace_dir: tmp.path().join("workspace"),
            config_path: tmp.path().join("config.toml"),
            ..Config::default()
        }
    }

    #[test]
    fn default_tools_has_expected_count() {
        let security = Arc::new(SecurityPolicy::default());
        let tools = default_tools(security);
        assert_eq!(tools.len(), 5);
    }

    #[test]
    fn all_tools_excludes_browser_when_disabled() {
        let tmp = TempDir::new().unwrap();
        let security = Arc::new(SecurityPolicy::default());
        let mem_cfg = MemoryConfig {
            backend: "markdown".into(),
            ..MemoryConfig::default()
        };
        let mem: Arc<dyn Memory> = Arc::from(crate::memory::create_memory(&mem_cfg, tmp.path(), None).unwrap());

        let browser = BrowserConfig {
            allowed_domains: vec!["example.com".into()],
            ..BrowserConfig::default()
        };
        let http = crate::config::HttpRequestConfig::default();
        let cfg = test_config(&tmp);

        let tools = all_tools(
            Arc::new(Config::default()),
            &security,
            mem,
            None,
            None,
            &browser,
            &http,
            tmp.path(),
            &HashMap::new(),
            None,
            &cfg,
        );
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        assert!(!names.contains(&"browser_open"));
        assert!(names.contains(&"cron"));
        // The seven legacy single-purpose scheduler tools are fully consolidated
        // into `cron` and must no longer be registered.
        for removed in [
            "schedule",
            "cron_add",
            "cron_list",
            "cron_remove",
            "cron_run",
            "cron_runs",
            "cron_update",
        ] {
            assert!(
                !names.contains(&removed),
                "removed tool `{removed}` is still registered"
            );
        }
        assert!(names.contains(&"pushover"));
        assert!(names.contains(&"proxy_config"));
        assert!(
            names.contains(&"mcp_call"),
            "MCP must be registered even with zero servers"
        );
        assert!(names.contains(&"http_request"));
        assert!(names.contains(&"web_search_tool"));
        for added in [
            "skills_list",
            "skill_read",
            "skills_manage",
            "skill_execute",
            "document_ingest",
            "document_sync",
            "mcp_status",
        ] {
            assert!(
                names.contains(&added),
                "new capability tool `{added}` is not registered"
            );
        }
        assert!(
            names.contains(&"web_fetch"),
            "web_fetch registration must not depend on its allowlist"
        );
    }

    #[test]
    fn all_tools_never_registers_removed_shell_shim_tools() {
        // The five thin-shim tools (canvas/screenshot/browser/tts/browser_open)
        // were removed in favour of the agent driving shell directly. They must
        // never be registered, even with browser support enabled in config.
        let tmp = TempDir::new().unwrap();
        let security = Arc::new(SecurityPolicy::default());
        let mem_cfg = MemoryConfig {
            backend: "markdown".into(),
            ..MemoryConfig::default()
        };
        let mem: Arc<dyn Memory> = Arc::from(crate::memory::create_memory(&mem_cfg, tmp.path(), None).unwrap());

        let browser = BrowserConfig {
            allowed_domains: vec!["example.com".into()],
            ..BrowserConfig::default()
        };
        let http = crate::config::HttpRequestConfig::default();
        let cfg = test_config(&tmp);

        let tools = all_tools(
            Arc::new(Config::default()),
            &security,
            mem,
            None,
            None,
            &browser,
            &http,
            tmp.path(),
            &HashMap::new(),
            None,
            &cfg,
        );
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        for removed in ["canvas", "screenshot", "browser", "tts", "browser_open"] {
            assert!(
                !names.contains(&removed),
                "removed shell-shim tool `{removed}` is still registered"
            );
        }
        // The surviving native tools are unaffected by the removal.
        assert!(names.contains(&"image_info"));
        assert!(names.contains(&"pushover"));
        assert!(names.contains(&"proxy_config"));
    }

    #[test]
    fn all_tools_registers_acl_scoped_memory_recall_when_acl_enabled() {
        let tmp = TempDir::new().unwrap();
        let security = Arc::new(SecurityPolicy::default());
        let mem_cfg = MemoryConfig {
            backend: "markdown".into(),
            acl_enabled: true,
            ..MemoryConfig::default()
        };
        let mem: Arc<dyn Memory> = Arc::from(crate::memory::create_memory(&mem_cfg, tmp.path(), None).unwrap());

        let browser = BrowserConfig::default();
        let http = crate::config::HttpRequestConfig::default();
        let cfg = Config {
            memory: mem_cfg.clone(),
            ..test_config(&tmp)
        };

        let tools = all_tools(
            Arc::new(cfg.clone()),
            &security,
            mem,
            None,
            None,
            &browser,
            &http,
            tmp.path(),
            &HashMap::new(),
            None,
            &cfg,
        );
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        assert!(names.contains(&"memory_recall"));
        assert!(names.contains(&"document_search"));
        assert!(names.contains(&"document_get_chunk"));
        assert!(names.contains(&"memory_reindex"));
        let catalog = ToolCatalog::from_boxed_registry(&tools);
        assert!(catalog.descriptor("document_ingest").is_some());
        assert!(catalog.descriptor("document_sync").is_some());
        assert!(
            catalog.tool_specs().iter().all(|spec| spec.name != "document_ingest"),
            "declared-only document ingestion must not be advertised for markdown memory"
        );
    }

    #[test]
    fn default_tools_names() {
        let security = Arc::new(SecurityPolicy::default());
        let tools = default_tools(security);
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        assert!(names.contains(&"capability_search"));
        assert!(names.contains(&"shell"));
        assert!(names.contains(&"file_read"));
        assert!(names.contains(&"file_write"));
        assert!(names.contains(&"file_edit"));
    }

    #[test]
    fn default_tools_all_have_descriptions() {
        let security = Arc::new(SecurityPolicy::default());
        let tools = default_tools(security);
        for tool in &tools {
            assert!(
                !tool.description().is_empty(),
                "Tool {} has empty description",
                tool.name()
            );
        }
    }

    #[test]
    fn default_tools_all_have_schemas() {
        let security = Arc::new(SecurityPolicy::default());
        let tools = default_tools(security);
        for tool in &tools {
            let schema = tool.parameters_schema();
            assert!(schema.is_object(), "Tool {} schema is not an object", tool.name());
            assert!(
                schema["properties"].is_object(),
                "Tool {} schema has no properties",
                tool.name()
            );
            crate::tools::schema::SchemaCleanr::validate(&schema)
                .unwrap_or_else(|error| panic!("Tool {} has an invalid schema: {error}", tool.name()));
        }
    }

    #[test]
    fn full_registry_specs_have_valid_schemas() {
        let tmp = TempDir::new().unwrap();
        let security = Arc::new(SecurityPolicy::default());
        let mem_cfg = MemoryConfig {
            backend: "markdown".into(),
            ..MemoryConfig::default()
        };
        let memory: Arc<dyn Memory> = Arc::from(crate::memory::create_memory(&mem_cfg, tmp.path(), None).unwrap());
        let browser = BrowserConfig::default();
        let http = crate::config::HttpRequestConfig::default();
        let config = test_config(&tmp);
        let agents = HashMap::from([(
            "schema-audit".to_string(),
            DelegateAgentConfig {
                rf_account_id: None,
                messaging: crate::config::schema::AgentMessaging::default(),
                approval_wait_secs: 600,
                limits: crate::config::AgentLimits::default(),
                provider: "ollama".to_string(),
                model: "test-model".to_string(),
                system_prompt: None,
                api_key: None,
                credential_ref: None,
                temperature: None,
                max_depth: 1,
                agentic: false,
                allowed_tools: vec!["shell".to_string()],
                identity_dir: None,
                memory_scope: None,
                spawn_enabled: None,
                enabled: true,
                autonomy: None,
                parent: None,
                profile: None,
                skills: None,
                tool_approvals: std::collections::BTreeMap::new(),
            },
        )]);
        let tools = all_tools(
            Arc::new(config.clone()),
            &security,
            memory,
            Some("schema-audit-key"),
            None,
            &browser,
            &http,
            tmp.path(),
            &agents,
            Some("schema-audit-fallback-key"),
            &config,
        );

        let names = tools.iter().map(|tool| tool.name()).collect::<HashSet<_>>();
        for conditional in ["composio", "agents_list", "delegate"] {
            assert!(
                names.contains(conditional),
                "conditional tool `{conditional}` was not audited"
            );
        }

        for tool in &tools {
            for spec in tool.specs() {
                crate::tools::schema::SchemaCleanr::validate(&spec.parameters).unwrap_or_else(|error| {
                    panic!(
                        "Tool spec {} from {} has an invalid schema: {error}",
                        spec.name,
                        tool.name()
                    )
                });
            }
        }
    }

    #[test]
    fn tool_spec_generation() {
        let security = Arc::new(SecurityPolicy::default());
        let tools = default_tools(security);
        for tool in &tools {
            let spec = tool.spec();
            assert_eq!(spec.name, tool.name());
            assert_eq!(spec.description, tool.description());
            assert!(spec.parameters.is_object());
        }
    }

    #[test]
    fn tool_result_serde() {
        let result = ToolResult {
            success: true,
            output: "hello".into(),
            error: None,
        };
        let json = serde_json::to_string(&result).unwrap();
        let parsed: ToolResult = serde_json::from_str(&json).unwrap();
        assert!(parsed.success);
        assert_eq!(parsed.output, "hello");
        assert!(parsed.error.is_none());
    }

    #[test]
    fn tool_result_with_error_serde() {
        let result = ToolResult {
            success: false,
            output: String::new(),
            error: Some("boom".into()),
        };
        let json = serde_json::to_string(&result).unwrap();
        let parsed: ToolResult = serde_json::from_str(&json).unwrap();
        assert!(!parsed.success);
        assert_eq!(parsed.error.as_deref(), Some("boom"));
    }

    #[test]
    fn tool_spec_serde() {
        let spec = ToolSpec {
            name: "test".into(),
            description: "A test tool".into(),
            parameters: serde_json::json!({"type": "object"}),
        };
        let json = serde_json::to_string(&spec).unwrap();
        let parsed: ToolSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.name, "test");
        assert_eq!(parsed.description, "A test tool");
    }

    #[test]
    fn all_tools_includes_delegate_when_agents_configured() {
        let tmp = TempDir::new().unwrap();
        let security = Arc::new(SecurityPolicy::default());
        let mem_cfg = MemoryConfig {
            backend: "markdown".into(),
            ..MemoryConfig::default()
        };
        let mem: Arc<dyn Memory> = Arc::from(crate::memory::create_memory(&mem_cfg, tmp.path(), None).unwrap());

        let browser = BrowserConfig::default();
        let http = crate::config::HttpRequestConfig::default();
        let cfg = test_config(&tmp);

        let mut agents = HashMap::new();
        agents.insert(
            "researcher".to_string(),
            DelegateAgentConfig {
                rf_account_id: None,
                messaging: crate::config::schema::AgentMessaging::default(),
                approval_wait_secs: 600,
                limits: crate::config::AgentLimits::default(),
                provider: "ollama".to_string(),
                model: "llama3".to_string(),
                system_prompt: None,
                api_key: None,
                credential_ref: None,
                temperature: None,
                max_depth: 3,
                agentic: false,
                allowed_tools: Vec::new(),
                identity_dir: None,
                memory_scope: None,
                spawn_enabled: None,
                enabled: true,
                autonomy: None,
                parent: None,
                profile: None,
                skills: None,
                tool_approvals: std::collections::BTreeMap::new(),
            },
        );

        let tools = all_tools(
            Arc::new(Config::default()),
            &security,
            mem,
            None,
            None,
            &browser,
            &http,
            tmp.path(),
            &agents,
            Some("delegate-test-credential"),
            &cfg,
        );
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        assert!(names.contains(&"delegate"));
    }

    /// INT-2B a32: the registry hands the delegate its root connection as
    /// one unit, so a child on the root provider reaches the root `api_url`
    /// with the root key. Wiring coverage (no red-before): drop `api_url`
    /// from the `RootConnection` the registry builds and the request goes to
    /// the catalog default host instead, so this test fails.
    #[tokio::test]
    async fn all_tools_delegate_reaches_the_root_api_url_with_the_root_key() {
        use crate::providers::credential_probe::{CredentialProbe, PROBE_MODEL};
        const ROOT_SENTINEL: &str = "A32-ALL-TOOLS-ROOT-SENTINEL";
        let tmp = TempDir::new().unwrap();
        let probe = CredentialProbe::start().await;
        let security = Arc::new(SecurityPolicy {
            workspace_dir: tmp.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let mem_cfg = MemoryConfig {
            backend: "sqlite".into(),
            ..MemoryConfig::default()
        };
        let mem: Arc<dyn Memory> = Arc::from(crate::memory::create_memory(&mem_cfg, tmp.path(), None).unwrap());
        let mut root = test_config(&tmp);
        std::fs::create_dir_all(&root.workspace_dir).expect("test: create delegate workspace");
        root.autonomy.level = crate::security::AutonomyLevel::Full;
        root.default_provider = Some("litellm".to_string());
        root.api_key = Some(ROOT_SENTINEL.to_string());
        root.api_url = Some(probe.base_url());
        root.providers.models.push(
            serde_json::from_value(serde_json::json!({
                "provider": "litellm",
                "model": PROBE_MODEL,
                "operations": ["chat"],
                "native_tools": false
            }))
            .expect("test: child model metadata"),
        );
        root.cost.prices.insert(
            format!("litellm/{PROBE_MODEL}"),
            crate::config::schema::ModelPricing {
                input: 1.0,
                output: 1.0,
                cache_write: 1.0,
                cache_read: 1.0,
            },
        );
        let agents = HashMap::from([(
            "a".to_string(),
            DelegateAgentConfig {
                rf_account_id: None,
                messaging: crate::config::schema::AgentMessaging::default(),
                approval_wait_secs: 600,
                limits: crate::config::AgentLimits::default(),
                provider: "litellm".to_string(),
                model: PROBE_MODEL.to_string(),
                system_prompt: None,
                api_key: None,
                credential_ref: None,
                temperature: None,
                max_depth: 3,
                agentic: false,
                allowed_tools: Vec::new(),
                identity_dir: None,
                memory_scope: None,
                spawn_enabled: None,
                enabled: true,
                autonomy: None,
                parent: None,
                profile: None,
                skills: None,
                tool_approvals: std::collections::BTreeMap::new(),
            },
        )]);
        root.agents = agents.clone();

        let tools = all_tools(
            Arc::new(root.clone()),
            &security,
            Arc::clone(&mem),
            None,
            None,
            &BrowserConfig::default(),
            &crate::config::HttpRequestConfig::default(),
            tmp.path(),
            &agents,
            Some(ROOT_SENTINEL),
            &root,
        );
        let registry = crate::agent::test_admission::registry_with_search(tools);
        let message = crate::channels::traits::ChannelMessage {
            id: "prx-tools-delegate-parent".to_owned(),
            sender: "prx_user".to_owned(),
            reply_target: "prx_channel".to_owned(),
            content: "delegate hi".to_owned(),
            channel: "tools-test".to_owned(),
            timestamp: 0,
            chat_kind: crate::channels::traits::ChatKind::Dm,
            chat_title: None,
            sender_display: None,
            thread_ts: None,
            mentioned_uuids: Vec::new(),
            mentioned: false,
            is_group_hint: false,
            sender_is_bot: false,
        };
        let cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
            .expect("test: delegate cleanup owner");
        // This fixture owns the large admission future. Keep it behind one
        // pointer through the cleanup scope's task-local and select wrappers.
        let result = cleanup
            .scope_admission(Box::pin(async {
                let admitted = crate::agent::test_admission::AdmittedTurn::ordinary_controlled_channel_with_memory(
                    root,
                    message,
                    registry,
                    mem,
                    ("ollama", "prx-local-model"),
                )
                .await;
                admitted
                    .execute_tool("delegate", serde_json::json!({"agent": "a", "prompt": "hi"}))
                    .await
            }))
            .await
            .expect("test: delegate returns a tool result");

        assert!(result.success, "{:?}", result.error);
        assert_eq!(
            probe.requests().len(),
            1,
            "the child reached the root api_url: {result:?}"
        );
        assert!(probe.saw(ROOT_SENTINEL), "with the root key");
        cleanup
            .run(async { Ok(()) })
            .await
            .expect("test: delegate cleanup is confirmed");
    }

    #[test]
    fn all_tools_excludes_delegate_when_no_agents() {
        let tmp = TempDir::new().unwrap();
        let security = Arc::new(SecurityPolicy::default());
        let mem_cfg = MemoryConfig {
            backend: "markdown".into(),
            ..MemoryConfig::default()
        };
        let mem: Arc<dyn Memory> = Arc::from(crate::memory::create_memory(&mem_cfg, tmp.path(), None).unwrap());

        let browser = BrowserConfig::default();
        let http = crate::config::HttpRequestConfig::default();
        let cfg = test_config(&tmp);

        let tools = all_tools(
            Arc::new(Config::default()),
            &security,
            mem,
            None,
            None,
            &browser,
            &http,
            tmp.path(),
            &HashMap::new(),
            None,
            &cfg,
        );
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        assert!(!names.contains(&"delegate"));
    }
}

#[cfg(test)]
#[cfg(unix)]
mod shell_parity_tests;
