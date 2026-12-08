use anyhow::bail;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const TOOL_EXECUTION_CANCELLED: &str = "Tool execution cancelled";

/// Result of a tool execution
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub success: bool,
    pub output: String,
    pub error: Option<String>,
}

#[must_use]
pub fn is_tool_cancelled_result(result: &ToolResult) -> bool {
    !result.success && result.error.as_deref() == Some(TOOL_EXECUTION_CANCELLED)
}

/// Process facts observed by an execution backend, independent of display text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProcessTermination {
    Exited,
    Cancelled,
    TimedOut,
    NotStarted,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessExecutionDetails {
    pub termination: ProcessTermination,
    pub started: bool,
    pub output_complete: bool,
    pub diagnostic: Option<String>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

impl ProcessExecutionDetails {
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

/// Compatibility envelope: existing tools keep their result contract while
/// process tools can supply facts without encoding metadata inside output.
pub struct ToolInvocationResult {
    pub result: ToolResult,
    pub process: Option<Box<ProcessExecutionDetails>>,
}

impl From<ToolResult> for ToolInvocationResult {
    fn from(result: ToolResult) -> Self {
        Self { result, process: None }
    }
}

/// Description of a tool for the LLM
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// Tool activation tier — controls when the tool is included in the LLM context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

/// Semantic categories for intent-based tool activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    /// Stable model-facing code used by capability discovery metadata.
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

/// Core tool trait — implement for any capability
#[async_trait]
pub trait Tool: Send + Sync {
    /// Tool name (used in LLM function calling)
    fn name(&self) -> &str;

    /// Human-readable description
    fn description(&self) -> &str;

    /// JSON schema for parameters
    fn parameters_schema(&self) -> serde_json::Value;

    /// Full private contract for a built-in whose published schema is flat.
    /// None uses the published schema unchanged, including dynamic aliases.
    fn execution_parameters_schema(&self) -> Option<Arc<serde_json::Value>> {
        None
    }

    /// Rewrite the raw arguments before the contract check; the default leaves them unchanged.
    fn normalize_arguments(&self, _arguments: &mut serde_json::Value) {}

    /// Execute the tool with given arguments
    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult>;

    /// Only audited native file tools opt in to source-bound private storage.
    fn supports_owner_filesystem(&self) -> bool {
        false
    }

    /// The live hook manager this tool controls, so sub-agents without their
    /// own runtime can share their parent's (see `tools::child_hooks`).
    fn live_hook_manager(&self) -> Option<std::sync::Arc<crate::hooks::HookManager>> {
        None
    }

    /// Whether this tool can be reconstructed and executed inside a process
    /// worker. Tools backed by the interactive parent's event loop opt out.
    fn process_worker_compatible(&self) -> bool {
        true
    }

    /// Resolve an exact approval operation using read-only runtime state.
    /// This must not execute, send, reserve, create files, or grant authority.
    /// Unsupported operations return None and cannot obtain a scoped grant.
    async fn resolve_approval_operation(
        &self,
        _args: &serde_json::Value,
    ) -> anyhow::Result<Option<(String, crate::acl::approval_grant::RiskLevel)>> {
        Ok(None)
    }

    /// Read-only path precheck that the execution service runs below Full
    /// before any approval prompt or reservation. A tool that implements it
    /// must call the same path policy it applies at execute time, and still
    /// re-checks there: a file can change between precheck and execution.
    /// It must not execute, create files, reserve, or grant authority.
    async fn path_precheck(&self, _args: &serde_json::Value) -> Result<(), crate::security::PathRefusal> {
        Ok(())
    }

    /// Execute the tool with an optional cancellation token.
    ///
    /// The default implementation races the existing `execute` future against
    /// the token. Tools that own subprocesses should override this method so
    /// cancellation terminates the underlying OS work instead of merely dropping
    /// the Rust future.
    async fn execute_with_cancellation(
        &self,
        args: serde_json::Value,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        let Some(cancellation) = cancellation else {
            return self.execute(args).await;
        };
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(TOOL_EXECUTION_CANCELLED.to_string()),
            }),
            result = self.execute(args) => result,
        }
    }

    /// Execute through the same named dispatch while retaining backend facts.
    async fn execute_named_observed(
        &self,
        name: &str,
        args: serde_json::Value,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolInvocationResult> {
        self.execute_named_with_cancellation(name, args, cancellation)
            .await
            .map(Into::into)
    }

    /// Optional pre-turn refresh hook for tools with dynamic capabilities.
    async fn refresh(&self) -> anyhow::Result<()> {
        Ok(())
    }

    /// Whether this tool handles the provided public tool name.
    fn supports_name(&self, name: &str) -> bool {
        self.name() == name
    }

    /// Optional: set the active message recipient for tools that send messages.
    /// Called before each message processing turn.
    async fn set_active_recipient(&self, _recipient: &str) {
        // default: no-op
    }

    /// Optional: set the active channel for tools that send messages.
    /// Called before each message processing turn so tools route replies to the
    /// correct channel (e.g., wacli instead of signal when a wacli message arrives).
    async fn set_active_channel(&self, _channel: Arc<dyn crate::channels::traits::Channel>) {
        // default: no-op
    }

    /// Get the full spec for LLM registration
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().to_string(),
            description: self.description().to_string(),
            parameters: self.parameters_schema(),
        }
    }

    /// Optional multi-spec export for dynamic tools.
    fn specs(&self) -> Vec<ToolSpec> {
        vec![self.spec()]
    }

    /// Resolve a current exact public spec. Dynamic backends may expose more
    /// executable names than fit in the provider-facing `specs()` window.
    fn spec_for_name(&self, name: &str) -> Option<ToolSpec> {
        self.specs().into_iter().find(|spec| spec.name == name)
    }

    /// Full read-only executable inventory, including dynamic aliases that
    /// the provider-facing `specs` window intentionally omits.
    fn catalog_specs(&self) -> Vec<ToolSpec> {
        self.specs()
    }

    /// Borrow a complete immutable executable inventory when the tool can
    /// prove that names, aliases, descriptions and schemas cannot change for
    /// this object's lifetime. The default keeps dynamic tools fully live.
    /// Availability and binding identity are always read separately.
    fn immutable_catalog_specs(&self) -> Option<&[ToolSpec]> {
        None
    }

    /// One coherent live metadata publication. None retains the legacy live path.
    /// Unlike immutable_catalog_specs, a fresh read may return a new publication.
    fn shared_catalog_snapshot(&self) -> Option<super::SharedToolCatalogSnapshot> {
        None
    }

    /// Exact read-only identity of a synthetic Skill or Node dispatch target.
    /// A root that cannot prove the target remains unbound to the catalog.
    fn catalog_binding_snapshot(&self) -> std::collections::BTreeMap<String, [u8; 32]> {
        std::collections::BTreeMap::new()
    }

    /// Tool tier for intelligent context management. Default: Standard.
    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    /// Semantic categories for intent matching. Default: empty (always matched in Standard tier).
    fn categories(&self) -> &'static [ToolCategory] {
        &[]
    }

    /// Evidence-backed runtime availability for the canonical capability catalog.
    fn availability(&self) -> crate::capability::CapabilityAvailability {
        crate::capability::CapabilityAvailability::ready(format!(
            "executable native backend '{}' is registered",
            self.name()
        ))
    }

    /// Read-only cached MCP runtime snapshot, implemented by `McpTool` so
    /// local `/mcp` surfaces can inspect server rows without starting servers.
    fn mcp_runtime_snapshot(&self) -> Option<crate::tools::mcp::McpRuntimeSnapshot> {
        None
    }

    /// Fresh availability projection used by catalog parity. An override
    /// must equal the configured-level or legacy empty-reason result of
    /// `availability()` on the same live state; schema validity is separate.
    fn catalog_availability_is_configured(&self) -> bool {
        let availability = self.availability();
        availability.level >= crate::capability::CapabilityAvailabilityLevel::Configured
            || availability.reason.trim().is_empty()
    }

    /// Execute by public tool name. Default maps to `execute`.
    async fn execute_named(&self, name: &str, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        if !self.supports_name(name) {
            bail!("Tool '{}' does not handle name '{}'", self.name(), name);
        }
        self.execute(args).await
    }

    async fn execute_named_with_cancellation(
        &self,
        name: &str,
        args: serde_json::Value,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        if !self.supports_name(name) {
            bail!("Tool '{}' does not handle name '{}'", self.name(), name);
        }
        if name == self.name() {
            return self.execute_with_cancellation(args, cancellation).await;
        }
        let Some(cancellation) = cancellation else {
            return self.execute_named(name, args).await;
        };
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(TOOL_EXECUTION_CANCELLED.to_string()),
            }),
            result = self.execute_named(name, args) => result,
        }
    }
}

