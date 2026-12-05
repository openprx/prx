//! Read-only cross-OS session posture and permission diagnostics, plus static
//! whitelisted official OS settings deep-link launchers.
//!
//! All checks in this module are passive diagnostics: they never block or gate
//! `OpenPRX` tool execution, never bypass OS access controls, and never open
//! dynamic or caller-supplied URLs.

pub mod linux;
pub mod macos;
pub mod windows;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::io::Read;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MAX_PROBE_OUTPUT_BYTES: usize = 64 * 1024;
const PROBE_POLL_INTERVAL: Duration = Duration::from_millis(15);
const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
#[cfg(any(target_os = "macos", target_os = "windows"))]
const OPEN_SETTINGS_TIMEOUT: Duration = Duration::from_secs(5);

const PROBE_STRIPPED_SECRET_ENV: &[&str] = &[
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "GOOGLE_API_KEY",
    "ANTHROPIC_OAUTH_TOKEN",
    "GITHUB_TOKEN",
    "SESSION_WORKER_SECRET",
    crate::tools::sessions_spawn::SESSION_WORKER_CAP_ENV,
    crate::tools::sessions_spawn::SESSION_WORKER_CAP_EXPIRY_ENV,
];

/// Supported whitelisted target identifiers for `prx permissions open <target>`.
pub const SUPPORTED_SETTINGS_TARGETS: &[&str] = &[
    "accessibility",
    "screen-recording",
    "full-disk-access",
    "automation",
    "developer-mode",
];

/// Canonical status of a single OS capability or session readiness check.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PermissionStatus {
    Granted,
    Denied,
    Unknown,
    Unsupported,
}

impl PermissionStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Unknown => "unknown",
            Self::Unsupported => "unsupported",
        }
    }

    const fn badge(self) -> &'static str {
        match self {
            Self::Granted => "GRANTED",
            Self::Denied => "DENIED",
            Self::Unknown => "UNKNOWN",
            Self::Unsupported => "UNSUPPORTED",
        }
    }
}

/// Diagnostic result for one OS permission or desktop-session capability.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PermissionCheck {
    pub id: &'static str,
    pub label: &'static str,
    pub status: PermissionStatus,
    pub detail: String,
    pub remediation: Option<String>,
    pub settings_uri: Option<&'static str>,
}

/// Unified cross-OS permission and GUI-session diagnostic report.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OsPermissionsReport {
    pub os: &'static str,
    pub arch: &'static str,
    pub session_kind: String,
    pub gui_ready: bool,
    pub autonomous_ready: bool,
    pub checks: Vec<PermissionCheck>,
}

/// Bounded output captured from a fixed OS diagnostic subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProbeOutput {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

fn is_secret_env_var(name: &std::ffi::OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    bytes.starts_with(b"OPENPRX_")
        || bytes.starts_with(b"MINIMAX_OAUTH_")
        || name.to_str().is_some_and(|key| {
            PROBE_STRIPPED_SECRET_ENV.contains(&key)
                || crate::providers::model_discovery::PROVIDER_CREDENTIAL_ENV
                    .iter()
                    .any(|(_, variable)| *variable == key)
        })
}

fn spawn_bounded_pipe_reader<R: Read + Send + 'static>(reader: Option<R>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::sync_channel(1);
    if let Some(stream) = reader {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut limited = stream.take(MAX_PROBE_OUTPUT_BYTES as u64);
            let _ = limited.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
    } else {
        let _ = tx.send(Vec::new());
    }
    rx
}

/// Execute a fixed OS probe binary with zero shell interpolation, stripped PRX
/// credentials, bounded output capture, and a hard wall-clock deadline.
pub(crate) fn run_probe_command(program: &str, args: &[&str], timeout: Duration) -> Result<ProbeOutput> {
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    for (key, _) in std::env::vars_os() {
        if is_secret_env_var(&key) {
            command.env_remove(key);
        }
    }

    let mut child = command
        .spawn()
        .with_context(|| format!("failed to spawn probe '{program}'"))?;
    let stdout_rx = spawn_bounded_pipe_reader(child.stdout.take());
    let stderr_rx = spawn_bounded_pipe_reader(child.stderr.take());

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("probe '{program}' timed out after {}ms", timeout.as_millis());
                }
                std::thread::sleep(PROBE_POLL_INTERVAL);
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).with_context(|| format!("failed while waiting for probe '{program}'"));
            }
        }
    };

    let stdout_bytes = stdout_rx.recv_timeout(PIPE_DRAIN_GRACE).unwrap_or_default();
    let stderr_bytes = stderr_rx.recv_timeout(PIPE_DRAIN_GRACE).unwrap_or_default();

    Ok(ProbeOutput {
        success: status.success(),
        exit_code: status.code(),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
    })
}

