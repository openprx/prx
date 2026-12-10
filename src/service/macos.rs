//! macOS `launchd` LaunchAgent (`com.prx.daemon`) installation, control, and status parsing.

use super::common::{
    ServiceState, ServiceStatus, SubprocessOutcome, build_service_env_path, config_root_dir, exec_captured,
    exec_checked,
};
use crate::config::Config;
use anyhow::{Context, Result};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use tokio::process::Command;

pub(super) const LAUNCHD_LABEL: &str = "com.prx.daemon";
const LAUNCHCTL_NOT_LOADED_CODE: i32 = 113;

pub(super) fn launchd_plist_path() -> Result<PathBuf> {
    let home_dir = crate::config::user_home_dir().context("Unable to resolve user home directory")?;
    Ok(home_dir
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist")))
}

pub(super) fn preview_launchd(config: &Config) -> Result<String> {
    let plist_file = launchd_plist_path()?;
    let binary = std::env::current_exe().context("Unable to determine current prx executable path")?;
    let cfg_dir = config_root_dir(config)?;
    let log_dir = cfg_dir.join("logs");
    let env_path = build_service_env_path(&binary);
    let xml = render_launchd_plist(
        &binary,
        cfg_dir,
        &log_dir.join("daemon.stdout.log"),
        &log_dir.join("daemon.stderr.log"),
        &env_path,
    );
    Ok(format!("# Dry run: would write {}\n{xml}", plist_file.display()))
}

pub(super) fn install_launchd(config: &Config) -> Result<()> {
    let plist_file = launchd_plist_path()?;
    if let Some(agents_dir) = plist_file.parent() {
        fs::create_dir_all(agents_dir)?;
    }

    let binary = std::env::current_exe().context("Unable to determine current prx executable path")?;
    let cfg_dir = config_root_dir(config)?;
    let log_dir = cfg_dir.join("logs");
    fs::create_dir_all(&log_dir)?;

    let env_path = build_service_env_path(&binary);
    let xml = render_launchd_plist(
        &binary,
        cfg_dir,
        &log_dir.join("daemon.stdout.log"),
        &log_dir.join("daemon.stderr.log"),
        &env_path,
    );

    fs::write(&plist_file, xml)?;
    println!("✅ Installed launchd service: {}", plist_file.display());
    println!("   Start with: prx service start");
    Ok(())
}

pub(super) async fn start_launchd() -> Result<()> {
    let plist_file = launchd_plist_path()?;
    exec_checked(Command::new("launchctl").arg("load").arg("-w").arg(&plist_file)).await?;
    exec_checked(Command::new("launchctl").arg("start").arg(LAUNCHD_LABEL)).await?;
    println!("✅ Service started");
    Ok(())
}

pub(super) async fn stop_launchd() -> Result<()> {
    let plist_file = launchd_plist_path()?;
    exec_checked(Command::new("launchctl").arg("stop").arg(LAUNCHD_LABEL)).await?;
    exec_checked(Command::new("launchctl").arg("unload").arg("-w").arg(&plist_file)).await?;
    println!("✅ Service stopped");
    Ok(())
}

pub(super) async fn status_launchd() -> Result<ServiceStatus> {
    let plist_file = launchd_plist_path()?;
    let result = exec_captured(Command::new("launchctl").arg("list").arg(LAUNCHD_LABEL)).await?;
    let (state, detail) = evaluate_launchd_status(&result, plist_file.is_file());
    Ok(ServiceStatus {
        state,
        manager: "launchd",
        unit: plist_file,
        detail,
    })
}

pub(super) fn uninstall_launchd() -> Result<()> {
    let plist_file = launchd_plist_path()?;
    if plist_file.exists() {
        fs::remove_file(&plist_file)
            .with_context(|| format!("Unable to remove LaunchAgent plist {}", plist_file.display()))?;
    }
    println!("✅ Service uninstalled ({})", plist_file.display());
    Ok(())
}

pub(super) fn render_launchd_plist(
    binary: &Path,
    cfg_dir: &Path,
    stdout_file: &Path,
    stderr_file: &Path,
    env_path: &OsStr,
) -> String {
    let escaped_bin = escape_plist_xml(&binary.display().to_string());
    let escaped_cfg = escape_plist_xml(&cfg_dir.display().to_string());
    let escaped_out = escape_plist_xml(&stdout_file.display().to_string());
    let escaped_err = escape_plist_xml(&stderr_file.display().to_string());
    let escaped_path = escape_plist_xml(&env_path.to_string_lossy());

    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n",
            "<dict>\n",
            "  <key>Label</key>\n",
            "  <string>{label}</string>\n",
            "  <key>ProgramArguments</key>\n",
            "  <array>\n",
            "    <string>{bin}</string>\n",
            "    <string>--config-dir</string>\n",
            "    <string>{cfg}</string>\n",
            "    <string>daemon</string>\n",
            "  </array>\n",
            "  <key>EnvironmentVariables</key>\n",
            "  <dict>\n",
            "    <key>PATH</key>\n",
            "    <string>{path}</string>\n",
            "  </dict>\n",
            "  <key>LimitLoadToSessionType</key>\n",
            "  <string>Aqua</string>\n",
            "  <key>ProcessType</key>\n",
            "  <string>Interactive</string>\n",
            "  <key>RunAtLoad</key>\n",
            "  <true/>\n",
            "  <key>KeepAlive</key>\n",
            "  <true/>\n",
            "  <key>StandardOutPath</key>\n",
            "  <string>{out}</string>\n",
            "  <key>StandardErrorPath</key>\n",
            "  <string>{err}</string>\n",
            "</dict>\n",
            "</plist>\n",
        ),
        label = LAUNCHD_LABEL,
        bin = escaped_bin,
        cfg = escaped_cfg,
        path = escaped_path,
        out = escaped_out,
        err = escaped_err,
    )
}

