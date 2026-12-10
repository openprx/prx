//! Shared service types, command dispatch, PATH inheritance, and subprocess execution helpers.

use super::{linux, macos, windows};
use crate::config::Config;
use anyhow::{Context, Result, bail};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use tokio::process::Command;

const STANDARD_UNIX_PATH: &str = "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";
const UNSUPPORTED_PLATFORM_MSG: &str = "Service management is supported on macOS and Linux only";

/// Lifecycle posture reported by the host OS service supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    Running,
    Stopped,
    NotInstalled,
    Unknown,
}

/// Structured status summary emitted by `prx service status` and health probes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStatus {
    pub state: ServiceState,
    pub manager: &'static str,
    pub unit: PathBuf,
    pub detail: String,
}

impl ServiceStatus {
    pub(super) const fn as_tag(&self) -> &'static str {
        match self.state {
            ServiceState::Running => "running",
            ServiceState::Stopped => "stopped",
            ServiceState::NotInstalled => "not-installed",
            ServiceState::Unknown => "unknown",
        }
    }

    pub(super) fn write_stdout(&self) {
        println!("Service state: {}", self.as_tag());
        println!("Manager: {}", self.manager);
        println!("Unit: {}", self.unit.display());
        let trimmed = self.detail.trim();
        if !trimmed.is_empty() {
            println!("Detail: {trimmed}");
        }
    }

    pub(super) fn require_active(&self) -> Result<()> {
        if self.state == ServiceState::Running {
            return Ok(());
        }
        bail!("service is {} ({})", self.as_tag(), self.detail.trim())
    }
}

/// Linux init supervisor selection (`auto`, `systemd`, or `openrc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InitSystem {
    /// Probe `/run/systemd/system` then `/run/openrc` at runtime.
    #[default]
    Auto,
    /// User-level systemd unit (`systemctl --user`).
    Systemd,
    /// System-wide OpenRC init script (`/etc/init.d/prx`).
    Openrc,
}

impl FromStr for InitSystem {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "systemd" => Ok(Self::Systemd),
            "openrc" => Ok(Self::Openrc),
            unrecognized => bail!("Unknown init system: '{unrecognized}'. Supported: auto, systemd, openrc"),
        }
    }
}

impl InitSystem {
    /// Resolve `Auto` to a concrete Linux init backend.
    #[cfg(target_os = "linux")]
    pub fn resolve(self) -> Result<Self> {
        match self {
            Self::Auto => linux::probe_active_init(),
            explicit => Ok(explicit),
        }
    }

    /// Non-Linux fallback used by cross-platform CLI parsing and unit tests.
    #[cfg(not(target_os = "linux"))]
    pub const fn resolve(self) -> Result<Self> {
        match self {
            Self::Auto => Ok(Self::Systemd),
            explicit => Ok(explicit),
        }
    }
}

/// Dispatch a `prx service <subcommand>` CLI invocation.
pub async fn handle_command(
    subcommand: &crate::ServiceCommands,
    config: &Config,
    init_system: InitSystem,
) -> Result<()> {
    match subcommand {
        crate::ServiceCommands::Install { user, dry_run, .. } => {
            if *user && cfg!(target_os = "linux") && init_system.resolve()? == InitSystem::Openrc {
                bail!("service_user_unsupported: OpenRC installation requires a system service");
            }
            if *dry_run {
                println!("{}", preview_service_unit(config, init_system)?);
                return Ok(());
            }
            install_service_unit(config, init_system).await
        }
        crate::ServiceCommands::Start => start_service_unit(config, init_system).await,
        crate::ServiceCommands::Stop => stop_service_unit(config, init_system).await,
        crate::ServiceCommands::Restart => restart_service_unit(config, init_system).await,
        crate::ServiceCommands::Status => {
            let status_report = query_status(config, init_system).await?;
            status_report.write_stdout();
            status_report.require_active()
        }
        crate::ServiceCommands::Uninstall => uninstall_service_unit(config, init_system).await,
    }
}

/// Probe the active OS service supervisor for the current PRX daemon unit state.
pub async fn query_status(config: &Config, init_system: InitSystem) -> Result<ServiceStatus> {
    if cfg!(target_os = "macos") {
        return macos::status_launchd().await;
    }
    if cfg!(target_os = "linux") {
        return linux::status_linux_service(config, init_system.resolve()?).await;
    }
    if cfg!(target_os = "windows") {
        return windows::status_windows_task().await;
    }
    bail!("{UNSUPPORTED_PLATFORM_MSG}")
}

fn preview_service_unit(config: &Config, init_system: InitSystem) -> Result<String> {
    if cfg!(target_os = "macos") {
        return macos::preview_launchd(config);
    }
    if cfg!(target_os = "linux") {
        return linux::preview_linux_service(config, init_system.resolve()?);
    }
    if cfg!(target_os = "windows") {
        return windows::preview_windows_task(config);
    }
    bail!("{UNSUPPORTED_PLATFORM_MSG}")
}

