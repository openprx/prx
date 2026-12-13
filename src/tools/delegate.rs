//! Sub-agent delegation tool (`delegate`) with admitted child-turn lineage, isolated credentials, and filtered tool loops.

use super::traits::{Tool, ToolCategory, ToolInvocationResult, ToolResult, ToolSpec, ToolTier};
use crate::agent::document_ingest::DocumentIngestRuntime;
use crate::agent::turn_contracts::ScopeContext;
use crate::config::{DelegateAgentConfig, MultimodalConfig, ReliabilityConfig};
use crate::hooks::HookManager;
use crate::memory::{Memory, MemoryEventRecording, MemoryFabric};
use crate::observability::NoopObserver;
use crate::observability::traits::Observer;
use crate::providers::{self, Provider};
use crate::security::SecurityPolicy;
use crate::security::policy::ToolOperation;
use async_trait::async_trait as prx_async_trait;
#[cfg(all(test, not(doctest)))]
use async_trait::async_trait;
use serde_json::{Map, Value as JsonValue, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument as _, instrument::WithSubscriber as _};

mod events;
mod scope;
#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
mod task_size_tests;

// Re-exported into module scope so existing `#[cfg(test)]` submodules reach them via `super::*`.
#[cfg(all(test, not(doctest)))]
use crate::memory::MessageEventScope;
#[cfg(all(test, not(doctest)))]
use crate::runtime::envelope::RuntimeEnvelope;
use events::{record_delegate_result_event, record_delegate_task_event, record_delegate_terminal_task_event};
use scope::{DelegateScope, delegate_event_scope, parse_delegate_scope};

type AgentRegistryHandle = Arc<HashMap<String, DelegateAgentConfig>>;
type SecurityPolicyHandle = Arc<SecurityPolicy>;
type ChainDepth = u32;
type SharedToolHandle = Arc<dyn Tool>;
type ParentToolsSnapshot = Arc<Vec<SharedToolHandle>>;

const DELEGATE_TOOL_NAME: &str = "delegate";
const DELEGATE_TOOL_CATEGORIES: &[ToolCategory] = &[ToolCategory::Automation];
const DEFAULT_DELEGATE_TEMPERATURE: f64 = 0.7;
const EMPTY_AGENT_LIST_LABEL: &str = "(none configured)";

const fn delegate_description_text() -> &'static str {
    concat!(
        "Delegate a subtask to a specialized agent. Use when: a task benefits from a different model ",
        "(e.g. fast summarization, deep reasoning, code generation). The sub-agent runs a single ",
        "prompt by default; with agentic=true it can iterate with a filtered tool-call loop."
    )
}

fn schema_text_property(summary: String, min_len: Option<u64>) -> JsonValue {
    let mut prop = Map::new();
    prop.insert("type".to_owned(), JsonValue::String("string".to_owned()));
    if let Some(minimum) = min_len {
        prop.insert("minLength".to_owned(), JsonValue::from(minimum));
    }
    prop.insert("description".to_owned(), JsonValue::String(summary));
    JsonValue::Object(prop)
}

fn build_delegate_parameters_schema(agents_map: &HashMap<String, DelegateAgentConfig>) -> JsonValue {
    let mut sorted_names: Vec<&str> = agents_map.keys().map(String::as_str).collect();
    sorted_names.sort_unstable();
    let roster_label = if sorted_names.is_empty() {
        EMPTY_AGENT_LIST_LABEL.to_owned()
    } else {
        sorted_names.join(", ")
    };

    let mut props = Map::new();
    props.insert(
        "agent".to_owned(),
        schema_text_property(
            ["Name of the agent to delegate to. Available: ", &roster_label].concat(),
            Some(1),
        ),
    );
    props.insert(
        "prompt".to_owned(),
        schema_text_property(["The task/prompt to send", " to the sub-agent"].concat(), Some(1)),
    );
    props.insert(
        "context".to_owned(),
        schema_text_property(
            ["Optional context to prepend ", "(e.g. relevant code, prior findings)"].concat(),
            None,
        ),
    );
    props.insert(
        "model".to_owned(),
        schema_text_property(
            "Optional model override. Defaults to the named agent's configured model.".to_owned(),
            None,
        ),
    );
    props.insert(
        "provider".to_owned(),
        schema_text_property(
            "Optional provider override. Must be a provider the operator configured (a named agent's provider, the default provider, a fallback provider or a model route); any other provider, including an unconfigured 'custom:<url>', is refused. Defaults to the named agent's configured provider.".to_owned(),
            None,
        ),
    );

    let mut root = Map::new();
    root.insert("type".to_owned(), JsonValue::String("object".to_owned()));
    root.insert("additionalProperties".to_owned(), JsonValue::Bool(false));
    root.insert("properties".to_owned(), JsonValue::Object(props));
    root.insert(
        "required".to_owned(),
        JsonValue::Array(vec![
            JsonValue::String("agent".to_owned()),
            JsonValue::String("prompt".to_owned()),
        ]),
    );
    JsonValue::Object(root)
}

fn required_trimmed_arg<'a>(arguments: &'a JsonValue, key: &str) -> anyhow::Result<&'a str> {
    arguments
        .get(key)
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .ok_or_else(|| anyhow::anyhow!("Missing '{key}' parameter"))
}

fn optional_trimmed_arg<'a>(arguments: &'a JsonValue, key: &str) -> &'a str {
    arguments
        .get(key)
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

fn optional_non_empty_owned(arguments: &JsonValue, key: &str) -> Option<String> {
    let trimmed = optional_trimmed_arg(arguments, key);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn compose_subagent_prompt(prepended_context: &str, task_body: &str) -> String {
    if prepended_context.is_empty() {
        task_body.to_owned()
    } else {
        ["[Context]\n", prepended_context, "\n\n[Task]\n", task_body].concat()
    }
}

fn normalize_tool_name_list<'a>(raw_names: &'a [String]) -> Vec<&'a str> {
    let mut cleaned = Vec::with_capacity(raw_names.len());
    for entry in raw_names {
        let trimmed = entry.trim();
        if !trimmed.is_empty() {
            cleaned.push(trimmed);
        }
    }
    cleaned
}

fn unmitted_execution_error(message: String) -> DelegateAgenticExecution {
    DelegateAgenticExecution {
        child_terminal_committed: false,
        result: ToolResult::failed(message),
        trace: None,
    }
}

// Box and erase owned suspension fields before caller polls or task spawning.
#[inline(never)]
fn boxed_delegate_field<'a, F>(make: impl FnOnce() -> F) -> Pin<Box<dyn Future<Output = F::Output> + Send + 'a>>
where
    F: Future + Send + 'a,
{
    Box::pin(make())
}

#[inline(never)]
fn try_boxed_delegate_field<'a, F>(
    make: impl FnOnce() -> anyhow::Result<F>,
) -> anyhow::Result<Pin<Box<dyn Future<Output = F::Output> + Send + 'a>>>
where
    F: Future + Send + 'a,
{
    Ok(Box::pin(make()?))
}

/// Admitted parent publication paired with the caller execution context for an ordinary child turn.
struct DelegateChildAuthority {
    publication: crate::runtime::child_source::publication::OrdinaryChildPublication,
    caller: crate::tools::ToolExecutionContext,
}