/// Collect a passive, read-only OS permissions and session report for the host.
pub fn collect_os_permissions_report() -> OsPermissionsReport {
    #[cfg(target_os = "macos")]
    {
        macos::collect_report()
    }
    #[cfg(target_os = "linux")]
    {
        linux::collect_report()
    }
    #[cfg(target_os = "windows")]
    {
        windows::collect_report()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        OsPermissionsReport {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            session_kind: "unsupported".to_string(),
            gui_ready: false,
            autonomous_ready: false,
            checks: vec![PermissionCheck {
                id: "os_support",
                label: "Operating System Probe Support",
                status: PermissionStatus::Unsupported,
                detail: format!(
                    "OS permission probes are not implemented for '{}'",
                    std::env::consts::OS
                ),
                remediation: None,
                settings_uri: None,
            }],
        }
    }
}

/// Return the static whitelist of supported `prx permissions open` targets.
pub const fn supported_settings_targets() -> &'static [&'static str] {
    SUPPORTED_SETTINGS_TARGETS
}

/// Resolve a whitelisted permission settings target to its static official URI
/// for the given OS identifier (`"macos"`, `"windows"`, `"linux"`, etc.).
pub fn resolve_settings_uri_for_os(os: &str, target: &str) -> Result<&'static str> {
    let normalized = target.trim().to_ascii_lowercase();
    let (required_os, uri) = match normalized.as_str() {
        "accessibility" => ("macos", macos::MACOS_ACCESSIBILITY_URI),
        "screen-recording" => ("macos", macos::MACOS_SCREEN_RECORDING_URI),
        "full-disk-access" => ("macos", macos::MACOS_FULL_DISK_ACCESS_URI),
        "automation" => ("macos", macos::MACOS_AUTOMATION_URI),
        "developer-mode" => ("windows", windows::WINDOWS_DEVELOPER_MODE_URI),
        _ => {
            bail!(
                "unknown permission settings target '{}'; supported targets: {}",
                target.trim(),
                SUPPORTED_SETTINGS_TARGETS.join(", ")
            );
        }
    };

    if os != required_os {
        bail!(
            "permission settings target '{}' is only supported on {} (current OS: {})",
            normalized,
            required_os,
            os
        );
    }

    Ok(uri)
}

/// Open the official OS Settings page for a strictly whitelisted target.
pub fn open_permission_settings(target: &str) -> Result<&'static str> {
    let uri = resolve_settings_uri_for_os(std::env::consts::OS, target)?;

    #[cfg(target_os = "macos")]
    {
        let output = run_probe_command("/usr/bin/open", &[uri], OPEN_SETTINGS_TIMEOUT)?;
        if !output.success {
            let detail = output.stderr.trim();
            if detail.is_empty() {
                bail!("macOS `open` exited with non-zero status for '{uri}'");
            }
            bail!("macOS `open` failed for '{uri}': {detail}");
        }
        Ok(uri)
    }

    #[cfg(target_os = "windows")]
    {
        // `explorer.exe ms-settings:...` delegates to ShellExecute and commonly
        // returns exit code 1 even when Settings opens cleanly.
        let _output = run_probe_command("explorer.exe", &[uri], OPEN_SETTINGS_TIMEOUT)?;
        Ok(uri)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = uri;
        bail!(
            "opening OS permission settings URIs is unsupported on '{}'",
            std::env::consts::OS
        )
    }
}

