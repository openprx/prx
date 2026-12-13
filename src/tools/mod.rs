//! Agent-callable capability registry, dynamic catalog adapters, and exposure gates.
//! Every built-in or dynamic capability implements [`Tool`] (defined in [`traits`]) and is
//! assembled into turn-scoped registries by [`default_tools`] or [`all_tools_with_runtime_ext_and_extensions`].

mod catalog_snapshot;
mod child_hooks;
pub use self::catalog_snapshot::{SharedToolCatalogEntry, SharedToolCatalogSnapshot};

pub mod a2ui;
pub mod agents_list;
pub mod atomic_file_cas;
pub mod browser_takeover;
pub mod build_diagnostics;
pub(crate) mod capability;
pub(crate) mod chat_assignment;
pub mod chat_profile_update;
pub mod code_outline;
pub mod code_search;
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
pub mod find_files;
pub mod gateway;
pub mod git_inspect;
pub mod http_request;
pub mod image;
pub mod image_info;
pub mod instance_awareness;
#[cfg(all(test, not(doctest)))]
#[path = "../../tests/support/legacy_tool_intent.rs"]
pub(crate) mod legacy_intent_tests;
#[cfg(all(test, not(doctest)))]
#[path = "../../tests/support/legacy_tool_surface_budget.rs"]
mod legacy_tool_surface_budget;
mod limits;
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
pub(crate) mod owner_filesystem;
mod owner_filesystem_dispatch;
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
pub(crate) mod surface_owner;
pub mod task_plan;
pub(crate) mod tool_diff;
pub mod traits;
pub mod transcript_history_lookup;
pub mod transcript_search;
pub mod web_fetch;
pub mod web_search_tool;
pub mod xin;