#[allow(clippy::indexing_slicing)]
#[cfg(test)]
mod tests {
    use super::*;

    struct DummyTool;

    struct DeclaredTool;

    #[async_trait]
    impl Tool for DummyTool {
        fn name(&self) -> &str {
            "dummy_tool"
        }

        fn description(&self) -> &str {
            "A deterministic test tool"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "value": { "type": "string" }
                }
            })
        }

        async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
            Ok(ToolResult {
                success: true,
                output: args
                    .get("value")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                error: None,
            })
        }
    }

    #[async_trait]
    impl Tool for DeclaredTool {
        fn name(&self) -> &str {
            "declared"
        }

        fn description(&self) -> &str {
            "Known but unavailable"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }

        async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolResult> {
            Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("declared capabilities are not executable".to_string()),
            })
        }

        fn availability(&self) -> crate::capability::CapabilityAvailability {
            crate::capability::CapabilityAvailability::declared("backend unavailable")
        }
    }

    #[test]
    fn spec_uses_tool_metadata_and_schema() {
        let tool = DummyTool;
        let spec = tool.spec();

        assert_eq!(spec.name, "dummy_tool");
        assert_eq!(spec.description, "A deterministic test tool");
        assert_eq!(spec.parameters["type"], "object");
        assert_eq!(spec.parameters["properties"]["value"]["type"], "string");
    }

    #[tokio::test]
    async fn execute_returns_expected_output() {
        let tool = DummyTool;
        let result = tool
            .execute(serde_json::json!({ "value": "hello-tool" }))
            .await
            .unwrap();

        assert!(result.success);
        assert_eq!(result.output, "hello-tool");
        assert!(result.error.is_none());
    }

    #[test]
    fn tool_result_serialization_roundtrip() {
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
    fn declared_capability_stays_discoverable_but_is_not_provider_visible() {
        let tool = DeclaredTool;
        let catalog = crate::tools::ToolCatalog::from_tools([&tool as &dyn Tool]);
        assert!(catalog.descriptor("declared").is_some());
        assert!(catalog.tool_specs().is_empty());
    }
}
