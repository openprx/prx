use super::{Deserialize, JsonSchema, Serialize, default_true};

// ── Runtime ──────────────────────────────────────────────────────

/// Runtime adapter configuration (`[runtime]` section).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RuntimeConfig {
    /// Runtime kind (`native` | `docker`).
    #[serde(default = "default_runtime_kind")]
    pub kind: String,

    /// Optional absolute existing working directory for shell, native files and git.
    /// Restart-only; does not change the security workspace or memory ACL root.
    #[serde(default)]
    pub workdir: Option<std::path::PathBuf>,

    /// Optional explicit project identity override (`proj-...` or `[A-Za-z0-9._:-]`).
    /// When unset, PRX resolves `project_id` automatically from `.git` common-dir
    /// or `.prx-project-id` / `<workspace_dir>/state/projects.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,

    /// Extra parent environment names inherited by the generic `shell` tool.
    /// Empty by default. Exact uppercase ASCII names only; no wildcards.
    /// This grants the shell access to their values and takes effect on restart.
    #[serde(default)]
    pub shell_env_allowlist: Vec<String>,

    /// Optional delegated Linux cgroup v2 root for managed native skill scripts.
    /// A configured but unavailable root refuses execution; macOS is unsupported.
    #[serde(default)]
    pub managed_cgroup_root: Option<std::path::PathBuf>,

    /// Docker runtime settings (used when `kind = "docker"`).
    #[serde(default)]
    pub docker: DockerRuntimeConfig,

    /// Global reasoning override for providers that expose explicit controls.
    /// - `None`: provider default behavior
    /// - `Some(true)`: request reasoning/thinking when supported
    /// - `Some(false)`: disable reasoning/thinking when supported
    #[serde(default)]
    pub reasoning_enabled: Option<bool>,

    /// Codex stream idle timeout in seconds
    #[serde(default)]
    pub codex_stream_idle_timeout_secs: Option<u64>,

    /// Codex reasoning effort
    #[serde(default)]
    pub codex_reasoning_effort: Option<String>,

    /// Hard cap on the tokio blocking-thread pool.
    ///
    /// PRX places no ceiling on concurrent turns, sub-agents or sessions, which
    /// makes this pool the last implicit concurrency gate in the process — and
    /// it fails by deadlock, not by rejection: once every slot is held, further
    /// blocking work queues forever with no timeout. Tokio's built-in default
    /// is a hardware-agnostic 512; leaving this unset instead derives the cap
    /// from `available_parallelism()` (cgroup-aware) with a 2048 floor. Raise
    /// it when `[runtime] blocking pool is saturated` warnings appear.
    ///
    /// Read during process bootstrap, before the runtime exists, so it takes
    /// effect only on restart — config hot-reload cannot resize a live pool.
    #[serde(default)]
    pub max_blocking_threads: Option<usize>,

    /// Seconds after which a still-running work item is reported in the log.
    ///
    /// **Notification only — nothing is ever terminated because of it.** PRX
    /// treats long tasks as normal business: a research run or a build can
    /// legitimately take hours, and ending one on a timer is a worse outcome
    /// than letting it finish. This threshold exists so that a task which is
    /// genuinely wedged becomes *visible*, leaving the decision to an operator
    /// (`prx tasks list` / `prx tasks kill`).
    ///
    /// Leave unset for the 900s default; set `0` to silence the warning
    /// entirely. Enabled values must be at least 10 seconds, below which the
    /// sweeper would warn about ordinary tool calls.
    #[serde(default)]
    pub long_task_warn_secs: Option<u64>,

    /// Seconds an agent turn may produce **no observable progress at all**
    /// before it is judged hung and terminated. A tool call that is still
    /// executing always counts as progress, however long it runs.
    ///
    /// **This is not a turn timeout.** The window is reset by every sign of
    /// life — a provider stream chunk, a tool call starting or finishing,
    /// history compaction, output written to a channel — so a turn that keeps
    /// working runs for as long as it needs to, however long that is. Only
    /// total silence for the whole window counts, which is a stall rather than
    /// a slow task.
    ///
    /// Contrast [`RuntimeConfig::long_task_warn_secs`], which measures elapsed
    /// run time, is *not* refreshed by progress, and never terminates anything.
    /// The two must not be conflated or merged: one reports that work is long,
    /// this one recovers from work that is wedged.
    ///
    /// Unset by default, which disables hang detection; `0` disables it too.
    /// Enabled values must be at least 30 seconds.
    #[serde(default)]
    pub idle_hang_secs: Option<u64>,
}