struct DelegateChildSource {
    authority: DelegateChildAuthority,
    proof: Arc<crate::runtime::turn_source::OwnedTurnSourceProof>,
    execution: crate::tools::ToolExecutionContext,
    fabric: MemoryFabric,
}

struct DelegateAgenticExecution {
    child_terminal_committed: bool,
    result: ToolResult,
    trace: Option<crate::agent::turn_contracts::ToolLoopTrace>,
}

/// Capability handing off a scoped subtask to a configured sub-agent profile on its own model/provider turn.
pub struct SubAgentDelegateTool {
    agents: AgentRegistryHandle,
    security: SecurityPolicyHandle,
    root: RootConnection,
    configured_providers: providers::ConfiguredProviders,
    model_catalog: Arc<providers::catalog::CatalogView>,
    reliability: ReliabilityConfig,
    depth: ChainDepth,
    parent_tools: ParentToolsSnapshot,
    parent_hooks: Option<Arc<HookManager>>,
    multimodal_config: MultimodalConfig,
    memory: Option<Arc<dyn Memory>>,
    event_recording: MemoryEventRecording,
}

/// Public alias preserving `DelegateTool` across registries, boundary scanners, and callers.
pub type DelegateTool = SubAgentDelegateTool;

// Only a typed unsupported-provider refusal becomes an operational ToolResult failure;
// credential, route, generation, and authority errors propagate as `Err`.
fn delegate_provider_failure(error: anyhow::Error) -> anyhow::Result<ToolResult> {
    match error.downcast_ref::<providers::catalog::ResolutionError>() {
        Some(refusal @ providers::catalog::ResolutionError::UnknownProvider { .. }) => {
            Ok(ToolResult::failed(refusal.to_string()))
        }
        _ => Err(error),
    }
}

/// Root provider identity paired with its credential and base URL as an indivisible unit (INT-2B a32).
#[derive(Clone, Default)]
pub struct RootConnection {
    pub provider: Option<String>,
    pub key: Option<String>,
    pub api_url: Option<String>,
}

impl std::fmt::Debug for RootConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RootConnection")
            .field(
                "provider",
                &self.provider.as_deref().map(providers::redact_endpoint_userinfo),
            )
            .field("key", &self.key.as_ref().map(|_| "[REDACTED]"))
            .field(
                "api_url",
                &self.api_url.as_deref().map(providers::redact_endpoint_userinfo),
            )
            .finish()
    }
}

fn construct_delegate_tool(
    agent_profiles: HashMap<String, DelegateAgentConfig>,
    policy_handle: SecurityPolicyHandle,
    chain_depth: ChainDepth,
) -> SubAgentDelegateTool {
    let configured_providers = providers::ConfiguredProviders::default()
        .with_providers(agent_profiles.values().map(|cfg| cfg.provider.as_str()));
    let empty_tools: ParentToolsSnapshot = Arc::default();
    SubAgentDelegateTool {
        agents: Arc::from(agent_profiles),
        security: policy_handle,
        root: RootConnection::default(),
        configured_providers,
        model_catalog: Arc::default(),
        reliability: ReliabilityConfig::default(),
        depth: chain_depth,
        parent_tools: empty_tools,
        parent_hooks: None,
        multimodal_config: MultimodalConfig::default(),
        memory: None,
        event_recording: MemoryEventRecording::default(),
    }
}

fn assign_parent_hooks(mut instance: SubAgentDelegateTool, hooks: Arc<HookManager>) -> SubAgentDelegateTool {
    instance.parent_hooks = Some(hooks);
    instance
}

fn assign_parent_tools(
    mut instance: SubAgentDelegateTool,
    tools_snapshot: ParentToolsSnapshot,
) -> SubAgentDelegateTool {
    instance.parent_tools = tools_snapshot;
    instance
}

impl SubAgentDelegateTool {
    #[must_use]
    pub fn new(agents: HashMap<String, DelegateAgentConfig>, security: Arc<SecurityPolicy>) -> Self {
        construct_delegate_tool(agents, security, 0)
    }

    /// Supply reliability settings for the delegated provider chain.
    #[must_use]
    pub fn with_reliability(mut self, reliability: ReliabilityConfig) -> Self {
        self.reliability = reliability;
        self
    }

    /// Construct a nested `DelegateTool` positioned at `chain_depth` in the delegation hierarchy.
    #[must_use]
    pub fn with_depth(
        agent_profiles: HashMap<String, DelegateAgentConfig>,
        policy_handle: SecurityPolicyHandle,
        chain_depth: u32,
    ) -> Self {
        construct_delegate_tool(agent_profiles, policy_handle, chain_depth)
    }

    /// Share the parent runtime hook manager with delegated child turns.
    #[must_use]
    pub fn with_parent_hooks(self, hooks: Arc<HookManager>) -> Self {
        assign_parent_hooks(self, hooks)
    }

    /// Supply the parent tool snapshot used when constructing sub-agent tool registries.
    #[must_use]
    pub fn with_parent_tools(self, tools_snapshot: ParentToolsSnapshot) -> Self {
        assign_parent_tools(self, tools_snapshot)
    }

    /// Bind the root provider connection (`default_provider`, `api_key`, and `api_url`) as a single unit.
    #[must_use]
    pub fn with_root_connection(mut self, root: RootConnection) -> Self {
        if let Some(name) = root.provider.as_deref() {
            self.configured_providers = self.configured_providers.with_providers(std::iter::once(name));
        }
        self.root = root;
        self
    }

    /// Expand selectable per-call `provider` overrides to all operator-configured providers.
    #[must_use]
    pub fn with_configured_providers(mut self, configured: &providers::ConfiguredProviders) -> Self {
        self.configured_providers = self.configured_providers.union(configured);
        self
    }

    /// Attach the model capability catalog consulted during child provider resolution.
    #[must_use]
    pub fn with_model_catalog(mut self, catalog: providers::catalog::CatalogView) -> Self {
        self.model_catalog = Arc::new(catalog);
        self
    }

    #[must_use]
    pub fn with_hint_config(self, config: &crate::config::Config) -> Self {
        let from_hint = providers::ConfiguredProviders::from_config(config);
        self.with_configured_providers(&from_hint)
    }

    #[cfg(all(test, not(doctest)))]
    fn child_connection<'a>(
        &'a self,
        agent_config: &'a DelegateAgentConfig,
        effective_provider: &str,
    ) -> providers::ProviderConnection<'a> {
        if let Some(agent_key) = providers::credential_for_provider_identity(
            effective_provider,
            &[(Some(agent_config.provider.as_str()), agent_config.api_key.as_deref())],
        ) {
            return providers::ProviderConnection {
                api_key: Some(agent_key),
                api_url: None,
                released: false,
            };
        }
        let Some(owner) = self.root.provider.as_deref() else {
            return providers::ProviderConnection {
                api_key: None,
                api_url: None,
                released: false,
            };
        };
        providers::configured_connection_for(
            effective_provider,
            owner,
            self.root.key.as_deref().map(str::trim).filter(|key| !key.is_empty()),
            self.root.api_url.as_deref(),
        )
    }

    /// Configure inherited multimodal handling settings for delegated turns.
    #[must_use]
    pub const fn with_multimodal_config(mut self, mm_settings: MultimodalConfig) -> Self {
        self.multimodal_config = mm_settings;
        self
    }

    /// Attach shared durable memory so delegation lifecycle events record into the fabric.
    #[must_use]
    pub fn with_shared_memory(mut self, memory: Arc<dyn Memory>) -> Self {
        self.memory = Some(memory);
        self
    }

    #[must_use]
    pub const fn with_event_recording(mut self, event_recording: MemoryEventRecording) -> Self {
        self.event_recording = event_recording;
        self
    }
}

