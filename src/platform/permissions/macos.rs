//! `macOS` session and `TCC` privacy posture diagnostics.

#[cfg(target_os = "macos")]
use super::{OsPermissionsReport, run_probe_command};
#[cfg(any(target_os = "macos", test))]
use super::{PermissionCheck, PermissionStatus, ProbeOutput};
#[cfg(any(target_os = "macos", test))]
use std::path::Path;
#[cfg(target_os = "macos")]
use std::time::Duration;

pub const MACOS_ACCESSIBILITY_URI: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
pub const MACOS_SCREEN_RECORDING_URI: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
pub const MACOS_FULL_DISK_ACCESS_URI: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";
pub const MACOS_AUTOMATION_URI: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation";

#[cfg(target_os = "macos")]
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FdaProbeOutcome {
    Readable,
    PermissionDenied,
    NotFound,
    OtherError(String),
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_gui_session(probe: Result<&ProbeOutput, &str>) -> (String, bool, PermissionCheck) {
    match probe {
        Ok(output) if output.success => {
            let manager = output.stdout.trim();
            if manager.eq_ignore_ascii_case("Aqua") {
                (
                    "aqua".to_string(),
                    true,
                    PermissionCheck {
                        id: "gui_session",
                        label: "macOS GUI Session (Aqua)",
                        status: PermissionStatus::Granted,
                        detail: "launchctl managername is 'Aqua' (interactive GUI session)".to_string(),
                        remediation: None,
                        settings_uri: None,
                    },
                )
            } else if manager.is_empty() {
                (
                    "unknown".to_string(),
                    false,
                    PermissionCheck {
                        id: "gui_session",
                        label: "macOS GUI Session (Aqua)",
                        status: PermissionStatus::Unknown,
                        detail: "launchctl managername returned empty output".to_string(),
                        remediation: Some(
                            "Run `prx service install && prx service start` to run inside an Aqua LaunchAgent session."
                                .to_string(),
                        ),
                        settings_uri: None,
                    },
                )
            } else {
                let kind = manager.to_ascii_lowercase();
                (
                    kind,
                    false,
                    PermissionCheck {
                        id: "gui_session",
                        label: "macOS GUI Session (Aqua)",
                        status: PermissionStatus::Denied,
                        detail: format!(
                            "launchctl managername is '{manager}' (non-GUI namespace; WindowServer/CoreGraphics unavailable)"
                        ),
                        remediation: Some(
                            "Install and run PRX as an Aqua LaunchAgent (`prx service install && prx service start`) or launch from an interactive macOS desktop terminal."
                                .to_string(),
                        ),
                        settings_uri: None,
                    },
                )
            }
        }
        Ok(output) => (
            "unknown".to_string(),
            false,
            PermissionCheck {
                id: "gui_session",
                label: "macOS GUI Session (Aqua)",
                status: PermissionStatus::Unknown,
                detail: format!(
                    "launchctl managername exited with status {:?}: {}",
                    output.exit_code,
                    output.stderr.trim()
                ),
                remediation: Some(
                    "Run `prx service install && prx service start` from a logged-in macOS desktop session."
                        .to_string(),
                ),
                settings_uri: None,
            },
        ),
        Err(error) => (
            "unknown".to_string(),
            false,
            PermissionCheck {
                id: "gui_session",
                label: "macOS GUI Session (Aqua)",
                status: PermissionStatus::Unknown,
                detail: format!("failed to query launchctl managername: {error}"),
                remediation: None,
                settings_uri: None,
            },
        ),
    }
}

#[cfg(any(target_os = "macos", test))]
fn plist_declares_aqua_session(xml: &str) -> bool {
    let Some((_, tail)) = xml.split_once("<key>LimitLoadToSessionType</key>") else {
        return false;
    };
    let Some((_, value_part)) = tail.split_once("<string>") else {
        return false;
    };
    let Some((session_type, _)) = value_part.split_once("</string>") else {
        return false;
    };
    session_type.trim().eq_ignore_ascii_case("Aqua")
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_launch_agent_aqua(plist_path: &Path, plist_content: Option<Result<&str, &str>>) -> PermissionCheck {
    match plist_content {
        None => PermissionCheck {
            id: "launch_agent_aqua",
            label: "LaunchAgent Aqua Session Configuration",
            status: PermissionStatus::Unknown,
            detail: format!("LaunchAgent plist is not installed at {}", plist_path.display()),
            remediation: Some(
                "Run `prx service install && prx service start` to install the Aqua GUI LaunchAgent.".to_string(),
            ),
            settings_uri: None,
        },
        Some(Ok(xml)) => {
            if plist_declares_aqua_session(xml) {
                PermissionCheck {
                    id: "launch_agent_aqua",
                    label: "LaunchAgent Aqua Session Configuration",
                    status: PermissionStatus::Granted,
                    detail: format!("{} declares LimitLoadToSessionType=Aqua", plist_path.display()),
                    remediation: None,
                    settings_uri: None,
                }
            } else {
                PermissionCheck {
                    id: "launch_agent_aqua",
                    label: "LaunchAgent Aqua Session Configuration",
                    status: PermissionStatus::Denied,
                    detail: format!(
                        "{} is missing LimitLoadToSessionType=Aqua",
                        plist_path.display()
                    ),
                    remediation: Some(
                        "Re-run `prx service install && prx service restart` to regenerate the LaunchAgent plist with LimitLoadToSessionType=Aqua."
                            .to_string(),
                    ),
                    settings_uri: None,
                }
            }
        }
        Some(Err(error)) => PermissionCheck {
            id: "launch_agent_aqua",
            label: "LaunchAgent Aqua Session Configuration",
            status: PermissionStatus::Unknown,
            detail: format!("Could not read {}: {error}", plist_path.display()),
            remediation: None,
            settings_uri: None,
        },
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_accessibility_probe(gui_ready: bool, probe: Option<Result<&ProbeOutput, &str>>) -> PermissionCheck {
    if !gui_ready {
        return PermissionCheck {
            id: "accessibility",
            label: "Accessibility (TCC)",
            status: PermissionStatus::Unknown,
            detail: "Skipped System Events UI probe because current session is not an Aqua GUI session".to_string(),
            remediation: Some(
                "Run inside an Aqua GUI session (`prx service install`) or open settings via `prx permissions open accessibility`."
                    .to_string(),
            ),
            settings_uri: Some(MACOS_ACCESSIBILITY_URI),
        };
    }

    match probe {
        Some(Ok(output)) if output.success && output.stdout.trim().eq_ignore_ascii_case("true") => PermissionCheck {
            id: "accessibility",
            label: "Accessibility (TCC)",
            status: PermissionStatus::Granted,
            detail: "System Events confirmed UI elements accessibility is enabled".to_string(),
            remediation: None,
            settings_uri: Some(MACOS_ACCESSIBILITY_URI),
        },
        Some(Ok(output)) => {
            let stdout = output.stdout.trim();
            let stderr = output.stderr.trim();
            let combined_lower = format!("{stdout} {stderr}").to_ascii_lowercase();
            if stdout.eq_ignore_ascii_case("false")
                || combined_lower.contains("not allowed assistive access")
                || combined_lower.contains("-1719")
                || combined_lower.contains("-25211")
                || combined_lower.contains("not authorized")
                || combined_lower.contains("-1743")
            {
                PermissionCheck {
                    id: "accessibility",
                    label: "Accessibility (TCC)",
                    status: PermissionStatus::Denied,
                    detail: if stderr.is_empty() {
                        format!("System Events reported UI elements enabled = {stdout}")
                    } else {
                        format!("TCC denied Accessibility / System Events probe: {stderr}")
                    },
                    remediation: Some(
                        "Grant Accessibility access to your terminal or PRX binary via `prx permissions open accessibility`."
                            .to_string(),
                    ),
                    settings_uri: Some(MACOS_ACCESSIBILITY_URI),
                }
            } else {
                PermissionCheck {
                    id: "accessibility",
                    label: "Accessibility (TCC)",
                    status: PermissionStatus::Unknown,
                    detail: format!(
                        "Accessibility probe returned inconclusive output (exit={:?}): {}",
                        output.exit_code,
                        if stderr.is_empty() { stdout } else { stderr }
                    ),
                    remediation: Some(
                        "Verify Accessibility permission in System Settings via `prx permissions open accessibility`."
                            .to_string(),
                    ),
                    settings_uri: Some(MACOS_ACCESSIBILITY_URI),
                }
            }
        }
        Some(Err(error)) => PermissionCheck {
            id: "accessibility",
            label: "Accessibility (TCC)",
            status: PermissionStatus::Unknown,
            detail: format!("Accessibility probe did not complete: {error}"),
            remediation: Some(
                "Verify Accessibility permission in System Settings via `prx permissions open accessibility`."
                    .to_string(),
            ),
            settings_uri: Some(MACOS_ACCESSIBILITY_URI),
        },
        None => PermissionCheck {
            id: "accessibility",
            label: "Accessibility (TCC)",
            status: PermissionStatus::Unknown,
            detail: "Accessibility status was not probed passively; verify in System Settings".to_string(),
            remediation: Some(
                "Open macOS Accessibility settings via `prx permissions open accessibility`.".to_string(),
            ),
            settings_uri: Some(MACOS_ACCESSIBILITY_URI),
        },
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn build_screen_recording_check(gui_ready: bool) -> PermissionCheck {
    let detail = if gui_ready {
        "Passive CLI inspection is unavailable without triggering a macOS TCC prompt; verify in System Settings"
            .to_string()
    } else {
        "Display capture requires an active Aqua GUI session and Screen Recording approval in System Settings"
            .to_string()
    };
    PermissionCheck {
        id: "screen_recording",
        label: "Screen Recording (TCC)",
        status: PermissionStatus::Unknown,
        detail,
        remediation: Some(
            "Verify or grant Screen Recording in System Settings via `prx permissions open screen-recording`."
                .to_string(),
        ),
        settings_uri: Some(MACOS_SCREEN_RECORDING_URI),
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn classify_full_disk_access(outcome: &FdaProbeOutcome, probed_path: &Path) -> PermissionCheck {
    match outcome {
        FdaProbeOutcome::Readable => PermissionCheck {
            id: "full_disk_access",
            label: "Full Disk Access (TCC)",
            status: PermissionStatus::Granted,
            detail: format!(
                "Protected directory metadata probe succeeded ({})",
                probed_path.display()
            ),
            remediation: None,
            settings_uri: Some(MACOS_FULL_DISK_ACCESS_URI),
        },
        FdaProbeOutcome::PermissionDenied => PermissionCheck {
            id: "full_disk_access",
            label: "Full Disk Access (TCC)",
            status: PermissionStatus::Denied,
            detail: format!(
                "TCC returned PermissionDenied on protected directory ({})",
                probed_path.display()
            ),
            remediation: Some(
                "Grant Full Disk Access in System Settings via `prx permissions open full-disk-access`.".to_string(),
            ),
            settings_uri: Some(MACOS_FULL_DISK_ACCESS_URI),
        },
        FdaProbeOutcome::NotFound => PermissionCheck {
            id: "full_disk_access",
            label: "Full Disk Access (TCC)",
            status: PermissionStatus::Unknown,
            detail: format!(
                "Protected TCC sentinel directory was not found ({})",
                probed_path.display()
            ),
            remediation: Some(
                "Verify Full Disk Access in System Settings via `prx permissions open full-disk-access`.".to_string(),
            ),
            settings_uri: Some(MACOS_FULL_DISK_ACCESS_URI),
        },
        FdaProbeOutcome::OtherError(error) => PermissionCheck {
            id: "full_disk_access",
            label: "Full Disk Access (TCC)",
            status: PermissionStatus::Unknown,
            detail: format!("Metadata probe on {} returned: {error}", probed_path.display()),
            remediation: Some(
                "Verify Full Disk Access in System Settings via `prx permissions open full-disk-access`.".to_string(),
            ),
            settings_uri: Some(MACOS_FULL_DISK_ACCESS_URI),
        },
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_automation_probe(gui_ready: bool, probe: Option<Result<&ProbeOutput, &str>>) -> PermissionCheck {
    if !gui_ready {
        return PermissionCheck {
            id: "automation",
            label: "Automation / AppleEvents (TCC)",
            status: PermissionStatus::Unknown,
            detail: "Skipped Finder AppleEvents probe because current session is not an Aqua GUI session".to_string(),
            remediation: Some(
                "Run inside an Aqua GUI session (`prx service install`) or open settings via `prx permissions open automation`."
                    .to_string(),
            ),
            settings_uri: Some(MACOS_AUTOMATION_URI),
        };
    }

    match probe {
        Some(Ok(output)) if output.success && !output.stdout.trim().is_empty() => PermissionCheck {
            id: "automation",
            label: "Automation / AppleEvents (TCC)",
            status: PermissionStatus::Granted,
            detail: format!(
                "AppleEvents probe succeeded (target reported '{}')",
                output.stdout.trim()
            ),
            remediation: None,
            settings_uri: Some(MACOS_AUTOMATION_URI),
        },
        Some(Ok(output)) => {
            let stderr = output.stderr.trim();
            let lower = format!("{} {stderr}", output.stdout.trim()).to_ascii_lowercase();
            if lower.contains("-1743")
                || lower.contains("not authorized to send apple events")
                || lower.contains("not permitted")
            {
                PermissionCheck {
                    id: "automation",
                    label: "Automation / AppleEvents (TCC)",
                    status: PermissionStatus::Denied,
                    detail: format!("TCC denied AppleEvents automation: {stderr}"),
                    remediation: Some(
                        "Grant Automation permission in System Settings via `prx permissions open automation`."
                            .to_string(),
                    ),
                    settings_uri: Some(MACOS_AUTOMATION_URI),
                }
            } else {
                PermissionCheck {
                    id: "automation",
                    label: "Automation / AppleEvents (TCC)",
                    status: PermissionStatus::Unknown,
                    detail: format!(
                        "AppleEvents probe returned inconclusive status (exit={:?}): {}",
                        output.exit_code, stderr
                    ),
                    remediation: Some(
                        "Verify Automation permission in System Settings via `prx permissions open automation`."
                            .to_string(),
                    ),
                    settings_uri: Some(MACOS_AUTOMATION_URI),
                }
            }
        }
        Some(Err(error)) => PermissionCheck {
            id: "automation",
            label: "Automation / AppleEvents (TCC)",
            status: PermissionStatus::Unknown,
            detail: format!("AppleEvents probe did not complete: {error}"),
            remediation: Some(
                "Verify Automation permission in System Settings via `prx permissions open automation`.".to_string(),
            ),
            settings_uri: Some(MACOS_AUTOMATION_URI),
        },
        None => PermissionCheck {
            id: "automation",
            label: "Automation / AppleEvents (TCC)",
            status: PermissionStatus::Unknown,
            detail: "Automation status was not probed passively; verify in System Settings".to_string(),
            remediation: Some("Open macOS Automation settings via `prx permissions open automation`.".to_string()),
            settings_uri: Some(MACOS_AUTOMATION_URI),
        },
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn classify_clipboard(gui_ready: bool, has_pbcopy: bool, has_pbpaste: bool) -> PermissionCheck {
    if has_pbcopy && has_pbpaste {
        if gui_ready {
            PermissionCheck {
                id: "clipboard",
                label: "Desktop Clipboard (pbcopy/pbpaste)",
                status: PermissionStatus::Granted,
                detail: "/usr/bin/pbcopy and /usr/bin/pbpaste are available in Aqua session".to_string(),
                remediation: None,
                settings_uri: None,
            }
        } else {
            PermissionCheck {
                id: "clipboard",
                label: "Desktop Clipboard (pbcopy/pbpaste)",
                status: PermissionStatus::Unknown,
                detail: "/usr/bin/pbcopy and /usr/bin/pbpaste exist, but non-Aqua pasteboard namespaces may be isolated from the user desktop"
                    .to_string(),
                remediation: Some(
                    "Run PRX in an Aqua GUI session (`prx service install && prx service start`) to share the desktop clipboard."
                        .to_string(),
                ),
                settings_uri: None,
            }
        }
    } else {
        PermissionCheck {
            id: "clipboard",
            label: "Desktop Clipboard (pbcopy/pbpaste)",
            status: PermissionStatus::Unsupported,
            detail: "macOS clipboard utilities (/usr/bin/pbcopy, /usr/bin/pbpaste) were not found".to_string(),
            remediation: None,
            settings_uri: None,
        }
    }
}

#[cfg(target_os = "macos")]
fn probe_directory_fda(path: &Path) -> FdaProbeOutcome {
    // Directory open check only: drop ReadDir immediately without reading entries or file contents.
    match std::fs::read_dir(path) {
        Ok(iter) => {
            drop(iter);
            FdaProbeOutcome::Readable
        }
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => FdaProbeOutcome::PermissionDenied,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => FdaProbeOutcome::NotFound,
        Err(error) => FdaProbeOutcome::OtherError(error.to_string()),
    }
}

#[cfg(target_os = "macos")]
pub(super) fn collect_report() -> OsPermissionsReport {
    let manager_probe = run_probe_command("/bin/launchctl", &["managername"], PROBE_TIMEOUT);
    let manager_ref = manager_probe.as_ref().map_err(ToString::to_string);
    let (session_kind, gui_ready, gui_check) = parse_gui_session(manager_ref.as_ref().copied().map_err(String::as_str));

    let home = crate::config::user_home_dir();
    let launch_agent_check = home.as_ref().map_or_else(
        || PermissionCheck {
            id: "launch_agent_aqua",
            label: "LaunchAgent Aqua Session Configuration",
            status: PermissionStatus::Unknown,
            detail: "Could not resolve user home directory for LaunchAgents inspection".to_string(),
            remediation: None,
            settings_uri: None,
        },
        |home_dir| {
            let plist_path = home_dir
                .join("Library")
                .join("LaunchAgents")
                .join("com.prx.daemon.plist");
            if plist_path.is_file() {
                let content = std::fs::read_to_string(&plist_path);
                let content_ref = content.as_deref().map_err(ToString::to_string);
                parse_launch_agent_aqua(&plist_path, Some(content_ref.as_ref().copied().map_err(String::as_str)))
            } else {
                parse_launch_agent_aqua(&plist_path, None)
            }
        },
    );

    // Sending AppleEvents (`osascript -e 'tell application ...'`) triggers a modal
    // macOS TCC consent dialog when Automation has not been decided yet. Only run
    // passive non-dialog checks during status inspection; report `Unknown` with
    // official System Settings deep links for AppleEvents/Accessibility/Screen Recording.
    let accessibility_check = parse_accessibility_probe(gui_ready, None);
    let screen_recording_check = build_screen_recording_check(gui_ready);

    let fda_check = home.as_ref().map_or_else(
        || PermissionCheck {
            id: "full_disk_access",
            label: "Full Disk Access (TCC)",
            status: PermissionStatus::Unknown,
            detail: "Could not resolve user home directory for Full Disk Access check".to_string(),
            remediation: Some(
                "Verify Full Disk Access in System Settings via `prx permissions open full-disk-access`.".to_string(),
            ),
            settings_uri: Some(MACOS_FULL_DISK_ACCESS_URI),
        },
        |home_dir| {
            let tcc_dir = home_dir
                .join("Library")
                .join("Application Support")
                .join("com.apple.TCC");
            let tcc_outcome = probe_directory_fda(&tcc_dir);
            if tcc_outcome == FdaProbeOutcome::NotFound {
                let mail_dir = home_dir.join("Library").join("Mail");
                let mail_outcome = probe_directory_fda(&mail_dir);
                classify_full_disk_access(&mail_outcome, &mail_dir)
            } else {
                classify_full_disk_access(&tcc_outcome, &tcc_dir)
            }
        },
    );

    let automation_check = parse_automation_probe(gui_ready, None);
    let clipboard_check = classify_clipboard(
        gui_ready,
        Path::new("/usr/bin/pbcopy").is_file(),
        Path::new("/usr/bin/pbpaste").is_file(),
    );

    let autonomous_ready = gui_ready
        && launch_agent_check.status != PermissionStatus::Denied
        && clipboard_check.status == PermissionStatus::Granted;

    OsPermissionsReport {
        os: "macos",
        arch: std::env::consts::ARCH,
        session_kind,
        gui_ready,
        autonomous_ready,
        checks: vec![
            gui_check,
            launch_agent_check,
            accessibility_check,
            screen_recording_check,
            fda_check,
            automation_check,
            clipboard_check,
        ],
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

    fn err_probe(code: i32, stdout: &str, stderr: &str) -> ProbeOutput {
        ProbeOutput {
            success: false,
            exit_code: Some(code),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    #[test]
    fn macos_gui_session_distinguishes_aqua_from_background() {
        let aqua = ok_probe("Aqua\n");
        let (kind, ready, check) = parse_gui_session(Ok(&aqua));
        assert_eq!(kind, "aqua", "Aqua managername must map to aqua session_kind");
        assert!(ready, "Aqua session must be gui_ready");
        assert_eq!(check.status, PermissionStatus::Granted);

        let bg = ok_probe("Background\n");
        let (bg_kind, bg_ready, bg_check) = parse_gui_session(Ok(&bg));
        assert_eq!(bg_kind, "background", "Background managername must map to background");
        assert!(!bg_ready, "Background session must not be gui_ready");
        assert_eq!(bg_check.status, PermissionStatus::Denied);
        assert!(
            bg_check
                .remediation
                .as_deref()
                .is_some_and(|text| text.contains("prx service install")),
            "Background session remediation must mention prx service install"
        );
    }

    #[test]
    fn macos_launch_agent_plist_parser_checks_aqua_session_type() {
        let plist_path = Path::new("/Users/prx_user/Library/LaunchAgents/com.prx.daemon.plist");
        let with_aqua = "<plist><dict><key>Label</key><string>com.prx.daemon</string><key>LimitLoadToSessionType</key><string>Aqua</string></dict></plist>";
        let without_aqua = "<plist><dict><key>Label</key><string>com.prx.daemon</string></dict></plist>";

        assert_eq!(
            parse_launch_agent_aqua(plist_path, Some(Ok(with_aqua))).status,
            PermissionStatus::Granted,
            "Aqua LaunchAgent plist must be Granted"
        );
        assert_eq!(
            parse_launch_agent_aqua(plist_path, Some(Ok(without_aqua))).status,
            PermissionStatus::Denied,
            "LaunchAgent plist missing LimitLoadToSessionType=Aqua must be Denied"
        );
        assert_eq!(
            parse_launch_agent_aqua(plist_path, None).status,
            PermissionStatus::Unknown,
            "Uninstalled LaunchAgent plist must be Unknown"
        );
    }

    #[test]
    fn macos_accessibility_and_automation_parsers_cover_granted_denied_and_passive_modes() {
        let granted_ax = ok_probe("true\n");
        assert_eq!(
            parse_accessibility_probe(true, Some(Ok(&granted_ax))).status,
            PermissionStatus::Granted
        );

        let denied_ax = ok_probe("false\n");
        assert_eq!(
            parse_accessibility_probe(true, Some(Ok(&denied_ax))).status,
            PermissionStatus::Denied
        );

        let tcc_denied = err_probe(
            1,
            "",
            "execution error: Not authorized to send Apple events to Finder. (-1743)",
        );
        assert_eq!(
            parse_automation_probe(true, Some(Ok(&tcc_denied))).status,
            PermissionStatus::Denied
        );

        let finder_ok = ok_probe("Finder\n");
        assert_eq!(
            parse_automation_probe(true, Some(Ok(&finder_ok))).status,
            PermissionStatus::Granted
        );

        let passive_ax = parse_accessibility_probe(true, None);
        assert_eq!(passive_ax.status, PermissionStatus::Unknown);
        assert_eq!(passive_ax.settings_uri, Some(MACOS_ACCESSIBILITY_URI));

        let non_aqua_auto = parse_automation_probe(false, None);
        assert_eq!(non_aqua_auto.status, PermissionStatus::Unknown);
        assert_eq!(non_aqua_auto.settings_uri, Some(MACOS_AUTOMATION_URI));
    }

    #[test]
    fn macos_fda_and_screen_recording_checks_never_read_contents_or_prompt() {
        let p = Path::new("/Users/prx_user/Library/Application Support/com.apple.TCC");
        assert_eq!(
            classify_full_disk_access(&FdaProbeOutcome::Readable, p).status,
            PermissionStatus::Granted
        );
        let denied = classify_full_disk_access(&FdaProbeOutcome::PermissionDenied, p);
        assert_eq!(denied.status, PermissionStatus::Denied);
        assert_eq!(denied.settings_uri, Some(MACOS_FULL_DISK_ACCESS_URI));

        let screen = build_screen_recording_check(true);
        assert_eq!(screen.status, PermissionStatus::Unknown);
        assert_eq!(screen.settings_uri, Some(MACOS_SCREEN_RECORDING_URI));

        assert_eq!(classify_clipboard(true, true, true).status, PermissionStatus::Granted);
        assert_eq!(classify_clipboard(false, true, true).status, PermissionStatus::Unknown);
        assert_eq!(
            classify_clipboard(true, false, false).status,
            PermissionStatus::Unsupported
        );
    }
}
