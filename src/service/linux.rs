//! Linux `systemd --user` and `OpenRC` service unit generation, provisioning, and lifecycle control.

use super::common::{
    InitSystem, ServiceState, ServiceStatus, build_service_env_path, config_root_dir, exec_captured, exec_checked,
};
use crate::config::Config;
use anyhow::{Context, Result, bail};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use tokio::process::Command;

const SYSTEMD_UNIT_NAME: &str = "prx.service";
const OPENRC_INIT_PATH: &str = "/etc/init.d/prx";
const OPENRC_ETC_DIR: &str = "/etc/prx";
const OPENRC_LOG_DIR: &str = "/var/log/prx";
const SYSTEMD_GUI_PASS_ENV: &str = "DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS";

#[cfg(target_os = "linux")]
pub(super) fn probe_active_init() -> Result<InitSystem> {
    if Path::new("/run/systemd/system").exists() {
        return Ok(InitSystem::Systemd);
    }
    if Path::new("/run/openrc").exists()
        && (Path::new("/sbin/openrc-run").exists() || which::which("rc-service").is_ok())
    {
        return Ok(InitSystem::Openrc);
    }
    bail!("Could not detect init system. Supported: systemd, OpenRC. Use --service-init to specify manually.")
}

pub(super) fn systemd_user_unit_path(config: &Config) -> Result<PathBuf> {
    let _ = config;
    let home_dir = crate::config::user_home_dir().context("Unable to resolve user home directory")?;
    Ok(home_dir
        .join(".config")
        .join("systemd")
        .join("user")
        .join(SYSTEMD_UNIT_NAME))
}

pub(super) fn preview_linux_service(config: &Config, backend: InitSystem) -> Result<String> {
    match backend {
        InitSystem::Systemd => {
            let unit_file = systemd_user_unit_path(config)?;
            let binary = std::env::current_exe().context("Unable to determine current prx executable path")?;
            let env_path = build_service_env_path(&binary);
            let content = render_systemd_user_unit(&binary, config_root_dir(config)?, &env_path);
            Ok(format!("# Dry run: would write {}\n{content}", unit_file.display()))
        }
        InitSystem::Openrc => {
            let binary = select_openrc_binary()?;
            let script = render_openrc_init_script(&binary, Path::new(OPENRC_ETC_DIR));
            Ok(format!("# Dry run: would write {OPENRC_INIT_PATH}\n{script}"))
        }
        InitSystem::Auto => bail!("InitSystem::Auto must be resolved prior to Linux preview"),
    }
}

pub(super) async fn install_linux_service(config: &Config, backend: InitSystem) -> Result<()> {
    match backend {
        InitSystem::Systemd => install_systemd_user(config).await,
        InitSystem::Openrc => install_openrc_system(config).await,
        InitSystem::Auto => bail!("InitSystem::Auto must be resolved prior to Linux install"),
    }
}

async fn install_systemd_user(config: &Config) -> Result<()> {
    let unit_file = systemd_user_unit_path(config)?;
    if let Some(unit_dir) = unit_file.parent() {
        fs::create_dir_all(unit_dir)?;
    }

    let binary = std::env::current_exe().context("Unable to determine current prx executable path")?;
    let env_path = build_service_env_path(&binary);
    let content = render_systemd_user_unit(&binary, config_root_dir(config)?, &env_path);

    fs::write(&unit_file, content)?;
    exec_checked(Command::new("systemctl").args(["--user", "daemon-reload"])).await?;
    exec_checked(Command::new("systemctl").args(["--user", "enable", SYSTEMD_UNIT_NAME])).await?;
    println!("✅ Installed systemd user service: {}", unit_file.display());
    println!("   Start with: prx service start");
    Ok(())
}

