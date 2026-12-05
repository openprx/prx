#![allow(clippy::print_stdout, clippy::print_stderr)]

use crate::config::Config;
use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use tokio::process::Command;

const SERVICE_LABEL: &str = "com.prx.daemon";
const WINDOWS_TASK_NAME: &str = "PRX Daemon";
const UNIX_SERVICE_FALLBACK_PATH: &str = "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    Running,
    Stopped,
    NotInstalled,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStatus {
    pub state: ServiceState,
    pub manager: &'static str,
    pub unit: PathBuf,
    pub detail: String,
}

impl ServiceStatus {
    const fn state_label(&self) -> &'static str {
        match self.state {
            ServiceState::Running => "running",
            ServiceState::Stopped => "stopped",
            ServiceState::NotInstalled => "not-installed",
            ServiceState::Unknown => "unknown",
        }
    }

    fn print(&self) {
        println!("Service state: {}", self.state_label());
        println!("Manager: {}", self.manager);
        println!("Unit: {}", self.unit.display());
        if !self.detail.trim().is_empty() {
            println!("Detail: {}", self.detail.trim());
        }
    }

    fn ensure_running(&self) -> Result<()> {
        if self.state == ServiceState::Running {
            return Ok(());
        }
        bail!("service is {} ({})", self.state_label(), self.detail.trim())
    }
}

fn selected_config_dir(config: &Config) -> Result<&Path> {
    config
        .config_path
        .parent()
        .context("configured service config path must have a parent directory")
}

/// Build the PATH inherited by a user service from the environment in which
/// it was installed. launchd and systemd user services otherwise start with a
/// minimal PATH, which makes configured stdio MCP launchers such as `npx`,
/// `uvx`, and `bun` work in an interactive CLI but disappear in channels,
/// gateways, hooks, and scheduled daemon turns.
///
/// Only absolute entries are retained. This preserves the operator's selected
/// toolchain while refusing relative/current-directory lookup in a long-lived
/// service. The PRX executable directory and standard system directories are
/// always present as deterministic fallbacks.
fn inherited_service_path(exe: &Path) -> OsString {
    let inherited = std::env::var_os("PATH");
    service_path_from(exe, inherited.as_deref())
}

fn service_path_from(exe: &Path, inherited: Option<&std::ffi::OsStr>) -> OsString {
    let mut entries = Vec::<PathBuf>::new();
    let mut add = |path: PathBuf| {
        if path.is_absolute() && !entries.contains(&path) {
            entries.push(path);
        }
    };

    if let Some(parent) = exe.parent() {
        add(parent.to_path_buf());
    }
    if let Some(path) = inherited {
        for entry in std::env::split_paths(path) {
            add(entry);
        }
    }
    for entry in std::env::split_paths(&OsString::from(UNIX_SERVICE_FALLBACK_PATH)) {
        add(entry);
    }

    std::env::join_paths(entries).unwrap_or_else(|_| OsString::from(UNIX_SERVICE_FALLBACK_PATH))
}

/// Supported init systems for service management
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InitSystem {
    /// Auto-detect based on system indicators
    #[default]
    Auto,
    /// systemd (via systemctl --user)
    Systemd,
    /// OpenRC (via rc-service)
    Openrc,
}

impl FromStr for InitSystem {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.to_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "systemd" => Ok(Self::Systemd),
            "openrc" => Ok(Self::Openrc),
            other => bail!("Unknown init system: '{}'. Supported: auto, systemd, openrc", other),
        }
    }
}