#[prx_async_trait]
impl Tool for SubAgentDelegateTool {
    fn name(&'_ self) -> &'_ str {
        DELEGATE_TOOL_NAME
    }

    fn description(&'_ self) -> &'_ str {
        delegate_description_text()
    }

    fn parameters_schema(&'_ self) -> JsonValue {
        build_delegate_parameters_schema(&self.agents)
    }

    async fn execute(&self, arguments: JsonValue) -> anyhow::Result<ToolResult> {
        #[cfg(all(test, unix))]
        delegate_diagnostic::phase("delegate-body.json");
        let caller = crate::tools::execution::current_child_call_context();
        if let Some(caller_ctx) = caller.as_ref() {
            caller_ctx.verify_tool(DELEGATE_TOOL_NAME)?;
        }
        let scope = caller
            .as_ref()
            .map(|caller_ctx| DelegateScope::from_execution_context(caller_ctx.context()))
            .or_else(|| parse_delegate_scope(&arguments));

        let requested_agent = required_trimmed_arg(&arguments, "agent")?;
        if requested_agent.is_empty() {
            return Ok(ToolResult::failed("'agent' parameter must not be empty"));
        }

        let task_prompt = required_trimmed_arg(&arguments, "prompt")?;
        if task_prompt.is_empty() {
            return Ok(ToolResult::failed("'prompt' parameter must not be empty"));
        }

        let extra_context = optional_trimmed_arg(&arguments, "context");
        let provider_override = optional_non_empty_owned(&arguments, "provider");
        let model_override = optional_non_empty_owned(&arguments, "model");

        let ordinary_publication = caller
            .as_ref()
            .and_then(|caller_ctx| caller_ctx.context().ordinary_child_publication.as_ref());
        if let (Some(publication), Some(caller_ctx)) = (ordinary_publication, caller.as_ref()) {
            publication.verify_caller(caller_ctx.context())?;
            publication.parent_authority().ensure_child_available()?;
        }
        let Some(ordinary_publication) = ordinary_publication else {
            return Ok(ToolResult::failed("delegation requires an admitted parent source"));
        };

        let security = ordinary_publication.security();
        let child_config = ordinary_publication.generation().effective.as_ref();
        let configured_agents = &child_config.agents;
        let Some(target_profile) = configured_agents.get(requested_agent) else {
            let roster: Vec<&str> = configured_agents.keys().map(String::as_str).collect();
            let listed = if roster.is_empty() {
                EMPTY_AGENT_LIST_LABEL.to_owned()
            } else {
                roster.join(", ")
            };
            return Ok(ToolResult::failed(format!(
                "Unknown agent '{requested_agent}'. Available agents: {listed}"
            )));
        };

        if self.depth >= target_profile.max_depth {
            let current_depth = self.depth;
            let limit_depth = target_profile.max_depth;
            return Ok(ToolResult::failed(format!(
                "Delegation depth limit reached ({current_depth}/{limit_depth}). Cannot delegate further to prevent infinite loops."
            )));
        }

        if let Err(policy_denial) = security.enforce_tool_operation(ToolOperation::Act, DELEGATE_TOOL_NAME) {
            return Ok(ToolResult::failed(policy_denial));
        }

        if let Some(requested_prov) = provider_override.as_deref() {
            let permitted = providers::ConfiguredProviders::from_config(child_config);
            if let Err(unconfigured_err) = permitted.ensure_permits(requested_prov) {
                return Ok(ToolResult::failed(unconfigured_err.to_string()));
            }
        }

        let candidate_provider = provider_override.unwrap_or_else(|| target_profile.provider.clone());
        let candidate_model = model_override.unwrap_or_else(|| target_profile.model.clone());

        let child_binding_result = {
            let owns_provider =
                providers::ProviderId::of(&candidate_provider) == providers::ProviderId::of(&target_profile.provider);
            let credential = if owns_provider {
                target_profile.credential_ref.as_deref().map_or_else(
                    || {
                        if target_profile
                            .api_key
                            .as_deref()
                            .is_some_and(|key| !key.trim().is_empty())
                        {
                            providers::credentials::CredentialRef::LegacyInline(
                                providers::credentials::LegacySlot::Agent(requested_agent.to_owned()),
                            )
                        } else {
                            providers::selection::credential_for(child_config, &candidate_provider)
                        }
                    },
                    |id| providers::credentials::CredentialRef::Profile { id: id.to_owned() },
                )
            } else {
                providers::selection::credential_for(child_config, &candidate_provider)
            };
            crate::runtime::child_source::ChildProviderBinding::build_ordinary(
                child_config,
                &self.model_catalog,
                &candidate_provider,
                &candidate_model,
                credential,
                Some(ordinary_publication),
            )
        };
        let child_binding = match child_binding_result {
            Ok(binding) => binding,
            Err(err) => return delegate_provider_failure(err),
        };

        let effective_provider = child_binding.provider_name().to_owned();
        let effective_model = child_binding.model().to_owned();
        let provider = child_binding.provider();
        let display_provider = providers::redact_endpoint_userinfo(&effective_provider).into_owned();
        let composed_prompt = compose_subagent_prompt(extra_context, task_prompt);
        let sampling_temp = target_profile.temperature.unwrap_or(DEFAULT_DELEGATE_TEMPERATURE);

        let delegate_run_id = uuid::Uuid::new_v4().to_string();
        let memory_fabric = ordinary_publication.source_fabric();
        let mut event_scope = delegate_event_scope(
            &security.effective_workspace_id(),
            &delegate_run_id,
            requested_agent,
            scope.as_ref(),
        );
        child_binding.bind_ordinary_input_scope(
            &provider,
            &security.effective_workspace_id(),
            &mut event_scope,
            caller.as_ref(),
        )?;

        let parent_run_id = event_scope
            .parent_run_id
            .as_deref()
            .or_else(|| scope.as_ref().and_then(|s| s.parent_run_id.as_deref()));
        let parent_session_key = event_scope
            .parent_session_key
            .as_deref()
            .or_else(|| scope.as_ref().and_then(|s| s.parent_session_key.as_deref()));
        let parent_operation_id = scope.as_ref().and_then(|s| s.parent_operation_id.as_deref());

        let input_fut = boxed_delegate_field(|| {
            crate::runtime::child_source::record_child_input(
                &memory_fabric,
                event_scope.clone(),
                &composed_prompt,
                Some(format!("delegate:{delegate_run_id}:request")),
                Some(
                    json!({
                        "agent": requested_agent,
                        "provider": display_provider,
                        "model": effective_model,
                        "agentic": target_profile.agentic,
                        "has_context": !extra_context.is_empty(),
                        "parent_run_id": parent_run_id,
                        "parent_session_key": parent_session_key,
                        "parent_operation_id": parent_operation_id
                    })
                    .to_string(),
                ),
            )
        });
        let source_receipt = input_fut.await?;

        record_delegate_task_event(
            &memory_fabric,
            event_scope.clone(),
            "delegate.task.started",
            json!({
                "agent": requested_agent,
                "provider": display_provider,
                "model": effective_model,
                "agentic": target_profile.agentic,
                "has_context": !extra_context.is_empty(),
                "owner_id": scope.as_ref().and_then(|s| s.owner_id.clone()),
                "topic_id": scope.as_ref().and_then(|s| s.topic_id.clone()),
                "parent_task_id": scope.as_ref().and_then(|s| s.task_id.clone()),
                "parent_run_id": parent_run_id,
                "parent_session_key": parent_session_key,
                "parent_operation_id": parent_operation_id,
                "source_message_event_id": scope.as_ref().and_then(|s| s.source_message_event_id.clone())
            }),
        )
        .await;

        let child_source = if let Some(caller_ctx) = caller.as_ref()
            && let Some(publication) = &caller_ctx.context().ordinary_child_publication
        {
            let level = crate::tools::capability::child::ChildLevel::from_named(
                crate::security::agent_level::named_child_level(
                    &publication.generation().effective,
                    Some(requested_agent),
                    publication.level(),
                ),
            );
            let publication = publication.with_child_level(level)?;
            let caller_ctx = caller_ctx.with_ordinary_publication(publication.clone())?;
            let (proof, execution) = child_binding.ordinary_execution_source(
                &provider,
                &caller_ctx,
                &event_scope,
                &composed_prompt,
                source_receipt.as_deref(),
            )?;
            Some(DelegateChildSource {
                authority: DelegateChildAuthority {
                    publication,
                    caller: caller_ctx.context().clone(),
                },
                proof,
                execution,
                fabric: memory_fabric.clone(),
            })
        } else {
            None
        };
        let child_source =
            child_source.ok_or_else(|| anyhow::anyhow!("delegate requires its admitted child source"))?;

        let task_req = DelegateTaskRequest {
            run_id: delegate_run_id,
            agent_name: requested_agent.to_owned(),
            effective_provider: effective_provider.clone(),
            effective_model: effective_model.clone(),
            provider,
            full_prompt: composed_prompt,
            sampling_temperature: sampling_temp,
            child_source,
        };
        let execution = self.spawn_delegate_loop(task_req).await?;
        anyhow::ensure!(
            execution.child_terminal_committed || (!execution.result.success && execution.trace.is_none()),
            "delegate model execution ended without its child terminal"
        );

        let tool_result = execution.result;
        {
            let outcome_envelope = Ok(tool_result.clone());
            boxed_delegate_field(|| {
                record_delegate_result_event(&memory_fabric, event_scope.clone(), &outcome_envelope)
            })
            .await;
            record_delegate_terminal_task_event(
                &memory_fabric,
                event_scope,
                requested_agent,
                &display_provider,
                &effective_model,
                target_profile.agentic,
                scope.as_ref(),
                &outcome_envelope,
            )
            .await;
        }
        Ok(tool_result)
    }

    fn tier(&'_ self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&'_ self) -> &'static [ToolCategory] {
        DELEGATE_TOOL_CATEGORIES
    }
}

struct DelegateTaskRequest {
    run_id: String,
    agent_name: String,
    effective_provider: String,
    effective_model: String,
    provider: Arc<dyn Provider>,
    full_prompt: String,
    sampling_temperature: f64,
    child_source: DelegateChildSource,
}

struct DelegateLoopRequest<'a> {
    target_agent: &'a str,
    profile_cfg: &'a DelegateAgentConfig,
    effective_provider: &'a str,
    effective_model: &'a str,
    provider_client: &'a dyn Provider,
    prompt_body: &'a str,
    sampling_temperature: f64,
    scope: Option<&'a DelegateScope>,
    child_source: Option<DelegateChildSource>,
    task_context: Option<DelegateTaskContext>,
}