pub(super) async fn start_linux_service(backend: InitSystem) -> Result<()> {
    match backend {
        InitSystem::Systemd => {
            exec_checked(Command::new("systemctl").args(["--user", "daemon-reload"])).await?;
            exec_checked(Command::new("systemctl").args(["--user", "start", SYSTEMD_UNIT_NAME])).await?;
        }
        InitSystem::Openrc => {
            exec_checked(Command::new("rc-service").args(["prx", "start"])).await?;
        }
        InitSystem::Auto => bail!("InitSystem::Auto must be resolved prior to Linux start"),
    }
    println!("✅ Service started");
    Ok(())
}

pub(super) async fn stop_linux_service(backend: InitSystem) -> Result<()> {
    match backend {
        InitSystem::Systemd => {
            exec_checked(Command::new("systemctl").args(["--user", "stop", SYSTEMD_UNIT_NAME])).await?;
        }
        InitSystem::Openrc => {
            exec_checked(Command::new("rc-service").args(["prx", "stop"])).await?;
        }
        InitSystem::Auto => bail!("InitSystem::Auto must be resolved prior to Linux stop"),
    }
    println!("✅ Service stopped");
    Ok(())
}

pub(super) async fn restart_linux_service(backend: InitSystem) -> Result<()> {
    match backend {
        InitSystem::Systemd => {
            exec_checked(Command::new("systemctl").args(["--user", "daemon-reload"])).await?;
            exec_checked(Command::new("systemctl").args(["--user", "restart", SYSTEMD_UNIT_NAME])).await?;
        }
        InitSystem::Openrc => {
            exec_checked(Command::new("rc-service").args(["prx", "restart"])).await?;
        }
        InitSystem::Auto => bail!("InitSystem::Auto must be resolved prior to Linux restart"),
    }
    println!("✅ Service restarted");
    Ok(())
}

pub(super) async fn status_linux_service(config: &Config, backend: InitSystem) -> Result<ServiceStatus> {
    match backend {
        InitSystem::Systemd => {
            let unit_file = systemd_user_unit_path(config)?;
            let result =
                exec_captured(Command::new("systemctl").args(["--user", "is-active", SYSTEMD_UNIT_NAME])).await?;
            let state = evaluate_systemd_state(result.succeeded, &result.stdout_text, unit_file.is_file());
            Ok(ServiceStatus {
                state,
                manager: "systemd-user",
                unit: unit_file,
                detail: result.summary_line(),
            })
        }
        InitSystem::Openrc => {
            let script_file = PathBuf::from(OPENRC_INIT_PATH);
            if !script_file.is_file() {
                return Ok(ServiceStatus {
                    state: ServiceState::NotInstalled,
                    manager: "openrc",
                    unit: script_file,
                    detail: "init script is missing".into(),
                });
            }
            let result = exec_captured(Command::new("rc-service").args(["prx", "status"])).await?;
            let detail = result.summary_line();
            let lower = detail.to_ascii_lowercase();
            let state = if result.succeeded && lower.contains("started") {
                ServiceState::Running
            } else if lower.contains("stopped") || lower.contains("crashed") {
                ServiceState::Stopped
            } else {
                ServiceState::Unknown
            };
            Ok(ServiceStatus {
                state,
                manager: "openrc",
                unit: script_file,
                detail,
            })
        }
        InitSystem::Auto => bail!("InitSystem::Auto must be resolved prior to Linux status"),
    }
}

pub(super) async fn uninstall_linux_service(config: &Config, backend: InitSystem) -> Result<()> {
    match backend {
        InitSystem::Systemd => {
            let unit_file = systemd_user_unit_path(config)?;
            if unit_file.exists() {
                fs::remove_file(&unit_file)
                    .with_context(|| format!("Unable to remove systemd unit {}", unit_file.display()))?;
            }
            exec_checked(Command::new("systemctl").args(["--user", "daemon-reload"])).await?;
            println!("✅ Service uninstalled ({})", unit_file.display());
        }
        InitSystem::Openrc => {
            let script_file = Path::new(OPENRC_INIT_PATH);
            if script_file.exists() {
                exec_checked(Command::new("rc-update").args(["del", "prx", "default"])).await?;
                fs::remove_file(script_file)
                    .with_context(|| format!("Unable to remove OpenRC script {}", script_file.display()))?;
            }
            println!("✅ Service uninstalled ({OPENRC_INIT_PATH})");
        }
        InitSystem::Auto => bail!("InitSystem::Auto must be resolved prior to Linux uninstall"),
    }
    Ok(())
}