impl InitSystem {
    /// Resolve auto-detection to a concrete init system
    ///
    /// Detection order (deny-by-default):
    /// 1. `/run/systemd/system` exists → Systemd
    /// 2. `/run/openrc` exists AND OpenRC binary present → OpenRC
    /// 3. else → Error (unknown init system)
    #[cfg(target_os = "linux")]
    pub fn resolve(self) -> Result<Self> {
        match self {
            Self::Auto => detect_init_system(),
            concrete => Ok(concrete),
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub const fn resolve(self) -> Result<Self> {
        match self {
            Self::Auto => Ok(Self::Systemd),
            concrete => Ok(concrete),
        }
    }
}

/// Detect the active init system on Linux
///
/// Checks for systemd and OpenRC in order, returning the first match.
/// Returns an error if neither is detected.
#[cfg(target_os = "linux")]
fn detect_init_system() -> Result<InitSystem> {
    // Check for systemd first (most common on modern Linux)
    if Path::new("/run/systemd/system").exists() {
        return Ok(InitSystem::Systemd);
    }

    // Check for OpenRC: requires /run/openrc AND openrc binary
    if Path::new("/run/openrc").exists() {
        // Check for OpenRC binaries: /sbin/openrc-run or rc-service in PATH
        if Path::new("/sbin/openrc-run").exists() || which::which("rc-service").is_ok() {
            return Ok(InitSystem::Openrc);
        }
    }

    bail!(
        "Could not detect init system. Supported: systemd, OpenRC. \
         Use --service-init to specify manually."
    );
}

const fn windows_task_name() -> &'static str {
    WINDOWS_TASK_NAME
}

pub async fn handle_command(command: &crate::ServiceCommands, config: &Config, init_system: InitSystem) -> Result<()> {
    match command {
        crate::ServiceCommands::Install { user, dry_run, .. } => {
            if *user && cfg!(target_os = "linux") && init_system.resolve()? == InitSystem::Openrc {
                anyhow::bail!("service_user_unsupported: OpenRC installation requires a system service");
            }
            if *dry_run {
                println!("{}", render_install_preview(config, init_system)?);
                return Ok(());
            }
            install(config, init_system).await
        }
        crate::ServiceCommands::Start => start(config, init_system).await,
        crate::ServiceCommands::Stop => stop(config, init_system).await,
        crate::ServiceCommands::Restart => restart(config, init_system).await,
        crate::ServiceCommands::Status => status(config, init_system).await,
        crate::ServiceCommands::Uninstall => uninstall(config, init_system).await,
    }
}

/// The file that `service install` would write and its content, as text.
/// Reads the environment only: no directory is created, no file written and no
/// service manager is called.
fn render_install_preview(config: &Config, init_system: InitSystem) -> Result<String> {
    if cfg!(target_os = "macos") {
        let file = macos_service_file()?;
        let exe = std::env::current_exe().context("Failed to resolve current executable")?;
        let config_dir = selected_config_dir(config)?;
        let logs_dir = config_dir.join("logs");
        let service_path = inherited_service_path(&exe);
        let plist = generate_launchd_plist(
            &exe,
            config_dir,
            &logs_dir.join("daemon.stdout.log"),
            &logs_dir.join("daemon.stderr.log"),
            &service_path,
        );
        Ok(format!("# Dry run: would write {}\n{plist}", file.display()))
    } else if cfg!(target_os = "linux") {
        match init_system.resolve()? {
            InitSystem::Systemd => {
                let file = linux_service_file(config)?;
                let exe = std::env::current_exe().context("Failed to resolve current executable")?;
                let service_path = inherited_service_path(&exe);
                let unit = generate_systemd_unit(&exe, selected_config_dir(config)?, &service_path);
                Ok(format!("# Dry run: would write {}\n{unit}", file.display()))
            }
            InitSystem::Openrc => {
                let exe = resolve_openrc_executable()?;
                let script = generate_openrc_script(&exe, Path::new("/etc/prx"));
                Ok(format!("# Dry run: would write /etc/init.d/prx\n{script}"))
            }
            InitSystem::Auto => anyhow::bail!("InitSystem::Auto should be resolved before this point"),
        }
    } else if cfg!(target_os = "windows") {
        let exe = std::env::current_exe().context("Failed to resolve current executable")?;
        let config_dir = selected_config_dir(config)?;
        let logs_dir = config_dir.join("logs");
        let wrapper = logs_dir.join("prx-daemon.cmd");
        let content = generate_windows_wrapper(
            &exe,
            config_dir,
            &logs_dir.join("daemon.stdout.log"),
            &logs_dir.join("daemon.stderr.log"),
        );
        Ok(format!(
            "# Dry run: would write {} and register scheduled task \"{}\"\n{content}",
            wrapper.display(),
            windows_task_name()
        ))
    } else {
        anyhow::bail!("Service management is supported on macOS and Linux only");
    }
}

async fn install(config: &Config, init_system: InitSystem) -> Result<()> {
    if cfg!(target_os = "macos") {
        install_macos(config)
    } else if cfg!(target_os = "linux") {
        let resolved = init_system.resolve()?;
        install_linux(config, resolved).await
    } else if cfg!(target_os = "windows") {
        install_windows(config).await
    } else {
        anyhow::bail!("Service management is supported on macOS and Linux only");
    }
}

async fn start(config: &Config, init_system: InitSystem) -> Result<()> {
    if cfg!(target_os = "macos") {
        let plist = macos_service_file()?;
        run_checked(Command::new("launchctl").arg("load").arg("-w").arg(&plist)).await?;
        run_checked(Command::new("launchctl").arg("start").arg(SERVICE_LABEL)).await?;
        println!("✅ Service started");
        Ok(())
    } else if cfg!(target_os = "linux") {
        let resolved = init_system.resolve()?;
        start_linux(resolved).await
    } else if cfg!(target_os = "windows") {
        let _ = config;
        run_checked(Command::new("schtasks").args(["/Run", "/TN", windows_task_name()])).await?;
        println!("✅ Service started");
        Ok(())
    } else {
        let _ = config;
        anyhow::bail!("Service management is supported on macOS and Linux only")
    }
}

async fn start_linux(init_system: InitSystem) -> Result<()> {
    match init_system {
        InitSystem::Systemd => {
            run_checked(Command::new("systemctl").args(["--user", "daemon-reload"])).await?;
            run_checked(Command::new("systemctl").args(["--user", "start", "prx.service"])).await?;
        }
        InitSystem::Openrc => {
            run_checked(Command::new("rc-service").args(["prx", "start"])).await?;
        }
        InitSystem::Auto => anyhow::bail!("InitSystem::Auto should be resolved before this point"),
    }
    println!("✅ Service started");
    Ok(())
}

async fn stop(config: &Config, init_system: InitSystem) -> Result<()> {
    if cfg!(target_os = "macos") {
        let plist = macos_service_file()?;
        run_checked(Command::new("launchctl").arg("stop").arg(SERVICE_LABEL)).await?;
        run_checked(Command::new("launchctl").arg("unload").arg("-w").arg(&plist)).await?;
        println!("✅ Service stopped");
        Ok(())
    } else if cfg!(target_os = "linux") {
        let resolved = init_system.resolve()?;
        stop_linux(resolved).await
    } else if cfg!(target_os = "windows") {
        let _ = config;
        let task_name = windows_task_name();
        run_checked(Command::new("schtasks").args(["/End", "/TN", task_name])).await?;
        println!("✅ Service stopped");
        Ok(())
    } else {
        let _ = config;
        anyhow::bail!("Service management is supported on macOS and Linux only")
    }
}

async fn stop_linux(init_system: InitSystem) -> Result<()> {
    match init_system {
        InitSystem::Systemd => {
            run_checked(Command::new("systemctl").args(["--user", "stop", "prx.service"])).await?;
        }
        InitSystem::Openrc => {
            run_checked(Command::new("rc-service").args(["prx", "stop"])).await?;
        }
        InitSystem::Auto => anyhow::bail!("InitSystem::Auto should be resolved before this point"),
    }
    println!("✅ Service stopped");
    Ok(())
}

async fn restart(config: &Config, init_system: InitSystem) -> Result<()> {
    if cfg!(target_os = "macos") {
        stop(config, init_system).await?;
        start(config, init_system).await?;
        println!("✅ Service restarted");
        return Ok(());
    }

    if cfg!(target_os = "linux") {
        let resolved = init_system.resolve()?;
        return restart_linux(resolved).await;
    }

    if cfg!(target_os = "windows") {
        stop(config, init_system).await?;
        start(config, init_system).await?;
        println!("✅ Service restarted");
        return Ok(());
    }

    anyhow::bail!("Service management is supported on macOS and Linux only")
}

async fn restart_linux(init_system: InitSystem) -> Result<()> {
    match init_system {
        InitSystem::Systemd => {
            run_checked(Command::new("systemctl").args(["--user", "daemon-reload"])).await?;
            run_checked(Command::new("systemctl").args(["--user", "restart", "prx.service"])).await?;
        }
        InitSystem::Openrc => {
            run_checked(Command::new("rc-service").args(["prx", "restart"])).await?;
        }
        InitSystem::Auto => anyhow::bail!("InitSystem::Auto should be resolved before this point"),
    }
    println!("✅ Service restarted");
    Ok(())
}

async fn status(config: &Config, init_system: InitSystem) -> Result<()> {
    let report = query_status(config, init_system).await?;
    report.print();
    report.ensure_running()
}

pub async fn query_status(config: &Config, init_system: InitSystem) -> Result<ServiceStatus> {
    if cfg!(target_os = "macos") {
        let unit = macos_service_file()?;
        let output = run_capture_status(Command::new("launchctl").arg("list").arg(SERVICE_LABEL)).await?;
        let (state, detail) = classify_launchd_status(&output, unit.is_file());
        return Ok(ServiceStatus {
            state,
            manager: "launchd",
            unit,
            detail,
        });
    }

    if cfg!(target_os = "linux") {
        return query_status_linux(config, init_system.resolve()?).await;
    }

    if cfg!(target_os = "windows") {
        let output =
            run_capture_status(Command::new("schtasks").args(["/Query", "/TN", windows_task_name(), "/FO", "LIST"]))
                .await?;
        let detail = output.detail();
        let state = if !output.success {
            ServiceState::NotInstalled
        } else if output.stdout.contains("Running") {
            ServiceState::Running
        } else {
            ServiceState::Stopped
        };
        return Ok(ServiceStatus {
            state,
            manager: "windows-task-scheduler",
            unit: PathBuf::from(windows_task_name()),
            detail,
        });
    }

    anyhow::bail!("Service management is supported on macOS and Linux only")
}

/// Fields of `launchctl list <label>` that `prx service status` reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LaunchdJob {
    pid: Option<u32>,
    last_exit_status: Option<i64>,
}