struct DelegateLoopResources {
    policy_fallback: SecurityPolicyHandle,
    inherited_tools: ParentToolsSnapshot,
    inherited_hooks: Option<Arc<HookManager>>,
}

struct DelegateTaskContext {
    cancellation: CancellationToken,
    cleanup_owner: Option<Arc<crate::runtime::turn_cleanup::CleanupTracker>>,
    loop_cleanup: crate::runtime::turn_cleanup::CleanupScope,
    cleanup_confirmed: tokio::sync::oneshot::Receiver<Result<(), String>>,
}

fn resolve_pinned_child_compaction(
    config: &crate::config::Config,
    provider: &str,
    model: &str,
) -> crate::providers::context_window::EffectiveCompactionConfig {
    let catalog = crate::providers::selection::catalog_for(config);
    crate::providers::context_window::resolve_effective_compaction_config_with_catalog(
        &config.agent.compaction,
        provider,
        model,
        crate::providers::context_window::ContextWindowSources::from_config(config),
        &config.model_routes,
        &catalog,
    )
}

impl DelegateTaskContext {
    fn new() -> anyhow::Result<Self> {
        let cleanup_owner = crate::runtime::turn_cleanup::current_tracker();
        let cancellation = CancellationToken::new();
        let (cleanup_ack, cleanup_confirmed) = tokio::sync::oneshot::channel();
        let loop_cleanup =
            crate::runtime::turn_cleanup::CleanupScope::new(cleanup_owner.as_ref(), cancellation.clone())?
                .with_acknowledgement(Some(cleanup_ack));
        Ok(Self {
            cancellation,
            cleanup_owner,
            loop_cleanup,
            cleanup_confirmed,
        })
    }
}

struct DelegateTask(tokio::task::JoinHandle<anyhow::Result<DelegateAgenticExecution>>);

impl Drop for DelegateTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl SubAgentDelegateTool {
    fn loop_resources(&self) -> DelegateLoopResources {
        DelegateLoopResources {
            policy_fallback: Arc::clone(&self.security),
            inherited_tools: Arc::clone(&self.parent_tools),
            inherited_hooks: self.parent_hooks.clone(),
        }
    }

