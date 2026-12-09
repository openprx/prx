# CLI Reference

This reference covers key `prx` CLI commands for interactive chat, service management, diagnostics, and OS-level permission readiness.

## Core Runtime Commands

- `prx init [--interactive]` — initialize or repair configuration, credentials, channels, and workspace files.
- `prx go [--message <text>]` — zero-configuration session in a temporary workspace without writing configuration files.
- `prx chat [--workdir <dir>] [--plain] [--message <text>] [--save] [--session <id>]` — interactive fullscreen TUI or single-turn chat execution.
- `prx project <status|list|trust|revoke>` — inspect, confirm, or revoke external project trust decisions stored in `<workspace_dir>/state/projects.json`.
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

## External Project Detection and Trust (`prx chat` & `prx project`)

When `prx chat` launches inside the personal PRX workspace (`workspace_dir`), the configuration directory, or an unanchored `$HOME` directory, it preserves standard personal-workspace behavior with no confirmation prompt.

When `prx chat` launches from an external directory (or with `--workdir <dir>` / `[runtime].workdir`), it resolves the canonical project root before building project context, reading repository instructions, or running project operations:

- **Git repositories and linked worktrees**: launching from the repository root or any nested subdirectory resolves the nearest Git root and binds the shared Git common directory (`proj-<16hex>`).
- **Non-Git directories**: resolves either the nearest ancestor carrying `.prx-project-id` or the canonical target directory itself.
- **Interactive trust prompt**: for new, unconfirmed legacy, revoked, or moved (`path-changed`) projects, `prx chat` displays the project name, canonical root path, registration status (`new` vs `existing`), and trust status, then offers three choices:
  1. **Trust project** — persists `trust_status = "trusted"` and `trusted_root` in `<workspace_dir>/state/projects.json` and enters isolated project context under `projects/<project_id>/`. Confirming trust never increases tool permissions (`[autonomy]` and `SecurityPolicy` remain unchanged).
  2. **Read-only mode** — inspects the directory with session autonomy clamped to `read_only`, skips external `AGENTS.md` / `CLAUDE.md` / `projects/<id>/MEMORY.md` instructions, and writes nothing to `state/projects.json`, `.prx-project-id`, saved sessions, or the repository.
  3. **Reject and exit** — exits cleanly (`0`) without touching disk or contacting any model provider.
- **Non-interactive safety stop**: launching `prx chat --message ...` (or with non-TTY standard input) against an untrusted, legacy-unconfirmed, revoked, or moved project exits non-zero before bootstrap and prints instructions to confirm trust interactively or via `prx project trust`.

### `prx project` CLI Subcommands

```bash
prx project status [--workdir <dir>] [--json]
prx project list [--json]
prx project trust [<dir>]
prx project revoke <project-id-or-path>
```

### `/project` Slash Commands in `prx chat`

- `/project` or `/project status` — display active scope (`Personal workspace` or external project name, canonical root, `project_id`, and trust badge).
- `/project list` — list `Personal workspace` and every registered project in `state/projects.json` with active marker, canonical path, `project_id`, and effective trust status (`trusted`, `untrusted`, `unconfirmed`, `revoked`, `path-changed`).
- `/project switch <personal|id|path>` — switch active session context between `Personal workspace` and a `trusted` project (refusing untrusted, revoked, or moved projects until confirmed).
- `/project trust [path]` — confirm trust for the current or specified external project directory.
- `/project revoke [id|path]` — revoke trust in `state/projects.json` so the next launch requires explicit re-confirmation.

### Status, Operational Awareness, Cost, and MCP Slash Commands in `prx chat`

- `/status` — display a unified read-only operational report covering session identity and mode/autonomy, active project context, current provider/model and reasoning level, context window usage (`ctx: X%`), cumulative session token/cache/cost metrics, live instance real-time status (`daemon`, channels, active flows, workers, schedules, providers), current-chat background tasks (`active` and `history`), main turn queue state, and cached MCP server status. Available both when idle and immediately during an active streaming turn (`/status` or `/now /status`).
- `/aware [status|on|off]` — inspect or toggle instance-wide operational awareness (`Alt+A` toggles the read-only `INSTANCE OVERVIEW` drawer). On normal `prx chat` startup, the background awareness stream runs silently with `0` top header rows and surfaces real-time operational state inside `/status` and `/aware`; running `/aware on` pins the 1-row top `INSTANCE` overview ribbon, and `/aware off` disables awareness for the session.
- `/cost` — display cumulative session turn count, metered prompt/completion/cache/total tokens, reported vs estimated split, and USD or subscription cost summary.
- `/mcp` — display configured MCP servers, transport, cached health, and discovered tool counts without spawning external server processes.


