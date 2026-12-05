//! Linux desktop display, headless fallback, linger, and privilege posture diagnostics.

#[cfg(target_os = "linux")]
use super::{OsPermissionsReport, run_probe_command};
#[cfg(any(target_os = "linux", test))]
use super::{PermissionCheck, PermissionStatus, ProbeOutput};
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LinuxSessionEnv {
    pub wayland_display: Option<String>,
    pub display: Option<String>,
    pub xdg_session_type: Option<String>,
    pub xdg_runtime_dir: Option<String>,
    pub dbus_session_bus_address: Option<String>,
}

#[cfg(any(target_os = "linux", test))]
fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_gui_session(env: &LinuxSessionEnv) -> (String, bool, PermissionCheck) {
    let wayland = non_empty(env.wayland_display.as_deref());
    let x11 = non_empty(env.display.as_deref());
    let dbus_note = if non_empty(env.dbus_session_bus_address.as_deref()).is_some() {
        "DBUS_SESSION_BUS_ADDRESS set"
    } else {
        "DBUS_SESSION_BUS_ADDRESS unset"
    };

    match (wayland, x11) {
        (Some(wl), _) => (
            "wayland".to_string(),
            true,
            PermissionCheck {
                id: "gui_session",
                label: "Linux Graphical Session",
                status: PermissionStatus::Granted,
                detail: format!("Wayland session active (WAYLAND_DISPLAY={wl}, {dbus_note})"),
                remediation: None,
                settings_uri: None,
            },
        ),
        (None, Some(disp)) => (
            "x11".to_string(),
            true,
            PermissionCheck {
                id: "gui_session",
                label: "Linux Graphical Session",
                status: PermissionStatus::Granted,
                detail: format!("X11 session active (DISPLAY={disp}, {dbus_note})"),
                remediation: None,
                settings_uri: None,
            },
        ),
        (None, None) => {
            let hint = non_empty(env.xdg_session_type.as_deref()).unwrap_or("tty/headless");
            (
                "headless".to_string(),
                false,
                PermissionCheck {
                    id: "gui_session",
                    label: "Linux Graphical Session",
                    status: PermissionStatus::Denied,
                    detail: format!(
                        "No DISPLAY or WAYLAND_DISPLAY in environment (XDG_SESSION_TYPE={hint}, {dbus_note})"
                    ),
                    remediation: Some(
                        "Launch from a desktop session, regenerate user unit via `prx service install` (PassEnvironment), or wrap browser/GUI commands with `xvfb-run`."
                            .to_string(),
                    ),
                    settings_uri: None,
                },
            )
        }
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn classify_headless_display(gui_ready: bool, has_xvfb: bool, has_xvfb_run: bool) -> PermissionCheck {
    let mut found = Vec::new();
    if has_xvfb {
        found.push("Xvfb");
    }
    if has_xvfb_run {
        found.push("xvfb-run");
    }

    if !found.is_empty() {
        PermissionCheck {
            id: "headless_display",
            label: "Headless Virtual Display (Xvfb)",
            status: PermissionStatus::Granted,
            detail: format!("Virtual framebuffer available in PATH: {}", found.join(", ")),
            remediation: None,
            settings_uri: None,
        }
    } else if gui_ready {
        PermissionCheck {
            id: "headless_display",
            label: "Headless Virtual Display (Xvfb)",
            status: PermissionStatus::Unknown,
            detail: "Xvfb / xvfb-run not installed (not required while an active desktop display is present)"
                .to_string(),
            remediation: Some(
                "Install `xvfb` (`apt install xvfb` or `dnf install xorg-x11-server-Xvfb`) if headless display fallback is needed."
                    .to_string(),
            ),
            settings_uri: None,
        }
    } else {
        PermissionCheck {
            id: "headless_display",
            label: "Headless Virtual Display (Xvfb)",
            status: PermissionStatus::Denied,
            detail: "Headless session has neither DISPLAY/WAYLAND_DISPLAY nor Xvfb/xvfb-run in PATH".to_string(),
            remediation: Some(
                "Install `xvfb` (`apt install xvfb` or `dnf install xorg-x11-server-Xvfb`) for headless GUI and browser automation."
                    .to_string(),
            ),
            settings_uri: None,
        }
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn classify_clipboard(available_tools: &[&str]) -> PermissionCheck {
    if available_tools.is_empty() {
        PermissionCheck {
            id: "clipboard",
            label: "Desktop Clipboard Utilities",
            status: PermissionStatus::Denied,
            detail: "None of wl-copy, xclip, xsel, or WSL clip.exe were found in PATH".to_string(),
            remediation: Some(
                "Install `wl-clipboard` (Wayland) or `xclip` / `xsel` (X11) for clipboard integration.".to_string(),
            ),
            settings_uri: None,
        }
    } else {
        PermissionCheck {
            id: "clipboard",
            label: "Desktop Clipboard Utilities",
            status: PermissionStatus::Granted,
            detail: format!("Clipboard tools available in PATH: {}", available_tools.join(", ")),
            remediation: None,
            settings_uri: None,
        }
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn classify_desktop_input(session_kind: &str, available_tools: &[&str]) -> PermissionCheck {
    if !available_tools.is_empty() {
        PermissionCheck {
            id: "desktop_input",
            label: "Desktop Input Automation Tools",
            status: PermissionStatus::Granted,
            detail: format!("Input automation tools in PATH: {}", available_tools.join(", ")),
            remediation: None,
            settings_uri: None,
        }
    } else {
        let hint = if session_kind == "wayland" {
            "Install `wtype` or `ydotool` for Wayland input automation."
        } else {
            "Install `xdotool` (X11) or `ydotool` / `wtype` (Wayland) if synthetic desktop input is needed."
        };
        PermissionCheck {
            id: "desktop_input",
            label: "Desktop Input Automation Tools",
            status: PermissionStatus::Unknown,
            detail: "No synthetic input helper (ydotool, wtype, xdotool) found in PATH".to_string(),
            remediation: Some(hint.to_string()),
            settings_uri: None,
        }
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_service_linger(probe: Result<&ProbeOutput, &str>, user: &str) -> PermissionCheck {
    let safe_user = if user.trim().is_empty() { "$USER" } else { user.trim() };
    match probe {
        Ok(output) if output.success => {
            let line = output.stdout.trim();
            if line.eq_ignore_ascii_case("Linger=yes") {
                PermissionCheck {
                    id: "service_linger",
                    label: "systemd User Linger",
                    status: PermissionStatus::Granted,
                    detail: format!("loginctl reports Linger=yes for '{safe_user}'"),
                    remediation: None,
                    settings_uri: None,
                }
            } else if line.eq_ignore_ascii_case("Linger=no") {
                PermissionCheck {
                    id: "service_linger",
                    label: "systemd User Linger",
                    status: PermissionStatus::Denied,
                    detail: format!(
                        "loginctl reports Linger=no for '{safe_user}' (user services stop when session logs out)"
                    ),
                    remediation: Some(format!(
                        "Run `loginctl enable-linger {safe_user}` to keep user services running."
                    )),
                    settings_uri: None,
                }
            } else {
                PermissionCheck {
                    id: "service_linger",
                    label: "systemd User Linger",
                    status: PermissionStatus::Unknown,
                    detail: format!("loginctl returned unexpected output: {line}"),
                    remediation: None,
                    settings_uri: None,
                }
            }
        }
        Ok(output) => PermissionCheck {
            id: "service_linger",
            label: "systemd User Linger",
            status: PermissionStatus::Unknown,
            detail: format!(
                "loginctl linger query unavailable (exit={:?}): {}",
                output.exit_code,
                output.stderr.trim()
            ),
            remediation: None,
            settings_uri: None,
        },
        Err(error) => PermissionCheck {
            id: "service_linger",
            label: "systemd User Linger",
            status: PermissionStatus::Unknown,
            detail: format!("loginctl unavailable: {error}"),
            remediation: None,
            settings_uri: None,
        },
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_privilege_automation(
    has_pkexec: bool,
    sudo_probe: Option<Result<&ProbeOutput, &str>>,
) -> PermissionCheck {
    if let Some(Ok(output)) = sudo_probe {
        if output.success {
            return PermissionCheck {
                id: "privilege_automation",
                label: "Privilege Automation (sudo -n / polkit)",
                status: PermissionStatus::Granted,
                detail: "Non-interactive `sudo -n true` succeeded".to_string(),
                remediation: None,
                settings_uri: None,
            };
        }
    }

    if has_pkexec {
        PermissionCheck {
            id: "privilege_automation",
            label: "Privilege Automation (sudo -n / polkit)",
            status: PermissionStatus::Unknown,
            detail: "Non-interactive `sudo -n` requires credentials; `pkexec` (Polkit) is installed for desktop elevation consent"
                .to_string(),
            remediation: None,
            settings_uri: None,
        }
    } else {
        PermissionCheck {
            id: "privilege_automation",
            label: "Privilege Automation (sudo -n / polkit)",
            status: PermissionStatus::Unknown,
            detail: "Neither passwordless `sudo -n` nor `pkexec` is active; administrative commands require interactive elevation"
                .to_string(),
            remediation: None,
            settings_uri: None,
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn collect_report() -> OsPermissionsReport {
    let env = LinuxSessionEnv {
        wayland_display: std::env::var("WAYLAND_DISPLAY").ok(),
        display: std::env::var("DISPLAY").ok(),
        xdg_session_type: std::env::var("XDG_SESSION_TYPE").ok(),
        xdg_runtime_dir: std::env::var("XDG_RUNTIME_DIR").ok(),
        dbus_session_bus_address: std::env::var("DBUS_SESSION_BUS_ADDRESS").ok(),
    };

    let (session_kind, gui_ready, gui_check) = parse_gui_session(&env);

    let has_xvfb = which::which("Xvfb").is_ok();
    let has_xvfb_run = which::which("xvfb-run").is_ok();
    let headless_check = classify_headless_display(gui_ready, has_xvfb, has_xvfb_run);

    let clipboard_candidates = ["wl-copy", "xclip", "xsel", "clip.exe"];
    let available_clipboard: Vec<&str> = clipboard_candidates
        .into_iter()
        .filter(|bin| which::which(bin).is_ok())
        .collect();
    let clipboard_check = classify_clipboard(&available_clipboard);

    let input_candidates = ["ydotool", "wtype", "xdotool"];
    let available_input: Vec<&str> = input_candidates
        .into_iter()
        .filter(|bin| which::which(bin).is_ok())
        .collect();
    let input_check = classify_desktop_input(&session_kind, &available_input);

    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_default();
    let linger_check = if user.trim().is_empty() {
        parse_service_linger(Err("USER environment variable is unset"), "$USER")
    } else {
        let probe = run_probe_command("loginctl", &["show-user", user.trim(), "-p", "Linger"], PROBE_TIMEOUT);
        let probe_ref = probe.as_ref().map_err(ToString::to_string);
        parse_service_linger(probe_ref.as_ref().copied().map_err(String::as_str), user.trim())
    };

    let has_pkexec = which::which("pkexec").is_ok();
    let sudo_probe = if which::which("sudo").is_ok() {
        Some(run_probe_command("sudo", &["-n", "true"], PROBE_TIMEOUT))
    } else {
        None
    };
    let sudo_err = sudo_probe
        .as_ref()
        .and_then(|res| res.as_ref().err().map(ToString::to_string));
    let sudo_ref = match (&sudo_probe, &sudo_err) {
        (Some(Ok(out)), _) => Some(Ok(out)),
        (_, Some(err)) => Some(Err(err.as_str())),
        (None, None) => None,
    };
    let privilege_check = parse_privilege_automation(has_pkexec, sudo_ref);

    let autonomous_ready = gui_ready || headless_check.status == PermissionStatus::Granted;

    OsPermissionsReport {
        os: "linux",
        arch: std::env::consts::ARCH,
        session_kind,
        gui_ready,
        autonomous_ready,
        checks: vec![
            gui_check,
            headless_check,
            clipboard_check,
            input_check,
            linger_check,
            privilege_check,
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

    fn err_probe(code: i32, stderr: &str) -> ProbeOutput {
        ProbeOutput {
            success: false,
            exit_code: Some(code),
            stdout: String::new(),
            stderr: stderr.to_string(),
        }
    }

    #[test]
    fn linux_gui_session_parses_wayland_x11_and_headless() {
        let wl_env = LinuxSessionEnv {
            wayland_display: Some("wayland-0".to_string()),
            display: Some(":0".to_string()),
            xdg_session_type: Some("wayland".to_string()),
            xdg_runtime_dir: Some("/run/user/1000".to_string()),
            dbus_session_bus_address: Some("unix:path=/run/user/1000/bus".to_string()),
        };
        let (kind, ready, check) = parse_gui_session(&wl_env);
        assert_eq!(kind, "wayland");
        assert!(ready);
        assert_eq!(check.status, PermissionStatus::Granted);

        let x11_env = LinuxSessionEnv {
            display: Some(":1".to_string()),
            ..LinuxSessionEnv::default()
        };
        let (x_kind, x_ready, x_check) = parse_gui_session(&x11_env);
        assert_eq!(x_kind, "x11");
        assert!(x_ready);
        assert_eq!(x_check.status, PermissionStatus::Granted);

        let headless_env = LinuxSessionEnv::default();
        let (h_kind, h_ready, h_check) = parse_gui_session(&headless_env);
        assert_eq!(h_kind, "headless");
        assert!(!h_ready);
        assert_eq!(h_check.status, PermissionStatus::Denied);
    }

    #[test]
    fn linux_linger_and_headless_display_parsers_report_actionable_remediation() {
        let linger_yes = ok_probe("Linger=yes\n");
        assert_eq!(
            parse_service_linger(Ok(&linger_yes), "prx_user").status,
            PermissionStatus::Granted
        );

        let linger_no = ok_probe("Linger=no\n");
        let denied = parse_service_linger(Ok(&linger_no), "prx_user");
        assert_eq!(denied.status, PermissionStatus::Denied);
        assert!(
            denied
                .remediation
                .as_deref()
                .is_some_and(|text| text.contains("loginctl enable-linger prx_user")),
            "linger remediation must include exact loginctl command"
        );

        assert_eq!(
            classify_headless_display(false, false, true).status,
            PermissionStatus::Granted
        );
        assert_eq!(
            classify_headless_display(false, false, false).status,
            PermissionStatus::Denied
        );
    }

    #[test]
    fn linux_clipboard_input_and_privilege_parsers_handle_all_states() {
        assert_eq!(classify_clipboard(&["wl-copy"]).status, PermissionStatus::Granted);
        assert_eq!(classify_clipboard(&[]).status, PermissionStatus::Denied);

        assert_eq!(
            classify_desktop_input("wayland", &["wtype"]).status,
            PermissionStatus::Granted
        );
        assert_eq!(classify_desktop_input("wayland", &[]).status, PermissionStatus::Unknown);

        let sudo_ok = ok_probe("");
        assert_eq!(
            parse_privilege_automation(false, Some(Ok(&sudo_ok))).status,
            PermissionStatus::Granted
        );
        let sudo_pw = err_probe(1, "sudo: a password is required");
        assert_eq!(
            parse_privilege_automation(true, Some(Ok(&sudo_pw))).status,
            PermissionStatus::Unknown
        );
    }
}