    async fn spawn_delegate_loop(&self, request: DelegateTaskRequest) -> anyhow::Result<DelegateAgenticExecution> {
        let DelegateTaskRequest {
            run_id,
            agent_name,
            effective_provider,
            effective_model,
            provider,
            full_prompt,
            sampling_temperature,
            child_source,
        } = request;
        let resources = self.loop_resources();
        let config = Arc::clone(&child_source.authority.publication.generation().effective);
        let task_context = DelegateTaskContext::new()?;
        let owner = Arc::clone(
            task_context
                .cleanup_owner
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("delegate child cleanup owner missing"))?,
        );
        let spawn_metadata = crate::tools::sessions_spawn::SPAWN_EXECUTION_CONTEXT
            .try_with(|parent| {
                let mut metadata = crate::tools::sessions_spawn::SpawnExecutionContext::seed_turn_context(
                    parent.run_id.clone(),
                    parent.session_scope_key.clone(),
                )
                .with_channel_excluded_tools(parent.channel_excluded_tools.clone());
                metadata.task_input = parent.task_input.clone();
                metadata.spawn_depth = parent.spawn_depth;
                metadata.is_turn_root = parent.is_turn_root;
                metadata.owner_id = parent.owner_id.clone();
                metadata.topic_id = parent.topic_id.clone();
                metadata.source_message_event_id = parent.source_message_event_id.clone();
                metadata
            })
            .ok();
        let parent_work = crate::runtime::registry::current_work_id();
        let run_guard = crate::runtime::registry::register_tool_call(
            "delegate run",
            Some(&run_id),
            Some(task_context.cancellation.clone()),
        );
        let progress = crate::agent::idle::current_beat();
        let span = tracing::debug_span!("delegate_child_segment");
        let work = boxed_delegate_field(move || {
            async move {
                owner
                    .scope(async move {
                        let profile_cfg = config
                            .agents
                            .get(&agent_name)
                            .ok_or_else(|| anyhow::anyhow!("delegate admitted agent configuration missing"))?;
                        crate::providers::model_settings::with_temperature(
                            profile_cfg.temperature,
                            resources.boxed_delegate_loop(DelegateLoopRequest {
                                target_agent: &agent_name,
                                profile_cfg,
                                effective_provider: &effective_provider,
                                effective_model: &effective_model,
                                provider_client: provider.as_ref(),
                                prompt_body: &full_prompt,
                                sampling_temperature,
                                scope: None,
                                child_source: Some(child_source),
                                task_context: Some(task_context),
                            }),
                        )
                        .await
                    })
                    .await
            }
            .instrument(span)
        });
        let work = Box::pin(async move {
            let _run_guard = run_guard;
            let work = async move {
                match spawn_metadata {
                    Some(metadata) => {
                        crate::tools::sessions_spawn::SPAWN_EXECUTION_CONTEXT
                            .scope(metadata, work)
                            .await
                    }
                    None => work.await,
                }
            };
            let work = crate::agent::idle::scope_beat(progress, work);
            match parent_work {
                Some(id) => crate::runtime::registry::scope_current(id, work).await,
                None => work.await,
            }
        });
        #[cfg(all(test, not(doctest)))]
        let work = crate::runtime::logical_clock::inherit(work);
        #[cfg(all(test, unix))]
        let work = delegate_diagnostic::inherit(work);
        let mut task = DelegateTask(crate::agent::channel_approval::spawn(boxed_delegate_field(|| {
            work.with_current_subscriber()
        })));
        match (&mut task.0).await {
            Ok(result) => result,
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(error) => Err(anyhow::Error::new(error).context(crate::runtime::turn_cleanup::CleanupIncomplete)),
        }
    }

    #[cfg(all(test, not(doctest)))]
    #[allow(clippy::too_many_arguments)]
    async fn boxed_delegate_loop(
        &self,
        target_agent: &str,
        profile_cfg: &DelegateAgentConfig,
        effective_provider: &str,
        effective_model: &str,
        provider_client: &dyn Provider,
        prompt_body: &str,
        sampling_temperature: f64,
        scope: Option<&DelegateScope>,
        child_source: Option<DelegateChildSource>,
    ) -> anyhow::Result<DelegateAgenticExecution> {
        let req = DelegateLoopRequest {
            target_agent,
            profile_cfg,
            effective_provider,
            effective_model,
            provider_client,
            prompt_body,
            sampling_temperature,
            scope,
            child_source,
            task_context: None,
        };
        let resources = self.loop_resources();
        let fut = resources.boxed_delegate_loop(req);
        fut.await
    }
}