async fn install_service_unit(config: &Config, init_system: InitSystem) -> Result<()> {
    if cfg!(target_os = "macos") {
        return macos::install_launchd(config);
    }
    if cfg!(target_os = "linux") {
        return linux::install_linux_service(config, init_system.resolve()?).await;
    }
    if cfg!(target_os = "windows") {
        return windows::install_windows_task(config).await;
    }
    bail!("{UNSUPPORTED_PLATFORM_MSG}")
}

async fn start_service_unit(config: &Config, init_system: InitSystem) -> Result<()> {
    let _ = config;
    if cfg!(target_os = "macos") {
        return macos::start_launchd().await;
    }
    if cfg!(target_os = "linux") {
        return linux::start_linux_service(init_system.resolve()?).await;
    }
    if cfg!(target_os = "windows") {
        return windows::start_windows_task().await;
    }
    bail!("{UNSUPPORTED_PLATFORM_MSG}")
}

async fn stop_service_unit(config: &Config, init_system: InitSystem) -> Result<()> {
    let _ = config;
    if cfg!(target_os = "macos") {
        return macos::stop_launchd().await;
    }
    if cfg!(target_os = "linux") {
        return linux::stop_linux_service(init_system.resolve()?).await;
    }
    if cfg!(target_os = "windows") {
        return windows::stop_windows_task().await;
    }
    bail!("{UNSUPPORTED_PLATFORM_MSG}")
}

async fn restart_service_unit(config: &Config, init_system: InitSystem) -> Result<()> {
    if cfg!(target_os = "macos") {
        stop_service_unit(config, init_system).await?;
        start_service_unit(config, init_system).await?;
        println!("✅ Service restarted");
        return Ok(());
    }
    if cfg!(target_os = "linux") {
        return linux::restart_linux_service(init_system.resolve()?).await;
    }
    if cfg!(target_os = "windows") {
        stop_service_unit(config, init_system).await?;
        start_service_unit(config, init_system).await?;
        println!("✅ Service restarted");
        return Ok(());
    }
    bail!("{UNSUPPORTED_PLATFORM_MSG}")
}

async fn uninstall_service_unit(config: &Config, init_system: InitSystem) -> Result<()> {
    stop_service_unit(config, init_system).await?;

    if cfg!(target_os = "macos") {
        return macos::uninstall_launchd();
    }
    if cfg!(target_os = "linux") {
        return linux::uninstall_linux_service(config, init_system.resolve()?).await;
    }
    if cfg!(target_os = "windows") {
        return windows::uninstall_windows_task(config).await;
    }
    bail!("{UNSUPPORTED_PLATFORM_MSG}")
}

pub(super) fn config_root_dir(config: &Config) -> Result<&Path> {
    config
        .config_path
        .parent()
        .context("service config.toml path must have a parent directory")
}

/// Build an absolute-only `PATH` for managed user services (`launchd` / `systemd --user`)
/// so developer toolchains (`npx`, `uvx`, `bun`, Cargo binaries) remain reachable in daemon turns.
pub(super) fn build_service_env_path(binary_path: &Path) -> OsString {
    let current_path = std::env::var_os("PATH");
    compose_service_env_path(binary_path, current_path.as_deref())
}

