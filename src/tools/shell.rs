//! Direct host shell execution tool backed by [`ShellProcessAdapter`].

use super::traits::{
    ProcessExecutionDetails, ProcessTermination, TOOL_EXECUTION_CANCELLED, Tool, ToolCategory, ToolInvocationResult,
    ToolResult, ToolTier,
};
use crate::runtime::RuntimeAdapter;
use crate::runtime::shell_process::{
    SHELL_OUTPUT_TRUNCATED_MARKER, ShellProcessAdapter, ShellProcessError, ShellProcessRequest,
};
use async_trait::async_trait as prx_async_trait;
use serde_json::{Map, Value as JsonValue};
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const SHELL_TOOL_NAME: &str = "shell";
const SHELL_TOOL_DESCRIPTION: &str = "Execute a shell command directly in the working directory";
const SHELL_TOOL_CATEGORIES: &[ToolCategory] = &[ToolCategory::FileSystem, ToolCategory::System];

/// Note appended when output collection stops after shell exit because a background job retains stdio pipes.
const BACKGROUND_HELD_OUTPUT_NOTE: &str =
    "[shell exited; output collection stopped because a background job still holds its output; the job keeps running]";

const fn shell_failure_result(error_msg: Option<String>, partial_stdout: String) -> ToolResult {
    ToolResult {
        success: false,
        output: partial_stdout,
        error: error_msg,
    }
}

fn shell_completed_result(succeeded: bool, captured_stdout: String, captured_stderr: String) -> ToolResult {
    let stderr_field = (!captured_stderr.is_empty()).then_some(captured_stderr);
    ToolResult {
        success: succeeded,
        output: captured_stdout,
        error: stderr_field,
    }
}

fn extract_command_argument(arguments: &JsonValue) -> anyhow::Result<&str> {
    arguments
        .get("command")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| anyhow::anyhow!("Missing '{}' parameter", "command"))
}

fn build_shell_parameters_schema() -> JsonValue {
    let mut command_prop = Map::new();
    command_prop.insert("type".to_owned(), JsonValue::String("string".to_owned()));
    command_prop.insert(
        "description".to_owned(),
        JsonValue::String("The shell command to execute".to_owned()),
    );

    let mut properties = Map::new();
    properties.insert("command".to_owned(), JsonValue::Object(command_prop));

    let mut schema = Map::new();
    schema.insert("type".to_owned(), JsonValue::String("object".to_owned()));
    schema.insert("properties".to_owned(), JsonValue::Object(properties));
    schema.insert(
        "required".to_owned(),
        JsonValue::Array(vec![JsonValue::String("command".to_owned())]),
    );
    JsonValue::Object(schema)
}

/// Direct host shell command executor delegating OS process management to [`ShellProcessAdapter`].
///
/// Orchestration gates authorize command execution beforehand; below `Full` autonomy, path
/// arguments are validated against the active turn root before dispatching to the runtime.
pub struct DirectShellTool {
    adapter: ShellProcessAdapter,
    default_root: PathBuf,
    path_policy: Option<Arc<crate::security::SecurityPolicy>>,
}

/// Public alias preserving the canonical `ShellTool` symbol across registries and callers.
pub type ShellTool = DirectShellTool;

impl DirectShellTool {
    #[must_use]
    pub fn new(runtime: Arc<dyn RuntimeAdapter>, workspace_dir: PathBuf) -> Self {
        Self {
            adapter: ShellProcessAdapter::new(runtime).with_environment_allowlist(Vec::new()),
            default_root: workspace_dir,
            path_policy: None,
        }
    }

    #[must_use]
    pub(crate) fn with_path_policy(mut self, policy: Arc<crate::security::SecurityPolicy>) -> Self {
        self.path_policy = Some(policy);
        self
    }

    /// Admit additional exact environment variable names configured by the operator.
    #[must_use]
    pub fn with_env_allowlist(mut self, names: Vec<String>) -> Self {
        self.adapter = self.adapter.with_environment_allowlist(names);
        self
    }

    /// Active call working directory, falling back to the tool's configured default root.
    fn working_dir(&self) -> PathBuf {
        crate::context::call::working_dir().unwrap_or_else(|| self.default_root.clone())
    }

    fn rewrite_truncation_suffix(mut text: String, was_truncated: bool, replacement_suffix: &str) -> String {
        if was_truncated && text.ends_with(SHELL_OUTPUT_TRUNCATED_MARKER) {
            text.truncate(text.len() - SHELL_OUTPUT_TRUNCATED_MARKER.len());
            text.push_str(replacement_suffix);
        }
        text
    }