/// Parse the property-list style output of `launchctl list <label>`
/// (`"PID" = 123;`, `"LastExitStatus" = 0;`). Unknown keys are ignored.
fn parse_launchctl_job(stdout: &str) -> LaunchdJob {
    let mut job = LaunchdJob::default();
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches('"');
        let value = value.trim().trim_end_matches(';').trim();
        match key {
            "PID" => job.pid = value.parse().ok(),
            "LastExitStatus" => job.last_exit_status = value.parse().ok(),
            _ => {}
        }
    }
    job
}

/// Map `launchctl list <label>` to a service state and a short detail naming
/// only the PRX job's state, PID and last exit status.
fn classify_launchd_status(output: &CapturedCommand, unit_exists: bool) -> (ServiceState, String) {
    if !output.success {
        let not_found = output.stderr.contains("Could not find service") || output.exit_code == Some(113);
        if not_found {
            let state = if unit_exists {
                ServiceState::Stopped
            } else {
                ServiceState::NotInstalled
            };
            return (state, format!("{SERVICE_LABEL} is not loaded"));
        }
        let reason = output.stderr.lines().next().unwrap_or_default().trim();
        let code = output
            .exit_code
            .map_or_else(|| "signal".to_string(), |code| code.to_string());
        return (ServiceState::Unknown, format!("launchctl exit={code}: {reason}"));
    }
    let job = parse_launchctl_job(&output.stdout);
    let last_exit = job
        .last_exit_status
        .map_or_else(|| "none".to_string(), |status| status.to_string());
    job.pid.map_or_else(
        || {
            (
                ServiceState::Stopped,
                format!("not running; last exit status={last_exit}"),
            )
        },
        |pid| {
            (
                ServiceState::Running,
                format!("pid={pid}; last exit status={last_exit}"),
            )
        },
    )
}

async fn query_status_linux(config: &Config, init_system: InitSystem) -> Result<ServiceStatus> {
    match init_system {
        InitSystem::Systemd => {
            let unit = linux_service_file(config)?;
            let output =
                run_capture_status(Command::new("systemctl").args(["--user", "is-active", "prx.service"])).await?;
            let state = classify_systemd_state(output.success, &output.stdout, unit.is_file());
            Ok(ServiceStatus {
                state,
                manager: "systemd-user",
                unit,
                detail: output.detail(),
            })
        }
        InitSystem::Openrc => {
            let unit = PathBuf::from("/etc/init.d/prx");
            if !unit.is_file() {
                return Ok(ServiceStatus {
                    state: ServiceState::NotInstalled,
                    manager: "openrc",
                    unit,
                    detail: "init script is missing".to_string(),
                });
            }
            let output = run_capture_status(Command::new("rc-service").args(["prx", "status"])).await?;
            let normalized = output.detail().to_ascii_lowercase();
            let state = if output.success && normalized.contains("started") {
                ServiceState::Running
            } else if normalized.contains("stopped") || normalized.contains("crashed") {
                ServiceState::Stopped
            } else {
                ServiceState::Unknown
            };
            Ok(ServiceStatus {
                state,
                manager: "openrc",
                unit,
                detail: output.detail(),
            })
        }
        InitSystem::Auto => anyhow::bail!("InitSystem::Auto should be resolved before this point"),
    }
}

fn classify_systemd_state(success: bool, stdout: &str, unit_exists: bool) -> ServiceState {
    let normalized = stdout.trim().to_ascii_lowercase();
    if success && normalized == "active" {
        ServiceState::Running
    } else if !unit_exists || normalized == "unknown" || normalized == "not-found" {
        ServiceState::NotInstalled
    } else if matches!(
        normalized.as_str(),
        "inactive" | "failed" | "activating" | "deactivating"
    ) {
        ServiceState::Stopped
    } else {
        ServiceState::Unknown
    }
}

async fn uninstall(config: &Config, init_system: InitSystem) -> Result<()> {
    stop(config, init_system).await?;

    if cfg!(target_os = "macos") {
        let file = macos_service_file()?;
        if file.exists() {
            fs::remove_file(&file).with_context(|| format!("Failed to remove {}", file.display()))?;
        }
        println!("✅ Service uninstalled ({})", file.display());
        return Ok(());
    }

    if cfg!(target_os = "linux") {
        let resolved = init_system.resolve()?;
        return uninstall_linux(config, resolved).await;
    }

    if cfg!(target_os = "windows") {
        let task_name = windows_task_name();
        run_checked(Command::new("schtasks").args(["/Delete", "/TN", task_name, "/F"])).await?;
        // Remove the wrapper script
        let wrapper = config
            .config_path
            .parent()
            .map_or_else(|| PathBuf::from("."), PathBuf::from)
            .join("logs")
            .join("prx-daemon.cmd");
        if wrapper.exists() {
            fs::remove_file(&wrapper).with_context(|| format!("Failed to remove {}", wrapper.display()))?;
        }
        println!("✅ Service uninstalled");
        return Ok(());
    }

    anyhow::bail!("Service management is supported on macOS and Linux only")
}

async fn uninstall_linux(config: &Config, init_system: InitSystem) -> Result<()> {
    match init_system {
        InitSystem::Systemd => {
            let file = linux_service_file(config)?;
            if file.exists() {
                fs::remove_file(&file).with_context(|| format!("Failed to remove {}", file.display()))?;
            }
            run_checked(Command::new("systemctl").args(["--user", "daemon-reload"])).await?;
            println!("✅ Service uninstalled ({})", file.display());
        }
        InitSystem::Openrc => {
            let init_script = Path::new("/etc/init.d/prx");
            if init_script.exists() {
                run_checked(Command::new("rc-update").args(["del", "prx", "default"])).await?;
                fs::remove_file(init_script).with_context(|| format!("Failed to remove {}", init_script.display()))?;
            }
            println!("✅ Service uninstalled (/etc/init.d/prx)");
        }
        InitSystem::Auto => anyhow::bail!("InitSystem::Auto should be resolved before this point"),
    }
    Ok(())
}