impl DelegateLoopResources {
    #[inline(never)]
    fn boxed_delegate_loop<'a>(
        &'a self,
        request: DelegateLoopRequest<'a>,
    ) -> Pin<Box<impl Future<Output = anyhow::Result<DelegateAgenticExecution>> + 'a>> {
        let DelegateLoopRequest {
            target_agent,
            profile_cfg,
            effective_provider,
            effective_model,
            provider_client,
            prompt_body,
            sampling_temperature,
            scope,
            child_source,
            task_context,
        } = request;
        let make = move || {
            self.execute_tool_loop(
                target_agent,
                profile_cfg,
                effective_provider,
                effective_model,
                provider_client,
                prompt_body,
                sampling_temperature,
                scope,
                child_source,
                task_context,
            )
        };
        #[cfg(all(test, unix))]
        delegate_diagnostic::future_layout("child-future-layout.json", &make);
        let work = Box::pin(make());
        #[cfg(all(test, unix))]
        delegate_diagnostic::phase("child-constructor-returned.json");
        work
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_tool_loop(
        &'_ self,
        target_agent: &str,
        profile_cfg: &DelegateAgentConfig,
        effective_provider: &str,
        effective_model: &str,
        provider_client: &dyn Provider,
        prompt_body: &str,
        sampling_temperature: f64,
        _scope: Option<&DelegateScope>,
        child_source: Option<DelegateChildSource>,
        task_context: Option<DelegateTaskContext>,
    ) -> anyhow::Result<DelegateAgenticExecution> {
        #[cfg(all(test, unix))]
        delegate_diagnostic::phase("child-body-entered.json");
        let security = child_source.as_ref().map_or_else(
            || Arc::clone(&self.policy_fallback),
            |source| Arc::clone(source.authority.publication.security()),
        );
        if let Some(source) = child_source.as_ref() {
            use crate::runtime::turn_source::TurnSourceProof;
            anyhow::ensure!(
                source.proof.routing_input() == prompt_body,
                "delegate execution input differs from its admitted source"
            );
        }
        let answer_only = child_source.is_some() && !profile_cfg.agentic;
        let full_level = child_source
            .as_ref()
            .is_some_and(|source| source.authority.publication.level() == crate::security::AutonomyLevel::Full);

        let cleaned_allowlist = normalize_tool_name_list(&profile_cfg.allowed_tools);
        let requested_set: HashSet<&str> = cleaned_allowlist.iter().copied().collect();
        let inherit_all = answer_only || full_level || requested_set.is_empty() || requested_set.contains("*");
        if !answer_only && !full_level && requested_set.contains("*") && requested_set.len() != 1 {
            return Ok(unmitted_execution_error(format!(
                "Agent '{target_agent}' must use allowed_tools=['*'] exclusively"
            )));
        }

        let eligible_parent_tools: Vec<&SharedToolHandle> = self
            .inherited_tools
            .iter()
            .filter(|candidate| child_source.is_some() || candidate.name() != DELEGATE_TOOL_NAME)
            .collect();

        if !inherit_all {
            let mut missing_names: Vec<&str> = requested_set
                .iter()
                .copied()
                .filter(|wanted| {
                    !eligible_parent_tools
                        .iter()
                        .any(|candidate| candidate.supports_name(wanted))
                })
                .collect();
            missing_names.sort_unstable();
            if !missing_names.is_empty() {
                let joined_unknown = missing_names.join(", ");
                return Ok(unmitted_execution_error(format!(
                    "Agent '{target_agent}' requested unknown or ineligible tools: {joined_unknown}"
                )));
            }
        }

        let mut sub_tools: Vec<Box<dyn Tool>> = if inherit_all || child_source.is_some() {
            let mut forwarded = Vec::with_capacity(eligible_parent_tools.len());
            for parent_entry in &eligible_parent_tools {
                forwarded.push(Box::new(ToolArcRef::new(Arc::clone(parent_entry))) as Box<dyn Tool>);
            }
            forwarded
        } else {
            let mut filtered = Vec::with_capacity(cleaned_allowlist.len());
            for wanted_name in &cleaned_allowlist {
                if let Some(matched) = eligible_parent_tools
                    .iter()
                    .find(|candidate| candidate.supports_name(wanted_name))
                    .and_then(|candidate| ToolArcRef::for_name(Arc::clone(candidate), wanted_name))
                {
                    filtered.push(Box::new(matched) as Box<dyn Tool>);
                }
            }
            filtered
        };

        let history_dependency_allowed = !answer_only
            && child_source.as_ref().is_none_or(|source| {
                source
                    .authority
                    .publication
                    .allows_tool(crate::tools::TRANSCRIPT_HISTORY_LOOKUP_TOOL_NAME)
            });
        if history_dependency_allowed
            && !sub_tools
                .iter()
                .any(|entry| entry.supports_name(crate::tools::TRANSCRIPT_HISTORY_LOOKUP_TOOL_NAME))
            && let Some(lookup_tool) = eligible_parent_tools
                .iter()
                .find(|entry| entry.supports_name(crate::tools::TRANSCRIPT_HISTORY_LOOKUP_TOOL_NAME))
                .and_then(|entry| {
                    ToolArcRef::for_name(Arc::clone(entry), crate::tools::TRANSCRIPT_HISTORY_LOOKUP_TOOL_NAME)
                })
        {
            sub_tools.push(Box::new(lookup_tool));
        }

        if !answer_only && sub_tools.is_empty() {
            let configured_list = profile_cfg.allowed_tools.join(", ");
            return Ok(unmitted_execution_error(format!(
                "Agent '{target_agent}' has no executable tools after filtering allowed_tools ({configured_list})"
            )));
        }

        let (hooks, observer): (Arc<HookManager>, Arc<dyn Observer>) = match child_source.as_ref() {
            Some(source) => {
                let runtime = source.authority.publication.loop_runtime()?;
                (Arc::clone(&runtime.hooks), Arc::clone(&runtime.observer))
            }
            None => (
                super::child_hooks::child_hooks(self.inherited_hooks.clone(), &security.workspace_dir),
                Arc::new(NoopObserver),
            ),
        };
        let child_source =
            child_source.ok_or_else(|| anyhow::anyhow!("delegate requires its admitted child source"))?;
        let child_execution = child_source.execution.clone();
        let child_event_fabric = child_source.fabric.clone();
        let child_memory = child_event_fabric.memory();
        let envelope = &child_execution.envelope;
        let scope_ctx = ScopeContext::from_execution_context(&security, &child_execution, &envelope.session_key);
        let child_config = &child_source.authority.publication.generation().effective;
        let resolved_compaction = resolve_pinned_child_compaction(child_config, effective_provider, effective_model);
        tracing::debug!(
            agent = target_agent,
            provider = %resolved_compaction.shown_provider(),
            model = resolved_compaction.selected_model.as_str(),
            max_context_tokens = resolved_compaction.config.max_context_tokens,
            source = ?resolved_compaction.max_context_source,
            kernel_capped = resolved_compaction.kernel_capped,
            "delegate resolved child compaction window"
        );

        let registry = child_source.authority.publication.registry();
        let DelegateTaskContext {
            cancellation,
            cleanup_owner,
            loop_cleanup,
            cleanup_confirmed,
        } = match task_context {
            Some(context) => context,
            None => DelegateTaskContext::new()?,
        };
        let (mut child_turn, child_config) = {
            let source = child_source;
            let allowed_tools = (!inherit_all).then(|| {
                let mut names: BTreeSet<String> = cleaned_allowlist.iter().map(|item| (*item).to_owned()).collect();
                names.insert(crate::tools::TRANSCRIPT_HISTORY_LOOKUP_TOOL_NAME.to_owned());
                names
            });
            let (service, config) = {
                let DelegateChildAuthority { publication, caller } = &source.authority;
                let owner = cleanup_owner
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("ordinary delegate cleanup owner missing"))?;
                let service = publication.child_service(caller, allowed_tools, None, Some(profile_cfg))?;
                owner.retain_child_service(Arc::clone(&service))?;
                (service, Arc::clone(&publication.generation().effective))
            };
            let admission_fut = try_boxed_delegate_field(|| {
                Ok(crate::runtime::child_turn::ChildSegmentTurn::admit(
                    service,
                    (source.proof, source.execution),
                    source.fabric,
                    Arc::clone(&config),
                    cleanup_owner
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("delegate child cleanup owner missing"))?,
                    &cancellation,
                    None,
                ))
            })?;
            let admitted = admission_fut.await?;
            let turn = admitted.with_child_cleanup(cleanup_confirmed);
            (turn, config)
        };
        let identity_path = profile_cfg
            .identity_dir
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|directory| security.workspace_dir.join(directory));
        let role_prompt =
            crate::identity::delegated::compose(identity_path.as_deref(), profile_cfg.system_prompt.as_deref());
        let mut history = {
            let turn = &mut child_turn;
            let prompt = turn.system_prompt(&child_config, &role_prompt, profile_cfg.skills.as_deref())?;
            let history = turn.open_first_input(Vec::new(), prompt, Some(hooks.as_ref())).await?;
            turn.project_history(history.len() + 1);
            history
        };
        let advice = {
            let routing = child_turn.routing();
            routing
                .service
                .advisory()
                .analyze_turn(routing.runtime, &cancellation)
                .await
        };
        let child_events = crate::hooks::ChildRun::started(
            &envelope.session_key,
            envelope.run_id.as_deref(),
            DELEGATE_TOOL_NAME,
            Some(target_agent),
            history.last().map_or(0, |message| message.content.chars().count()),
        );
        let turn_fut = Box::pin(crate::agent::turn_engine::run_turn(
            &mut history,
            crate::agent::turn_request::TurnRequest {
                advice,
                channel_name: DELEGATE_TOOL_NAME,
                scope: Some(&scope_ctx),
                mode: crate::agent::turn_contracts::ChatMode::default(),
                silent: true,
                expose_stay_silent: false,
                multimodal: &child_config.multimodal,
                schedule: crate::agent::turn_request::TurnSchedule {
                    read_only_tool_concurrency_window: child_config.agent.read_only_tool_concurrency_window,
                    priority_scheduling_enabled: false,
                    low_priority_tool_names: vec![
                        "sessions_spawn".to_string(),
                        "delegate".to_string(),
                        "cron".to_string(),
                    ],
                },
                compaction: Some(child_turn.compaction()),
                decision: child_turn.routing(),
            },
            crate::agent::turn_request::TurnServices {
                provider: provider_client,
                provider_name: effective_provider,
                model: effective_model,
                temperature: sampling_temperature,
                tools_registry: registry,
                observer: observer.as_ref(),
                hooks: hooks.as_ref(),
                approval: None,
                approval_resolver: None,
                runtime_adapter: Some(child_turn.adapter()),
                memory: crate::agent::turn_request::ToolLoopMemory::new(
                    &child_memory,
                    &security.workspace_dir,
                    Some(
                        DocumentIngestRuntime::from_scope(child_memory.clone(), &scope_ctx)
                            .with_child_partition(envelope.agent_partition.as_ref())
                            .into_nested_turn(),
                    ),
                )
                .with_event_fabric(child_event_fabric),
            },
            crate::agent::turn_request::TurnDelivery {
                cancellation: Some(cancellation.clone()),
                on_delta: None,
                on_tool_call: None,
            },
        ));
        let loop_outcome = loop_cleanup.run(turn_fut).await;
        match &loop_outcome {
            Ok((outcome, _)) => child_events.finished(match outcome {
                crate::agent::turn_contracts::ToolLoopOutcome::Text(text) => text.chars().count(),
                crate::agent::turn_contracts::ToolLoopOutcome::AwaitingApproval { reply } => reply.chars().count(),
                crate::agent::turn_contracts::ToolLoopOutcome::Silent { .. } => 0,
            }),
            Err(error) => child_events.failed(
                cancellation.is_cancelled() || crate::agent::turn_contracts::is_tool_loop_cancelled(error),
                &error.to_string(),
            ),
        }
        let settled = match loop_outcome {
            Ok((outcome, trace)) => {
                child_turn.project_history(history.len());
                boxed_delegate_field(|| child_turn.complete(&outcome, &trace)).await?;
                Ok((outcome.into_text(), trace))
            }
            Err(error) => {
                boxed_delegate_field(|| {
                    child_turn.fail(
                        &error,
                        cancellation.is_cancelled() || crate::agent::turn_contracts::is_tool_loop_cancelled(&error),
                    )
                })
                .await?;
                if error.is::<crate::runtime::turn_cleanup::CleanupIncomplete>() {
                    return Err(error);
                }
                Err(error)
            }
        };

        match settled {
            Ok((reply_body, trace)) => {
                let body_or_placeholder = if reply_body.trim().is_empty() {
                    concat!("[Empty ", "response]").to_owned()
                } else {
                    reply_body
                };
                let mode_tag = if profile_cfg.agentic { ", agentic" } else { "" };
                let safe_prov = providers::redact_endpoint_userinfo(effective_provider);
                let header = format!(
                    "[Agent '{target_agent}' ({safe_prov}/{effective_model}{mode_tag})]\n{body_or_placeholder}"
                );
                Ok(DelegateAgenticExecution {
                    child_terminal_committed: true,
                    result: ToolResult::succeeded(header),
                    trace: Some(trace),
                })
            }
            Err(turn_err) => Ok(DelegateAgenticExecution {
                child_terminal_committed: true,
                result: ToolResult::failed(format!("Agent '{target_agent}' failed: {turn_err}")),
                trace: None,
            }),
        }
    }
}