/// Docker runtime configuration (`[runtime.docker]` section).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DockerRuntimeConfig {
    /// Runtime image used to execute shell commands.
    #[serde(default = "default_docker_image")]
    pub image: String,

    /// Docker network mode (`none`, `bridge`, etc.).
    #[serde(default = "default_docker_network")]
    pub network: String,

    /// Optional memory limit in MB (`None` = no explicit limit).
    #[serde(default = "default_docker_memory_limit_mb")]
    pub memory_limit_mb: Option<u64>,

    /// Optional CPU limit (`None` = no explicit limit).
    #[serde(default = "default_docker_cpu_limit")]
    pub cpu_limit: Option<f64>,

    /// Mount root filesystem as read-only.
    #[serde(default = "default_true")]
    pub read_only_rootfs: bool,

    /// Mount configured workspace into `/workspace`.
    #[serde(default = "default_true")]
    pub mount_workspace: bool,

    /// Optional workspace root allowlist for Docker mount validation.
    #[serde(default)]
    pub allowed_workspace_roots: Vec<String>,
}

pub(super) fn default_runtime_kind() -> String {
    "native".into()
}

pub(super) fn default_docker_image() -> String {
    "alpine:3.20".into()
}

pub(super) fn default_docker_network() -> String {
    "none".into()
}

pub(super) const fn default_docker_memory_limit_mb() -> Option<u64> {
    Some(512)
}

pub(super) const fn default_docker_cpu_limit() -> Option<f64> {
    Some(1.0)
}

impl Default for DockerRuntimeConfig {
    fn default() -> Self {
        Self {
            image: default_docker_image(),
            network: default_docker_network(),
            memory_limit_mb: default_docker_memory_limit_mb(),
            cpu_limit: default_docker_cpu_limit(),
            read_only_rootfs: true,
            mount_workspace: true,
            allowed_workspace_roots: Vec::new(),
        }
    }
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            kind: default_runtime_kind(),
            workdir: None,
            project_id: None,
            shell_env_allowlist: Vec::new(),
            managed_cgroup_root: None,
            docker: DockerRuntimeConfig::default(),
            reasoning_enabled: None,
            codex_stream_idle_timeout_secs: None,
            codex_reasoning_effort: None,
            max_blocking_threads: None,
            long_task_warn_secs: None,
            idle_hang_secs: None,
        }
    }
}

/// Invalid configured or CLI native working directory.
#[derive(Debug, thiserror::Error)]
pub enum WorkdirError {
    #[error("runtime.workdir must be absolute")]
    Relative,
    #[error("invalid runtime.workdir: {0}")]
    Canonicalize(#[source] std::io::Error),
    #[error("runtime.workdir must be an existing directory")]
    NotDirectory,
}

impl RuntimeConfig {
    pub fn validate_workdir(path: &std::path::Path) -> Result<std::path::PathBuf, WorkdirError> {
        if !path.is_absolute() {
            return Err(WorkdirError::Relative);
        }
        let canonical = path.canonicalize().map_err(WorkdirError::Canonicalize)?;
        if !canonical.is_dir() {
            return Err(WorkdirError::NotDirectory);
        }
        Ok(canonical)
    }

