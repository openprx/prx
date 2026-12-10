//! Windows interactive session vs `Session 0`, `UAC` token, and `Developer Mode` diagnostics.

#[cfg(target_os = "windows")]
use super::{OsPermissionsReport, run_probe_command};
#[cfg(any(target_os = "windows", test))]
use super::{PermissionCheck, PermissionStatus, ProbeOutput};
#[cfg(target_os = "windows")]
use std::time::Duration;

pub const WINDOWS_DEVELOPER_MODE_URI: &str = "ms-settings:developers";

#[cfg(target_os = "windows")]
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(any(target_os = "windows", test))]
pub(crate) fn parse_gui_session(session_name: Option<&str>) -> (String, bool, PermissionCheck) {
    let trimmed = session_name.map(str::trim).filter(|s| !s.is_empty());
    match trimmed {
        Some(name)
            if name.eq_ignore_ascii_case("Console")
                || name.to_ascii_lowercase().starts_with("rdp-")
                || name.to_ascii_lowercase().starts_with("ica-") =>
        {
            (
                "interactive".to_string(),
                true,
                PermissionCheck {
                    id: "gui_session",
                    label: "Windows Interactive Desktop Session",
                    status: PermissionStatus::Granted,
                    detail: format!("Interactive desktop session active (SESSIONNAME={name})"),
                    remediation: None,
                    settings_uri: None,
                },
            )
        }
        Some(name)
            if name.eq_ignore_ascii_case("Services")
                || name.to_ascii_lowercase().starts_with("service-") =>
        {
            (
                "service_session_0".to_string(),
                false,
                PermissionCheck {
                    id: "gui_session",
                    label: "Windows Interactive Desktop Session",
                    status: PermissionStatus::Denied,
                    detail: format!(
                        "Process is isolated in non-interactive Windows Session 0 (SESSIONNAME={name})"
                    ),
                    remediation: Some(
                        "Install PRX via `prx service install` (interactive ONLOGON scheduled task) instead of a Session 0 service so desktop and browser tools can access the interactive station."
                            .to_string(),
                    ),
                    settings_uri: None,
                },
            )
        }
        Some(other) => (
            other.to_ascii_lowercase(),
            true,
            PermissionCheck {
                id: "gui_session",
                label: "Windows Interactive Desktop Session",
                status: PermissionStatus::Unknown,
                detail: format!("Unrecognized Windows SESSIONNAME='{other}'"),
                remediation: None,
                settings_uri: None,
            },
        ),
        None => (
            "interactive".to_string(),
            true,
            PermissionCheck {
                id: "gui_session",
                label: "Windows Interactive Desktop Session",
                status: PermissionStatus::Unknown,
                detail: "SESSIONNAME environment variable is unset (common in Windows Terminal / SSH shells)"
                    .to_string(),
                remediation: Some(
                    "Ensure PRX runs inside an interactive desktop logon session (`prx service install` registers an ONLOGON scheduled task)."
                        .to_string(),
                ),
                settings_uri: None,
            },
        ),
    }
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn parse_uac_elevation(net_session_probe: Result<&ProbeOutput, &str>) -> PermissionCheck {
    match net_session_probe {
        Ok(output) if output.success => PermissionCheck {
            id: "uac_elevation",
            label: "UAC Administrator Token",
            status: PermissionStatus::Granted,
            detail: "Process holds an elevated Administrator token (`net session` succeeded)".to_string(),
            remediation: None,
            settings_uri: None,
        },
        Ok(_) => PermissionCheck {
            id: "uac_elevation",
            label: "UAC Administrator Token",
            status: PermissionStatus::Unknown,
            detail: "Running as a standard non-elevated user token".to_string(),
            remediation: Some(
                "Launch an Administrator terminal or install the `/RL HIGHEST` scheduled task via `prx service install` when elevated system tasks are needed."
                    .to_string(),
            ),
            settings_uri: None,
        },
        Err(error) => PermissionCheck {
            id: "uac_elevation",
            label: "UAC Administrator Token",
            status: PermissionStatus::Unknown,
            detail: format!("Could not probe elevation token via `net session`: {error}"),
            remediation: None,
            settings_uri: None,
        },
    }
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn classify_clipboard(has_clip_exe: bool) -> PermissionCheck {
    if has_clip_exe {
        PermissionCheck {
            id: "clipboard",
            label: "Windows Clipboard (clip.exe)",
            status: PermissionStatus::Granted,
            detail: "clip.exe is available in PATH".to_string(),
            remediation: None,
            settings_uri: None,
        }
    } else {
        PermissionCheck {
            id: "clipboard",
            label: "Windows Clipboard (clip.exe)",
            status: PermissionStatus::Unsupported,
            detail: "clip.exe was not found in PATH".to_string(),
            remediation: None,
            settings_uri: None,
        }
    }
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn parse_developer_mode(reg_probe: Result<&ProbeOutput, &str>) -> PermissionCheck {
    match reg_probe {
        Ok(output) if output.success => {
            let matching_line = output
                .stdout
                .lines()
                .find(|line| line.contains("AllowDevelopmentWithoutDevLicense"));
            let value_token = matching_line.and_then(|line| line.split_whitespace().last());
            match value_token {
                Some("0x1" | "1") => PermissionCheck {
                    id: "developer_mode",
                    label: "Windows Developer Mode (Symlinks)",
                    status: PermissionStatus::Granted,
                    detail: "AllowDevelopmentWithoutDevLicense is enabled (0x1)".to_string(),
                    remediation: None,
                    settings_uri: Some(WINDOWS_DEVELOPER_MODE_URI),
                },
                Some("0x0" | "0") => PermissionCheck {
                    id: "developer_mode",
                    label: "Windows Developer Mode (Symlinks)",
                    status: PermissionStatus::Denied,
                    detail: "AllowDevelopmentWithoutDevLicense is disabled (0x0)".to_string(),
                    remediation: Some(
                        "Enable Developer Mode for unprivileged symlinks via `prx permissions open developer-mode`."
                            .to_string(),
                    ),
                    settings_uri: Some(WINDOWS_DEVELOPER_MODE_URI),
                },
                _ => PermissionCheck {
                    id: "developer_mode",
                    label: "Windows Developer Mode (Symlinks)",
                    status: PermissionStatus::Unknown,
                    detail: "AppModelUnlock registry value was not present in `reg query` output".to_string(),
                    remediation: Some(
                        "Open Windows Developer settings via `prx permissions open developer-mode`.".to_string(),
                    ),
                    settings_uri: Some(WINDOWS_DEVELOPER_MODE_URI),
                },
            }
        }
        Ok(_) | Err(_) => PermissionCheck {
            id: "developer_mode",
            label: "Windows Developer Mode (Symlinks)",
            status: PermissionStatus::Unknown,
            detail: "Developer Mode registry key is not configured yet".to_string(),
            remediation: Some(
                "Enable Developer Mode via `prx permissions open developer-mode` if unprivileged symlinks are needed."
                    .to_string(),
            ),
            settings_uri: Some(WINDOWS_DEVELOPER_MODE_URI),
        },
    }
}

#[cfg(target_os = "windows")]
pub(super) fn collect_report() -> OsPermissionsReport {
    let session_name = std::env::var("SESSIONNAME").ok();
    let (session_kind, gui_ready, gui_check) = parse_gui_session(session_name.as_deref());

    let net_probe = run_probe_command("net", &["session"], PROBE_TIMEOUT);
    let net_ref = net_probe.as_ref().map_err(ToString::to_string);
    let uac_check = parse_uac_elevation(net_ref.as_ref().copied().map_err(String::as_str));

    let clipboard_check = classify_clipboard(which::which("clip.exe").is_ok() || which::which("clip").is_ok());

    let reg_probe = run_probe_command(
        "reg",
        &[
            "query",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock",
            "/v",
            "AllowDevelopmentWithoutDevLicense",
        ],
        PROBE_TIMEOUT,
    );
    let reg_ref = reg_probe.as_ref().map_err(ToString::to_string);
    let dev_mode_check = parse_developer_mode(reg_ref.as_ref().copied().map_err(String::as_str));

    let autonomous_ready = gui_ready && gui_check.status != PermissionStatus::Denied;

    OsPermissionsReport {
        os: "windows",
        arch: std::env::consts::ARCH,
        session_kind,
        gui_ready,
        autonomous_ready,
        checks: vec![gui_check, uac_check, clipboard_check, dev_mode_check],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_probe(stdout: &str) -> ProbeOutput {
        ProbeOutput {
            success: true,
            exit_code: Some(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    fn err_probe(code: i32, stderr: &str) -> ProbeOutput {
        ProbeOutput {
            success: false,
            exit_code: Some(code),
            stdout: String::new(),
            stderr: stderr.to_string(),
        }
    }

    #[test]
    fn windows_session_parser_distinguishes_console_rdp_and_session_0() {
        let (c_kind, c_ready, c_check) = parse_gui_session(Some("Console"));
        assert_eq!(c_kind, "interactive");
        assert!(c_ready);
        assert_eq!(c_check.status, PermissionStatus::Granted);

        let (r_kind, r_ready, r_check) = parse_gui_session(Some("RDP-Tcp#2"));
        assert_eq!(r_kind, "interactive");
        assert!(r_ready);
        assert_eq!(r_check.status, PermissionStatus::Granted);

        let (s_kind, s_ready, s_check) = parse_gui_session(Some("Services"));
        assert_eq!(s_kind, "service_session_0");
        assert!(!s_ready);
        assert_eq!(s_check.status, PermissionStatus::Denied);
    }

    #[test]
    fn windows_uac_and_developer_mode_parsers_classify_probe_outputs() {
        let elevated = ok_probe("There are no entries in the list.\r\n");
        assert_eq!(parse_uac_elevation(Ok(&elevated)).status, PermissionStatus::Granted);

        let standard = err_probe(2, "System error 5 has occurred. Access is denied.\r\n");
        assert_eq!(parse_uac_elevation(Ok(&standard)).status, PermissionStatus::Unknown);

        let dev_enabled = ok_probe(
            "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModelUnlock\r\n    AllowDevelopmentWithoutDevLicense    REG_DWORD    0x1\r\n",
        );
        let enabled_check = parse_developer_mode(Ok(&dev_enabled));
        assert_eq!(enabled_check.status, PermissionStatus::Granted);
        assert_eq!(enabled_check.settings_uri, Some(WINDOWS_DEVELOPER_MODE_URI));

        let dev_disabled = ok_probe(
            "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModelUnlock\r\n    AllowDevelopmentWithoutDevLicense    REG_DWORD    0x0\r\n",
        );
        let disabled_check = parse_developer_mode(Ok(&dev_disabled));
        assert_eq!(disabled_check.status, PermissionStatus::Denied);
        assert_eq!(disabled_check.settings_uri, Some(WINDOWS_DEVELOPER_MODE_URI));

        assert_eq!(classify_clipboard(true).status, PermissionStatus::Granted);
        assert_eq!(classify_clipboard(false).status, PermissionStatus::Unsupported);
    }
}
