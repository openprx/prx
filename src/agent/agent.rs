//! Embedded `Agent` shell and fluent `AgentBuilder` over the shared source-bound turn engine.
#![allow(clippy::print_stdout, clippy::print_stderr)]

#[path = "embedded_turn.rs"]
mod embedded_turn;

use crate::agent::dispatcher::ToolDispatcher;
#[cfg(test)] // test-tool-types
use crate::agent::dispatcher::{ParsedToolCall, ToolExecutionResult as OutcomeRecord};
use crate::agent::memory_loader::{MemoryLoader, SelectedMemoryFormatter};
use crate::agent::prompt::SystemPromptBuilder;
use crate::hooks::HookManager;
#[cfg(test)] // test-hook-events
use crate::hooks::{HookEvent, payload_error};
use crate::memory::Memory;
#[cfg(test)] // test-memory-category
use crate::memory::MemoryCategory;
use crate::observability::Observer;
#[cfg(test)] // test-observer-event
use crate::observability::ObserverEvent;
#[cfg(test)] // test-chat-request
use crate::providers::ChatRequest;
use crate::providers::{ConversationMessage, Provider};
#[cfg(feature = "llm-router")]
use crate::router::RouterEngine;
use crate::runtime::control_ladder::ControlLadderSnapshot;
use crate::tools::Tool;
use anyhow::Result;
use std::sync::Arc;
#[cfg(test)] // test-instant
use std::time::Instant;

const DEFAULT_AGENT_TEMPERATURE: f64 = 0.7;

mod shell {
    #[cfg(feature = "llm-router")]
    use super::RouterEngine;
    use super::{
        Arc, ControlLadderSnapshot, ConversationMessage, HookManager, Memory, MemoryLoader, Observer, Provider,
        SelectedMemoryFormatter, SystemPromptBuilder, Tool, ToolDispatcher, embedded_turn,
    };

    /// Embedded conversational agent bound to a provider, memory backend, and tool registry.
    pub struct EmbeddedAgent {
        pub(super) provider: Arc<dyn Provider>,
        pub(super) embedded_binding: Option<Arc<crate::agent::embedded_source::EmbeddedAgentBinding>>,
        pub(super) runtime_generation: Option<Arc<crate::config::ConfigGeneration>>,
        pub(super) cleanup_state: embedded_turn::CleanupState,
        pub(super) security: Arc<crate::security::SecurityPolicy>,
        pub(super) mcp_tool: Option<Arc<crate::tools::McpTool>>,
        pub(super) tools: Arc<Vec<Box<dyn Tool>>>,
        #[cfg(test)] // test-execution-service
        pub(super) tool_execution: Arc<crate::tools::ToolExecutionService>,
        #[cfg(test)] // test-session-key
        pub(super) session_key: String,
        pub(super) memory: Arc<dyn Memory>,
        pub(super) observer: Arc<dyn Observer>,
        pub(super) hooks: Arc<HookManager>,
        pub(super) prompt_builder: SystemPromptBuilder,
        pub(super) tool_dispatcher: Box<dyn ToolDispatcher>,
        pub(super) selected_memory_formatter: Option<Box<dyn SelectedMemoryFormatter>>,
        pub(super) memory_loader: Option<Arc<dyn MemoryLoader>>,
        pub(super) _config: crate::config::AgentConfig,
        pub(super) model_name: String,
        pub(super) temperature: f64,
        pub(super) workspace_dir: std::path::PathBuf,
        pub(super) identity_config: crate::config::IdentityConfig,
        pub(super) history: Vec<ConversationMessage>,
        #[cfg(feature = "llm-router")]
        pub(super) router: Option<Arc<RouterEngine>>,
    }