pub(super) fn render_systemd_user_unit(binary: &Path, cfg_dir: &Path, env_path: &OsStr) -> String {
    let quoted_path_env = quote_systemd_token(&format!("PATH={}", env_path.to_string_lossy()));
    let quoted_bin = quote_systemd_token(&binary.to_string_lossy());
    let quoted_cfg = quote_systemd_token(&cfg_dir.to_string_lossy());

    format!(
        concat!(
            "[Unit]\n",
            "Description=PRX daemon\n",
            "After=network.target\n\n",
            "[Service]\n",
            "Type=notify\n",
            "NotifyAccess=main\n",
            "WatchdogSec=30s\n",
            "Environment={path_env}\n",
            "PassEnvironment={gui_env}\n",
            "ExecStart={bin} --config-dir {cfg} daemon\n",
            "Restart=always\n",
            "RestartSec=3\n\n",
            "[Install]\n",
            "WantedBy=default.target\n",
        ),
        path_env = quoted_path_env,
        gui_env = SYSTEMD_GUI_PASS_ENV,
        bin = quoted_bin,
        cfg = quoted_cfg,
    )
}

fn quote_systemd_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

pub(super) fn evaluate_systemd_state(succeeded: bool, stdout_text: &str, unit_present: bool) -> ServiceState {
    let tag = stdout_text.trim().to_ascii_lowercase();
    if succeeded && tag == "active" {
        ServiceState::Running
    } else if !unit_present || matches!(tag.as_str(), "unknown" | "not-found") {
        ServiceState::NotInstalled
    } else if matches!(tag.as_str(), "inactive" | "failed" | "activating" | "deactivating") {
        ServiceState::Stopped
    } else {
        ServiceState::Unknown
    }
}

pub(super) fn render_openrc_init_script(binary: &Path, cfg_dir: &Path) -> String {
    let quoted_bin = quote_posix_single(&binary.to_string_lossy());
    let quoted_cfg = quote_posix_single(&cfg_dir.to_string_lossy());

    format!(
        concat!(
            "#!/sbin/openrc-run\n\n",
            "name=\"prx\"\n",
            "description=\"PRX daemon\"\n\n",
            "command={bin}\n",
            "command_args=\"--config-dir {cfg} daemon\"\n",
            "command_background=\"yes\"\n",
            "command_user=\"prx:prx\"\n",
            "pidfile=\"/run/${{RC_SVCNAME}}.pid\"\n",
            "umask 027\n",
            "output_log=\"/var/log/prx/access.log\"\n",
            "error_log=\"/var/log/prx/error.log\"\n\n",
            "depend() {{\n",
            "    need net\n",
            "    after firewall\n",
            "}}\n",
        ),
        bin = quoted_bin,
        cfg = quoted_cfg,
    )
}