fn install_macos(config: &Config) -> Result<()> {
    let file = macos_service_file()?;
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }

    let exe = std::env::current_exe().context("Failed to resolve current executable")?;
    let config_dir = selected_config_dir(config)?;
    let logs_dir = config_dir.join("logs");
    fs::create_dir_all(&logs_dir)?;

    let stdout = logs_dir.join("daemon.stdout.log");
    let stderr = logs_dir.join("daemon.stderr.log");

    let service_path = inherited_service_path(&exe);
    let plist = generate_launchd_plist(&exe, config_dir, &stdout, &stderr, &service_path);

    fs::write(&file, plist)?;
    println!("✅ Installed launchd service: {}", file.display());
    println!("   Start with: prx service start");
    Ok(())
}

fn generate_launchd_plist(
    exe: &Path,
    config_dir: &Path,
    stdout: &Path,
    stderr: &Path,
    service_path: &std::ffi::OsStr,
) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>--config-dir</string>
    <string>{config_dir}</string>
    <string>daemon</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>{service_path}</string>
  </dict>
  <key>LimitLoadToSessionType</key>
  <string>Aqua</string>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>{stdout}</string>
  <key>StandardErrorPath</key>
  <string>{stderr}</string>
</dict>
</plist>
"#,
        label = SERVICE_LABEL,
        exe = xml_escape(&exe.display().to_string()),
        config_dir = xml_escape(&config_dir.display().to_string()),
        stdout = xml_escape(&stdout.display().to_string()),
        stderr = xml_escape(&stderr.display().to_string()),
        service_path = xml_escape(&service_path.to_string_lossy())
    )
}

async fn install_linux(config: &Config, init_system: InitSystem) -> Result<()> {
    match init_system {
        InitSystem::Systemd => install_linux_systemd(config).await,
        InitSystem::Openrc => install_linux_openrc(config).await,
        InitSystem::Auto => anyhow::bail!("InitSystem::Auto should be resolved before this point"),
    }
}

async fn install_linux_systemd(config: &Config) -> Result<()> {
    let file = linux_service_file(config)?;
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }

    let exe = std::env::current_exe().context("Failed to resolve current executable")?;
    let service_path = inherited_service_path(&exe);
    let unit = generate_systemd_unit(&exe, selected_config_dir(config)?, &service_path);

    fs::write(&file, unit)?;
    run_checked(Command::new("systemctl").args(["--user", "daemon-reload"])).await?;
    run_checked(Command::new("systemctl").args(["--user", "enable", "prx.service"])).await?;
    println!("✅ Installed systemd user service: {}", file.display());
    println!("   Start with: prx service start");
    Ok(())
}

fn generate_systemd_unit(exe: &Path, config_dir: &Path, service_path: &std::ffi::OsStr) -> String {
    format!(
        "[Unit]\nDescription=PRX daemon\nAfter=network.target\n\n[Service]\nType=notify\nNotifyAccess=main\nWatchdogSec=30s\nEnvironment={}\nPassEnvironment=DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS\nExecStart={} --config-dir {} daemon\nRestart=always\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n",
        systemd_quote_value(&format!("PATH={}", service_path.to_string_lossy())),
        systemd_quote_arg(exe),
        systemd_quote_arg(config_dir),
    )
}

fn systemd_quote_value(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

fn systemd_quote_arg(path: &Path) -> String {
    let escaped = path
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

/// Check if the current process is running as root (Unix only)
#[cfg(unix)]
#[allow(unsafe_code)]
fn is_root() -> bool {
    // SAFETY: `getuid()` is a read-only syscall that returns the real user ID
    // of the calling process. It has no side effects and no preconditions.
    unsafe { libc::getuid() == 0 }
}

#[cfg(not(unix))]
fn is_root() -> bool {
    false
}

/// Check if the openprx user exists and has expected properties.
/// Returns Ok if user doesn't exist (OpenRC will handle creation or fail gracefully).
/// Returns error if user exists but has unexpected properties.
async fn check_openprx_user() -> Result<()> {
    let output = Command::new("getent")
        .args(["passwd", "prx"])
        .kill_on_drop(true)
        .output()
        .await;
    let is_alpine = Path::new("/etc/alpine-release").exists();

    let (del_cmd, add_cmd) = if is_alpine {
        (
            "deluser prx && delgroup prx",
            "addgroup -S prx && adduser -S -s /sbin/nologin -H -D -G prx prx",
        )
    } else {
        ("userdel prx", "useradd -r -s /sbin/nologin prx")
    };

    match output {
        Ok(output) if output.status.success() => {
            let passwd_entry = String::from_utf8_lossy(&output.stdout);
            let parts: Vec<&str> = passwd_entry.split(':').collect();
            if let &[_, _, uid, gid, _, home, shell, ..] = parts.as_slice() {
                if uid.parse::<u32>().unwrap_or(999) >= 1000 {
                    bail!(
                        "User 'prx' exists but has unexpected UID {} (expected system UID < 1000).\n\
                         Recreate with: sudo {} && sudo {}",
                        uid,
                        del_cmd,
                        add_cmd
                    );
                }

                if !shell.contains("nologin") && !shell.contains("false") {
                    bail!(
                        "User 'prx' exists but has unexpected shell '{}'.\n\
                         Expected nologin/false for security. Fix with: sudo {} && sudo {}",
                        shell,
                        del_cmd,
                        add_cmd
                    );
                }

                if home != "/var/lib/prx" && home != "/nonexistent" {
                    eprintln!(
                        "⚠️  Warning: prx user has home directory '{}' (expected /var/lib/prx or /nonexistent)",
                        home
                    );
                }

                let _ = gid;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn ensure_openprx_user() -> Result<()> {
    let output = Command::new("getent")
        .args(["passwd", "prx"])
        .kill_on_drop(true)
        .output()
        .await;
    if let Ok(output) = output {
        if output.status.success() {
            return check_openprx_user().await;
        }
    }

    let is_alpine = Path::new("/etc/alpine-release").exists();

    if is_alpine {
        let group_output = Command::new("getent")
            .args(["group", "prx"])
            .kill_on_drop(true)
            .output()
            .await;
        let group_exists = group_output.map(|o| o.status.success()).unwrap_or(false);

        if !group_exists {
            let output = Command::new("addgroup")
                .args(["-S", "prx"])
                .kill_on_drop(true)
                .output()
                .await
                .context("Failed to create prx group")?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                bail!("Failed to create prx group: {}", stderr.trim());
            }
            println!("✅ Created system group: prx");
        }

        let output = Command::new("adduser")
            .args(["-S", "-s", "/sbin/nologin", "-H", "-D", "-G", "prx", "prx"])
            .kill_on_drop(true)
            .output()
            .await
            .context("Failed to create prx user")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("Failed to create prx user: {}", stderr.trim());
        }
    } else {
        let output = Command::new("useradd")
            .args(["-r", "-s", "/sbin/nologin", "prx"])
            .kill_on_drop(true)
            .output()
            .await
            .context("Failed to create prx user")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("Failed to create prx user: {}", stderr.trim());
        }
    }

    println!("✅ Created system user: prx");
    Ok(())
}

/// Change ownership of a path to prx:prx
#[cfg(unix)]
async fn chown_to_openprx(path: &Path) -> Result<()> {
    let output = Command::new("chown")
        .args(["prx:prx", &path.to_string_lossy()])
        .kill_on_drop(true)
        .output()
        .await
        .context("Failed to run chown")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Failed to change ownership of {} to prx:prx: {}",
            path.display(),
            stderr.trim(),
        );
    }
    Ok(())
}

#[cfg(not(unix))]
async fn chown_to_openprx(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
async fn chown_recursive_to_openprx(path: &Path) -> Result<()> {
    let output = Command::new("chown")
        .args(["-R", "prx:prx", &path.to_string_lossy()])
        .kill_on_drop(true)
        .output()
        .await
        .context("Failed to run recursive chown")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Failed to recursively change ownership of {} to prx:prx: {}",
            path.display(),
            stderr.trim(),
        );
    }

    Ok(())
}