/// Format an [`OsPermissionsReport`] for human-readable CLI display.
pub fn format_os_permissions_report(report: &OsPermissionsReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "OS Permissions & Interactive Session Posture");
    let _ = writeln!(out, "  OS / Arch:         {} / {}", report.os, report.arch);
    let _ = writeln!(out, "  Session kind:      {}", report.session_kind);
    let _ = writeln!(
        out,
        "  GUI ready:         {}",
        if report.gui_ready { "yes" } else { "no" }
    );
    let _ = writeln!(
        out,
        "  Autonomous ready:  {}",
        if report.autonomous_ready { "yes" } else { "no" }
    );
    let _ = writeln!(out);

    for check in &report.checks {
        let _ = writeln!(out, "  [{:<11}] {} ({})", check.status.badge(), check.label, check.id);
        let _ = writeln!(out, "                {}", check.detail);
        if let Some(remediation) = &check.remediation {
            let _ = writeln!(out, "                Remediation: {remediation}");
        }
        if let Some(uri) = check.settings_uri {
            let _ = writeln!(out, "                Settings URI: {uri}");
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_whitelist_resolves_exact_static_uris_and_rejects_unknown_targets() {
        assert_eq!(
            resolve_settings_uri_for_os("macos", "accessibility").expect("test: macOS accessibility URI"),
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
        );
        assert_eq!(
            resolve_settings_uri_for_os("macos", "screen-recording").expect("test: macOS screen recording URI"),
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
        );
        assert_eq!(
            resolve_settings_uri_for_os("macos", "full-disk-access").expect("test: macOS FDA URI"),
            "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"
        );
        assert_eq!(
            resolve_settings_uri_for_os("macos", "automation").expect("test: macOS automation URI"),
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation"
        );
        assert_eq!(
            resolve_settings_uri_for_os("windows", "developer-mode").expect("test: Windows developer-mode URI"),
            "ms-settings:developers"
        );

        let unknown = resolve_settings_uri_for_os("macos", "https://evil.example/payload")
            .expect_err("test: arbitrary URLs must be rejected");
        assert!(
            unknown.to_string().contains("unknown permission settings target"),
            "unexpected error for arbitrary target: {unknown}"
        );

        let wrong_os =
            resolve_settings_uri_for_os("linux", "accessibility").expect_err("test: macOS target must fail on Linux");
        assert!(
            wrong_os.to_string().contains("only supported on macos"),
            "unexpected wrong-OS error: {wrong_os}"
        );

        let wrong_win = resolve_settings_uri_for_os("macos", "developer-mode")
            .expect_err("test: Windows target must fail on macOS");
        assert!(
            wrong_win.to_string().contains("only supported on windows"),
            "unexpected wrong-OS error: {wrong_win}"
        );
    }

    #[test]
    fn open_permission_settings_rejects_unknown_target_before_spawning() {
        let err = open_permission_settings("custom-injected-uri")
            .expect_err("test: unknown target must be refused immediately");
        assert!(
            err.to_string().contains("unknown permission settings target"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn format_report_renders_badges_remediation_and_uris() {
        let report = OsPermissionsReport {
            os: "macos",
            arch: "aarch64",
            session_kind: "background".to_string(),
            gui_ready: false,
            autonomous_ready: false,
            checks: vec![PermissionCheck {
                id: "gui_session",
                label: "macOS GUI Session (Aqua)",
                status: PermissionStatus::Denied,
                detail: "launchctl managername reported 'Background'".to_string(),
                remediation: Some("Run `prx service install`.".to_string()),
                settings_uri: Some(macos::MACOS_ACCESSIBILITY_URI),
            }],
        };
        let formatted = format_os_permissions_report(&report);
        assert!(
            formatted.contains("Session kind:      background"),
            "missing session_kind: {formatted}"
        );
        assert!(
            formatted.contains("[DENIED     ] macOS GUI Session (Aqua) (gui_session)"),
            "missing check line: {formatted}"
        );
        assert!(
            formatted.contains("Remediation: Run `prx service install`."),
            "missing remediation: {formatted}"
        );
        assert!(
            formatted.contains(macos::MACOS_ACCESSIBILITY_URI),
            "missing settings URI: {formatted}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_probe_command_captures_output_and_enforces_timeout() {
        let out = run_probe_command("/bin/echo", &["probe-ok"], Duration::from_secs(2))
            .expect("test: /bin/echo probe should succeed");
        assert!(out.success, "expected zero exit status");
        assert_eq!(out.stdout.trim(), "probe-ok", "unexpected stdout");

        let timed_out = run_probe_command("/bin/sleep", &["5"], Duration::from_millis(80))
            .expect_err("test: /bin/sleep must time out");
        assert!(
            timed_out.to_string().contains("timed out"),
            "expected timeout message, got: {timed_out}"
        );
    }
}
