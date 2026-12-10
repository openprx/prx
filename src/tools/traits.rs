//! Core tool execution trait, invocation outcome envelopes, and capability tiering contracts.

use anyhow::bail;
use async_trait::async_trait as prx_async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

type Flag = bool;
type Text = String;

/// Canonical error string attached when a tool call is aborted via its cancellation token.
pub const TOOL_EXECUTION_CANCELLED: &str = "Tool execution cancelled";

/// Structured outcome returned by an executed tool invocation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename = "ToolResult")]
pub struct ToolExecutionOutcome {
    pub success: Flag,
    pub output: Text,
    pub error: Option<Text>,
}

impl ToolExecutionOutcome {
    /// Build a successful outcome with rendered stdout and no error diagnostic.
    #[must_use]
    pub fn succeeded(output: impl Into<Text>) -> Self {
        let success = true;
        let output = output.into();
        let error = None;
        Self { success, output, error }
    }

    /// Build a failed outcome carrying `message` and empty stdout.
    #[must_use]
    pub fn failed(message: impl Into<Text>) -> Self {
        let success = false;
        let output = Text::default();
        let error = Some(message.into());
        Self { success, output, error }
    }

    /// Build a failed outcome carrying [`TOOL_EXECUTION_CANCELLED`].
    #[must_use]
    pub fn cancelled() -> Self {
        Self::failed(TOOL_EXECUTION_CANCELLED)
    }
}

/// Public result alias used across tool implementations and execution adapters.
pub type ToolResult = ToolExecutionOutcome;

/// Returns `true` when `result` represents a cancellation-aborted tool invocation.
#[must_use]
pub fn is_tool_cancelled_result(result: &ToolResult) -> bool {
    !result.success && result.error.as_deref() == Some(TOOL_EXECUTION_CANCELLED)
}

/// Process lifecycle state observed by a subprocess backend, independent of rendered text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessTermination {
    Exited,
    Cancelled,
    TimedOut,
    NotStarted,
    Failed,
}

/// Subprocess execution telemetry captured alongside a [`ToolResult`].
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ProcessExecutionDetails {
    pub termination: ProcessTermination,
    pub started: Flag,
    pub output_complete: Flag,
    pub diagnostic: Option<Text>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout_truncated: Flag,
    pub stderr_truncated: Flag,
}

impl ProcessExecutionDetails {
    #[must_use]
    pub fn summary(&self) -> String {
        match self.termination {
            ProcessTermination::Exited => match (self.exit_code, self.signal) {
                (Some(code), _) => format!("Process exited with code {code}"),
                (_, Some(signal)) => format!("Process terminated by signal {signal}"),
                _ => "Process exited; exit code unavailable".to_string(),
            },
            ProcessTermination::Cancelled => "Process execution cancelled".to_string(),
            ProcessTermination::TimedOut => "Process execution timed out".to_string(),
            ProcessTermination::NotStarted => "Process was not started".to_string(),
            ProcessTermination::Failed => "Process execution failed; completion unverified".to_string(),
        }
    }

    #[must_use]
    pub fn render(&self, result: &ToolResult) -> String {
        let status = self.summary();
        format!(
            "{status}\nProcess started: {}\nOutput complete: {}\nstdout{}:\n{}\n\nstderr{}:\n{}\n{}",
            self.started,
            self.output_complete,
            if self.stdout_truncated { " (truncated)" } else { "" },
            result.output,
            if self.stderr_truncated { " (truncated)" } else { "" },
            result.error.as_deref().unwrap_or_default(),
            self.diagnostic
                .as_ref()
                .map(|message| format!("Diagnostics: {message}"))
                .unwrap_or_default(),
        )
    }
}

/// Envelope pairing a standard [`ToolResult`] with optional subprocess execution telemetry.
pub struct ToolInvocationResult {
    pub result: ToolResult,
    pub process: Option<Box<ProcessExecutionDetails>>,
}

impl From<ToolResult> for ToolInvocationResult {
    fn from(result: ToolResult) -> Self {
        Self { result, process: None }
    }
}