struct ScopedParentToolRef {
    target: SharedToolHandle,
    pinned_spec: Option<ToolSpec>,
}

type ToolArcRef = ScopedParentToolRef;

impl ScopedParentToolRef {
    fn new(target: SharedToolHandle) -> Self {
        Self {
            target,
            pinned_spec: None,
        }
    }

    fn for_name(target: SharedToolHandle, public_name: &str) -> Option<Self> {
        let resolved_spec = target.spec_for_name(public_name)?;
        Some(Self {
            target,
            pinned_spec: Some(resolved_spec),
        })
    }
}

#[prx_async_trait]
impl Tool for ScopedParentToolRef {
    async fn execute_named_observed(
        &self,
        name: &str,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolInvocationResult> {
        if !self.supports_name(name) {
            anyhow::bail!("Tool '{}' does not handle name '{name}'", self.name());
        }
        self.target.execute_named_observed(name, args, cancellation).await
    }

    fn live_hook_manager(&self) -> Option<Arc<HookManager>> {
        self.target.live_hook_manager()
    }

    fn name(&'_ self) -> &'_ str {
        self.pinned_spec
            .as_ref()
            .map_or_else(|| self.target.name(), |spec| spec.name.as_str())
    }

    fn description(&'_ self) -> &'_ str {
        self.pinned_spec
            .as_ref()
            .map_or_else(|| self.target.description(), |spec| spec.description.as_str())
    }

    fn parameters_schema(&'_ self) -> JsonValue {
        self.pinned_spec
            .as_ref()
            .map_or_else(|| self.target.parameters_schema(), |spec| spec.parameters.clone())
    }

    fn execution_parameters_schema(&self) -> Option<Arc<JsonValue>> {
        (self.name() == self.target.name())
            .then(|| self.target.execution_parameters_schema())
            .flatten()
    }

    fn normalize_arguments(&self, arguments: &mut JsonValue) {
        if self.name() == self.target.name() {
            self.target.normalize_arguments(arguments);
        }
    }

    async fn execute(&self, arguments: JsonValue) -> anyhow::Result<ToolResult> {
        if let Some(spec) = &self.pinned_spec {
            self.target.execute_named(&spec.name, arguments).await
        } else {
            let delegate = self.target.as_ref();
            delegate.execute(arguments).await
        }
    }

    async fn execute_with_cancellation(
        &self,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        if let Some(spec) = &self.pinned_spec {
            self.target
                .execute_named_with_cancellation(&spec.name, args, cancellation)
                .await
        } else {
            self.target.execute_with_cancellation(args, cancellation).await
        }
    }

    async fn refresh(&self) -> anyhow::Result<()> {
        self.target.refresh().await
    }

    fn supports_name(&self, name: &str) -> bool {
        self.pinned_spec
            .as_ref()
            .map_or_else(|| self.target.supports_name(name), |spec| spec.name == name)
    }

    async fn set_active_recipient(&self, recipient: &str) {
        self.target.set_active_recipient(recipient).await;
    }

    async fn set_active_channel(&self, channel: Arc<dyn crate::channels::traits::Channel>) {
        self.target.set_active_channel(channel).await;
    }

    fn specs(&self) -> Vec<ToolSpec> {
        self.pinned_spec
            .as_ref()
            .map_or_else(|| self.target.specs(), |spec| vec![spec.clone()])
    }

    fn spec_for_name(&self, name: &str) -> Option<ToolSpec> {
        if self.pinned_spec.as_ref().is_some_and(|spec| spec.name != name) {
            return None;
        }
        self.target.spec_for_name(name)
    }

    fn catalog_specs(&self) -> Vec<ToolSpec> {
        self.pinned_spec.as_ref().map_or_else(
            || self.target.catalog_specs(),
            |spec| self.target.spec_for_name(&spec.name).into_iter().collect(),
        )
    }

    fn immutable_catalog_specs(&self) -> Option<&[ToolSpec]> {
        match &self.pinned_spec {
            Some(_) => None,
            None => self.target.immutable_catalog_specs(),
        }
    }

    fn shared_catalog_snapshot(&self) -> Option<super::SharedToolCatalogSnapshot> {
        let snapshot = self.target.shared_catalog_snapshot()?;
        Some(match &self.pinned_spec {
            Some(spec) => snapshot.restrict_to(&spec.name, spec.name == self.target.name()),
            None => snapshot,
        })
    }

    fn catalog_binding_snapshot(&self) -> BTreeMap<String, [u8; 32]> {
        let mut bindings = self.target.catalog_binding_snapshot();
        if let Some(spec) = &self.pinned_spec
            && spec.name != self.target.name()
        {
            bindings.retain(|name, _| name == &spec.name);
        }
        bindings
    }

    fn catalog_availability_is_configured(&self) -> bool {
        self.target.catalog_availability_is_configured()
    }

    async fn resolve_approval_operation(
        &self,
        args: &JsonValue,
    ) -> anyhow::Result<Option<(String, crate::acl::approval_grant::RiskLevel)>> {
        if self.name() != self.target.name() {
            return Ok(None);
        }
        self.target.resolve_approval_operation(args).await
    }

    async fn path_precheck(&self, args: &JsonValue) -> Result<(), crate::security::PathRefusal> {
        if self.name() != self.target.name() {
            return Ok(());
        }
        self.target.path_precheck(args).await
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
        if self.name() != self.target.name() {
            return None;
        }
        self.target.mcp_runtime_snapshot()
    }

    async fn execute_named(&self, name: &str, args: JsonValue) -> anyhow::Result<ToolResult> {
        if !self.supports_name(name) {
            anyhow::bail!("Tool '{}' does not handle name '{name}'", self.name());
        }
        self.target.execute_named(name, args).await
    }

    async fn execute_named_with_cancellation(
        &self,
        name: &str,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        if !self.supports_name(name) {
            anyhow::bail!("Tool '{}' does not handle name '{name}'", self.name());
        }
        self.target
            .execute_named_with_cancellation(name, args, cancellation)
            .await
    }
}

#[cfg(all(test, unix))]
#[path = "delegate_diagnostic.rs"]
mod delegate_diagnostic;

#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
mod task_boundary_tests {
    use super::{DelegateTask, DelegateTaskContext};
    use std::sync::Arc;

    #[tokio::test(flavor = "current_thread")]
    async fn abort_before_first_poll_retains_parent_cleanup_until_drain() {
        let owner = Arc::new(crate::runtime::turn_cleanup::CleanupTracker::default());
        let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        owner
            .scope(async {
                let context = DelegateTaskContext::new().expect("child task context");
                let entered_child = Arc::clone(&entered);
                let task = DelegateTask(crate::agent::channel_approval::spawn(async move {
                    let _context = context;
                    entered_child.store(true, std::sync::atomic::Ordering::SeqCst);
                    std::future::pending().await
                }));
                drop(task);
                owner
                    .drain(tokio::time::Instant::now() + std::time::Duration::from_secs(5))
                    .await
                    .expect("aborted unpolled child cleanup acknowledged");
            })
            .await;
        assert!(!entered.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn abort_pending_child_drops_work_before_cleanup_confirmation() {
        struct WorkDropped(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for WorkDropped {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let owner = Arc::new(crate::runtime::turn_cleanup::CleanupTracker::default());
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        owner
            .scope(async {
                let context = DelegateTaskContext::new().expect("child task context");
                let work_dropped = WorkDropped(Arc::clone(&dropped));
                let (entered, started) = tokio::sync::oneshot::channel();
                let task = DelegateTask(crate::agent::channel_approval::spawn(async move {
                    context
                        .loop_cleanup
                        .run(async move {
                            let _work_dropped = work_dropped;
                            entered.send(()).expect("parent remains waiting");
                            std::future::pending().await
                        })
                        .await
                }));
                started.await.expect("child was polled");
                drop(task);
                owner
                    .drain(tokio::time::Instant::now() + std::time::Duration::from_secs(5))
                    .await
                    .expect("aborted polled child cleanup acknowledged");
            })
            .await;
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
    }
}

#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests;

#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
mod credential_containment_tests;

#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
mod result_contract_tests {
    use super::{DelegateTool, delegate_provider_failure};
    use crate::providers::catalog::ResolutionError;
    use crate::security::SecurityPolicy;
    use crate::tools::traits::Tool;
    use core::prelude::v1::test as unit_test;
    use std::collections::HashMap;
    use std::sync::Arc;

    #[tokio::test(flavor = "current_thread")]
    async fn missing_parent_returns_unsuccessful_result() -> anyhow::Result<()> {
        let delegate = DelegateTool::new(HashMap::new(), Arc::new(SecurityPolicy::default()));
        let result = delegate
            .execute(serde_json::json!({"agent": "prx_agent", "prompt": "task"}))
            .await?;
        assert!(!result.success);
        assert!(result.output.is_empty(), "refused delegation produces no output");
        assert_eq!(
            result.error.as_deref(),
            Some("delegation requires an admitted parent source")
        );
        Ok(())
    }

    #[unit_test]
    fn unsupported_provider_returns_unsuccessful_result() -> anyhow::Result<()> {
        let refusal = ResolutionError::UnknownProvider {
            provider: "prx_unsupported".into(),
        };
        let expected = refusal.to_string();
        let result = delegate_provider_failure(refusal.into())?;
        assert!(!result.success);
        assert!(result.output.is_empty(), "refused delegation produces no output");
        assert_eq!(result.error.as_deref(), Some(expected.as_str()));
        Ok(())
    }

    #[unit_test]
    fn credential_and_selection_errors_preserve_typed_failure() {
        let errors = [
            ResolutionError::CredentialOwnerMismatch {
                provider: "prx_provider".into(),
                reference: "profile:prx_profile".into(),
            },
            ResolutionError::CredentialMissing {
                provider: "prx_provider".into(),
                reference: "profile:prx_profile".into(),
            },
            ResolutionError::CredentialRequired {
                provider: "prx_provider".into(),
            },
            ResolutionError::CredentialLookup {
                provider: "prx_provider".into(),
                reason: "unavailable".into(),
            },
            ResolutionError::UnknownRouteHint {
                provider: "prx_provider".into(),
                hint: "prx_route".into(),
                configured: String::new(),
            },
            ResolutionError::ModelIncompatible {
                provider: "prx_provider".into(),
                model: "prx_model".into(),
                detail: "incompatible".into(),
            },
        ];
        for refusal in errors {
            let actual = delegate_provider_failure(refusal.clone().into());
            assert!(matches!(actual, Err(error) if error.downcast_ref::<ResolutionError>() == Some(&refusal)));
        }
    }

    #[unit_test]
    fn opaque_integrity_and_factory_errors_remain_errors() {
        for message in [
            "delegate caller authority mismatch",
            "ordinary child requires disabled decision plane",
            "worker provider or credential provenance differs from issued selection",
            "provider 'prx_provider' is not one PRX can construct",
            "provider factory construction failed",
        ] {
            let actual = delegate_provider_failure(anyhow::anyhow!(message));
            assert!(matches!(actual, Err(error) if error.to_string() == message));
        }
    }
}
