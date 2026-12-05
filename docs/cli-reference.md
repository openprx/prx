# CLI Reference

This reference covers key `prx` CLI commands for interactive chat, service management, diagnostics, and OS-level permission readiness.

## Core Runtime Commands

- `prx init [--interactive]` — initialize or repair configuration, credentials, channels, and workspace files.
- `prx go [--message <text>]` — zero-configuration session in a temporary workspace without writing configuration files.
- `prx chat [--plain] [--message <text>] [--save] [--session <id>]` — interactive fullscreen TUI or single-turn chat execution.
- `prx daemon [--host <addr>] [--port <port>]` — run the gateway server, configured channels, heartbeat monitor, and schedulers.
- `prx gateway [--host <addr>] [--port <port>]` — run the HTTP gateway and Web Console API server.
- `prx status [--json]` — inspect active runtime and configuration status.
- `prx doctor` — run non-destructive configuration, credential, daemon, OS session/permission, and environment checks.

## OS Permissions and Interactive Session Commands (`prx permissions`)

Modern operating systems enforce session and privacy boundaries outside PRX's internal policy engine (such as macOS `Aqua` vs `Background` `launchd` sessions and TCC grants, Linux `WAYLAND_DISPLAY` / `DISPLAY` / `Xvfb` / `loginctl` linger, and Windows Session 0 isolation / Developer Mode).

### `prx permissions status`

Inspect the current OS session posture and capability readiness passively without modifying configuration or triggering OS consent dialogs:

```bash
prx permissions status
prx permissions status --json
```

JSON fields returned by `prx permissions status --json` (and identically by the `os_permissions_status` tool and `GET /api/system/permissions`):

- `os` — host operating system (`macos`, `linux`, `windows`).
- `arch` — CPU architecture (`aarch64`, `x86_64`, etc.).
- `session_kind` — detected session class (`aqua`, `background`, `wayland`, `x11`, `headless`, `interactive`, `service_session_0`, etc.).
- `gui_ready` — whether the current process is attached to an interactive graphical session.
- `autonomous_ready` — whether graphical or headless display prerequisites for desktop/browser automation are satisfied.
- `checks` — array of `PermissionCheck` entries (`id`, `label`, `status` in `granted | denied | unknown | unsupported`, `detail`, optional `remediation`, and optional static `settings_uri`).

### `prx permissions open <target>`

Open the official OS Settings page for a strictly whitelisted static target URI:

```bash
prx permissions open accessibility
prx permissions open screen-recording
prx permissions open full-disk-access
prx permissions open automation
prx permissions open developer-mode
```

Supported targets:

| Target | OS | Official URI |
|--------|----|--------------|
| `accessibility` | macOS | `x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility` |
| `screen-recording` | macOS | `x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture` |
| `full-disk-access` | macOS | `x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles` |
| `automation` | macOS | `x-apple.systempreferences:com.apple.preference.security?Privacy_Automation` |
| `developer-mode` | Windows | `ms-settings:developers` |

Unknown targets or targets belonging to a different operating system are rejected with a descriptive error and never invoke a shell.

## Service Management (`prx service`)

```bash
prx service install [--user] [--yes] [--dry-run]
prx service start
prx service status
prx service restart
prx service stop
prx service uninstall
```

- **macOS (`launchd`)**: writes `~/Library/LaunchAgents/com.prx.daemon.plist` with `LimitLoadToSessionType = Aqua` and `ProcessType = Interactive` so the daemon runs inside the logged-in user's graphical session.
- **Linux (`systemd --user`)**: writes `~/.config/systemd/user/prx.service` with `PassEnvironment=DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS` alongside the resolved `PATH`.
- **Windows (`schtasks`)**: registers an interactive `ONLOGON` scheduled task (`PRX Daemon`).
