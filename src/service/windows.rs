//! Windows Task Scheduler (`schtasks`) wrapper script and service lifecycle management.

use super::common::{ServiceState, ServiceStatus, config_root_dir, exec_captured, exec_checked};
use crate::config::Config;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use tokio::process::Command;

pub(super) const WINDOWS_TASK_LABEL: &str = "PRX Daemon";
const WRAPPER_SCRIPT_NAME: &str = "prx-daemon.cmd";

pub(super) fn preview_windows_task(config: &Config) -> Result<String> {
    let binary = std::env::current_exe().context("Unable to determine current prx executable path")?;
    let cfg_dir = config_root_dir(config)?;
    let log_dir = cfg_dir.join("logs");
    let cmd_file = log_dir.join(WRAPPER_SCRIPT_NAME);
    let body = render_windows_cmd_wrapper(
        &binary,
        cfg_dir,
        &log_dir.join("daemon.stdout.log"),
        &log_dir.join("daemon.stderr.log"),
    );
    Ok(format!(
        "# Dry run: would write {} and register scheduled task \"{WINDOWS_TASK_LABEL}\"\n{body}",
        cmd_file.display()
    ))
}

pub(super) async fn install_windows_task(config: &Config) -> Result<()> {
    let binary = std::env::current_exe().context("Unable to determine current prx executable path")?;
    let cfg_dir = config_root_dir(config)?;
    let log_dir = cfg_dir.join("logs");
    fs::create_dir_all(&log_dir)?;

    let cmd_file = log_dir.join(WRAPPER_SCRIPT_NAME);
    let body = render_windows_cmd_wrapper(
        &binary,
        cfg_dir,
        &log_dir.join("daemon.stdout.log"),
        &log_dir.join("daemon.stderr.log"),
    );
    fs::write(&cmd_file, &body)?;

    let quoted_runner = format!("\"{}\"", cmd_file.display());
    exec_checked(Command::new("schtasks").args([
        "/Create",
        "/TN",
        WINDOWS_TASK_LABEL,
        "/SC",
        "ONLOGON",
        "/TR",
        &quoted_runner,
        "/RL",
        "HIGHEST",
        "/F",
    ]))
    .await?;

    println!("✅ Installed Windows scheduled task: {WINDOWS_TASK_LABEL}");
    println!("   Wrapper: {}", cmd_file.display());
    println!("   Logs: {}", log_dir.display());
    println!("   Start with: prx service start");
    Ok(())
}

pub(super) async fn start_windows_task() -> Result<()> {
    exec_checked(Command::new("schtasks").args(["/Run", "/TN", WINDOWS_TASK_LABEL])).await?;
    println!("✅ Service started");
    Ok(())
}

pub(super) async fn stop_windows_task() -> Result<()> {
    exec_checked(Command::new("schtasks").args(["/End", "/TN", WINDOWS_TASK_LABEL])).await?;
    println!("✅ Service stopped");
    Ok(())
}

pub(super) async fn status_windows_task() -> Result<ServiceStatus> {
    let result =
        exec_captured(Command::new("schtasks").args(["/Query", "/TN", WINDOWS_TASK_LABEL, "/FO", "LIST"])).await?;
    let state = if !result.succeeded {
        ServiceState::NotInstalled
    } else if result.stdout_text.contains("Running") {
        ServiceState::Running
    } else {
        ServiceState::Stopped
    };
    Ok(ServiceStatus {
        state,
        manager: "windows-task-scheduler",
        unit: PathBuf::from(WINDOWS_TASK_LABEL),
        detail: result.summary_line(),
    })
}

pub(super) async fn uninstall_windows_task(config: &Config) -> Result<()> {
    exec_checked(Command::new("schtasks").args(["/Delete", "/TN", WINDOWS_TASK_LABEL, "/F"])).await?;
    let cmd_file = config
        .config_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
        .join("logs")
        .join(WRAPPER_SCRIPT_NAME);
    if cmd_file.exists() {
        fs::remove_file(&cmd_file)
            .with_context(|| format!("Unable to remove wrapper script {}", cmd_file.display()))?;
    }
    println!("✅ Service uninstalled");
    Ok(())
}

pub(super) fn render_windows_cmd_wrapper(
    binary: &Path,
    cfg_dir: &Path,
    stdout_file: &Path,
    stderr_file: &Path,
) -> String {
    format!(
        "@echo off\r\n\"{}\" --config-dir \"{}\" daemon >>\"{}\" 2>>\"{}\"",
        binary.display(),
        cfg_dir.display(),
        stdout_file.display(),
        stderr_file.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_task_label_matches_expected_contract() {
        assert_eq!(WINDOWS_TASK_LABEL, "PRX Daemon");
    }

    #[test]
    fn cmd_wrapper_quotes_executable_and_config_directory() {
        let script = render_windows_cmd_wrapper(
            Path::new(r"C:\Program Files\PRX\prx.exe"),
            Path::new(r"C:\Users\example\PRX Config"),
            Path::new(r"C:\logs\out.log"),
            Path::new(r"C:\logs\err.log"),
        );
        assert!(
            script.contains(r#"--config-dir "C:\Users\example\PRX Config" daemon"#),
            "wrapper must quote config directory path containing spaces"
        );
    }
}