/// Provider-facing tool metadata and JSON Schema declaration exported for model function calling.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename = "ToolSpec")]
pub struct ToolSpecification {
    pub name: Text,
    pub description: Text,
    pub parameters: JsonValue,
}

impl ToolSpecification {
    /// Assemble a provider-facing tool specification from its identifier, summary, and JSON Schema.
    #[must_use]
    pub fn new(name: impl Into<Text>, description: impl Into<Text>, parameters: JsonValue) -> Self {
        let name = name.into();
        let description = description.into();
        Self {
            name,
            description,
            parameters,
        }
    }
}

/// Canonical tool specification alias used by registries, catalogs, and provider adapters.
pub type ToolSpec = ToolSpecification;

/// Context-management activation tier governing when a tool spec enters model turns.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ToolTier {
    /// Always included in every request.
    Core,
    /// Included when user intent matches a category keyword.
    Standard,
    /// Only included when explicitly activated by keyword match.
    Extended,
}

impl Default for ToolTier {
    fn default() -> Self {
        Self::Standard
    }
}

/// Semantic domain tags used for intent-driven tool selection.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum ToolCategory {
    FileSystem,
    Memory,
    WebBrowsing,
    Communication,
    Scheduling,
    Automation,
    DevOps,
    Media,
    System,
}

impl ToolCategory {
    /// Stable model-facing identifier emitted in capability discovery catalogs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FileSystem => "file_system",
            Self::Memory => "memory",
            Self::WebBrowsing => "web_browsing",
            Self::Communication => "communication",
            Self::Scheduling => "scheduling",
            Self::Automation => "automation",
            Self::DevOps => "dev_ops",
            Self::Media => "media",
            Self::System => "system",
        }
    }
}