pub(super) fn escape_plist_xml(text: &str) -> String {
    let mut buf = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            '"' => buf.push_str("&quot;"),
            '\'' => buf.push_str("&apos;"),
            other => buf.push(other),
        }
    }
    buf
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LaunchdListingFields {
    active_pid: Option<u32>,
    previous_exit: Option<i64>,
}

fn parse_launchd_listing(listing: &str) -> LaunchdListingFields {
    let mut parsed = LaunchdListingFields::default();
    for row in listing.lines() {
        let Some((lhs, rhs)) = row.split_once('=') else {
            continue;
        };
        let field_name = lhs.trim().trim_matches('"');
        let raw_val = rhs.trim().trim_end_matches(';').trim();
        match field_name {
            "PID" => parsed.active_pid = raw_val.parse().ok(),
            "LastExitStatus" => parsed.previous_exit = raw_val.parse().ok(),
            _ => {}
        }
    }
    parsed
}

fn evaluate_launchd_status(outcome: &SubprocessOutcome, plist_present: bool) -> (ServiceState, String) {
    if !outcome.succeeded {
        let unloaded = outcome.stderr_text.contains("Could not find service")
            || outcome.status_code == Some(LAUNCHCTL_NOT_LOADED_CODE);
        if unloaded {
            let state = if plist_present {
                ServiceState::Stopped
            } else {
                ServiceState::NotInstalled
            };
            return (state, format!("{LAUNCHD_LABEL} is not loaded"));
        }

        let first_err = outcome.stderr_text.lines().next().unwrap_or_default().trim();
        let exit_tag = outcome
            .status_code
            .map_or_else(|| "signal".to_owned(), |c| c.to_string());
        return (ServiceState::Unknown, format!("launchctl exit={exit_tag}: {first_err}"));
    }

    let fields = parse_launchd_listing(&outcome.stdout_text);
    let exit_str = fields
        .previous_exit
        .map_or_else(|| "none".to_owned(), |code| code.to_string());

    fields.active_pid.map_or_else(
        || {
            (
                ServiceState::Stopped,
                format!("not running; last exit status={exit_str}"),
            )
        },
        |pid| (ServiceState::Running, format!("pid={pid}; last exit status={exit_str}")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_outcome(ok: bool, code: i32, out: &str, err: &str) -> SubprocessOutcome {
        SubprocessOutcome {
            succeeded: ok,
            status_code: Some(code),
            stdout_text: out.to_owned(),
            stderr_text: err.to_owned(),
        }
    }

    #[test]
    fn xml_escaper_handles_all_five_xml_entities() {
        assert_eq!(
            escape_plist_xml("<&>\"' and text"),
            "&lt;&amp;&gt;&quot;&apos; and text",
            "all five reserved XML characters must be entity-encoded"
        );
    }

    #[test]
    fn launchd_plist_binds_aqua_interactive_session_and_escapes_paths() {
        let rendered = render_launchd_plist(
            Path::new("/Applications/PRX & Tools/prx"),
            Path::new("/Users/example/PRX & Config"),
            Path::new("/var/log/prx.out"),
            Path::new("/var/log/prx.err"),
            OsStr::new("/Users/example/.nvm/current/bin:/usr/bin:/bin"),
        );

        assert!(
            rendered.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"),
            "plist must open with XML declaration"
        );
        assert!(
            !rendered.contains("\\\""),
            "plist XML must never contain backslash-escaped quotes"
        );
        assert!(rendered.contains("<string>--config-dir</string>"));
        assert!(rendered.contains("<string>/Users/example/PRX &amp; Config</string>"));
        assert!(rendered.contains("<key>EnvironmentVariables</key>"));
        assert!(rendered.contains("<string>/Users/example/.nvm/current/bin:/usr/bin:/bin</string>"));
        assert!(
            rendered.contains("<key>LimitLoadToSessionType</key>\n  <string>Aqua</string>"),
            "LaunchAgent must target Aqua GUI session"
        );
        assert!(
            rendered.contains("<key>ProcessType</key>\n  <string>Interactive</string>"),
            "LaunchAgent must declare Interactive process type"
        );
        assert!(rendered.ends_with("</plist>\n"));
    }

    #[test]
    fn launchd_status_classifier_distinguishes_running_exited_and_unloaded() {
        let running_dump = "{\n\t\"LimitLoadToSessionType\" = \"Aqua\";\n\t\"Label\" = \"com.prx.daemon\";\n\t\"LastExitStatus\" = 0;\n\t\"PID\" = 4242;\n};\n";
        let (st_run, det_run) = evaluate_launchd_status(&sample_outcome(true, 0, running_dump, ""), true);
        assert_eq!(st_run, ServiceState::Running);
        assert_eq!(det_run, "pid=4242; last exit status=0");

        let exited_dump = "{\n\t\"Label\" = \"com.prx.daemon\";\n\t\"LastExitStatus\" = 19968;\n};\n";
        let (st_exit, det_exit) = evaluate_launchd_status(&sample_outcome(true, 0, exited_dump, ""), true);
        assert_eq!(st_exit, ServiceState::Stopped);
        assert_eq!(det_exit, "not running; last exit status=19968");

        let not_found_err = "Could not find service \"com.prx.daemon\" in domain for port\n";
        let missing = sample_outcome(false, 113, "", not_found_err);
        assert_eq!(
            evaluate_launchd_status(&missing, true),
            (ServiceState::Stopped, "com.prx.daemon is not loaded".into()),
            "unloaded job with plist on disk must classify as Stopped"
        );
        assert_eq!(
            evaluate_launchd_status(&missing, false),
            (ServiceState::NotInstalled, "com.prx.daemon is not loaded".into()),
            "unloaded job without plist on disk must classify as NotInstalled"
        );
    }
}