    fn format_process_error(err: ShellProcessError) -> String {
        match err {
            ShellProcessError::Interrupted { reason, .. } => Self::format_process_error(*reason),
            ShellProcessError::Cancelled => TOOL_EXECUTION_CANCELLED.to_owned(),
            ShellProcessError::Timeout(limit) => format!("Command timed out after {limit:?} and was killed"),
            ShellProcessError::Runtime(cause) => format!("Failed to build runtime command: {cause}"),
            ShellProcessError::Spawn(cause) | ShellProcessError::Wait(cause) | ShellProcessError::Output(cause) => {
                format!("Failed to execute command: {cause}")
            }
        }
    }

    fn collapse_observed_result(mut invocation: ToolInvocationResult) -> ToolResult {
        if let Some(diag) = invocation.process.and_then(|proc_facts| proc_facts.diagnostic) {
            invocation.result.error = Some(diag);
        }
        invocation.result
    }

    async fn execute_inner(
        &self,
        arguments: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolInvocationResult> {
        let cmd_text = extract_command_argument(&arguments)?;
        let active_dir = self.working_dir();
        if super::effective_autonomy::current() != Some(crate::security::AutonomyLevel::Full)
            && let Some(policy) = &self.path_policy
            && let Err(refusal) = policy.validate_command_paths_at(&active_dir, cmd_text)
        {
            return Ok(ToolInvocationResult {
                result: shell_failure_result(Some(refusal.to_string()), String::new()),
                process: None,
            });
        }

        let request = ShellProcessRequest {
            command: cmd_text,
            workspace_dir: &active_dir,
            timeout: None,
            cancellation,
        };

        match self.adapter.execute_observed(request).await {
            Ok(captured) => {
                let mut rendered_stdout = Self::rewrite_truncation_suffix(
                    captured.stdout,
                    captured.stdout_truncated,
                    "\n... [output truncated at 1MB]",
                );
                if captured.output_held_by_background {
                    if !rendered_stdout.is_empty() && !rendered_stdout.ends_with('\n') {
                        rendered_stdout.push('\n');
                    }
                    rendered_stdout.push_str(BACKGROUND_HELD_OUTPUT_NOTE);
                }
                let rendered_stderr = Self::rewrite_truncation_suffix(
                    captured.stderr,
                    captured.stderr_truncated,
                    "\n... [stderr truncated at 1MB]",
                );
                #[cfg(unix)]
                let term_signal = {
                    use std::os::unix::process::ExitStatusExt;
                    captured.status.signal()
                };
                #[cfg(not(unix))]
                let term_signal = None;

                let exited_cleanly = captured.status.success();
                Ok(ToolInvocationResult {
                    process: Some(Box::new(ProcessExecutionDetails {
                        termination: ProcessTermination::Exited,
                        started: true,
                        output_complete: !captured.output_held_by_background,
                        diagnostic: None,
                        exit_code: captured.status.code(),
                        signal: term_signal,
                        stdout_truncated: captured.stdout_truncated,
                        stderr_truncated: captured.stderr_truncated,
                    })),
                    result: shell_completed_result(exited_cleanly, rendered_stdout, rendered_stderr),
                })
            }
            Err(proc_err) => {
                let (root_err, partial_streams) = match proc_err {
                    ShellProcessError::Interrupted { reason, output } => (*reason, Some(output)),
                    unwrapped => (unwrapped, None),
                };
                let termination = match &root_err {
                    ShellProcessError::Cancelled => ProcessTermination::Cancelled,
                    ShellProcessError::Timeout(_) => ProcessTermination::TimedOut,
                    ShellProcessError::Wait(_) | ShellProcessError::Output(_) => ProcessTermination::Failed,
                    _ => ProcessTermination::NotStarted,
                };
                let did_start = partial_streams.is_some()
                    || matches!(root_err, ShellProcessError::Wait(_) | ShellProcessError::Output(_));
                let diagnostic = Self::format_process_error(root_err);
                let partial_out = partial_streams
                    .as_ref()
                    .map(|streams| streams.stdout.clone())
                    .unwrap_or_default();
                let stdout_trunc = partial_streams.as_ref().is_some_and(|streams| streams.stdout_truncated);
                let stderr_trunc = partial_streams.as_ref().is_some_and(|streams| streams.stderr_truncated);
                let out_complete = partial_streams.as_ref().is_some_and(|streams| streams.complete);
                let partial_err = partial_streams
                    .map(|streams| streams.stderr)
                    .filter(|err_text| !err_text.is_empty());

                Ok(ToolInvocationResult {
                    process: Some(Box::new(ProcessExecutionDetails {
                        termination,
                        started: did_start,
                        output_complete: out_complete,
                        diagnostic: Some(diagnostic),
                        exit_code: None,
                        signal: None,
                        stdout_truncated: stdout_trunc,
                        stderr_truncated: stderr_trunc,
                    })),
                    result: shell_failure_result(partial_err, partial_out),
                })
            }
        }
    }
}

#[prx_async_trait]
impl Tool for DirectShellTool {
    async fn execute_named_observed(
        &self,
        name: &str,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolInvocationResult> {
        anyhow::ensure!(name == self.name(), "unsupported shell tool name");
        self.execute_inner(args, cancellation).await
    }

    async fn path_precheck(&self, args: &JsonValue) -> Result<(), crate::security::PathRefusal> {
        let (Some(policy), Some(cmd_text)) = (
            self.path_policy.as_ref(),
            args.get("command").and_then(JsonValue::as_str),
        ) else {
            return Ok(());
        };
        policy.validate_command_paths_at(&self.working_dir(), cmd_text)
    }

    fn name(&'_ self) -> &'_ str {
        SHELL_TOOL_NAME
    }

    fn description(&'_ self) -> &'_ str {
        SHELL_TOOL_DESCRIPTION
    }

    fn parameters_schema(&'_ self) -> JsonValue {
        build_shell_parameters_schema()
    }

    async fn execute(&self, arguments: JsonValue) -> anyhow::Result<ToolResult> {
        self.execute_inner(arguments, None)
            .await
            .map(Self::collapse_observed_result)
    }

    async fn execute_with_cancellation(
        &self,
        args: JsonValue,
        cancellation: Option<CancellationToken>,
    ) -> anyhow::Result<ToolResult> {
        self.execute_inner(args, cancellation)
            .await
            .map(Self::collapse_observed_result)
    }

    fn tier(&'_ self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&'_ self) -> &'static [ToolCategory] {
        SHELL_TOOL_CATEGORIES
    }
}

#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::runtime::NativeRuntime;
    use core::prelude::v1::test as unit_test;
    use serde_json::json;
    use tempfile::TempDir;

    fn build_shell_tool(workspace: &std::path::Path) -> ShellTool {
        ShellTool::new(Arc::new(NativeRuntime::new()), workspace.to_path_buf())
    }

    #[unit_test]
    fn shell_tool_contract() {
        let dir = TempDir::new().expect("test: temp workspace");
        let shell_tool = build_shell_tool(dir.path());
        assert_eq!(shell_tool.name(), SHELL_TOOL_NAME, "tool name must stay 'shell'");
        assert_eq!(shell_tool.tier(), ToolTier::Core, "shell belongs to Core tier");
        assert!(
            shell_tool.categories().contains(&ToolCategory::System),
            "shell must expose System category"
        );
        assert_eq!(
            shell_tool
                .parameters_schema()
                .pointer("/required/0")
                .and_then(JsonValue::as_str),
            Some("command"),
            "command parameter must be required"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn direct_shell_supports_dev_null_variables_substitution_and_background_wait() {
        let dir = TempDir::new().expect("test: temp workspace");
        let payload = json!({
            "command": "printf ignored >/dev/null; value=$(pwd); sleep 0.01 & pid=$!; wait \"$pid\"; printf '%s' \"$value\""
        });
        let shell_tool = build_shell_tool(dir.path());
        let call_res = shell_tool.execute(payload).await;
        let outcome = call_res.expect("test: shell execution succeeds");
        assert!(outcome.success, "{:?}", outcome.error);
        assert_eq!(
            outcome.output.trim(),
            dir.path()
                .canonicalize()
                .expect("test: canonicalize temp dir")
                .to_string_lossy()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn direct_shell_inherits_parent_path() {
        let dir = TempDir::new().expect("test: temp workspace");
        let expected_path = std::env::var("PATH").unwrap_or_default();
        let outcome = build_shell_tool(dir.path())
            .execute(json!({"command": "printf '%s' \"$PATH\""}))
            .await
            .expect("test: read PATH inside shell");
        assert!(outcome.success, "{:?}", outcome.error);
        assert_eq!(outcome.output, expected_path);
    }

    #[unit_test]
    fn direct_shell_filters_parent_environment() {
        const PROBE: &str = "PRX_SHELL_ENV_PROBE";
        if std::env::var_os(PROBE).is_none() {
            let status = std::process::Command::new(std::env::current_exe().expect("test: current exe"))
                .args([
                    "--exact",
                    "tools::shell::tests::direct_shell_filters_parent_environment",
                    "--nocapture",
                ])
                .env(PROBE, "1")
                .env("PRX_SHELL_TEST_TOKEN", "synthetic-secret")
                .env("PRX_SHELL_TEST_ALLOWED", "synthetic-allowed")
                .env("LC_PRX_TEST_TOKEN", "synthetic-locale-secret")
                .env("BASH_ENV", "/nonexistent/prx-shell-startup")
                .env("ENV", "/nonexistent/prx-shell-startup")
                .status()
                .expect("test: execute isolated probe process");
            assert!(status.success(), "isolated environment probe failed");
            return;
        }
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test: tokio runtime")
            .block_on(async {
                let dir = TempDir::new().expect("test: temp workspace");
                let baseline = build_shell_tool(dir.path()).execute(json!({"command":
                    "test -n \"$PATH\" && test -n \"$HOME\" && test -z \"${PRX_SHELL_TEST_TOKEN+x}\" && test -z \"${PRX_SHELL_TEST_ALLOWED+x}\" && test -z \"${PRX_SHELL_ENV_PROBE+x}\" && printf ENV_FILTERED"
                })).await.expect("test: baseline filtered shell");
                assert!(baseline.success, "unlisted host variables reached the shell");
                assert_eq!(baseline.output, "ENV_FILTERED");

                let mut config = crate::config::Config::default();
                config.workspace_dir = dir.path().to_path_buf();
                config.config_path = dir.path().join("config.toml");
                config.runtime.shell_env_allowlist = vec!["PRX_SHELL_TEST_ALLOWED".into()];
                let security = Arc::new(crate::security::SecurityPolicy::from_config(
                    &config.autonomy,
                    dir.path(),
                ));
                let memory = Arc::new(crate::memory::SqliteMemory::new(dir.path()).expect("test: sqlite memory"));
                let tools = crate::tools::all_tools(
                    Arc::new(config.clone()),
                    &security,
                    memory,
                    None,
                    None,
                    &config.browser,
                    &config.http_request,
                    dir.path(),
                    &config.agents,
                    None,
                    &config,
                );
                let shell = tools
                    .iter()
                    .find(|candidate| candidate.name() == "shell")
                    .expect("test: shell registered");
                let overridden = shell.execute(json!({"command":
                    "test \"$PRX_SHELL_TEST_ALLOWED\" = synthetic-allowed && test -z \"${PRX_SHELL_TEST_TOKEN+x}\" && test -z \"${LC_PRX_TEST_TOKEN+x}\" && test -z \"${BASH_ENV+x}\" && test -z \"${ENV+x}\" && printf OVERRIDE_FILTERED"
                })).await.expect("test: allowlist override shell");
                assert!(overridden.success, "override must only admit the named variable");
                assert_eq!(overridden.output, "OVERRIDE_FILTERED");

                let invalid = build_shell_tool(dir.path())
                    .with_env_allowlist(vec!["*".into()])
                    .execute(json!({"command": "printf MUST_NOT_RUN"}))
                    .await
                    .expect("test: invalid wildcard allowlist");
                assert!(!invalid.success);
                assert_eq!(invalid.output, "");
                assert!(
                    invalid
                        .error
                        .expect("test: error present")
                        .contains("shell_env_allowlist")
                );
            });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn direct_shell_can_read_paths_outside_workspace() {
        let dir = TempDir::new().expect("test: temp workspace");
        let check_cmd = json!({"command": "test -r /dev/null && test -r /etc/passwd && printf readable"});
        let shell_tool = build_shell_tool(dir.path());
        let call_res = shell_tool.execute(check_cmd).await;
        let outcome = call_res.expect("test: unrestricted read succeeds");
        assert!(outcome.success, "{:?}", outcome.error);
        assert_eq!(outcome.output, "readable");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn direct_shell_preserves_nonzero_status_and_stderr() {
        let dir = TempDir::new().expect("test: temp workspace");
        let outcome = build_shell_tool(dir.path())
            .execute(json!({"command": "printf failure >&2; exit 7"}))
            .await
            .expect("test: nonzero status handled");
        assert!(!outcome.success);
        assert_eq!(outcome.error.as_deref(), Some("failure"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn direct_shell_honors_pre_cancelled_token() {
        let dir = TempDir::new().expect("test: temp workspace");
        let token = CancellationToken::new();
        token.cancel();
        let outcome = build_shell_tool(dir.path())
            .execute_with_cancellation(json!({"command": "sleep 10"}), Some(token))
            .await
            .expect("test: pre-cancelled shell call");
        assert!(!outcome.success);
        assert_eq!(outcome.error.as_deref(), Some(TOOL_EXECUTION_CANCELLED));
    }
}