    pub(crate) fn validate_shell_env_allowlist(names: &[String]) -> anyhow::Result<()> {
        for name in names {
            let valid_first = name.bytes().next().is_some_and(|b| b.is_ascii_uppercase() || b == b'_');
            if !valid_first
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            {
                anyhow::bail!(
                    "runtime.shell_env_allowlist requires exact uppercase ASCII variable names (no wildcards or values)"
                );
            }
        }
        Ok(())
    }
}

// ── Reliability / supervision ────────────────────────────────────

/// Reliability and supervision configuration (`[reliability]` section).
///
/// Controls provider retries, fallback chains, API key rotation, and channel restart backoff.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct ReliabilityConfig {
    /// Retries per provider before failing over.
    #[serde(default = "default_provider_retries")]
    pub provider_retries: u32,
    /// Base backoff (ms) for provider retry delay.
    #[serde(default = "default_provider_backoff_ms")]
    pub provider_backoff_ms: u64,
    /// Fallback provider chain (e.g. `["anthropic", "openai"]`).
    #[serde(default)]
    pub fallback_providers: Vec<String>,
    /// Operator acknowledgement that no provider failover is configured.
    /// This suppresses doctor noise only; it does not add a fallback.
    #[serde(default)]
    pub acknowledge_single_provider_risk: bool,
    /// Additional API keys for round-robin rotation on rate-limit (429) errors.
    /// The primary `api_key` is always tried first; these are extras.
    #[serde(default)]
    pub api_keys: Vec<String>,
    /// Per-model fallback chains. When a model fails, try these alternatives in order.
    /// Example: `{ "claude-opus-4-20250514" = ["claude-sonnet-4-20250514", "gpt-4o"] }`
    #[serde(default)]
    pub model_fallbacks: std::collections::HashMap<String, Vec<String>>,
    /// Per-provider consecutive failure protection.
    #[serde(default)]
    pub circuit_breaker: ReliabilityCircuitBreakerConfig,
    /// Initial backoff for channel/daemon restarts.
    #[serde(default = "default_channel_backoff_secs")]
    pub channel_initial_backoff_secs: u64,
    /// Max backoff for channel/daemon restarts.
    #[serde(default = "default_channel_backoff_max_secs")]
    pub channel_max_backoff_secs: u64,
    /// Scheduler polling cadence in seconds.
    #[serde(default = "default_scheduler_poll_secs")]
    pub scheduler_poll_secs: u64,
    /// Max retries for cron shell attempts and Agent startup before decision admission.
    /// Admitted Agent turns are not replanned automatically; provider request retries
    /// remain controlled by `provider_retries`.
    #[serde(default = "default_scheduler_retries")]
    pub scheduler_retries: u32,
    /// Seconds of provider silence after which a call is ended and retried as a
    /// timeout: a streamed call without response headers, counted from its start;
    /// an SSE body without a keep-alive cadence, counted from its last byte; a
    /// buffered call without an answer, counted from its start. An SSE body that
    /// has sent two keep-alives may stay silent four times its longest pause if
    /// that is longer. Ollama calls, Bedrock and Ollama bodies and rate-limit waits
    /// are never measured. `0` turns it off; otherwise at least 30.
    #[serde(default = "default_provider_stall_secs")]
    pub provider_stall_secs: u64,
    /// Read timeout in seconds for provider clients: the wait for headers and
    /// for each body read. Unset or `0` (the default) sets none.
    #[serde(default)]
    pub provider_read_timeout_secs: Option<u64>,
    /// Silence in seconds after which the operator is told PRX is still
    /// waiting for a provider, repeated at doubling intervals. It ends
    /// nothing. `0` turns it off.
    #[serde(default = "default_provider_silence_notice_secs")]
    pub provider_silence_notice_secs: u64,
    /// Most seconds one provider request may spend waiting out rate limits,
    /// overloads and open circuits, over all its retries and passes; at the
    /// limit the request fails, so a turn always ends by itself. 600 by
    /// default; `0` sets no limit: PRX then waits until the provider answers
    /// or the turn is cancelled.
    #[serde(default = "default_provider_wait_max_secs")]
    pub provider_wait_max_secs: u64,
}

/// Default of `reliability.provider_stall_secs`.
pub const DEFAULT_PROVIDER_STALL_SECS: u64 = 120;

/// Default of `reliability.provider_wait_max_secs`.
pub const DEFAULT_PROVIDER_WAIT_MAX_SECS: u64 = 600;

pub(super) const fn default_provider_wait_max_secs() -> u64 {
    DEFAULT_PROVIDER_WAIT_MAX_SECS
}

/// Smallest `reliability.provider_stall_secs` other than `0`.
pub const MIN_PROVIDER_STALL_SECS: u64 = 30;

/// Default of `reliability.provider_silence_notice_secs`.
pub const DEFAULT_PROVIDER_SILENCE_NOTICE_SECS: u64 = 60;

pub(super) const fn default_provider_stall_secs() -> u64 {
    DEFAULT_PROVIDER_STALL_SECS
}

pub(super) const fn default_provider_silence_notice_secs() -> u64 {
    DEFAULT_PROVIDER_SILENCE_NOTICE_SECS
}

pub(super) const fn default_provider_retries() -> u32 {
    2
}

pub(super) const fn default_provider_backoff_ms() -> u64 {
    500
}