    /// Fluent builder constructing an embedded [`EmbeddedAgent`] instance.
    #[derive(Default)]
    pub struct EmbeddedAgentBuilder {
        pub(super) provider: Option<Box<dyn Provider>>,
        pub(super) runtime_config: Option<(crate::config::Config, String)>,
        pub(super) route_providers: Vec<crate::agent::embedded_source::EmbeddedProviderInput>,
        pub(super) mcp_tool: Option<Arc<crate::tools::McpTool>>,
        pub(super) tools: Option<Vec<Box<dyn Tool>>>,
        pub(super) memory: Option<Arc<dyn Memory>>,
        pub(super) observer: Option<Arc<dyn Observer>>,
        pub(super) hooks: Option<Arc<HookManager>>,
        pub(super) prompt_builder: Option<SystemPromptBuilder>,
        pub(super) tool_dispatcher: Option<Box<dyn ToolDispatcher>>,
        pub(super) memory_loader: Option<Box<dyn MemoryLoader>>,
        pub(super) selected_memory_formatter: Option<Box<dyn SelectedMemoryFormatter>>,
        pub(super) config: Option<crate::config::AgentConfig>,
        pub(super) model_name: Option<String>,
        pub(super) temperature: Option<f64>,
        pub(super) workspace_dir: Option<std::path::PathBuf>,
        pub(super) identity_config: Option<crate::config::IdentityConfig>,
        pub(super) skills: Option<Vec<crate::skills::Skill>>,
        pub(super) auto_save: Option<bool>,
        pub(super) classification_config: Option<crate::config::QueryClassificationConfig>,
        pub(super) task_routing_config: Option<crate::config::TaskRoutingConfig>,
        pub(super) tool_tiering: Option<crate::config::ToolTieringConfig>,
        pub(super) available_hints: Option<Vec<String>>,
        pub(super) control_ladder: Option<ControlLadderSnapshot>,
        pub(super) security_policy: Option<Arc<crate::security::SecurityPolicy>>,
        #[cfg(feature = "llm-router")]
        pub(super) model_routes: Option<Vec<crate::config::ModelRouteConfig>>,
        #[cfg(feature = "llm-router")]
        pub(super) router: Option<RouterEngine>,
    }
}

pub use self::shell::{EmbeddedAgent as Agent, EmbeddedAgentBuilder as AgentBuilder};