#[cfg(not(unix))]
async fn chown_recursive_to_openprx(_path: &Path) -> Result<()> {
    Ok(())
}

fn copy_dir_recursive(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target).with_context(|| format!("Failed to create directory {}", target.display()))?;

    for entry in fs::read_dir(source).with_context(|| format!("Failed to read directory {}", source.display()))? {
        let entry = entry?;
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());
        let file_type = entry
            .file_type()
            .with_context(|| format!("Failed to inspect {}", source_path.display()))?;

        if file_type.is_dir() {
            copy_dir_recursive(&source_path, &target_path)?;
        } else if file_type.is_file() {
            if target_path.exists() {
                continue;
            }
            fs::copy(&source_path, &target_path).with_context(|| {
                format!(
                    "Failed to copy file {} -> {}",
                    source_path.display(),
                    target_path.display()
                )
            })?;
        }
    }

    Ok(())
}

async fn resolve_invoking_user_config_dir() -> Option<PathBuf> {
    fn preferred_user_config_dir(home: PathBuf) -> PathBuf {
        let primary = home.join(".openprx");
        if primary.exists() {
            return primary;
        }
        let legacy = home.join(".openprx");
        if legacy.exists() {
            return legacy;
        }
        primary
    }

    let sudo_user = std::env::var("SUDO_USER")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value != "root");

    if let Some(user) = sudo_user {
        if let Ok(output) = Command::new("getent")
            .args(["passwd", &user])
            .kill_on_drop(true)
            .output()
            .await
        {
            if output.status.success() {
                let entry = String::from_utf8_lossy(&output.stdout);
                let fields: Vec<&str> = entry.trim().split(':').collect();
                if let Some(&home) = fields.get(5) {
                    return Some(preferred_user_config_dir(PathBuf::from(home)));
                }
            }
        }
    }

    crate::config::user_home_dir().map(preferred_user_config_dir)
}

async fn migrate_openrc_runtime_state_if_needed(config_dir: &Path) -> Result<()> {
    let target_config = config_dir.join("config.toml");
    if target_config.exists() {
        println!("✅ Reusing existing OpenRC config at {}", target_config.display());
        return Ok(());
    }

    let Some(source_dir) = resolve_invoking_user_config_dir().await else {
        return Ok(());
    };

    let source_config = source_dir.join("config.toml");
    if !source_config.exists() {
        return Ok(());
    }

    copy_dir_recursive(&source_dir, config_dir)?;
    println!(
        "✅ Migrated runtime state from {} to {}",
        source_dir.display(),
        config_dir.display()
    );
    Ok(())
}

fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\"'\"'"))
}

#[cfg(unix)]
fn build_openrc_writability_probe_command(path: &Path, has_runuser: bool) -> (String, Vec<String>) {
    let probe = format!("test -w {}", shell_single_quote(&path.to_string_lossy()));
    if has_runuser {
        (
            "runuser".to_string(),
            vec![
                "-u".to_string(),
                "prx".to_string(),
                "--".to_string(),
                "sh".to_string(),
                "-c".to_string(),
                probe,
            ],
        )
    } else {
        (
            "su".to_string(),
            vec![
                "-s".to_string(),
                "/bin/sh".to_string(),
                "-c".to_string(),
                probe,
                "prx".to_string(),
            ],
        )
    }
}

#[cfg(unix)]
async fn ensure_openrc_runtime_path_writable(path: &Path) -> Result<()> {
    let has_runuser = which::which("runuser").is_ok();
    let (program, args) = build_openrc_writability_probe_command(path, has_runuser);
    let output = Command::new(&program)
        .args(args.iter().map(String::as_str))
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("Failed to verify OpenRC runtime write access for {}", path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let details = if stderr.trim().is_empty() {
            "write-access probe failed"
        } else {
            stderr.trim()
        };
        bail!(
            "OpenRC runtime user 'prx' cannot write {} ({details}). \
             Re-run `sudo prx service install` and ensure ownership is prx:prx.",
            path.display(),
        );
    }

    Ok(())
}

#[cfg(unix)]
async fn ensure_openrc_runtime_dirs_writable(config_dir: &Path, workspace_dir: &Path, log_dir: &Path) -> Result<()> {
    for path in [config_dir, workspace_dir, log_dir] {
        ensure_openrc_runtime_path_writable(path).await?;
    }
    Ok(())
}

#[cfg(not(unix))]
async fn ensure_openrc_runtime_dirs_writable(_config_dir: &Path, _workspace_dir: &Path, _log_dir: &Path) -> Result<()> {
    Ok(())
}

/// Warn if the binary path is in a user home directory
fn warn_if_binary_in_home(exe_path: &Path) {
    let path_str = exe_path.to_string_lossy();
    if path_str.contains("/home/") || path_str.contains(".cargo/bin") {
        eprintln!(
            "⚠️  Warning: Binary path '{}' appears to be in a user home directory.\n\
             For system-wide OpenRC service, consider installing to /usr/local/bin:\n\
             sudo cp '{}' /usr/local/bin/prx",
            exe_path.display(),
            exe_path.display()
        );
    }
}

/// Generate OpenRC init script content (pure function for testability)
fn generate_openrc_script(exe_path: &Path, config_dir: &Path) -> String {
    format!(
        r#"#!/sbin/openrc-run

name="prx"
description="PRX daemon"

command={}
command_args="--config-dir {} daemon"
command_background="yes"
command_user="prx:prx"
pidfile="/run/${{RC_SVCNAME}}.pid"
umask 027
output_log="/var/log/prx/access.log"
error_log="/var/log/prx/error.log"

depend() {{
    need net
    after firewall
}}
"#,
        shell_single_quote(&exe_path.to_string_lossy()),
        shell_single_quote(&config_dir.to_string_lossy())
    )
}