/// Uniform interface implemented by every agent-callable capability registered in PRX.
#[prx_async_trait]
pub trait Tool: Sync + Send {
    /// Canonical function-call identifier advertised to models and dispatchers.
    fn name(&'_ self) -> &'_ str;

    /// Concise human- and model-facing summary of what the capability performs.
    fn description(&'_ self) -> &'_ str;

    /// JSON Schema object describing accepted input parameters.
    fn parameters_schema(&'_ self) -> JsonValue;

    /// Full private contract for a built-in whose published schema is flat.
    /// `None` uses the published schema unchanged, including dynamic aliases.
    fn execution_parameters_schema(&self) -> Option<Arc<JsonValue>> {
        None
    }

    /// Rewrite raw arguments before contract validation; defaults to a no-op.
    fn normalize_arguments(&self, _arguments: &mut JsonValue) {}

    /// Run the capability against validated JSON input arguments.
    async fn execute(&self, arguments: JsonValue) -> anyhow::Result<ToolResult>;

    /// Only audited native file tools opt in to source-bound private storage.
    fn supports_owner_filesystem(&self) -> bool {
        false
    }

    /// Live hook manager controlled by this tool so sub-agents can share parent hooks.
    fn live_hook_manager(&self) -> Option<Arc<crate::hooks::HookManager>> {
        None
    }

    /// Whether this tool can be reconstructed and executed inside a process worker.
    fn process_worker_compatible(&self) -> bool {
        true
    }

    /// Resolve an exact approval operation using read-only runtime state without side effects.
    async fn resolve_approval_operation(
        &self,
        _args: &JsonValue,
    ) -> anyhow::Result<Option<(String, crate::acl::approval_grant::RiskLevel)>> {
        Ok(None)
    }

    /// Read-only path precheck executed below `Full` autonomy before any prompt or reservation.
    async fn path_precheck(&self, _args: &JsonValue) -> Result<(), crate::security::PathRefusal> {
        Ok(())
    }

    /// Run the capability while racing against an optional cancellation token.
    ///
    /// Subprocess-backed tools override this entry point to terminate underlying OS children
    /// when cancelled rather than merely dropping the Rust future.
    async fn execute_with_cancellation(
        &self,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        let Some(token) = cancellation else {
            return self.execute(args).await;
        };
        tokio::select! {
            biased;
            () = token.cancelled() => Ok(ToolResult::cancelled()),
            outcome = self.execute(args) => outcome,
        }
    }

    /// Dispatch by public name while preserving backend process telemetry.
    async fn execute_named_observed(
        &self,
        name: &str,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolInvocationResult> {
        self.execute_named_with_cancellation(name, args, cancellation)
            .await
            .map(Into::into)
    }

    /// Optional pre-turn refresh hook for capabilities with dynamic inventories.
    async fn refresh(&self) -> anyhow::Result<()> {
        Ok(())
    }

    /// Returns `true` when this instance dispatches the supplied public tool name.
    fn supports_name(&self, candidate: &str) -> bool {
        self.name() == candidate
    }

    /// Optional pre-turn hook updating the active outbound message recipient.
    async fn set_active_recipient(&self, _recipient: &str) {}

    /// Optional pre-turn hook binding the active outbound channel adapter.
    async fn set_active_channel(&self, _channel: Arc<dyn crate::channels::traits::Channel>) {}

    /// Export this tool's single primary [`ToolSpec`] for model registration.
    fn spec(&'_ self) -> ToolSpec {
        ToolSpec::new(self.name(), self.description(), self.parameters_schema())
    }

    /// Multi-spec export for dynamic multi-alias tool backends.
    fn specs(&self) -> Vec<ToolSpec> {
        vec![self.spec()]
    }

    /// Look up the exact public [`ToolSpec`] matching `name`.
    fn spec_for_name(&self, name: &str) -> Option<ToolSpec> {
        self.specs().into_iter().find(|entry| entry.name == name)
    }

    /// Complete read-only executable inventory, including dynamic aliases omitted from `specs()`.
    fn catalog_specs(&self) -> Vec<ToolSpec> {
        self.specs()
    }

    /// Borrow an immutable executable inventory when names and schemas are static for `self`'s lifetime.
    fn immutable_catalog_specs(&self) -> Option<&[ToolSpec]> {
        None
    }

    /// Coherent live metadata snapshot for dynamic backends; `None` uses the uncached live path.
    fn shared_catalog_snapshot(&self) -> Option<super::SharedToolCatalogSnapshot> {
        None
    }

    /// Read-only content hashes of synthetic Skill or Node dispatch targets.
    fn catalog_binding_snapshot(&self) -> BTreeMap<String, [u8; 32]> {
        BTreeMap::new()
    }

    /// Activation tier for context window management (`ToolTier::Standard` by default).
    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    /// Semantic categories used for intent matching (empty slice by default).
    fn categories(&self) -> &'static [ToolCategory] {
        &[]
    }

    /// Runtime availability descriptor surfaced in the canonical capability catalog.
    fn availability(&self) -> crate::capability::CapabilityAvailability {
        crate::capability::CapabilityAvailability::ready(format!(
            "executable native backend '{}' is registered",
            self.name()
        ))
    }

    /// Cached read-only MCP runtime state snapshot when implemented by `McpTool`.
    fn mcp_runtime_snapshot(&self) -> Option<crate::tools::mcp::McpRuntimeSnapshot> {
        None
    }

    /// Fast availability check used by catalog parity assertions.
    fn catalog_availability_is_configured(&self) -> bool {
        let state = self.availability();
        state.level >= crate::capability::CapabilityAvailabilityLevel::Configured || state.reason.trim().is_empty()
    }

    /// Dispatch a call addressed to `name`; defaults to verifying `supports_name` then calling `execute`.
    async fn execute_named(&self, name: &str, args: JsonValue) -> anyhow::Result<ToolResult> {
        if !self.supports_name(name) {
            bail!("Tool '{}' does not handle name '{}'", self.name(), name);
        }
        self.execute(args).await
    }

    /// Dispatch a named call with optional cooperative cancellation.
    async fn execute_named_with_cancellation(
        &self,
        name: &str,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        if !self.supports_name(name) {
            bail!("Tool '{}' does not handle name '{}'", self.name(), name);
        }
        if name == self.name() {
            return self.execute_with_cancellation(args, cancellation).await;
        }
        let Some(token) = cancellation else {
            return self.execute_named(name, args).await;
        };
        tokio::select! {
            biased;
            () = token.cancelled() => Ok(ToolResult::cancelled()),
            outcome = self.execute_named(name, args) => outcome,
        }
    }
}

#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use core::prelude::v1::test as unit_test;

    struct EchoProbeTool;

    struct UnconfiguredProbeTool;

    #[prx_async_trait]
    impl Tool for EchoProbeTool {
        fn name(&'_ self) -> &'_ str {
            "echo_probe"
        }

        fn description(&'_ self) -> &'_ str {
            "Deterministic echo probe for trait contract checks"
        }

        fn parameters_schema(&'_ self) -> JsonValue {
            let mut payload_prop = serde_json::Map::new();
            payload_prop.insert("type".to_owned(), JsonValue::String("string".to_owned()));
            let mut props = serde_json::Map::new();
            props.insert("payload".to_owned(), JsonValue::Object(payload_prop));
            let mut root = serde_json::Map::new();
            root.insert("type".to_owned(), JsonValue::String("object".to_owned()));
            root.insert("properties".to_owned(), JsonValue::Object(props));
            JsonValue::Object(root)
        }

        async fn execute(&self, arguments: JsonValue) -> anyhow::Result<ToolResult> {
            let text = arguments
                .get("payload")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned();
            Ok(ToolResult::succeeded(text))
        }
    }

    #[prx_async_trait]
    impl Tool for UnconfiguredProbeTool {
        fn name(&'_ self) -> &'_ str {
            "declared"
        }

        fn description(&'_ self) -> &'_ str {
            "Catalog-declared capability without an active backend"
        }

        fn parameters_schema(&'_ self) -> JsonValue {
            serde_json::json!({"type": "object", "properties": {}})
        }

        async fn execute(&self, _arguments: JsonValue) -> anyhow::Result<ToolResult> {
            Ok(ToolResult::failed("declared capabilities are not executable"))
        }

        fn availability(&self) -> crate::capability::CapabilityAvailability {
            crate::capability::CapabilityAvailability::declared("backend unavailable")
        }
    }

    #[unit_test]
    fn spec_exports_registered_metadata_and_json_schema() {
        let probe = EchoProbeTool;
        let exported = probe.spec();

        assert_eq!(exported.name, "echo_probe", "spec must carry tool name");
        assert_eq!(
            exported.description, "Deterministic echo probe for trait contract checks",
            "spec must carry tool description"
        );
        assert_eq!(exported.parameters["type"], "object", "root schema must be an object");
        assert_eq!(
            exported.parameters["properties"]["payload"]["type"], "string",
            "payload property must remain string-typed"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn execute_echoes_string_argument() {
        let probe = EchoProbeTool;
        let args = serde_json::json!({ "payload": "prx-echo-check" });
        let call_res = probe.execute(args).await;
        let outcome = call_res.expect("test: echo probe execution succeeds");

        assert!(outcome.success, "echo probe should succeed");
        assert_eq!(outcome.output, "prx-echo-check", "output must match input payload");
        assert!(outcome.error.is_none(), "successful outcome carries no error");
    }

    #[unit_test]
    fn tool_result_json_roundtrip_preserves_failure_diagnostic() {
        let original = ToolResult::failed("synthetic-failure");

        let encoded = serde_json::to_string(&original).expect("test: serialize ToolResult");
        let decoded: ToolResult = serde_json::from_str(&encoded).expect("test: deserialize ToolResult");

        assert!(!decoded.success, "deserialized failure flag must remain false");
        assert_eq!(
            decoded.error.as_deref(),
            Some("synthetic-failure"),
            "deserialized error diagnostic must survive roundtrip"
        );
    }

    #[unit_test]
    fn declared_capability_stays_discoverable_but_is_not_provider_visible() {
        let probe = UnconfiguredProbeTool;
        let catalog = crate::tools::ToolCatalog::from_tools([&probe as &dyn Tool]);
        assert!(
            catalog.descriptor("declared").is_some(),
            "declared capability must remain inspectable in catalog"
        );
        assert!(
            catalog.tool_specs().is_empty(),
            "unconfigured capability must not enter provider-facing specs"
        );
    }
}