macro_rules! builder_setter {
    ($(#[$attr:meta])* pub fn $method:ident($arg:ident : $ty:ty) => $field:ident) => {
        $(#[$attr])*
        pub fn $method(mut self, $arg: $ty) -> Self {
            self.$field = Some($arg);
            self
        }
    };
    ($(#[$attr:meta])* pub const fn $method:ident($arg:ident : $ty:ty) => $field:ident) => {
        $(#[$attr])*
        pub const fn $method(mut self, $arg: $ty) -> Self {
            self.$field = Some($arg);
            self
        }
    };
    ($(#[$attr:meta])* pub fn $method:ident(mut $self_ident:ident, $($arg:ident : $ty:ty),+ $(,)?) $body:block) => {
        $(#[$attr])*
        pub fn $method(mut $self_ident, $($arg: $ty),+) -> Self {
            $body
            $self_ident
        }
    };
}

#[allow(clippy::return_self_not_must_use)]
impl shell::EmbeddedAgentBuilder {
    /// Create an empty [`AgentBuilder`].
    #[must_use]
    pub fn r#new() -> Self {
        Self::default()
    }

    builder_setter!(pub fn provider(instance: Box<dyn Provider>) => provider);

    builder_setter!(
        /// Supply the complete runtime configuration and exact provider label for an embedded [`Agent`].
        pub fn runtime_config(mut self, config: crate::config::Config, provider_name: impl Into<String>) {
            self.runtime_config = Some((config, provider_name.into()));
        }
    );

    builder_setter!(
        /// Retain the shared MCP metadata owner used by the registered tool backend.
        pub fn mcp_tool(tool: Arc<crate::tools::McpTool>) => mcp_tool
    );

    builder_setter!(pub fn tools(registry: Vec<Box<dyn Tool>>) => tools);

    builder_setter!(
        /// Bind the autonomy/scope policy enforced for this agent's tool calls.
        pub fn security_policy(policy: Arc<crate::security::SecurityPolicy>) => security_policy
    );

    builder_setter!(pub fn memory(store: Arc<dyn Memory>) => memory);
    builder_setter!(pub fn observer(sink: Arc<dyn Observer>) => observer);
    builder_setter!(pub fn hooks(manager: Arc<HookManager>) => hooks);
    builder_setter!(pub fn prompt_builder(builder: SystemPromptBuilder) => prompt_builder);
    builder_setter!(pub fn tool_dispatcher(adapter: Box<dyn ToolDispatcher>) => tool_dispatcher);

    builder_setter!(
        /// Bind an additional provider connection for configured model routes.
        pub fn route_provider(mut self, provider_name: String, model_name: String, provider: Box<dyn Provider>) {
            self.route_providers
                .push(super::embedded_source::EmbeddedProviderInput {
                    provider_name,
                    model_name,
                    provider: Arc::from(provider),
                });
        }
    );

    builder_setter!(
        /// Attach a custom bounded [`MemoryLoader`] invoked when the decision engine selects Memory.
        pub fn memory_loader(loader: Box<dyn MemoryLoader>) => memory_loader
    );

    builder_setter!(
        /// Attach a custom [`SelectedMemoryFormatter`] for decision-selected memory summaries.
        pub fn selected_memory_formatter(formatter: Box<dyn SelectedMemoryFormatter>) => selected_memory_formatter
    );

    builder_setter!(pub fn config(agent_cfg: crate::config::AgentConfig) => config);
    builder_setter!(pub fn model_name(target_model: String) => model_name);
    builder_setter!(pub const fn temperature(sampling_temp: f64) => temperature);
    builder_setter!(pub fn workspace_dir(root_dir: std::path::PathBuf) => workspace_dir);
    builder_setter!(pub fn identity_config(id_cfg: crate::config::IdentityConfig) => identity_config);
    builder_setter!(pub fn skills(skill_set: Vec<crate::skills::Skill>) => skills);
    builder_setter!(pub const fn auto_save(enabled: bool) => auto_save);
    builder_setter!(pub fn classification_config(rules_cfg: crate::config::QueryClassificationConfig) => classification_config);
    builder_setter!(pub fn available_hints(hint_names: Vec<String>) => available_hints);
    builder_setter!(pub fn control_ladder(ladder: ControlLadderSnapshot) => control_ladder);

    builder_setter!(
        #[cfg(feature = "llm-router")]
        pub fn model_routes(routes: Vec<crate::config::ModelRouteConfig>) => model_routes
    );

    builder_setter!(pub fn task_routing_config(routing_cfg: crate::config::TaskRoutingConfig) => task_routing_config);
    builder_setter!(pub fn tool_tiering(tiering_cfg: crate::config::ToolTieringConfig) => tool_tiering);

    builder_setter!(
        #[cfg(feature = "llm-router")]
        pub fn router(engine: RouterEngine) => router
    );

    fn pin_runtime_config(&'_ mut self) -> Result<Option<(Arc<crate::config::ConfigGeneration>, String)>> {
        let Some((mut config, provider_name)) = self.runtime_config.take() else {
            return Ok(Option::None);
        };
        anyhow::ensure!(
            !provider_name.trim().is_empty(),
            "embedded Agent requires an explicit provider label"
        );
        config.workspace_dir = self
            .workspace_dir
            .get_or_insert_with(|| config.workspace_dir.clone())
            .clone();
        config.agent = self.config.get_or_insert_with(|| config.agent.clone()).clone();
        config.identity = self
            .identity_config
            .get_or_insert_with(|| config.identity.clone())
            .clone();
        config.tool_tiering = self
            .tool_tiering
            .get_or_insert_with(|| config.tool_tiering.clone())
            .clone();
        config.query_classification = self
            .classification_config
            .get_or_insert_with(|| config.query_classification.clone())
            .clone();
        config.task_routing = self
            .task_routing_config
            .get_or_insert_with(|| config.task_routing.clone())
            .clone();
        config.default_temperature = *self.temperature.get_or_insert(config.default_temperature);
        config.memory.auto_save = *self.auto_save.get_or_insert(config.memory.auto_save);
        let model = self
            .model_name
            .get_or_insert_with(|| crate::providers::selection::default_model(&config).to_owned())
            .clone();
        config.default_model = Some(model);
        config.default_provider = Some(provider_name.clone());
        #[cfg(feature = "llm-router")]
        {
            config.model_routes = self
                .model_routes
                .get_or_insert_with(|| config.model_routes.clone())
                .clone();
        }
        Ok(Some((crate::config::new_shared(config).pin(), provider_name)))
    }

    /// Validate required dependencies, pin runtime configuration when present, and assemble [`Agent`].
    pub fn build(mut self) -> Result<Agent> {
        anyhow::ensure!(
            self.memory_loader.is_none() || self.runtime_config.is_some(),
            "embedded Agent custom MemoryLoader requires runtime_config for selected retrieval"
        );
        if self.runtime_config.is_some() {
            anyhow::ensure!(
                self.skills.as_ref().is_none_or(Vec::is_empty),
                "embedded Agent skills must come from the workspace capability catalog; injected skill bodies cannot bypass selected skill_read"
            );
        }
        anyhow::ensure!(
            self.runtime_config.is_some() || self.route_providers.is_empty(),
            "embedded Agent route providers require runtime_config"
        );
        let runtime = self.pin_runtime_config()?;
        if runtime.is_some() {
            crate::runtime::decision_accounting::initialize_tokenizers();
        }
        let mut tool_vec = self.tools.ok_or_else(|| anyhow::anyhow!("tools are required"))?;
        if runtime.is_some() && !tool_vec.iter().any(|tool| tool.name() == "capability_search") {
            tool_vec.push(Box::new(crate::tools::capability::search_tool::CapabilitySearchTool));
        }
        let registered_tools = Arc::new(tool_vec);
        let workspace_dir = self.workspace_dir.unwrap_or_else(|| std::path::PathBuf::from("."));
        let hooks = self
            .hooks
            .unwrap_or_else(|| Arc::new(HookManager::new(workspace_dir.clone())));

        let policy = self.security_policy.unwrap_or_else(|| {
            let base = crate::security::SecurityPolicy::from_config(
                &runtime
                    .as_ref()
                    .map(|(generation, _)| generation.effective.autonomy.clone())
                    .unwrap_or_default(),
                &workspace_dir,
            );
            let scoped = if let Some((generation, _)) = &runtime {
                base.with_workspace_id(generation.effective.workspace_id().into_owned())
            } else {
                base
            };
            Arc::new(scoped)
        });
        #[cfg(test)] // test-execution-pipeline
        let tool_execution = Arc::new(crate::tools::ToolExecutionService::from_shared_boxed_registry(
            Arc::clone(&registered_tools),
            Arc::new(crate::tools::SecurityEffectPolicy::new(Arc::clone(&policy))),
            Arc::new(crate::tools::DenyApprovalStrategy),
            Arc::new(crate::tools::AdapterOwnedPreparation),
            Arc::new(crate::tools::TracingToolExecutionAudit),
        ));

        let provider: Arc<dyn Provider> =
            Arc::from(self.provider.ok_or_else(|| anyhow::anyhow!("provider is required"))?);
        let memory = self.memory.ok_or_else(|| anyhow::anyhow!("memory is required"))?;
        #[cfg(feature = "llm-router")]
        if let Some(router) = &self.router {
            let (generation, provider_name) = runtime
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("embedded Router requires runtime_config"))?;
            router.validate_embedded_binding(&generation.effective, provider_name, &memory)?;
        }
        let embedded_binding = runtime
            .as_ref()
            .map(|(generation, provider_name)| {
                anyhow::ensure!(
                    policy.workspace_dir == workspace_dir,
                    "embedded Agent security workspace differs from its pinned configuration"
                );
                super::embedded_source::EmbeddedAgentBinding::capture_with_providers(
                    Arc::clone(generation),
                    Arc::clone(&provider),
                    (
                        provider_name,
                        self.model_name
                            .as_deref()
                            .ok_or_else(|| anyhow::anyhow!("embedded Agent runtime model is missing"))?,
                    ),
                    Arc::clone(&memory),
                    std::mem::take(&mut self.route_providers),
                )
            })
            .transpose()?;
        drop(self.available_hints);
        drop(self.control_ladder);

        let observer = self.observer.ok_or_else(|| anyhow::anyhow!("observer is required"))?;
        let dispatcher = self
            .tool_dispatcher
            .ok_or_else(|| anyhow::anyhow!("tool_dispatcher is required"))?;
        let prompt_builder = self.prompt_builder.unwrap_or_else(SystemPromptBuilder::with_defaults);
        let resolved_model = self
            .model_name
            .unwrap_or_else(|| crate::providers::selection::default_model_for_unset().to_owned());
        let resolved_temp = self.temperature.unwrap_or(DEFAULT_AGENT_TEMPERATURE);
        let resolved_id_cfg = self.identity_config.unwrap_or_default();
        let initial_history = Vec::new();

        let assembled = Agent {
            provider,
            embedded_binding,
            runtime_generation: runtime.map(|(generation, _)| generation),
            cleanup_state: embedded_turn::CleanupState::default(),
            security: policy,
            mcp_tool: self.mcp_tool,
            tools: registered_tools,
            #[cfg(test)] // bind-test-execution
            tool_execution,
            #[cfg(test)] // mint-test-session
            session_key: format!("agent:{}", uuid::Uuid::now_v7()),
            memory,
            observer,
            hooks,
            prompt_builder,
            tool_dispatcher: dispatcher,
            selected_memory_formatter: self.selected_memory_formatter,
            memory_loader: self.memory_loader.map(Arc::from),
            _config: self.config.unwrap_or_default(),
            model_name: resolved_model,
            temperature: resolved_temp,
            workspace_dir,
            identity_config: resolved_id_cfg,
            history: initial_history,
            #[cfg(feature = "llm-router")]
            router: self.router.map(Arc::new),
        };
        Ok(assembled)
    }
}

impl shell::EmbeddedAgent {
    /// Start configuring a new embedded [`Agent`] via [`AgentBuilder`].
    #[must_use]
    pub fn builder() -> shell::EmbeddedAgentBuilder {
        shell::EmbeddedAgentBuilder::default()
    }

    /// Borrow the in-memory conversation transcript accumulated across turns.
    #[must_use]
    pub const fn history(&'_ self) -> &'_ [ConversationMessage] {
        self.history.as_slice()
    }

    /// Drop all accumulated transcript entries so the next turn re-initializes the system prompt.
    pub fn clear_history(&'_ mut self) {
        self.history.clear(); // reset transcript
    }

    #[cfg(test)] // test-execution-envelope
    fn tool_execution_context(&'_ self, model: &'_ str) -> crate::tools::ToolExecutionContext {
        let workspace_id = self.runtime_generation.as_ref().map_or_else(
            || self.security.effective_workspace_id().into_owned(),
            |generation| generation.effective.workspace_id().into_owned(),
        );
        let envelope = crate::runtime::envelope::RuntimeEnvelope::chat_terminal(
            workspace_id,
            self.session_key.clone(),
            crate::memory::MemoryVisibility::Workspace,
        )
        .with_sender("agent")
        .with_channel("agent");
        crate::tools::ToolExecutionContext::new(envelope, "private")
            .with_chat_id("agent:local")
            .with_schema_dialect(self.provider.tool_schema_dialect_for(model))
    }

    /// Execute one parsed tool call through [`crate::tools::ToolExecutionService`] (test harness).
    #[cfg(test)] // test-tool-runner
    async fn execute_tool_call(
        &'_ self,
        invocation: &'_ ParsedToolCall,
        compiled_tools: &'_ crate::agent::turn_context::CompiledToolContext,
        model: &'_ str,
    ) -> OutcomeRecord {
        let begun_at = Instant::now();
        let target_name = invocation.name.as_str();
        let corr_id = invocation.tool_call_id.clone();

        self.hooks
            .emit(
                HookEvent::ToolCallStart,
                serde_json::json!({
                    "tool": target_name,
                    "arguments": invocation.arguments,
                }),
            )
            .await;

        if !self.tools.iter().any(|tool| tool.supports_name(target_name)) {
            let available_names: Vec<&str> = self.tools.iter().map(|tool| tool.name()).collect();
            let suggestion = crate::tools::error_hints::suggest_tool_name(target_name, &available_names);
            let hint = suggestion
                .map(|suggested| format!(" Did you mean '{suggested}'?"))
                .unwrap_or_default();
            let message = format!(
                "Error: unknown tool '{target_name}'.{hint}\nAvailable tools: {}",
                available_names.join(", ")
            );
            self.hooks.emit(HookEvent::Error, payload_error("tool", &message)).await;
            return OutcomeRecord {
                name: String::from(target_name),
                output: message,
                success: false,
                tool_call_id: corr_id,
            };
        }

        if !compiled_tools.allows(target_name) {
            return OutcomeRecord {
                name: String::from(target_name),
                output: format!("Error: tool '{target_name}' was not exposed for this turn and was not executed"),
                success: false,
                tool_call_id: corr_id,
            };
        }

        let command = crate::tools::ToolExecutionCommand::new(String::from(target_name), invocation.arguments.clone());
        let outcome = self
            .tool_execution
            .execute(command, self.tool_execution_context(model), Option::None)
            .await;
        let ok = outcome.succeeded();
        let rendered_output = match outcome.result {
            Some(result) if result.success => result.output,
            Some(result) => {
                let error_text = result.error.unwrap_or(result.output);
                let hint = crate::tools::error_hints::recovery_hint(target_name, &error_text);
                if hint.is_empty() {
                    format!("Error: {error_text}")
                } else {
                    format!("Error: {error_text}\n{hint}")
                }
            }
            Option::None => {
                let hint = crate::tools::error_hints::recovery_hint(
                    target_name,
                    outcome.error.as_deref().unwrap_or(&outcome.model_content),
                );
                if hint.is_empty() {
                    outcome.model_content
                } else {
                    format!("{}\n{hint}", outcome.model_content)
                }
            }
        };

        let elapsed_dur = begun_at.elapsed();
        if ok {
            self.hooks
                .emit(
                    HookEvent::ToolCall,
                    serde_json::json!({
                        "tool": target_name,
                        "duration_ms": elapsed_dur.as_millis(),
                        "success": true,
                        "error": serde_json::Value::Null,
                        "output": rendered_output,
                    }),
                )
                .await;
        } else {
            self.hooks
                .emit(HookEvent::Error, payload_error("tool", &rendered_output))
                .await;
        }
        let obs_event = ObserverEvent::ToolCall {
            tool: String::from(target_name),
            duration: elapsed_dur,
            success: ok,
        };
        self.observer.record_event(&obs_event);

        OutcomeRecord {
            name: String::from(target_name),
            output: rendered_output,
            success: ok,
            tool_call_id: corr_id,
        }
    }

    /// Execute one conversational turn on this embedded agent shell.
    pub fn turn(&mut self, user_message: &str) -> impl std::future::Future<Output = Result<String>> {
        embedded_turn::run(self, user_message)
    }

    /// Alias for [`Self::turn`] executing a single user message.
    pub fn run_single(&mut self, message: &str) -> impl std::future::Future<Output = Result<String>> {
        self.turn(message)
    }
}

#[cfg(test)] // test-route-decision
fn turn_route_decision(effective_model: &'_ str, turn_id: &'_ str) -> crate::llm::route_decision::RouteDecision {
    let target = crate::providers::redact_endpoint_userinfo(effective_model);
    let (provider, model) = target.split_once('/').unwrap_or(("default", &*target));
    crate::llm::route_decision::RouteDecision::single_candidate_for_context(
        provider,
        model,
        "owner:agent",
        format!("agent:{turn_id}"),
        Option::None,
        Option::None,
        "agent.turn",
        0,
        true,
        false,
    )
}

#[cfg(test)] // embedded-agent-unit-tests
mod tests; // shell-tests

#[cfg(all(test, feature = "llm-router"))]
mod retired_escalation_tests; // router-escalation-tests

#[cfg(test)] // native-decision-fixture-support
pub(crate) mod native_decision_fixture;

#[cfg(all(test, unix))]
#[path = "agent/cleanup_diagnostic_tests.rs"]
mod cleanup_diagnostic_tests; // cleanup-diag-tests