pub(super) const fn default_channel_backoff_secs() -> u64 {
    2
}

pub(super) const fn default_channel_backoff_max_secs() -> u64 {
    60
}

/// Ceiling on the gateway component's restart backoff. The gateway is an
/// always-available capability, so it never inherits the channel maximum.
pub const GATEWAY_RESTART_MAX_BACKOFF_SECS: u64 = 5;

pub(super) const fn default_scheduler_poll_secs() -> u64 {
    15
}

pub(super) const fn default_scheduler_retries() -> u32 {
    2
}

impl Default for ReliabilityConfig {
    fn default() -> Self {
        Self {
            provider_retries: default_provider_retries(),
            provider_backoff_ms: default_provider_backoff_ms(),
            fallback_providers: Vec::new(),
            acknowledge_single_provider_risk: false,
            api_keys: Vec::new(),
            model_fallbacks: std::collections::HashMap::new(),
            circuit_breaker: ReliabilityCircuitBreakerConfig::default(),
            channel_initial_backoff_secs: default_channel_backoff_secs(),
            channel_max_backoff_secs: default_channel_backoff_max_secs(),
            scheduler_poll_secs: default_scheduler_poll_secs(),
            scheduler_retries: default_scheduler_retries(),
            provider_stall_secs: default_provider_stall_secs(),
            provider_read_timeout_secs: None,
            provider_silence_notice_secs: default_provider_silence_notice_secs(),
            provider_wait_max_secs: default_provider_wait_max_secs(),
        }
    }
}

impl ReliabilityConfig {
    /// Reject a provider stall limit too short to tell a stall from a pause.
    pub fn validate_liveness(&self) -> anyhow::Result<()> {
        if self.provider_stall_secs != 0 && self.provider_stall_secs < MIN_PROVIDER_STALL_SECS {
            anyhow::bail!(
                "reliability.provider_stall_secs must be 0 (off) or at least {MIN_PROVIDER_STALL_SECS}; fix the key or delete it to restore the default"
            );
        }
        Ok(())
    }
}

/// Process-local provider circuit policy (`[reliability.circuit_breaker]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ReliabilityCircuitBreakerConfig {
    /// Enable protection for factory-built provider chains.
    pub enabled: bool,
    /// Consecutive transient failures that open a circuit (at least 1).
    pub failure_threshold: u32,
    /// Initial open window in seconds (at least 1).
    pub open_secs: u64,
    /// Maximum doubled window, between open_secs and 3600 seconds.
    pub max_open_secs: u64,
}

impl Default for ReliabilityCircuitBreakerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            failure_threshold: 5,
            open_secs: 30,
            max_open_secs: 300,
        }
    }
}

impl ReliabilityCircuitBreakerConfig {
    /// Reject unsafe timings even when the breaker is disabled.
    pub fn validate(&self) -> anyhow::Result<()> {
        for (key, valid, requirement) in [
            ("failure_threshold", self.failure_threshold >= 1, "must be at least 1"),
            ("open_secs", self.open_secs >= 1, "must be at least 1"),
            (
                "max_open_secs",
                self.max_open_secs >= self.open_secs && self.max_open_secs <= 3600,
                "must be at least open_secs and at most 3600",
            ),
        ] {
            if !valid {
                anyhow::bail!(
                    "reliability.circuit_breaker.{key} {requirement}; fix the key or delete [reliability.circuit_breaker] to restore defaults"
                );
            }
        }
        Ok(())
    }
}

// ── Scheduler ────────────────────────────────────────────────────

/// Scheduler configuration for periodic task execution (`[scheduler]` section).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SchedulerConfig {
    /// Maximum number of persisted scheduled tasks.
    #[serde(default = "default_scheduler_max_tasks")]
    pub max_tasks: usize,
    /// Execution claim lease. Active jobs renew this lease every one third of
    /// the interval; expired claims may be recovered by another scheduler.
    #[serde(default = "default_scheduler_claim_lease_secs")]
    pub claim_lease_secs: u64,
}

pub(super) const fn default_scheduler_max_tasks() -> usize {
    64
}

pub(super) const fn default_scheduler_claim_lease_secs() -> u64 {
    90
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            max_tasks: default_scheduler_max_tasks(),
            claim_lease_secs: default_scheduler_claim_lease_secs(),
        }
    }
}

#[cfg(test)]
mod workdir_tests {
    use super::*;