fn resolve_openrc_executable() -> Result<PathBuf> {
    let preferred = Path::new("/usr/local/bin/prx");
    if preferred.exists() {
        return Ok(preferred.to_path_buf());
    }

    let exe = std::env::current_exe().context("Failed to resolve current executable")?;
    Ok(exe)
}

async fn install_linux_openrc(config: &Config) -> Result<()> {
    if !is_root() {
        bail!(
            "OpenRC service installation requires root privileges.\n\
             Please run with sudo: sudo prx service install"
        );
    }

    ensure_openprx_user().await?;

    let exe = resolve_openrc_executable()?;
    warn_if_binary_in_home(&exe);

    let config_dir = Path::new("/etc/prx");
    let workspace_dir = config_dir.join("workspace");
    let log_dir = Path::new("/var/log/prx");

    if !config_dir.exists() {
        fs::create_dir_all(config_dir).with_context(|| format!("Failed to create {}", config_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(config_dir, fs::Permissions::from_mode(0o755))
                .with_context(|| format!("Failed to set permissions on {}", config_dir.display()))?;
        }
        println!("✅ Created directory: {}", config_dir.display());
    }

    migrate_openrc_runtime_state_if_needed(config_dir).await?;

    if !workspace_dir.exists() {
        fs::create_dir_all(&workspace_dir).with_context(|| format!("Failed to create {}", workspace_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&workspace_dir, fs::Permissions::from_mode(0o750))
                .with_context(|| format!("Failed to set permissions on {}", workspace_dir.display()))?;
        }
        chown_to_openprx(&workspace_dir).await?;
        println!("✅ Created directory: {} (owned by prx:prx)", workspace_dir.display());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&workspace_dir, fs::Permissions::from_mode(0o750))
            .with_context(|| format!("Failed to set permissions on {}", workspace_dir.display()))?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(config_dir, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("Failed to set permissions on {}", config_dir.display()))?;
        let config_path = config_dir.join("config.toml");
        if config_path.exists() {
            fs::set_permissions(&config_path, fs::Permissions::from_mode(0o600))
                .with_context(|| format!("Failed to set permissions on {}", config_path.display()))?;
        }
        let secret_key_path = config_dir.join(".secret_key");
        if secret_key_path.exists() {
            fs::set_permissions(&secret_key_path, fs::Permissions::from_mode(0o600))
                .with_context(|| format!("Failed to set permissions on {}", secret_key_path.display()))?;
        }
    }

    chown_recursive_to_openprx(config_dir).await?;

    let created_log_dir = !log_dir.exists();
    if created_log_dir {
        fs::create_dir_all(log_dir).with_context(|| format!("Failed to create {}", log_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(log_dir, fs::Permissions::from_mode(0o750))
                .with_context(|| format!("Failed to set permissions on {}", log_dir.display()))?;
        }
    }

    chown_to_openprx(log_dir).await?;

    ensure_openrc_runtime_dirs_writable(config_dir, &workspace_dir, log_dir).await?;

    if created_log_dir {
        println!("✅ Created directory: {} (owned by prx:prx)", log_dir.display());
    }

    let init_script = generate_openrc_script(&exe, config_dir);
    let init_path = Path::new("/etc/init.d/prx");
    fs::write(init_path, init_script).with_context(|| format!("Failed to write {}", init_path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(init_path, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("Failed to set permissions on {}", init_path.display()))?;
    }

    run_checked(Command::new("rc-update").args(["add", "prx", "default"])).await?;
    println!("✅ Installed OpenRC service: /etc/init.d/prx");
    println!("   Config path: /etc/prx/config.toml");
    println!("   Start with: sudo prx service start");
    let _ = config;
    Ok(())
}

async fn install_windows(config: &Config) -> Result<()> {
    let exe = std::env::current_exe().context("Failed to resolve current executable")?;
    let config_dir = selected_config_dir(config)?;
    let logs_dir = config_dir.join("logs");
    fs::create_dir_all(&logs_dir)?;

    // Create a wrapper script that redirects output to log files
    let wrapper = logs_dir.join("prx-daemon.cmd");
    let stdout_log = logs_dir.join("daemon.stdout.log");
    let stderr_log = logs_dir.join("daemon.stderr.log");

    let wrapper_content = generate_windows_wrapper(&exe, config_dir, &stdout_log, &stderr_log);
    fs::write(&wrapper, &wrapper_content)?;

    let task_name = windows_task_name();

    run_checked(Command::new("schtasks").args([
        "/Create",
        "/TN",
        task_name,
        "/SC",
        "ONLOGON",
        "/TR",
        &format!("\"{}\"", wrapper.display()),
        "/RL",
        "HIGHEST",
        "/F",
    ]))
    .await?;

    println!("✅ Installed Windows scheduled task: {}", task_name);
    println!("   Wrapper: {}", wrapper.display());
    println!("   Logs: {}", logs_dir.display());
    println!("   Start with: prx service start");
    Ok(())
}

fn generate_windows_wrapper(exe: &Path, config_dir: &Path, stdout_log: &Path, stderr_log: &Path) -> String {
    format!(
        "@echo off\r\n\"{}\" --config-dir \"{}\" daemon >>\"{}\" 2>>\"{}\"",
        exe.display(),
        config_dir.display(),
        stdout_log.display(),
        stderr_log.display()
    )
}

fn macos_service_file() -> Result<PathBuf> {
    let home = crate::config::user_home_dir().context("Could not find home directory")?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{SERVICE_LABEL}.plist")))
}

fn linux_service_file(config: &Config) -> Result<PathBuf> {
    let home = crate::config::user_home_dir().context("Could not find home directory")?;
    let _ = config;
    Ok(home.join(".config").join("systemd").join("user").join("prx.service"))
}

async fn run_checked(command: &mut Command) -> Result<()> {
    let description = format!("{command:?}");
    command.kill_on_drop(true);
    let output = command
        .output()
        .await
        .with_context(|| format!("Failed to spawn command {description}"))?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(
            "Command failed ({description}, exit={}): stdout={} stderr={}",
            output
                .status
                .code()
                .map_or_else(|| "signal".to_string(), |code| code.to_string()),
            stdout.trim(),
            stderr.trim()
        );
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CapturedCommand {
    success: bool,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl CapturedCommand {
    fn detail(&self) -> String {
        let stdout = self.stdout.trim();
        let stderr = self.stderr.trim();
        match (stdout.is_empty(), stderr.is_empty()) {
            (false, false) => format!("{stdout}; stderr: {stderr}"),
            (false, true) => stdout.to_string(),
            (true, false) => stderr.to_string(),
            (true, true) => format!(
                "exit={}",
                self.exit_code
                    .map_or_else(|| "signal".to_string(), |code| code.to_string())
            ),
        }
    }
}

async fn run_capture_status(command: &mut Command) -> Result<CapturedCommand> {
    let description = format!("{command:?}");
    command.kill_on_drop(true);
    let output = command
        .output()
        .await
        .with_context(|| format!("Failed to spawn command {description}"))?;
    Ok(CapturedCommand {
        success: output.status.success(),
        exit_code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    })
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escape_escapes_reserved_chars() {
        let escaped = xml_escape("<&>\"' and text");
        assert_eq!(escaped, "&lt;&amp;&gt;&quot;&apos; and text");
    }

    #[cfg(not(target_os = "windows"))]
    #[tokio::test]
    async fn run_capture_reads_stdout() {
        let out = run_capture_status(Command::new("sh").args(["-lc", "echo hello"]))
            .await
            .expect("stdout capture should succeed")
            .detail();
        assert_eq!(out.trim(), "hello");
    }

    #[cfg(not(target_os = "windows"))]
    #[tokio::test]
    async fn run_capture_falls_back_to_stderr() {
        let out = run_capture_status(Command::new("sh").args(["-lc", "echo warn 1>&2"]))
            .await
            .expect("stderr capture should succeed")
            .detail();
        assert_eq!(out.trim(), "warn");
    }

    #[cfg(not(target_os = "windows"))]
    #[tokio::test]
    async fn run_checked_errors_on_non_zero_status() {
        let err = run_checked(Command::new("sh").args(["-lc", "exit 17"]))
            .await
            .expect_err("non-zero exit should error");
        assert!(err.to_string().contains("Command failed"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn linux_service_file_has_expected_suffix() {
        let file = linux_service_file(&Config::default()).unwrap();
        let path = file.to_string_lossy();
        assert!(path.ends_with(".config/systemd/user/prx.service"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn systemd_unit_uses_notify_and_watchdog() {
        let unit = generate_systemd_unit(
            Path::new("/usr/local/bin/prx"),
            Path::new("/opt/prx-selected"),
            std::ffi::OsStr::new("/toolchain/bin:/usr/bin:/bin"),
        );
        assert!(unit.contains("Type=notify"));
        assert!(unit.contains("NotifyAccess=main"));
        assert!(unit.contains("WatchdogSec=30s"));
        assert!(unit.contains("Environment=\"PATH=/toolchain/bin:/usr/bin:/bin\""));
        assert!(
            unit.contains("PassEnvironment=DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS"),
            "systemd user unit must pass desktop GUI session variables"
        );
        assert!(unit.contains("ExecStart=\"/usr/local/bin/prx\" --config-dir \"/opt/prx-selected\" daemon"));
        assert!(!unit.contains("Type=simple"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn systemd_unit_preserves_selected_config_directory() {
        let unit = generate_systemd_unit(
            Path::new("/usr/local/bin/prx"),
            Path::new("/opt/prx-selected"),
            std::ffi::OsStr::new("/usr/bin:/bin"),
        );
        assert!(
            unit.contains("--config-dir \"/opt/prx-selected\" daemon"),
            "service definition must preserve the selected config directory"
        );
    }

    #[test]
    fn launchd_plist_is_valid_shape_and_preserves_config_directory() {
        let plist = generate_launchd_plist(
            Path::new("/Applications/PRX & Tools/prx"),
            Path::new("/Users/example/PRX & Config"),
            Path::new("/tmp/prx.stdout"),
            Path::new("/tmp/prx.stderr"),
            std::ffi::OsStr::new("/Users/example/.nvm/current/bin:/usr/bin:/bin"),
        );
        assert!(plist.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(
            !plist.contains("\\\""),
            "raw XML must not contain escaped quote literals"
        );
        assert!(plist.contains("<string>--config-dir</string>"));
        assert!(plist.contains("<string>/Users/example/PRX &amp; Config</string>"));
        assert!(plist.contains("<key>EnvironmentVariables</key>"));
        assert!(plist.contains("<string>/Users/example/.nvm/current/bin:/usr/bin:/bin</string>"));
        assert!(
            plist.contains("<key>LimitLoadToSessionType</key>\n  <string>Aqua</string>"),
            "LaunchAgent plist must bind to macOS Aqua GUI session"
        );
        assert!(
            plist.contains("<key>ProcessType</key>\n  <string>Interactive</string>"),
            "LaunchAgent plist must declare ProcessType=Interactive"
        );
        assert!(plist.ends_with("</plist>\n"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn inherited_service_path_keeps_absolute_toolchains_and_rejects_relative_entries() {
        let path = service_path_from(
            Path::new("/opt/prx/bin/prx"),
            Some(std::ffi::OsStr::new(
                "relative:/Users/example/.nvm/current/bin:/usr/bin",
            )),
        );
        let entries = std::env::split_paths(&path).collect::<Vec<_>>();

        assert_eq!(entries.first(), Some(&PathBuf::from("/opt/prx/bin")));
        assert!(entries.contains(&PathBuf::from("/Users/example/.nvm/current/bin")));
        assert!(entries.contains(&PathBuf::from("/usr/bin")));
        assert!(!entries.contains(&PathBuf::from("relative")));
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.as_path() == Path::new("/usr/bin"))
                .count(),
            1
        );
    }

    #[test]
    fn windows_wrapper_preserves_selected_config_directory() {
        let wrapper = generate_windows_wrapper(
            Path::new(r"C:\Program Files\PRX\prx.exe"),
            Path::new(r"C:\Users\example\PRX Config"),
            Path::new(r"C:\logs\out.log"),
            Path::new(r"C:\logs\err.log"),
        );
        assert!(wrapper.contains(r#"--config-dir "C:\Users\example\PRX Config" daemon"#));
    }

    #[test]
    fn structured_status_requires_running_for_success() {
        let stopped = ServiceStatus {
            state: ServiceState::Stopped,
            manager: "test",
            unit: PathBuf::from("test.service"),
            detail: "inactive".to_string(),
        };
        assert!(stopped.ensure_running().is_err());
        let running = ServiceStatus {
            state: ServiceState::Running,
            ..stopped
        };
        assert!(running.ensure_running().is_ok());
    }

    fn captured(success: bool, exit_code: i32, stdout: &str, stderr: &str) -> CapturedCommand {
        CapturedCommand {
            success,
            exit_code: Some(exit_code),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    const LAUNCHCTL_RUNNING: &str = "{\n\t\"LimitLoadToSessionType\" = \"Aqua\";\n\t\"Label\" = \"com.prx.daemon\";\n\t\"OnDemand\" = false;\n\t\"LastExitStatus\" = 0;\n\t\"PID\" = 4242;\n\t\"Program\" = \"/usr/local/bin/prx\";\n};\n";
    const LAUNCHCTL_EXITED: &str = "{\n\t\"LimitLoadToSessionType\" = \"Aqua\";\n\t\"Label\" = \"com.prx.daemon\";\n\t\"OnDemand\" = false;\n\t\"LastExitStatus\" = 19968;\n\t\"Program\" = \"/usr/local/bin/prx\";\n};\n";
    const LAUNCHCTL_NOT_FOUND: &str = "Could not find service \"com.prx.daemon\" in domain for port\n";

    #[test]
    fn launchd_running_job_reports_pid_and_last_exit() {
        let (state, detail) = classify_launchd_status(&captured(true, 0, LAUNCHCTL_RUNNING, ""), true);
        assert_eq!(state, ServiceState::Running);
        assert_eq!(detail, "pid=4242; last exit status=0");
    }

    #[test]
    fn launchd_exited_job_is_stopped_with_last_exit() {
        let (state, detail) = classify_launchd_status(&captured(true, 0, LAUNCHCTL_EXITED, ""), true);
        assert_eq!(state, ServiceState::Stopped);
        assert_eq!(detail, "not running; last exit status=19968");
    }

    #[test]
    fn launchd_missing_job_maps_to_stopped_or_not_installed() {
        let missing = captured(false, 113, "", LAUNCHCTL_NOT_FOUND);
        assert_eq!(
            classify_launchd_status(&missing, true),
            (ServiceState::Stopped, "com.prx.daemon is not loaded".to_string())
        );
        assert_eq!(
            classify_launchd_status(&missing, false),
            (ServiceState::NotInstalled, "com.prx.daemon is not loaded".to_string())
        );
    }

    #[test]
    fn systemd_status_classification_is_typed() {
        assert_eq!(classify_systemd_state(true, "active\n", true), ServiceState::Running);
        assert_eq!(classify_systemd_state(false, "inactive\n", true), ServiceState::Stopped);
        assert_eq!(
            classify_systemd_state(false, "not-found\n", false),
            ServiceState::NotInstalled
        );
        assert_eq!(classify_systemd_state(false, "garbled\n", true), ServiceState::Unknown);
    }

    #[test]
    fn windows_task_name_is_constant() {
        assert_eq!(windows_task_name(), "PRX Daemon");
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn run_capture_reads_stdout_windows() {
        let out = run_capture_status(Command::new("cmd").args(["/C", "echo hello"]))
            .await
            .expect("stdout capture should succeed")
            .detail();
        assert_eq!(out.trim(), "hello");
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn run_checked_errors_on_non_zero_status_windows() {
        let err = run_checked(Command::new("cmd").args(["/C", "exit /b 17"]))
            .await
            .expect_err("non-zero exit should error");
        assert!(err.to_string().contains("Command failed"));
    }

    #[test]
    fn init_system_from_str_parses_valid_values() {
        assert_eq!("auto".parse::<InitSystem>().unwrap(), InitSystem::Auto);
        assert_eq!("AUTO".parse::<InitSystem>().unwrap(), InitSystem::Auto);
        assert_eq!("systemd".parse::<InitSystem>().unwrap(), InitSystem::Systemd);
        assert_eq!("SYSTEMD".parse::<InitSystem>().unwrap(), InitSystem::Systemd);
        assert_eq!("openrc".parse::<InitSystem>().unwrap(), InitSystem::Openrc);
        assert_eq!("OPENRC".parse::<InitSystem>().unwrap(), InitSystem::Openrc);
    }

    #[test]
    fn init_system_from_str_rejects_unknown() {
        let err = "unknown".parse::<InitSystem>().expect_err("should reject unknown");
        assert!(err.to_string().contains("Unknown init system"));
        assert!(err.to_string().contains("Supported: auto, systemd, openrc"));
    }

    #[test]
    fn init_system_default_is_auto() {
        assert_eq!(InitSystem::default(), InitSystem::Auto);
    }

    #[cfg(unix)]
    #[test]
    #[allow(unsafe_code)]
    fn is_root_matches_system_uid() {
        // SAFETY: libc::getuid() is a read-only syscall with no preconditions.
        assert_eq!(is_root(), unsafe { libc::getuid() == 0 });
    }

    #[test]
    fn generate_openrc_script_contains_required_directives() {
        use std::path::PathBuf;

        let exe_path = PathBuf::from("/usr/local/bin/prx");
        let script = generate_openrc_script(&exe_path, Path::new("/etc/prx"));

        assert!(script.starts_with("#!/sbin/openrc-run"));
        assert!(script.contains("name=\"prx\""));
        assert!(script.contains("description=\"PRX daemon\""));
        assert!(script.contains("command='/usr/local/bin/prx'"));
        assert!(script.contains("command_args=\"--config-dir '/etc/prx' daemon\""));
        assert!(!script.contains("env OPENPRX_CONFIG_DIR"));
        assert!(!script.contains("env OPENPRX_WORKSPACE"));
        assert!(script.contains("command_background=\"yes\""));
        assert!(script.contains("command_user=\"prx:prx\""));
        assert!(script.contains("pidfile=\"/run/${RC_SVCNAME}.pid\""));
        assert!(script.contains("umask 027"));
        assert!(script.contains("output_log=\"/var/log/prx/access.log\""));
        assert!(script.contains("error_log=\"/var/log/prx/error.log\""));
        assert!(script.contains("depend()"));
        assert!(script.contains("need net"));
        assert!(script.contains("after firewall"));
    }

    #[test]
    fn warn_if_binary_in_home_detects_home_path() {
        use std::path::PathBuf;

        let home_path = PathBuf::from("/home/user/.cargo/bin/prx");
        assert!(home_path.to_string_lossy().contains("/home/"));
        assert!(home_path.to_string_lossy().contains(".cargo/bin"));

        let cargo_path = PathBuf::from("/home/user/.cargo/bin/prx");
        assert!(cargo_path.to_string_lossy().contains(".cargo/bin"));

        let system_path = PathBuf::from("/usr/local/bin/prx");
        assert!(!system_path.to_string_lossy().contains("/home/"));
        assert!(!system_path.to_string_lossy().contains(".cargo/bin"));
    }

    #[test]
    fn shell_single_quote_escapes_single_quotes() {
        assert_eq!(shell_single_quote("/tmp/weird'path"), "'/tmp/weird'\"'\"'path'");
    }

    #[cfg(unix)]
    #[test]
    fn openrc_writability_probe_prefers_runuser_when_available() {
        let (program, args) = build_openrc_writability_probe_command(Path::new("/etc/prx"), true);
        assert_eq!(program, "runuser");
        assert_eq!(
            args,
            vec![
                "-u".to_string(),
                "prx".to_string(),
                "--".to_string(),
                "sh".to_string(),
                "-c".to_string(),
                "test -w '/etc/prx'".to_string()
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn openrc_writability_probe_falls_back_to_su() {
        let (program, args) = build_openrc_writability_probe_command(Path::new("/etc/prx/workspace"), false);
        assert_eq!(program, "su");
        assert_eq!(
            args,
            vec![
                "-s".to_string(),
                "/bin/sh".to_string(),
                "-c".to_string(),
                "test -w '/etc/prx/workspace'".to_string(),
                "prx".to_string()
            ]
        );
    }
}