pub(super) fn compose_service_env_path(binary_path: &Path, ambient_path: Option<&OsStr>) -> OsString {
    let mut dirs = Vec::<PathBuf>::new();
    let mut push_unique_abs = |candidate: PathBuf| {
        if candidate.is_absolute() && !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    };

    if let Some(bin_dir) = binary_path.parent() {
        push_unique_abs(bin_dir.to_path_buf());
    }
    if let Some(env_val) = ambient_path {
        for segment in std::env::split_paths(env_val) {
            push_unique_abs(segment);
        }
    }
    for fallback_dir in std::env::split_paths(&OsString::from(STANDARD_UNIX_PATH)) {
        push_unique_abs(fallback_dir);
    }

    std::env::join_paths(dirs).unwrap_or_else(|_| OsString::from(STANDARD_UNIX_PATH))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SubprocessOutcome {
    pub(super) succeeded: bool,
    pub(super) status_code: Option<i32>,
    pub(super) stdout_text: String,
    pub(super) stderr_text: String,
}

impl SubprocessOutcome {
    pub(super) fn summary_line(&self) -> String {
        let out = self.stdout_text.trim();
        let err = self.stderr_text.trim();
        match (out.is_empty(), err.is_empty()) {
            (false, false) => format!("{out}; stderr: {err}"),
            (false, true) => out.to_owned(),
            (true, false) => err.to_owned(),
            (true, true) => {
                let exit_label = self.status_code.map_or_else(|| "signal".to_owned(), |n| n.to_string());
                format!("exit={exit_label}")
            }
        }
    }
}

pub(super) async fn exec_checked(cmd: &mut Command) -> Result<()> {
    let formatted = format!("{cmd:?}");
    cmd.kill_on_drop(true);
    let out = cmd
        .output()
        .await
        .with_context(|| format!("Failed to spawn command {formatted}"))?;
    if !out.status.success() {
        let stdout_msg = String::from_utf8_lossy(&out.stdout);
        let stderr_msg = String::from_utf8_lossy(&out.stderr);
        let exit_tag = out.status.code().map_or_else(|| "signal".to_owned(), |n| n.to_string());
        bail!(
            "Command failed ({formatted}, exit={exit_tag}): stdout={} stderr={}",
            stdout_msg.trim(),
            stderr_msg.trim()
        );
    }
    Ok(())
}

pub(super) async fn exec_captured(cmd: &mut Command) -> Result<SubprocessOutcome> {
    let formatted = format!("{cmd:?}");
    cmd.kill_on_drop(true);
    let out = cmd
        .output()
        .await
        .with_context(|| format!("Failed to spawn command {formatted}"))?;
    Ok(SubprocessOutcome {
        succeeded: out.status.success(),
        status_code: out.status.code(),
        stdout_text: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr_text: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "windows"))]
    #[tokio::test]
    async fn captured_command_prefers_stdout_and_falls_back_to_stderr() {
        let ok_out = exec_captured(Command::new("sh").args(["-lc", "echo hello"]))
            .await
            .expect("test: capture stdout")
            .summary_line();
        assert_eq!(ok_out.trim(), "hello", "stdout summary must match emitted line");

        let err_out = exec_captured(Command::new("sh").args(["-lc", "echo warn 1>&2"]))
            .await
            .expect("test: capture stderr")
            .summary_line();
        assert_eq!(
            err_out.trim(),
            "warn",
            "stderr summary must be used when stdout is empty"
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[tokio::test]
    async fn checked_command_surfaces_nonzero_exit() {
        let err = exec_checked(Command::new("sh").args(["-lc", "exit 17"]))
            .await
            .expect_err("test: exit 17 must return Err");
        assert!(
            err.to_string().contains("Command failed"),
            "error must contain Command failed banner: {err}"
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn service_path_composer_retains_unique_absolute_dirs_only() {
        let joined = compose_service_env_path(
            Path::new("/opt/prx/bin/prx"),
            Some(OsStr::new("relative:/Users/example/.nvm/current/bin:/usr/bin")),
        );
        let parts = std::env::split_paths(&joined).collect::<Vec<_>>();

        assert_eq!(
            parts.first(),
            Some(&PathBuf::from("/opt/prx/bin")),
            "executable parent directory must appear first"
        );
        assert!(
            parts.contains(&PathBuf::from("/Users/example/.nvm/current/bin")),
            "absolute toolchain path must be preserved"
        );
        assert!(
            !parts.contains(&PathBuf::from("relative")),
            "relative PATH entry must be discarded"
        );
        assert_eq!(
            parts.iter().filter(|p| p.as_path() == Path::new("/usr/bin")).count(),
            1,
            "duplicate /usr/bin entries must be deduplicated"
        );
    }

    #[test]
    fn status_require_active_fails_when_not_running() {
        let inactive = ServiceStatus {
            state: ServiceState::Stopped,
            manager: "unit-test",
            unit: PathBuf::from("prx.service"),
            detail: "inactive".into(),
        };
        assert!(
            inactive.require_active().is_err(),
            "stopped service must return non-Ok status"
        );

        let active = ServiceStatus {
            state: ServiceState::Running,
            ..inactive
        };
        assert!(active.require_active().is_ok(), "running service must pass check");
    }

    #[test]
    fn init_system_parser_handles_case_insensitivity_and_rejects_invalid() {
        assert_eq!(InitSystem::default(), InitSystem::Auto, "default must be Auto");
        for (raw, expected) in [
            ("auto", InitSystem::Auto),
            ("AUTO", InitSystem::Auto),
            ("systemd", InitSystem::Systemd),
            ("SYSTEMD", InitSystem::Systemd),
            ("openrc", InitSystem::Openrc),
            ("OPENRC", InitSystem::Openrc),
        ] {
            assert_eq!(
                raw.parse::<InitSystem>().expect("test: valid init system"),
                expected,
                "{raw} must parse accurately"
            );
        }

        let err = "runit"
            .parse::<InitSystem>()
            .expect_err("test: unsupported init system must fail");
        assert!(
            err.to_string().contains("Unknown init system")
                && err.to_string().contains("Supported: auto, systemd, openrc"),
            "error message must list supported init systems: {err}"
        );
    }
}