    #[test]
    #[serial_test::serial]
    fn workdir_validation_and_restart_contract() {
        let root = tempfile::tempdir().expect("test: root");
        let mut config = crate::config::Config::default();
        for path in [std::path::PathBuf::from("relative"), root.path().join("missing")] {
            config.runtime.workdir = Some(path);
            assert!(config.validate().is_err(), "test: invalid working root rejected");
        }
        let file = root.path().join("file");
        std::fs::write(&file, b"file").expect("test: file");
        assert!(
            RuntimeConfig::validate_workdir(&file).is_err(),
            "test: file is not directory"
        );
        config.runtime.workdir = Some(root.path().into());
        config.validate().expect("test: valid root");
        let manager = crate::config::ConfigGenerationManager::new(crate::config::Config::default());
        let report = manager
            .apply_runtime_config(config, crate::config::ConfigReloadTrigger::Test)
            .expect("test: reload");
        assert!(
            report.restart_required.iter().any(|field| field == "runtime"),
            "test: workdir is restart-only"
        );
        assert!(
            manager.pin().effective.runtime.workdir.is_none(),
            "test: running root stays pinned"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn configured_symlink_root_uses_canonical_forbidden_policy() {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            let home = tempfile::tempdir().expect("test: fixture");
            let workspace = home.path().join("workspace");
            let forbidden = home.path().join("forbidden");
            std::fs::create_dir(&workspace).expect("test: workspace");
            std::fs::create_dir(&forbidden).expect("test: forbidden directory");
            std::fs::write(forbidden.join("target"), "private").expect("test: private target");
            let alias = home.path().join("allowed-looking");
            std::os::unix::fs::symlink(&forbidden, &alias).expect("test: root alias");
            let config_path = home.path().join("config.toml");
            let mut config = crate::config::Config::default();
            config.secrets.encrypt = false;
            config.runtime.workdir = Some(alias.clone());
            config.autonomy.workspace_only = false;
            config.autonomy.forbidden_paths = vec![
                forbidden
                    .canonicalize()
                    .expect("test: forbidden root")
                    .to_string_lossy()
                    .into_owned(),
            ];
            std::fs::write(&config_path, toml::to_string(&config).expect("test: stored config"))
                .expect("test: config file");
            let loaded = crate::config::Config::load_from_path(&config_path, workspace).expect("test: load config");
            assert_eq!(
                loaded.runtime.workdir.as_deref(),
                Some(forbidden.canonicalize().expect("test: canonical root").as_path()),
                "test: effective config must store the canonical root"
            );
            let security = crate::runtime::bootstrap::build_security_policy(&loaded);
            let tool = crate::tools::file_read::FileReadTool::new(security, false).with_workdir(loaded.runtime.workdir);
            use crate::tools::Tool as _;
            for level in [
                crate::security::AutonomyLevel::Supervised,
                crate::security::AutonomyLevel::ReadOnly,
            ] {
                let result =
                    crate::tools::effective_autonomy::scope(level, tool.execute(serde_json::json!({"path":"target"})))
                        .await
                        .expect("test: read result");
                assert_eq!(
                    result.error.as_deref(),
                    Some("Path not allowed: target is a forbidden path"),
                    "test: the forbidden real root must be refused: {result:?}"
                );
            }
            std::fs::remove_file(&alias).expect("test: remove alias");
            let error = crate::config::Config::load_from_path(&config_path, home.path().join("workspace"))
                .expect_err("test: missing config root");
            assert!(
                matches!(
                    error.downcast_ref::<WorkdirError>(),
                    Some(WorkdirError::Canonicalize(_))
                ),
                "test: canonicalization failure retains its typed error: {error}"
            );
        })
        .await
        .expect("test: config root deadline");
    }

    #[test]
    fn docker_workdir_must_pass_mount_allowlist_at_startup() {
        let root = tempfile::tempdir().expect("test: root");
        let allowed = tempfile::tempdir().expect("test: allowed root");
        let mut config = crate::config::Config::default();
        config.runtime.kind = "docker".into();
        config.runtime.workdir = Some(root.path().into());
        config.runtime.docker.allowed_workspace_roots = vec![allowed.path().to_string_lossy().into_owned()];
        assert!(config.validate().is_err(), "test: docker root refused before execution");
        config.runtime.workdir = Some(allowed.path().into());
        config.validate().expect("test: allowed docker root");
    }
}
