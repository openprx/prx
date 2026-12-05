# Web Console v2 DIY, Skins, Sandboxed UI Plugins & Marketplace

PRX Web Console v2 provides a persistent, authenticated customization plane backed by `$PRX_STATE/console/`. All API routes are mounted under `/api/console/*` with standard bearer / `prx_console_token` authentication and atomic `fs2`-locked storage.

## Storage Layout (`$PRX_STATE/console/`)

- `diy/profile.json` — Visual DIY profile (active skin, density, brand, sidebar layout, overview widgets, validated custom CSS tokens).
- `console.patch.toml` (+ `console.patch.toml.bak`) — Declarative TOML patch with automatic backup and one-step revert.
- `skins/<id>/` — Pure-asset skin packs (`skin.json`, `tokens.css`, optional `overrides.css`).
- `plugins/<id>/` — Tier A sandboxed UI plugins (`prx-ui-plugin.json`, `index.html`).
- `plugin-kv/<id>.json` — Isolated per-plugin JSON key-value store (`<= 1 MiB` per plugin).
- `local-market/index.json` — Optional local marketplace overlay merged with the built-in starter catalog.
- `market-sources.json` — User-configured marketplace catalog sources.
- `prompts.json` — Shared workspace prompt library (`/api/prompts`), included in portable bundle export/import.

## API Reference

### Foundation & Hot Reload

- `GET /api/console/bootstrap` — Read-only 7-field bootstrap metadata (`version`, `default_skin`, `skins`, `locales`, `autonomy`, `diy_enabled`, `override_active`).
- `POST /api/console/diy/reload` — Re-scans `$PRX_STATE/console/`, increments the reload generation, and broadcasts `console_diy_reloaded`.
- `GET /api/console/diy/events` — Authenticated Server-Sent Events (`text/event-stream`) stream emitting `event: console_diy_reloaded` frames and 20-second keep-alive heartbeats.

### Visual DIY Profile & Declarative Patch

- `GET / PUT /api/console/diy/profile` — Reads or updates `diy/profile.json`. Validates `density` (`compact`, `comfortable`, `zen`), `active_skin`, relative routes, widget spans (`1..=4`), and `custom_tokens` (`--color-*`, `--radius-*`, `--font-*`, `--blur-*` only; rejects `url(`, `@import`, `expression(`, `javascript:`, comments, and braces).
- `GET / PUT /api/console/diy/patch` — Reads or atomically replaces `console.patch.toml`. Invalid TOML returns `400` (`invalid_toml`). Saving over an existing patch writes `console.patch.toml.bak`.
- `POST /api/console/diy/patch/revert` — Restores `console.patch.toml.bak` (`404` when no backup exists).

### Pure-Asset Skin Packs

- `GET /api/console/skins` — Lists the 5 built-in skins (`jade`, `cyber`, `amber`, `crimson`, `mono`) plus installed pure-asset skins.
- `POST /api/console/skins/install` — Validates skin ID (cannot collide with built-ins), enforces token-only CSS safety (no `@import`, `url(`, quotes, comments, `javascript:`, or `expression(`), verifies optional `expected_sha256` against `sha256(tokens_css + overrides_css)`, and installs atomically.
- `DELETE /api/console/skins/{id}` — Deletes an installed skin (`400` for built-in skins).
- Static assets are served at `GET /console-assets/skins/{skin_id}/{*path}` with strict sandboxing and CSS validation.

### Tier A Sandboxed UI Plugins & Isolated KV

- `GET /api/console/ui-plugins` — Lists installed UI plugins with their `entry_url`.
- `POST /api/console/ui-plugins/install` — Validates safe ID, mount slots (`sidebar.nav`, `overview.widget`, `chat.rightPanel`, `chat.toolbar`, `chat.messageAction`, `session.dashboard`, `commandPalette`, `statusBar`), permission allowlist (`ui:theme`, `ui:i18n`, `ui:toast`, `ui:navigate`, `read:status`, `read:cost`, `read:sessions`, `read:agents`, `read:tasks`, `read:xin`, `chat:insertDraft`, `storage:plugin`, or `proxy:wasm:<id>`), `<= 512 KiB` HTML limit, and optional `expected_sha256`.
- `PATCH /api/console/ui-plugins/{id}/toggle` — Enables or disables a plugin (`{ "enabled": true }`).
- `DELETE /api/console/ui-plugins/{id}` — Deletes plugin assets and its isolated KV store.
- `GET / PUT /api/console/ui-plugins/{id}/kv` — Reads or writes plugin KV entries (`<= 1 MiB`, returning `413 Payload Too Large` on exceed).
- Static assets are served at `GET /console-assets/ui-plugins/{plugin_id}/{*path}` with `X-Content-Type-Options: nosniff` and strict sandbox CSP (`default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'none'; form-action 'none'; frame-ancestors 'self'`).

Tier A plugins run inside `<iframe sandbox="allow-scripts allow-forms">` (without `allow-same-origin`) and communicate with the Console host over the `@prx/ui-sdk` `prx_rpc: "1.0"` `postMessage` bridge without ever receiving bearer tokens or cookies.

### Unified 5-Kind Marketplace

- `GET /api/console/market/index?kind=&q=&source=` — Returns unified catalog items across all 5 kinds (`ui-plugin`, `skin`, `skill`, `wasm-plugin`, `mcp-server`), merging the built-in starter catalog (including `prx-kanban-board`, `prx-telemetry-widget`, `frosted-jade`, `obsidian-gold`, and `console-diy-architect`) with any local `$PRX_STATE/console/local-market/index.json` overlay and annotating live `installed` and `enabled` state.
- `GET / POST /api/console/market/sources` — Lists or registers marketplace catalog sources (`https://`, `local://`, `file://`, or loopback `http://`).

### Credential-Free Portable Bundles

- `POST /api/console/diy/bundle/export` — Exports a `prx.console.bundle.v1` JSON bundle containing the visual DIY profile, declarative patch, installed skins, installed UI plugin metadata, and workspace prompts. Credentials, API keys, pairing tokens, KV stores, and transcripts are never included.
- `POST /api/console/diy/bundle/import` — Validates schema, rejects secret-like keys/values and path traversal, previews changes when `dry_run: true`, and applies profile, patch, skins, plugin toggle states, and prompts when `dry_run: false`.

## Self-DIY Workflow

An operator or PRX agent can customize the console live without rebuilding the frontend:

1. Inspect current state via `GET /api/console/diy/profile`, `GET /api/console/skins`, and `GET /api/console/market/index`.
2. Apply layout or token edits via `PUT /api/console/diy/profile`, write declarative overrides via `PUT /api/console/diy/patch`, or install a pure-asset skin / Tier A UI plugin.
3. Connected Console tabs receive `console_diy_reloaded` over `GET /api/console/diy/events` and hot-refresh immediately.
4. Export a credential-free snapshot via `POST /api/console/diy/bundle/export` to replicate the setup across machines.