pub(super) fn quote_posix_single(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

fn select_openrc_binary() -> Result<PathBuf> {
    let system_bin = Path::new("/usr/local/bin/prx");
    if system_bin.exists() {
        return Ok(system_bin.to_path_buf());
    }
    std::env::current_exe().context("Unable to determine current prx executable path")
}

#[cfg(unix)]
fn running_as_root() -> bool {
    rustix::process::getuid().as_raw() == 0
}

#[cfg(not(unix))]
fn running_as_root() -> bool {
    false
}

fn warn_if_user_scoped_binary(binary: &Path) {
    let text = binary.to_string_lossy();
    if text.contains("/home/") || text.contains(".cargo/bin") {
        eprintln!(
            "⚠️  Warning: Binary path '{}' appears to be inside a user home directory.\n\
             For a system-wide OpenRC service, install to /usr/local/bin:\n\
             sudo cp '{}' /usr/local/bin/prx",
            binary.display(),
            binary.display()
        );
    }
}

async fn validate_prx_system_account() -> Result<()> {
    let probe = Command::new("getent")
        .args(["passwd", "prx"])
        .kill_on_drop(true)
        .output()
        .await;

    let Ok(out) = probe else {
        return Ok(());
    };
    if !out.status.success() {
        return Ok(());
    }

    let alpine = Path::new("/etc/alpine-release").exists();
    let (remove_hint, create_hint) = if alpine {
        (
            "deluser prx && delgroup prx",
            "addgroup -S prx && adduser -S -s /sbin/nologin -H -D -G prx prx",
        )
    } else {
        ("userdel prx", "useradd -r -s /sbin/nologin prx")
    };

    let row = String::from_utf8_lossy(&out.stdout);
    let cols: Vec<&str> = row.split(':').collect();
    if let &[_, _, raw_uid, _raw_gid, _, home_col, shell_col, ..] = cols.as_slice() {
        if raw_uid.parse::<u32>().unwrap_or(999) >= 1000 {
            bail!(
                "User 'prx' exists with non-system UID {raw_uid} (expected < 1000).\n\
                 Recreate with: sudo {remove_hint} && sudo {create_hint}"
            );
        }
        if !shell_col.contains("nologin") && !shell_col.contains("false") {
            bail!(
                "User 'prx' has interactive login shell '{shell_col}' (expected nologin/false).\n\
                 Recreate with: sudo {remove_hint} && sudo {create_hint}"
            );
        }
        if home_col != "/var/lib/prx" && home_col != "/nonexistent" {
            eprintln!("⚠️  Warning: prx system user home is '{home_col}' (expected /var/lib/prx or /nonexistent)");
        }
    }
    Ok(())
}

async fn provision_prx_system_account() -> Result<()> {
    let existing = Command::new("getent")
        .args(["passwd", "prx"])
        .kill_on_drop(true)
        .output()
        .await;
    if let Ok(out) = existing
        && out.status.success()
    {
        return validate_prx_system_account().await;
    }

    if Path::new("/etc/alpine-release").exists() {
        let group_probe = Command::new("getent")
            .args(["group", "prx"])
            .kill_on_drop(true)
            .output()
            .await;
        let has_group = group_probe.is_ok_and(|o| o.status.success());

        if !has_group {
            let group_create = Command::new("addgroup")
                .args(["-S", "prx"])
                .kill_on_drop(true)
                .output()
                .await
                .context("Failed to spawn addgroup for prx")?;
            if !group_create.status.success() {
                bail!(
                    "Failed to create prx system group: {}",
                    String::from_utf8_lossy(&group_create.stderr).trim()
                );
            }
            println!("✅ Created system group: prx");
        }

        let user_create = Command::new("adduser")
            .args(["-S", "-s", "/sbin/nologin", "-H", "-D", "-G", "prx", "prx"])
            .kill_on_drop(true)
            .output()
            .await
            .context("Failed to spawn adduser for prx")?;
        if !user_create.status.success() {
            bail!(
                "Failed to create prx system user: {}",
                String::from_utf8_lossy(&user_create.stderr).trim()
            );
        }
    } else {
        let user_create = Command::new("useradd")
            .args(["-r", "-s", "/sbin/nologin", "prx"])
            .kill_on_drop(true)
            .output()
            .await
            .context("Failed to spawn useradd for prx")?;
        if !user_create.status.success() {
            bail!(
                "Failed to create prx system user: {}",
                String::from_utf8_lossy(&user_create.stderr).trim()
            );
        }
    }

    println!("✅ Created system user: prx");
    Ok(())
}

#[cfg(unix)]
async fn assign_prx_owner(target: &Path) -> Result<()> {
    let out = Command::new("chown")
        .args(["prx:prx", &target.to_string_lossy()])
        .kill_on_drop(true)
        .output()
        .await
        .context("Failed to run chown")?;
    if !out.status.success() {
        bail!(
            "Failed to assign prx:prx ownership on {}: {}",
            target.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(not(unix))]
async fn assign_prx_owner(_target: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
async fn assign_prx_owner_tree(target: &Path) -> Result<()> {
    let out = Command::new("chown")
        .args(["-R", "prx:prx", &target.to_string_lossy()])
        .kill_on_drop(true)
        .output()
        .await
        .context("Failed to run recursive chown")?;
    if !out.status.success() {
        bail!(
            "Failed to recursively assign prx:prx ownership on {}: {}",
            target.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(not(unix))]
async fn assign_prx_owner_tree(_target: &Path) -> Result<()> {
    Ok(())
}

fn clone_missing_tree(src_dir: &Path, dst_dir: &Path) -> Result<()> {
    fs::create_dir_all(dst_dir).with_context(|| format!("Unable to create target directory {}", dst_dir.display()))?;

    for item in fs::read_dir(src_dir).with_context(|| format!("Unable to list directory {}", src_dir.display()))? {
        let item = item?;
        let from_path = item.path();
        let to_path = dst_dir.join(item.file_name());
        let kind = item
            .file_type()
            .with_context(|| format!("Unable to stat {}", from_path.display()))?;

        if kind.is_dir() {
            clone_missing_tree(&from_path, &to_path)?;
        } else if kind.is_file() && !to_path.exists() {
            fs::copy(&from_path, &to_path).with_context(|| {
                format!(
                    "Unable to copy runtime state file {} -> {}",
                    from_path.display(),
                    to_path.display()
                )
            })?;
        }
    }
    Ok(())
}

async fn invoking_user_state_dir() -> Option<PathBuf> {
    let invoker = std::env::var("SUDO_USER")
        .ok()
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty() && u != "root");

    if let Some(username) = invoker
        && let Ok(passwd_out) = Command::new("getent")
            .args(["passwd", &username])
            .kill_on_drop(true)
            .output()
            .await
        && passwd_out.status.success()
    {
        let row = String::from_utf8_lossy(&passwd_out.stdout);
        if let Some(home_dir) = row.trim().split(':').nth(5) {
            return Some(PathBuf::from(home_dir).join(".openprx"));
        }
    }

    crate::config::user_home_dir().map(|home| home.join(".openprx"))
}

async fn seed_openrc_config_from_invoker(etc_dir: &Path) -> Result<()> {
    let dest_toml = etc_dir.join("config.toml");
    if dest_toml.exists() {
        println!("✅ Reusing existing OpenRC config at {}", dest_toml.display());
        return Ok(());
    }

    let Some(user_state) = invoking_user_state_dir().await else {
        return Ok(());
    };
    if !user_state.join("config.toml").exists() {
        return Ok(());
    }

    clone_missing_tree(&user_state, etc_dir)?;
    println!(
        "✅ Migrated runtime state from {} to {}",
        user_state.display(),
        etc_dir.display()
    );
    Ok(())
}

#[cfg(unix)]
pub(super) fn build_openrc_write_probe(dir: &Path, prefer_runuser: bool) -> (String, Vec<String>) {
    let shell_expr = format!("test -w {}", quote_posix_single(&dir.to_string_lossy()));
    if prefer_runuser {
        (
            "runuser".into(),
            vec![
                "-u".into(),
                "prx".into(),
                "--".into(),
                "sh".into(),
                "-c".into(),
                shell_expr,
            ],
        )
    } else {
        (
            "su".into(),
            vec!["-s".into(), "/bin/sh".into(), "-c".into(), shell_expr, "prx".into()],
        )
    }
}

#[cfg(unix)]
async fn verify_openrc_dir_writable(dir: &Path) -> Result<()> {
    let prefer_runuser = which::which("runuser").is_ok();
    let (binary, argv) = build_openrc_write_probe(dir, prefer_runuser);
    let out = Command::new(&binary)
        .args(argv.iter().map(String::as_str))
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("Unable to verify OpenRC write permission for {}", dir.display()))?;

    if !out.status.success() {
        let stderr_text = String::from_utf8_lossy(&out.stderr);
        let reason = match stderr_text.trim() {
            "" => "write-access probe failed",
            non_empty => non_empty,
        };
        bail!(
            "OpenRC runtime user 'prx' cannot write {} ({reason}). Re-run `sudo prx service install` and ensure ownership is prx:prx.",
            dir.display()
        );
    }
    Ok(())
}

#[cfg(unix)]
async fn verify_openrc_dirs_writable(etc_dir: &Path, workspace_dir: &Path, log_dir: &Path) -> Result<()> {
    for candidate in [etc_dir, workspace_dir, log_dir] {
        verify_openrc_dir_writable(candidate).await?;
    }
    Ok(())
}

#[cfg(not(unix))]
async fn verify_openrc_dirs_writable(_etc_dir: &Path, _workspace_dir: &Path, _log_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn apply_unix_mode(target: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(target, fs::Permissions::from_mode(mode))
        .with_context(|| format!("Unable to set mode {mode:#o} on {}", target.display()))
}

#[cfg(not(unix))]
fn apply_unix_mode(_target: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

async fn install_openrc_system(config: &Config) -> Result<()> {
    let _ = config;
    if !running_as_root() {
        bail!(
            "OpenRC service installation requires root privileges.\n\
             Please run with sudo: sudo prx service install"
        );
    }

    provision_prx_system_account().await?;

    let binary = select_openrc_binary()?;
    warn_if_user_scoped_binary(&binary);

    let etc_dir = Path::new(OPENRC_ETC_DIR);
    let workspace_dir = etc_dir.join("workspace");
    let log_dir = Path::new(OPENRC_LOG_DIR);

    if !etc_dir.exists() {
        fs::create_dir_all(etc_dir).with_context(|| format!("Unable to create {}", etc_dir.display()))?;
        apply_unix_mode(etc_dir, 0o755)?;
        println!("✅ Created directory: {}", etc_dir.display());
    }

    seed_openrc_config_from_invoker(etc_dir).await?;

    if !workspace_dir.exists() {
        fs::create_dir_all(&workspace_dir).with_context(|| format!("Unable to create {}", workspace_dir.display()))?;
        apply_unix_mode(&workspace_dir, 0o750)?;
        assign_prx_owner(&workspace_dir).await?;
        println!("✅ Created directory: {} (owned by prx:prx)", workspace_dir.display());
    }

    apply_unix_mode(&workspace_dir, 0o750)?;
    apply_unix_mode(etc_dir, 0o755)?;

    for secret_name in ["config.toml", ".secret_key"] {
        let candidate = etc_dir.join(secret_name);
        if candidate.exists() {
            apply_unix_mode(&candidate, 0o600)?;
        }
    }

    assign_prx_owner_tree(etc_dir).await?;

    let fresh_logs = !log_dir.exists();
    if fresh_logs {
        fs::create_dir_all(log_dir).with_context(|| format!("Unable to create {}", log_dir.display()))?;
        apply_unix_mode(log_dir, 0o750)?;
    }
    assign_prx_owner(log_dir).await?;

    verify_openrc_dirs_writable(etc_dir, &workspace_dir, log_dir).await?;

    if fresh_logs {
        println!("✅ Created directory: {} (owned by prx:prx)", log_dir.display());
    }

    let script_body = render_openrc_init_script(&binary, etc_dir);
    let script_path = Path::new(OPENRC_INIT_PATH);
    fs::write(script_path, script_body).with_context(|| format!("Unable to write {}", script_path.display()))?;
    apply_unix_mode(script_path, 0o755)?;

    exec_checked(Command::new("rc-update").args(["add", "prx", "default"])).await?;
    println!("✅ Installed OpenRC service: {OPENRC_INIT_PATH}");
    println!("   Config path: /etc/prx/config.toml");
    println!("   Start with: sudo prx service start");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn systemd_unit_path_targets_user_systemd_directory() {
        let resolved = systemd_user_unit_path(&Config::default()).expect("test: user home");
        assert!(
            resolved.to_string_lossy().ends_with(".config/systemd/user/prx.service"),
            "systemd user unit must live under ~/.config/systemd/user/prx.service"
        );
    }

    #[test]
    fn systemd_unit_renders_notify_watchdog_gui_env_and_selected_config_dir() {
        let rendered = render_systemd_user_unit(
            Path::new("/usr/local/bin/prx"),
            Path::new("/opt/prx-selected"),
            OsStr::new("/toolchain/bin:/usr/bin:/bin"),
        );

        assert!(rendered.contains("Type=notify"));
        assert!(rendered.contains("NotifyAccess=main"));
        assert!(rendered.contains("WatchdogSec=30s"));
        assert!(rendered.contains("Environment=\"PATH=/toolchain/bin:/usr/bin:/bin\""));
        assert!(
            rendered.contains("PassEnvironment=DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS"),
            "systemd user unit must forward desktop GUI session variables"
        );
        assert!(rendered.contains("ExecStart=\"/usr/local/bin/prx\" --config-dir \"/opt/prx-selected\" daemon"));
        assert!(!rendered.contains("Type=simple"));
    }

    #[test]
    fn systemd_state_classifier_maps_systemctl_outputs() {
        assert_eq!(evaluate_systemd_state(true, "active\n", true), ServiceState::Running);
        assert_eq!(evaluate_systemd_state(false, "inactive\n", true), ServiceState::Stopped);
        assert_eq!(
            evaluate_systemd_state(false, "not-found\n", false),
            ServiceState::NotInstalled
        );
        assert_eq!(
            evaluate_systemd_state(false, "unexpected\n", true),
            ServiceState::Unknown
        );
    }

    #[test]
    fn openrc_script_renders_expected_openrc_run_directives() {
        let script = render_openrc_init_script(Path::new("/usr/local/bin/prx"), Path::new("/etc/prx"));
        assert!(script.starts_with("#!/sbin/openrc-run"));
        assert!(script.contains("name=\"prx\""));
        assert!(script.contains("description=\"PRX daemon\""));
        assert!(script.contains("command='/usr/local/bin/prx'"));
        assert!(script.contains("command_args=\"--config-dir '/etc/prx' daemon\""));
        assert!(script.contains("command_background=\"yes\""));
        assert!(script.contains("command_user=\"prx:prx\""));
        assert!(script.contains("pidfile=\"/run/${RC_SVCNAME}.pid\""));
        assert!(script.contains("umask 027"));
        assert!(script.contains("output_log=\"/var/log/prx/access.log\""));
        assert!(script.contains("error_log=\"/var/log/prx/error.log\""));
        assert!(script.contains("need net"));
        assert!(script.contains("after firewall"));
    }

    #[test]
    fn posix_single_quoting_escapes_embedded_apostrophes() {
        assert_eq!(
            quote_posix_single("/opt/path'with'quote"),
            "'/opt/path'\"'\"'with'\"'\"'quote'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn openrc_write_probe_selects_runuser_or_su() {
        let (prog_ru, args_ru) = build_openrc_write_probe(Path::new("/etc/prx"), true);
        assert_eq!(prog_ru, "runuser");
        assert_eq!(
            args_ru,
            vec!["-u", "prx", "--", "sh", "-c", "test -w '/etc/prx'"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );

        let (prog_su, args_su) = build_openrc_write_probe(Path::new("/etc/prx/workspace"), false);
        assert_eq!(prog_su, "su");
        assert_eq!(
            args_su,
            vec!["-s", "/bin/sh", "-c", "test -w '/etc/prx/workspace'", "prx"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
    }

    #[cfg(unix)]
    #[test]
    fn root_uid_check_agrees_with_rustix_uid() {
        assert_eq!(running_as_root(), rustix::process::getuid().as_raw() == 0);
    }
}