pub use self::a2ui::{RENDER_UI_TOOL_NAME, RenderUiTool, UI_ACTION_TOOL_NAME, UiActionTool};
pub use self::agents_list::AgentsListTool;
pub use self::browser_takeover::{
    BROWSER_REQUEST_TAKEOVER_TOOL_NAME, BROWSER_SESSION_STATUS_TOOL_NAME, BrowserRequestTakeoverTool,
    BrowserSessionStatusTool,
};
pub use self::build_diagnostics::BuildDiagnosticsTool;
pub use self::chat_profile_update::ChatProfileUpdateTool;
pub use self::code_outline::CodeOutlineTool;
pub use self::code_search::CodeSearchTool;
pub use self::composio::ComposioTool;
pub use self::config_reload::ConfigReloadTool;
pub use self::cron::CronTool;
pub use self::delegate::DelegateTool;
pub use self::document_get_chunk::DocumentGetChunkTool;
pub use self::document_ingest::{DocumentIngestTool, DocumentSyncTool};
pub use self::document_search::DocumentSearchTool;
pub use self::execution::{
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
pub use self::file_edit::FileEditTool;
pub use self::file_read::FileReadTool;
pub use self::file_write::FileWriteTool;
pub use self::find_files::FindFilesTool;
pub use self::gateway::GatewayTool;
pub use self::git_inspect::GitInspectTool;
pub use self::http_request::HttpRequestTool;
pub use self::image::ImageTool;
pub use self::image_info::ImageInfoTool;
pub use self::instance_awareness::{INSTANCE_AWARENESS_TOOL_NAME, InstanceAwarenessTool};
pub use self::mcp::{McpStatusTool, McpTool};
pub use self::memory_forget::MemoryForgetTool;
pub use self::memory_get::MemoryGetTool;
pub use self::memory_recall::MemoryRecallTool;
pub use self::memory_reindex::MemoryReindexTool;
pub use self::memory_search::MemorySearchTool;
pub use self::memory_store::MemoryStoreTool;
pub use self::message_send::{DaemonMessageSendTool, MessageSendTool};
pub use self::nodes::NodesTool;
pub use self::os_permissions::{OS_PERMISSIONS_STATUS_TOOL_NAME, OsPermissionsStatusTool};
pub use self::project_coord::ProjectCoordTool;
pub use self::proxy_config::ProxyConfigTool;
pub use self::pushover::PushoverTool;
pub use self::reply_attach::{REPLY_ATTACH_TOOL_NAME, ReplyAttachTool};
pub use self::schema::{ToolSchemaDialect, ToolSchemaRefusals};
pub use self::session_status::SessionStatusTool;
pub use self::sessions_history::SessionsHistoryTool;
pub use self::sessions_list::SessionsListTool;
pub use self::sessions_send::SessionsSendTool;
pub use self::sessions_spawn::{ParentToolRegistry, SessionsSpawnTool};
pub use self::shell::ShellTool;
pub use self::skills::{SkillExecuteTool, SkillReadTool, SkillsListTool, SkillsManageTool};
pub use self::stay_silent::{STAY_SILENT_TOOL_NAME, StaySilentTool};
pub use self::subagents::SubagentsTool;
pub use self::task_plan::TaskPlanTool;
pub use self::traits::{Tool, ToolCategory, ToolResult, ToolSpec, ToolTier};
pub use self::transcript_history_lookup::{TRANSCRIPT_HISTORY_LOOKUP_TOOL_NAME, TranscriptHistoryLookupTool};
pub use self::web_fetch::WebFetchTool;
pub use self::web_search_tool::WebSearchTool;
pub use self::xin::XinTool;

/// Statically declared public tool names prior to runtime eligibility filtering.
/// Dynamic Skill, MCP, and WASM aliases derive from the live runtime generation and are excluded here.
pub const STATIC_PUBLIC_TOOL_NAMES: &[&str] = &[
    "capability_search",
    "shell",
    "file_read",
    "file_write",
    "file_edit",
    "code_search",
    "code_outline",
    "find_files",
    "git_inspect",
    "build_diagnostics",
    "task_plan",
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

use crate::config::{BrowserConfig, Config, DelegateAgentConfig, HttpRequestConfig, SharedConfig};
use crate::memory::Memory;
use crate::runtime::{NativeRuntime, RuntimeAdapter};
use crate::security::SecurityPolicy;
use async_trait::async_trait as prx_async_trait;
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

type SharedToolHandle = Arc<dyn Tool>;
type SecurityRef = Arc<SecurityPolicy>;
type RuntimeRef = Arc<dyn RuntimeAdapter>;
type BoxedToolList = Vec<Box<dyn Tool>>;
type AgentProfileMap = HashMap<String, DelegateAgentConfig>;

/// Authoritative gate controlling whether `stay_silent` is advertised in provider-facing specs.
/// `stay_silent` stays registered globally for resolution, while non-smart-group turns strip its spec.
pub fn filter_tool_specs_for_exposure(specs: &mut Vec<ToolSpec>, expose_stay_silent: bool) {
    if !expose_stay_silent {
        specs.retain(|spec| spec.name != STAY_SILENT_TOOL_NAME);
    }
}

/// Returns `true` when `name` may be advertised under the current smart-group exposure flag.
#[must_use]
pub fn tool_name_is_exposed(name: &str, expose_stay_silent: bool) -> bool {
    expose_stay_silent || name != STAY_SILENT_TOOL_NAME
}

pub(crate) struct SharedArcToolAdapter {
    target: SharedToolHandle,
}

impl Clone for SharedArcToolAdapter {
    fn clone(&self) -> Self {
        Self {
            target: Arc::clone(&self.target),
        }
    }
}

pub(crate) type ArcDelegatingTool = SharedArcToolAdapter;

impl SharedArcToolAdapter {
    pub(crate) fn boxed(target: SharedToolHandle) -> Box<dyn Tool> {
        let adapter = Self { target };
        Box::new(adapter)
    }
}

#[prx_async_trait]
impl Tool for SharedArcToolAdapter {
    async fn execute_named_observed(
        &self,
        name: &str,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<crate::tools::traits::ToolInvocationResult> {
        self.target.execute_named_observed(name, args, cancellation).await
    }

    fn name(&'_ self) -> &'_ str {
        let delegate = self.target.as_ref();
        delegate.name()
    }

    fn live_hook_manager(&self) -> Option<Arc<crate::hooks::HookManager>> {
        self.target.live_hook_manager()
    }

    fn description(&'_ self) -> &'_ str {
        let delegate = self.target.as_ref();
        delegate.description()
    }

    fn parameters_schema(&'_ self) -> JsonValue {
        let delegate = self.target.as_ref();
        delegate.parameters_schema()
    }

    fn execution_parameters_schema(&self) -> Option<Arc<JsonValue>> {
        self.target.execution_parameters_schema()
    }

    fn normalize_arguments(&self, arguments: &mut JsonValue) {
        self.target.normalize_arguments(arguments);
    }

    async fn execute(&self, arguments: JsonValue) -> anyhow::Result<ToolResult> {
        let delegate = self.target.as_ref();
        delegate.execute(arguments).await
    }

    async fn execute_with_cancellation(
        &self,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        self.target.execute_with_cancellation(args, cancellation).await
    }

    async fn path_precheck(&self, args: &JsonValue) -> Result<(), crate::security::PathRefusal> {
        self.target.path_precheck(args).await
    }

    async fn refresh(&self) -> anyhow::Result<()> {
        self.target.refresh().await
    }

    fn supports_name(&self, name: &str) -> bool {
        self.target.supports_name(name)
    }

    async fn set_active_recipient(&self, recipient: &str) {
        self.target.set_active_recipient(recipient).await;
    }

    async fn set_active_channel(&self, channel: Arc<dyn crate::channels::traits::Channel>) {
        self.target.set_active_channel(channel).await;
    }

    fn specs(&self) -> Vec<ToolSpec> {
        self.target.specs()
    }

    fn spec_for_name(&self, name: &str) -> Option<ToolSpec> {
        self.target.spec_for_name(name)
    }

    fn catalog_specs(&self) -> Vec<ToolSpec> {
        self.target.catalog_specs()
    }

    fn immutable_catalog_specs(&self) -> Option<&[ToolSpec]> {
        self.target.immutable_catalog_specs()
    }

    fn shared_catalog_snapshot(&self) -> Option<SharedToolCatalogSnapshot> {
        self.target.shared_catalog_snapshot()
    }

    fn catalog_binding_snapshot(&self) -> BTreeMap<String, [u8; 32]> {
        self.target.catalog_binding_snapshot()
    }

    async fn execute_named(&self, name: &str, args: JsonValue) -> anyhow::Result<ToolResult> {
        self.target.execute_named(name, args).await
    }

    async fn execute_named_with_cancellation(
        &self,
        name: &str,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        self.target
            .execute_named_with_cancellation(name, args, cancellation)
            .await
    }

    fn tier(&self) -> ToolTier {
        self.target.tier()
    }

    fn categories(&self) -> &'static [ToolCategory] {
        self.target.categories()
    }

    fn availability(&self) -> crate::capability::CapabilityAvailability {
        self.target.availability()
    }

    fn mcp_runtime_snapshot(&self) -> Option<crate::tools::mcp::McpRuntimeSnapshot> {
        self.target.mcp_runtime_snapshot()
    }

    fn catalog_availability_is_configured(&self) -> bool {
        self.target.catalog_availability_is_configured()
    }
}

fn boxed_registry_from_arcs(shared_tools: Vec<SharedToolHandle>) -> BoxedToolList {
    let mut out = Vec::with_capacity(shared_tools.len());
    for entry in shared_tools {
        out.push(ArcDelegatingTool::boxed(entry));
    }
    out
}

/// Assemble the minimal core tool registry using [`NativeRuntime`].
#[must_use]
pub fn default_tools(policy_handle: SecurityRef) -> BoxedToolList {
    let native_rt: RuntimeRef = Arc::new(NativeRuntime::new());
    self::default_tools_with_runtime(policy_handle, native_rt)
}

/// Assemble the minimal core tool registry bound to an explicit [`RuntimeAdapter`].
#[must_use]
pub fn default_tools_with_runtime(policy: SecurityRef, rt: RuntimeRef) -> BoxedToolList {
    let root_dir = crate::security::path_policy::effective_root(None, &policy).to_path_buf();
    let core_array: [Box<dyn Tool>; 11] = [
        Box::new(capability::search_tool::CapabilitySearchTool),
        Box::new(ShellTool::new(rt, root_dir).with_path_policy(Arc::clone(&policy))),
        Box::new(FileReadTool::new(Arc::clone(&policy), false)),
        Box::new(FileWriteTool::new(Arc::clone(&policy))),
        Box::new(FileEditTool::new(Arc::clone(&policy))),
        Box::new(CodeSearchTool::new(Arc::clone(&policy))),
        Box::new(CodeOutlineTool::new(Arc::clone(&policy))),
        Box::new(FindFilesTool::new(Arc::clone(&policy))),
        Box::new(GitInspectTool::new(Arc::clone(&policy))),
        Box::new(BuildDiagnosticsTool::new(Arc::clone(&policy))),
        Box::new(TaskPlanTool::new(policy)),
    ];
    BoxedToolList::from(core_array)
}

/// Assemble the complete PRX tool registry over [`NativeRuntime`].
#[allow(clippy::too_many_arguments, clippy::implicit_hasher)]
pub fn all_tools<'a>(
    app_cfg: Arc<Config>,
    policy_handle: &'a SecurityRef,
    mem_backend: Arc<dyn Memory>,
    composio_api_key: Option<&'a str>,
    composio_entity: Option<&'a str>,
    browser_cfg: &'a BrowserConfig,
    http_cfg: &'a HttpRequestConfig,
    workspace_path: &'a Path,
    agent_profiles: &'a AgentProfileMap,
    root_fallback_key: Option<&'a str>,
    root_cfg: &'a Config,
) -> BoxedToolList {
    let live_cfg = crate::config::new_shared(app_cfg.as_ref().clone());
    let native_rt: RuntimeRef = Arc::new(NativeRuntime::new());
    self::all_tools_with_runtime(
        app_cfg,
        live_cfg,
        policy_handle,
        native_rt,
        mem_backend,
        composio_api_key,
        composio_entity,
        browser_cfg,
        http_cfg,
        workspace_path,
        agent_profiles,
        root_fallback_key,
        root_cfg,
    )
}

/// Output of full registry construction, pairing boxed tools with optional direct gateway handles.
pub struct ToolsRegistryResult {
    pub tools: BoxedToolList,
    /// Shared handle to `McpTool` so gateway endpoints can inspect MCP state without downcasting.
    pub mcp_tool: Option<Arc<McpTool>>,
}

/// Assemble the complete PRX tool registry bound to an explicit [`RuntimeAdapter`].
#[allow(clippy::too_many_arguments, clippy::implicit_hasher)]
pub fn all_tools_with_runtime<'a>(
    app_cfg: Arc<Config>,
    live_cfg: SharedConfig,
    policy_handle: &'a SecurityRef,
    runtime_adapter: RuntimeRef,
    mem_backend: Arc<dyn Memory>,
    composio_api_key: Option<&'a str>,
    composio_entity: Option<&'a str>,
    browser_cfg: &'a BrowserConfig,
    http_cfg: &'a HttpRequestConfig,
    workspace_path: &'a Path,
    agent_profiles: &'a AgentProfileMap,
    root_fallback_key: Option<&'a str>,
    root_cfg: &'a Config,
) -> BoxedToolList {
    all_tools_with_runtime_ext(
        app_cfg,
        live_cfg,
        policy_handle,
        runtime_adapter,
        mem_backend,
        composio_api_key,
        composio_entity,
        browser_cfg,
        http_cfg,
        workspace_path,
        agent_profiles,
        root_fallback_key,
        root_cfg,
    )
    .tools
}

/// Assemble the complete PRX tool registry and return side-channel inspection handles.
#[allow(clippy::too_many_arguments, clippy::implicit_hasher)]
pub fn all_tools_with_runtime_ext(
    app_cfg: Arc<Config>,
    live_cfg: SharedConfig,
    policy_handle: &Arc<SecurityPolicy>,
    runtime_adapter: Arc<dyn RuntimeAdapter>,
    mem_backend: Arc<dyn Memory>,
    composio_api_key: Option<&str>,
    composio_entity: Option<&str>,
    browser_cfg: &BrowserConfig,
    http_cfg: &HttpRequestConfig,
    workspace_path: &Path,
    agent_profiles: &AgentProfileMap,
    root_fallback_key: Option<&str>,
    root_cfg: &Config,
) -> ToolsRegistryResult {
    all_tools_with_runtime_ext_and_extensions(
        app_cfg,
        live_cfg,
        policy_handle,
        runtime_adapter,
        mem_backend,
        composio_api_key,
        composio_entity,
        browser_cfg,
        http_cfg,
        workspace_path,
        agent_profiles,
        root_fallback_key,
        root_cfg,
        Vec::new(),
        None,
    )
}

/// Assemble the complete registry while injecting extra live capabilities for both parent and child turns.
#[allow(clippy::too_many_arguments, clippy::implicit_hasher)]
pub fn all_tools_with_runtime_ext_and_extensions(
    app_cfg: Arc<Config>,
    live_cfg: SharedConfig,
    policy_handle: &Arc<SecurityPolicy>,
    runtime_adapter: Arc<dyn RuntimeAdapter>,
    memory: Arc<dyn Memory>,
    composio_api_key: Option<&str>,
    composio_entity: Option<&str>,
    browser_cfg: &BrowserConfig,
    http_cfg: &HttpRequestConfig,
    workspace_path: &Path,
    agent_profiles: &AgentProfileMap,
    root_fallback_key: Option<&str>,
    root_cfg: &Config,
    extra_capabilities: Vec<SharedToolHandle>,
    inherited_hooks: Option<Arc<crate::hooks::HookManager>>,
) -> ToolsRegistryResult {
    let working_root =
        crate::security::path_policy::effective_root(app_cfg.runtime.workdir.as_deref(), policy_handle).to_path_buf();
    let ws_buf = workspace_path.to_path_buf();
    let acl_flag = app_cfg.memory.acl_enabled;

    let mut shared_inventory: Vec<SharedToolHandle> = vec![
        Arc::new(
            ShellTool::new(Arc::clone(&runtime_adapter), working_root.clone())
                .with_env_allowlist(app_cfg.runtime.shell_env_allowlist.clone())
                .with_path_policy(Arc::clone(policy_handle)),
        ),
        Arc::new(FileReadTool::new(Arc::clone(policy_handle), acl_flag).with_workdir(Some(working_root.clone()))),
        Arc::new(FileWriteTool::new(Arc::clone(policy_handle)).with_workdir(Some(working_root.clone()))),
        Arc::new(FileEditTool::new(Arc::clone(policy_handle)).with_workdir(Some(working_root.clone()))),
        Arc::new(CodeSearchTool::new(Arc::clone(policy_handle)).with_workdir(Some(working_root.clone()))),
        Arc::new(CodeOutlineTool::new(Arc::clone(policy_handle)).with_workdir(Some(working_root.clone()))),
        Arc::new(FindFilesTool::new(Arc::clone(policy_handle)).with_workdir(Some(working_root.clone()))),
        Arc::new(GitInspectTool::new(Arc::clone(policy_handle)).with_workdir(Some(working_root.clone()))),
        Arc::new(BuildDiagnosticsTool::new(Arc::clone(policy_handle)).with_workdir(Some(working_root.clone()))),
        Arc::new(TaskPlanTool::new(Arc::clone(policy_handle))),
        Arc::new(ReplyAttachTool::new(Arc::clone(policy_handle)).with_workdir(Some(working_root))),
        Arc::new(ProxyConfigTool::new(live_cfg.clone(), Arc::clone(policy_handle))),
        Arc::new(PushoverTool::new(Arc::clone(policy_handle), ws_buf.clone())),
        Arc::new(SkillsListTool::new(ws_buf.clone(), root_cfg.clone())),
        Arc::new(SkillReadTool::new(ws_buf.clone(), root_cfg.clone())),
        Arc::new(SkillsManageTool::from_config(
            ws_buf.clone(),
            root_cfg.clone(),
            Arc::clone(policy_handle),
        )),
        Arc::new(SkillExecuteTool::new(
            ws_buf.clone(),
            root_cfg.clone(),
            runtime_adapter,
            Arc::clone(policy_handle),
            browser_cfg,
            http_cfg,
        )),
        Arc::new(StaySilentTool::new()),
        Arc::new(capability::search_tool::CapabilitySearchTool),
    ];

    shared_inventory.extend(extra_capabilities);

    // Media, system introspection, and UI surfaces are unconditionally registered.
    shared_inventory.push(Arc::new(ImageInfoTool::new(Arc::clone(policy_handle))));
    shared_inventory.push(Arc::new(OsPermissionsStatusTool::new()));
    shared_inventory.push(Arc::new(InstanceAwarenessTool::new(live_cfg.clone())));
    shared_inventory.push(Arc::new(RenderUiTool::new()));
    shared_inventory.push(Arc::new(UiActionTool::new()));
    shared_inventory.push(Arc::new(BrowserSessionStatusTool::new()));
    shared_inventory.push(Arc::new(BrowserRequestTakeoverTool::new()));

    // Unified schedulers.
    shared_inventory.push(Arc::new(CronTool::new(live_cfg.clone(), Arc::clone(policy_handle))));
    shared_inventory.push(Arc::new(XinTool::new(live_cfg.clone(), Arc::clone(policy_handle))));

    // Memory, transcript, and document index tools.
    shared_inventory.push(Arc::new(ChatProfileUpdateTool::new(
        Arc::clone(&memory),
        Arc::clone(policy_handle),
    )));
    shared_inventory.push(Arc::new(MemoryStoreTool::new(
        Arc::clone(&memory),
        Arc::clone(policy_handle),
    )));
    shared_inventory.push(Arc::new(
        MemoryForgetTool::new(Arc::clone(&memory), Arc::clone(policy_handle)).with_acl(acl_flag),
    ));
    shared_inventory.push(Arc::new(MemorySearchTool::new(
        ws_buf.clone(),
        Arc::clone(&memory),
        acl_flag,
    )));
    shared_inventory.push(Arc::new(MemoryGetTool::new(
        ws_buf.clone(),
        Arc::clone(&memory),
        acl_flag,
    )));
    shared_inventory.push(Arc::new(TranscriptHistoryLookupTool::new(memory.clone())));
    shared_inventory.push(Arc::new(transcript_search::TranscriptSearchTool::new(Arc::clone(
        &memory,
    ))));
    transcript_search::warm_index_in_background(Arc::clone(&memory));

    let doc_ws_id = app_cfg.workspace_id().into_owned();
    shared_inventory.push(Arc::new(
        DocumentSearchTool::new(ws_buf.clone(), Arc::clone(&memory)).with_workspace_id(doc_ws_id.clone()),
    ));
    shared_inventory.push(Arc::new(
        DocumentGetChunkTool::new(ws_buf.clone(), Arc::clone(&memory)).with_workspace_id(doc_ws_id),
    ));
    shared_inventory.push(Arc::new(DocumentIngestTool::new(
        ws_buf.clone(),
        Arc::clone(&memory),
        Arc::clone(policy_handle),
    )));
    shared_inventory.push(Arc::new(DocumentSyncTool::new(
        ws_buf.clone(),
        Arc::clone(&memory),
        Arc::clone(policy_handle),
    )));
    shared_inventory.push(Arc::new(MemoryReindexTool::new(
        Arc::clone(&memory),
        Arc::clone(policy_handle),
    )));
    shared_inventory.push(Arc::new(MemoryRecallTool::new(Arc::clone(&memory), acl_flag)));
    shared_inventory.push(Arc::new(ProjectCoordTool::new(
        live_cfg.clone(),
        Arc::clone(&memory),
        Arc::clone(policy_handle),
    )));

    shared_inventory.push(Arc::new(
        NodesTool::new(live_cfg, Arc::clone(policy_handle))
            .with_shared_memory(Arc::clone(&memory))
            .with_event_recording(root_cfg.memory.event_recording_config()),
    ));

    // MCP runtime and status surfaces (launch directory stays beside config.toml, outside workspace).
    let mut mcp_builder = McpTool::new(Arc::clone(policy_handle), app_cfg.mcp.clone(), ws_buf)
        .with_full_caller(mcp::level_view::has_full_agent(agent_profiles));
    if let Some(cfg_parent) = root_cfg.config_path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        mcp_builder = mcp_builder.with_launch_root(cfg_parent.join("mcp"));
    }
    let mcp_arc = Arc::new(mcp_builder);
    let mcp_tool_handle: SharedToolHandle = Arc::<McpTool>::clone(&mcp_arc);
    shared_inventory.push(mcp_tool_handle);
    shared_inventory.push(Arc::new(McpStatusTool::new(Arc::clone(&mcp_arc))));
    mcp::subscriptions::adopt(&mcp_arc, workspace_path, root_cfg);

    if let Some(non_empty_key) = composio_api_key.filter(|k| !k.is_empty()) {
        shared_inventory.push(Arc::new(ComposioTool::new(
            non_empty_key,
            composio_entity,
            Arc::clone(policy_handle),
        )));
    }

    // Network tools enforcing public-domain and SSRF policies.
    let allowed_domains = browser_cfg.allowed_domains.clone();
    shared_inventory.push(Arc::new(HttpRequestTool::new(
        Arc::clone(policy_handle),
        allowed_domains.clone(),
        http_cfg.max_response_size,
        http_cfg.timeout_secs,
    )));

    let search_settings = &root_cfg.web_search;
    shared_inventory.push(Arc::new(WebSearchTool::new(
        search_settings.provider.clone(),
        search_settings.brave_api_key.clone(),
        search_settings.max_results,
        search_settings.timeout_secs,
    )));
    shared_inventory.push(Arc::new(WebFetchTool::new(
        allowed_domains,
        search_settings.fetch_max_chars,
        search_settings.timeout_secs,
    )));

    if !agent_profiles.is_empty() {
        let cloned_profiles: AgentProfileMap = agent_profiles.clone();
        shared_inventory.push(Arc::new(AgentsListTool::new(cloned_profiles.clone())));

        let root_api_key = root_cfg.api_key.as_deref().map(str::trim).filter(|val| !val.is_empty());
        let verified_fallback_key = root_fallback_key
            .map(str::trim)
            .filter(|val| !val.is_empty() && Some(*val) == root_api_key)
            .map(str::to_owned);
        let parent_snapshot = Arc::new(shared_inventory.clone());

        let mut delegation = DelegateTool::new(cloned_profiles, Arc::clone(policy_handle))
            .with_root_connection(delegate::RootConnection {
                provider: root_cfg.default_provider.clone(),
                key: verified_fallback_key,
                api_url: root_cfg.api_url.clone(),
            })
            .with_configured_providers(&crate::providers::ConfiguredProviders::from_config(root_cfg))
            .with_model_catalog(crate::providers::selection::catalog_for(root_cfg))
            .with_hint_config(root_cfg)
            .with_parent_tools(parent_snapshot)
            .with_reliability(root_cfg.reliability.clone())
            .with_multimodal_config(root_cfg.multimodal.clone())
            .with_shared_memory(Arc::clone(&memory))
            .with_event_recording(root_cfg.memory.event_recording_config());
        if let Some(hooks_mgr) = inherited_hooks {
            delegation = delegation.with_parent_hooks(hooks_mgr);
        }
        shared_inventory.push(Arc::new(delegation));
    }

    ToolsRegistryResult {
        tools: boxed_registry_from_arcs(shared_inventory),
        mcp_tool: Some(mcp_arc),
    }
}

#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
mod mcp_publication_tests;

#[cfg(all(test, not(doctest)))]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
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
    use core::prelude::v1::test as unit_test;
    use std::collections::HashSet;
    use tempfile::TempDir;

    fn empty_spec(name: &str) -> ToolSpec {
        ToolSpec::new(name, "", serde_json::json!({}))
    }

    struct WorkspaceRegistryFixture {
        temp_dir: TempDir,
        policy: Arc<SecurityPolicy>,
        memory: Arc<dyn Memory>,
        root_cfg: Config,
    }

    impl WorkspaceRegistryFixture {
        fn markdown(acl_enabled: bool) -> Self {
            let temp_dir = TempDir::new().expect("test: create temp dir");
            let policy = Arc::from(SecurityPolicy::default());
            let mut mem_cfg = MemoryConfig::default();
            mem_cfg.backend = "markdown".to_owned();
            mem_cfg.acl_enabled = acl_enabled;
            let memory: Arc<dyn Memory> =
                Arc::from(crate::memory::create_memory(&mem_cfg, temp_dir.path(), None).expect("test: create memory"));
            let mut root_cfg = Config::default();
            root_cfg.workspace_dir = temp_dir.path().join("workspace");
            root_cfg.config_path = temp_dir.path().join("config.toml");
            root_cfg.memory = mem_cfg;
            Self {
                temp_dir,
                policy,
                memory,
                root_cfg,
            }
        }

        fn build_tools(
            &self,
            browser_cfg: &BrowserConfig,
            agents: &AgentProfileMap,
            opt_composio_token: Option<&str>,
            fallback_key: Option<&str>,
        ) -> BoxedToolList {
            let http_cfg = HttpRequestConfig::default();
            all_tools(
                Arc::new(self.root_cfg.clone()),
                &self.policy,
                Arc::clone(&self.memory),
                opt_composio_token,
                None,
                browser_cfg,
                &http_cfg,
                self.temp_dir.path(),
                agents,
                fallback_key,
                &self.root_cfg,
            )
        }
    }

    fn sample_delegate_agent(model_name: &str, max_depth: u32, allowed: Vec<String>) -> DelegateAgentConfig {
        let no_str: Option<String> = None;
        crate::config::DelegateAgentConfig {
            rf_account_id: None,
            messaging: crate::config::schema::AgentMessaging::default(),
            approval_wait_secs: 600,
            limits: crate::config::AgentLimits::default(),
            provider: "ollama".to_owned(),
            model: model_name.to_owned(),
            system_prompt: no_str.clone(),
            api_key: no_str,
            credential_ref: None,
            temperature: None,
            max_depth,
            agentic: false,
            allowed_tools: allowed,
            identity_dir: None,
            memory_scope: None,
            spawn_enabled: None,
            enabled: true,
            autonomy: None,
            parent: None,
            profile: None,
            skills: None,
            tool_approvals: BTreeMap::new(),
        }
    }

    #[unit_test]
    fn static_public_tool_inventory_is_complete_unique_and_documented() {
        assert_eq!(STATIC_PUBLIC_TOOL_NAMES.len(), 69);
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

    #[prx_async_trait]
    impl Tool for DynamicDeclaredTool {
        fn name(&'_ self) -> &'_ str {
            "dynamic_root"
        }

        fn description(&'_ self) -> &'_ str {
            "test dynamic adapter"
        }

        fn parameters_schema(&'_ self) -> JsonValue {
            serde_json::json!({"type": "object", "properties": {}})
        }

        async fn execute(&self, _arguments: JsonValue) -> anyhow::Result<ToolResult> {
            Ok(ToolResult::failed("not executable"))
        }

        fn specs(&self) -> Vec<ToolSpec> {
            vec![self.spec(), empty_spec("dynamic_alias")]
        }

        fn catalog_specs(&self) -> Vec<ToolSpec> {
            vec![self.spec(), empty_spec("catalog_alias")]
        }

        fn immutable_catalog_specs(&self) -> Option<&[ToolSpec]> {
            static SPECS: std::sync::OnceLock<Vec<ToolSpec>> = std::sync::OnceLock::new();
            Some(SPECS.get_or_init(|| self.catalog_specs()))
        }

        fn shared_catalog_snapshot(&self) -> Option<SharedToolCatalogSnapshot> {
            Some(SharedToolCatalogSnapshot::new(vec![(
                empty_spec("catalog_alias"),
                Some([7; 32]),
            )]))
        }

        fn catalog_binding_snapshot(&self) -> BTreeMap<String, [u8; 32]> {
            BTreeMap::from([("catalog_alias".to_string(), [7; 32])])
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

    #[unit_test]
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

    #[prx_async_trait]
    impl Tool for CatalogAliasTool {
        fn name(&'_ self) -> &'_ str {
            "prx_catalog_root"
        }

        fn description(&'_ self) -> &'_ str {
            "PRX executable catalog alias fixture"
        }

        fn parameters_schema(&'_ self) -> JsonValue {
            serde_json::json!({"type":"object","properties":{}})
        }

        fn catalog_specs(&self) -> Vec<ToolSpec> {
            vec![self.spec(), empty_spec("prx_catalog_alias")]
        }

        fn spec_for_name(&self, name: &str) -> Option<ToolSpec> {
            self.catalog_specs().into_iter().find(|entry| entry.name == name)
        }

        fn supports_name(&self, name: &str) -> bool {
            matches!(name, "prx_catalog_root" | "prx_catalog_alias")
        }

        async fn execute(&self, _: JsonValue) -> anyhow::Result<ToolResult> {
            anyhow::bail!("catalog alias fixture requires named dispatch")
        }

        async fn execute_named(&self, name: &str, _: JsonValue) -> anyhow::Result<ToolResult> {
            if !self.supports_name(name) {
                anyhow::bail!("unsupported PRX fixture alias");
            }
            Ok(ToolResult::succeeded(format!("executed:{name}")))
        }
    }

    #[tokio::test(flavor = "current_thread")]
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

    #[unit_test]
    fn filter_tool_specs_for_exposure_removes_stay_silent_when_not_exposed() {
        let mut specs = vec![
            empty_spec("shell"),
            empty_spec(STAY_SILENT_TOOL_NAME),
            empty_spec("file_read"),
        ];
        filter_tool_specs_for_exposure(&mut specs, false);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["shell", "file_read"]);
        assert!(!names.contains(&STAY_SILENT_TOOL_NAME));
    }

    #[unit_test]
    fn filter_tool_specs_for_exposure_keeps_stay_silent_when_exposed() {
        let mut specs = vec![empty_spec("shell"), empty_spec(STAY_SILENT_TOOL_NAME)];
        filter_tool_specs_for_exposure(&mut specs, true);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&STAY_SILENT_TOOL_NAME));
        assert_eq!(names.len(), 2);
    }

    #[unit_test]
    fn tool_name_is_exposed_gates_only_stay_silent() {
        assert!(tool_name_is_exposed("shell", false));
        assert!(tool_name_is_exposed("shell", true));
        assert!(!tool_name_is_exposed(STAY_SILENT_TOOL_NAME, false));
        assert!(tool_name_is_exposed(STAY_SILENT_TOOL_NAME, true));
    }

    #[unit_test]
    fn default_tools_contract_names_descriptions_and_schemas() {
        let core_tools = default_tools(Arc::from(SecurityPolicy::default()));
        assert_eq!(core_tools.len(), 11, "default core registry carries 11 tools");

        let registered: HashSet<&str> = core_tools.iter().map(|entry| entry.name()).collect();
        for expected_name in [
            "capability_search",
            "shell",
            "file_read",
            "file_write",
            "file_edit",
            "code_search",
            "code_outline",
            "find_files",
            "git_inspect",
            "build_diagnostics",
            "task_plan",
        ] {
            assert!(
                registered.contains(expected_name),
                "missing default tool `{expected_name}`"
            );
        }

        for entry in &core_tools {
            let label = entry.name();
            assert!(!entry.description().is_empty(), "tool `{label}` has blank description");
            let contract = entry.parameters_schema();
            assert!(contract.is_object(), "tool `{label}` schema must be a JSON object");
            assert!(
                contract["properties"].is_object(),
                "tool `{label}` schema must declare properties"
            );
            crate::tools::schema::SchemaCleanr::validate(&contract)
                .unwrap_or_else(|err| panic!("tool `{label}` produced invalid schema: {err}"));

            let exported = entry.spec();
            assert_eq!(exported.name, label);
            assert_eq!(exported.description, entry.description());
            assert!(exported.parameters.is_object());
        }
    }

    #[unit_test]
    fn all_tools_consolidates_schedulers_and_omits_legacy_shims() {
        let fixture = WorkspaceRegistryFixture::markdown(false);
        let mut browser_cfg = BrowserConfig::default();
        browser_cfg.allowed_domains = vec!["example.com".to_owned()];
        let inventory = fixture.build_tools(&browser_cfg, &HashMap::new(), None, None);
        let registered: HashSet<&str> = inventory.iter().map(|item| item.name()).collect();

        for obsolete in [
            "schedule",
            "cron_add",
            "cron_list",
            "cron_remove",
            "cron_run",
            "cron_runs",
            "cron_update",
            "canvas",
            "screenshot",
            "browser",
            "tts",
            "browser_open",
            "delegate",
        ] {
            assert!(
                !registered.contains(obsolete),
                "obsolete or unconfigured tool `{obsolete}` must stay absent"
            );
        }

        for required in [
            "cron",
            "image_info",
            "pushover",
            "proxy_config",
            "mcp_call",
            "mcp_status",
            "http_request",
            "web_search_tool",
            "web_fetch",
            "skills_list",
            "skill_read",
            "skills_manage",
            "skill_execute",
            "document_ingest",
            "document_sync",
        ] {
            assert!(
                registered.contains(required),
                "expected built-in tool `{required}` missing from all_tools"
            );
        }
    }

    #[unit_test]
    fn all_tools_registers_acl_scoped_memory_recall_when_acl_enabled() {
        let fixture = WorkspaceRegistryFixture::markdown(true);
        let inventory = fixture.build_tools(&BrowserConfig::default(), &HashMap::new(), None, None);
        let registered: HashSet<&str> = inventory.iter().map(|item| item.name()).collect();
        for expected in [
            "memory_recall",
            "document_search",
            "document_get_chunk",
            "memory_reindex",
        ] {
            assert!(registered.contains(expected), "missing `{expected}`");
        }
        let catalog = ToolCatalog::from_boxed_registry(&inventory);
        assert!(catalog.descriptor("document_ingest").is_some());
        assert!(catalog.descriptor("document_sync").is_some());
        assert!(
            catalog.tool_specs().iter().all(|spec| spec.name != "document_ingest"),
            "declared-only document ingestion must not be advertised for markdown memory"
        );
    }

    #[unit_test]
    fn full_registry_with_agents_and_composio_validates_every_published_schema() {
        let fixture = WorkspaceRegistryFixture::markdown(false);
        let agents = HashMap::from([(
            "schema-audit".to_owned(),
            sample_delegate_agent("audit-model", 1, vec!["shell".to_owned()]),
        )]);
        let inventory = fixture.build_tools(
            &BrowserConfig::default(),
            &agents,
            Some("schema-audit-key"),
            Some("schema-audit-fallback-key"),
        );

        let registered: HashSet<&str> = inventory.iter().map(|item| item.name()).collect();
        for conditional in ["composio", "agents_list", "delegate"] {
            assert!(
                registered.contains(conditional),
                "conditional capability `{conditional}` missing from audited inventory"
            );
        }

        for entry in &inventory {
            for published in entry.specs() {
                crate::tools::schema::SchemaCleanr::validate(&published.parameters).unwrap_or_else(|err| {
                    panic!(
                        "invalid JSON schema on spec `{}` from backend `{}`: {err}",
                        published.name,
                        entry.name()
                    )
                });
            }
        }
    }

    #[unit_test]
    fn tool_result_and_spec_json_roundtrip() {
        let ok_res = ToolResult::succeeded("prx-ok");
        let ok_decoded: ToolResult = serde_json::from_str(&serde_json::to_string(&ok_res).unwrap()).unwrap();
        assert!(ok_decoded.success && ok_decoded.output == "prx-ok" && ok_decoded.error.is_none());

        let err_res = ToolResult::failed("prx-failure");
        let err_decoded: ToolResult = serde_json::from_str(&serde_json::to_string(&err_res).unwrap()).unwrap();
        assert!(!err_decoded.success && err_decoded.error.as_deref() == Some("prx-failure"));

        let sample_spec = ToolSpec::new("probe_spec", "Probe summary", serde_json::json!({"type": "object"}));
        let spec_decoded: ToolSpec = serde_json::from_str(&serde_json::to_string(&sample_spec).unwrap()).unwrap();
        assert_eq!(spec_decoded.name, "probe_spec");
        assert_eq!(spec_decoded.description, "Probe summary");
    }

    /// INT-2B a32: the registry hands the delegate its root connection as one unit.
    #[tokio::test(flavor = "current_thread")]
    async fn all_tools_delegate_reaches_the_root_api_url_with_the_root_key() {
        use crate::providers::credential_probe::{CredentialProbe, PROBE_MODEL};
        const ROOT_SENTINEL: &str = "A32-ALL-TOOLS-ROOT-SENTINEL";
        let dir = TempDir::new().expect("test: temp dir");
        let probe = CredentialProbe::start().await;
        let security = Arc::new(SecurityPolicy {
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let mut mem_cfg = MemoryConfig::default();
        mem_cfg.backend = "sqlite".to_owned();
        let mem: Arc<dyn Memory> =
            Arc::from(crate::memory::create_memory(&mem_cfg, dir.path(), None).expect("test: sqlite memory"));
        let mut root = Config::default();
        root.workspace_dir = dir.path().join("workspace");
        root.config_path = dir.path().join("config.toml");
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
        let mut child_agent = sample_delegate_agent(PROBE_MODEL, 3, Vec::new());
        child_agent.provider = "litellm".to_owned();
        let agents = HashMap::from([("a".to_string(), child_agent)]);
        root.agents = agents.clone();

        let tools = all_tools(
            Arc::new(root.clone()),
            &security,
            Arc::clone(&mem),
            None,
            None,
            &BrowserConfig::default(),
            &HttpRequestConfig::default(),
            dir.path(),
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
        let cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, CancellationToken::new())
            .expect("test: delegate cleanup owner");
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
}

#[cfg(all(test, unix, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
mod shell_parity_tests;
