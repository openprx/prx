//! Unified 5-kind Console Marketplace (`ui-plugin`, `skin`, `skill`,
//! `wasm-plugin`, `mcp-server`), built-in starter catalog, local overlay
//! (`$PRX_STATE/console/local-market/index.json`), and source registry.

use super::{
    MAX_TEXT_FILE_BYTES, acquire_write_lock, atomic_write_file, coded_error, console_root, is_safe_id,
    read_file_bounded, sha256_hex, skins, storage_error, ui_plugins,
};
use crate::gateway::AppState;
use crate::gateway::api::{authorize_operator_mutation, prompts::ApiError};
use crate::security::policy::ResourceRiskLevel;
use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path};

const BUILTIN_SOURCE_ID: &str = "builtin-starter";
const LOCAL_MARKET_SOURCE_ID: &str = "local-market";
const ALLOWED_MARKET_KINDS: [&str; 5] = ["ui-plugin", "skin", "skill", "wasm-plugin", "mcp-server"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct MarketSource {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) url: String,
    #[serde(default = "default_true")]
    pub(super) enabled: bool,
    #[serde(default = "default_status_ready")]
    pub(super) status: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct MarketSourceInput {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) url: String,
    #[serde(default = "default_true")]
    pub(super) enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct MarketItem {
    pub(super) id: String,
    pub(super) kind: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: String,
    #[serde(default = "default_version")]
    pub(super) version: String,
    #[serde(default = "default_author")]
    pub(super) author: String,
    #[serde(default)]
    pub(super) verified: bool,
    #[serde(default)]
    pub(super) tags: Vec<String>,
    #[serde(default)]
    pub(super) sha256: String,
    #[serde(default)]
    pub(super) installed: bool,
    #[serde(default)]
    pub(super) enabled: bool,
    #[serde(default = "default_local_source")]
    pub(super) source_id: String,
    #[serde(default)]
    pub(super) permissions: Vec<String>,
    #[serde(default)]
    pub(super) slots: Vec<String>,
    #[serde(default)]
    pub(super) install_payload: Value,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct MarketIndexQuery {
    pub(super) kind: Option<String>,
    pub(super) q: Option<String>,
    pub(super) source: Option<String>,
}

const fn default_true() -> bool {
    true
}

fn default_status_ready() -> String {
    "ready".to_string()
}

fn default_version() -> String {
    "1.0.0".to_string()
}

fn default_author() -> String {
    "Community".to_string()
}

fn default_local_source() -> String {
    LOCAL_MARKET_SOURCE_ID.to_string()
}

const KANBAN_PLUGIN_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>Kanban Task Board</title>
<style>
  :root {
    --bg: #0e1513; --surface: #16221e; --border: #2a3f37;
    --accent: #2ee6a6; --text: #e8f5f0; --muted: #8faea2;
  }
  * { box-sizing: border-box; }
  body { margin: 0; padding: 14px; font: 13px/1.45 system-ui, sans-serif; background: var(--bg); color: var(--text); }
  header { display: flex; justify-content: space-between; align-items: center; gap: 8px; margin-bottom: 12px; }
  h1 { margin: 0; font-size: 15px; font-weight: 600; }
  form { display: flex; gap: 6px; margin-bottom: 12px; }
  input { flex: 1; padding: 7px 10px; border-radius: 8px; border: 1px solid var(--border); background: var(--surface); color: var(--text); }
  button { padding: 7px 12px; border-radius: 8px; border: 1px solid var(--border); background: var(--accent); color: #09130f; font-weight: 600; cursor: pointer; }
  .cols { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 10px; }
  .col { background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 10px; min-height: 180px; }
  .col h2 { margin: 0 0 8px; font-size: 12px; text-transform: uppercase; letter-spacing: 0.06em; color: var(--muted); }
  .card { background: rgba(255,255,255,0.03); border: 1px solid var(--border); border-radius: 8px; padding: 8px; margin-bottom: 8px; }
  .actions { display: flex; gap: 6px; margin-top: 6px; }
  .ghost { background: transparent; color: var(--text); padding: 3px 7px; font-size: 11px; }
</style>
</head>
<body>
  <header>
    <h1>Kanban Task Board</h1>
    <span id="status" style="color:var(--muted);font-size:12px">Synced via @prx/ui-sdk</span>
  </header>
  <form id="add-form">
    <input id="card-input" type="text" placeholder="Add a new task..." maxlength="120" required />
    <button type="submit">Add</button>
  </form>
  <div class="cols" id="board"></div>
<script>
(() => {
  const pending = new Map();
  let seq = 0;
  function rpc(method, params) {
    const id = 'kanban-' + (++seq);
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      window.parent.postMessage({ prx_rpc: '1.0', id, method, params: params || {} }, '*');
    });
  }
  window.addEventListener('message', (ev) => {
    const msg = ev.data;
    if (!msg || msg.prx_rpc !== '1.0') return;
    if (msg.id && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) reject(msg.error); else resolve(msg.result);
    } else if (msg.event === 'theme_changed' && msg.data) {
      applyTheme(msg.data);
    }
  });
  function applyTheme(t) {
    const r = document.documentElement.style;
    if (t.bg) r.setProperty('--bg', t.bg);
    if (t.surface) r.setProperty('--surface', t.surface);
    if (t.accent) r.setProperty('--accent', t.accent);
    if (t.text) r.setProperty('--text', t.text);
  }
  let cards = [
    { id: 'c1', title: 'Customize Console skin & layout', col: 'todo' },
    { id: 'c2', title: 'Review active gateway telemetry', col: 'doing' },
    { id: 'c3', title: 'Export portable .prxbundle', col: 'done' }
  ];
  const cols = [['todo', 'To Do'], ['doing', 'In Progress'], ['done', 'Done']];
  function render() {
    const board = document.getElementById('board');
    board.innerHTML = '';
    for (const [key, label] of cols) {
      const col = document.createElement('section');
      col.className = 'col';
      const h = document.createElement('h2');
      h.textContent = label + ' (' + cards.filter(c => c.col === key).length + ')';
      col.appendChild(h);
      for (const card of cards.filter(c => c.col === key)) {
        const el = document.createElement('div');
        el.className = 'card';
        const title = document.createElement('div');
        title.textContent = card.title;
        el.appendChild(title);
        const actions = document.createElement('div');
        actions.className = 'actions';
        if (key !== 'done') {
          const nextBtn = document.createElement('button');
          nextBtn.type = 'button';
          nextBtn.className = 'ghost';
          nextBtn.textContent = 'Advance';
          nextBtn.onclick = () => { card.col = key === 'todo' ? 'doing' : 'done'; persist(); };
          actions.appendChild(nextBtn);
        }
        const delBtn = document.createElement('button');
        delBtn.type = 'button';
        delBtn.className = 'ghost';
        delBtn.textContent = 'Remove';
        delBtn.onclick = () => { cards = cards.filter(c => c.id !== card.id); persist(); };
        actions.appendChild(delBtn);
        el.appendChild(actions);
        col.appendChild(el);
      }
      board.appendChild(col);
    }
  }
  async function persist() {
    render();
    try {
      await rpc('storage:set', { key: 'cards', value: cards });
      await rpc('ui:toast', { message: 'Kanban board saved', level: 'info' });
    } catch (_) {}
  }
  document.getElementById('add-form').addEventListener('submit', (ev) => {
    ev.preventDefault();
    const input = document.getElementById('card-input');
    const title = input.value.trim();
    if (!title) return;
    cards.push({ id: 'c-' + Date.now(), title, col: 'todo' });
    input.value = '';
    persist();
  });
  (async () => {
    render();
    try {
      const theme = await rpc('ui:theme', {});
      if (theme) applyTheme(theme);
      const saved = await rpc('storage:get', { key: 'cards' });
      if (Array.isArray(saved && saved.value)) { cards = saved.value; render(); }
    } catch (_) {}
  })();
})();
</script>
</body>
</html>
"#;

const TELEMETRY_WIDGET_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>Live Telemetry Widget</title>
<style>
  :root {
    --bg: #0e1513; --surface: #16221e; --border: #2a3f37;
    --accent: #2ee6a6; --text: #e8f5f0; --muted: #8faea2;
  }
  * { box-sizing: border-box; }
  body { margin: 0; padding: 12px; font: 13px/1.4 system-ui, sans-serif; background: var(--bg); color: var(--text); }
  .head { display: flex; justify-content: space-between; align-items: center; margin-bottom: 10px; }
  .grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 8px; }
  .metric { background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 10px; }
  .label { font-size: 11px; color: var(--muted); text-transform: uppercase; letter-spacing: 0.05em; }
  .value { margin-top: 4px; font-size: 16px; font-weight: 700; color: var(--accent); }
  button { padding: 4px 10px; border-radius: 7px; border: 1px solid var(--border); background: var(--surface); color: var(--text); cursor: pointer; }
</style>
</head>
<body>
  <div class="head">
    <strong>Runtime &amp; Cost Telemetry</strong>
    <button id="refresh" type="button">Refresh</button>
  </div>
  <div class="grid">
    <div class="metric"><div class="label">Status</div><div class="value" id="m-status">--</div></div>
    <div class="metric"><div class="label">Uptime</div><div class="value" id="m-uptime">--</div></div>
    <div class="metric"><div class="label">Daily Spend</div><div class="value" id="m-cost">--</div></div>
    <div class="metric"><div class="label">Tokens</div><div class="value" id="m-tokens">--</div></div>
  </div>
<script>
(() => {
  const pending = new Map();
  let seq = 0;
  function rpc(method, params) {
    const id = 'telem-' + (++seq);
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      window.parent.postMessage({ prx_rpc: '1.0', id, method, params: params || {} }, '*');
    });
  }
  window.addEventListener('message', (ev) => {
    const msg = ev.data;
    if (!msg || msg.prx_rpc !== '1.0') return;
    if (msg.id && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) reject(msg.error); else resolve(msg.result);
    } else if (msg.event === 'theme_changed' && msg.data) {
      applyTheme(msg.data);
    }
  });
  function applyTheme(t) {
    const r = document.documentElement.style;
    if (t.bg) r.setProperty('--bg', t.bg);
    if (t.surface) r.setProperty('--surface', t.surface);
    if (t.accent) r.setProperty('--accent', t.accent);
    if (t.text) r.setProperty('--text', t.text);
  }
  async function refresh() {
    try {
      const [status, cost] = await Promise.all([rpc('read:status', {}), rpc('read:cost', {})]);
      document.getElementById('m-status').textContent = (status && (status.status || status.state)) || 'online';
      const up = status && typeof status.uptime_seconds === 'number' ? status.uptime_seconds + 's' : 'live';
      document.getElementById('m-uptime').textContent = up;
      const usd = cost && typeof cost.daily_cost_usd === 'number' ? '$' + cost.daily_cost_usd.toFixed(4) : '$0.0000';
      document.getElementById('m-cost').textContent = usd;
      const tok = cost && typeof cost.total_tokens === 'number' ? String(cost.total_tokens) : '0';
      document.getElementById('m-tokens').textContent = tok;
    } catch (_) {
      document.getElementById('m-status').textContent = 'waiting';
    }
  }
  document.getElementById('refresh').addEventListener('click', refresh);
  (async () => {
    try {
      const theme = await rpc('ui:theme', {});
      if (theme) applyTheme(theme);
    } catch (_) {}
    refresh();
  })();
})();
</script>
</body>
</html>
"#;

const FROSTED_JADE_TOKENS_CSS: &str =
    ":root { --color-bg: #081214; --color-surface: #112226; --color-accent: #38f2c2; --color-text: #edfbf7; }";
const FROSTED_JADE_OVERRIDES_CSS: &str = ":root { --radius-card: 14px; --blur-glass: 14px; }";

const OBSIDIAN_GOLD_TOKENS_CSS: &str =
    ":root { --color-bg: #0f0d0a; --color-surface: #1c1710; --color-accent: #f3c15b; --color-text: #fbf6eb; }";
const OBSIDIAN_GOLD_OVERRIDES_CSS: &str = ":root { --radius-card: 12px; --blur-glass: 10px; }";

fn builtin_source() -> MarketSource {
    MarketSource {
        id: BUILTIN_SOURCE_ID.to_string(),
        name: "PRX Starter Catalog".to_string(),
        url: "builtin://starter".to_string(),
        enabled: true,
        status: "ready".to_string(),
    }
}

fn starter_catalog_items() -> Vec<MarketItem> {
    let kanban_sha = sha256_hex(KANBAN_PLUGIN_HTML.as_bytes());
    let telemetry_sha = sha256_hex(TELEMETRY_WIDGET_HTML.as_bytes());
    let frosted_sha = skins::skin_content_sha256(FROSTED_JADE_TOKENS_CSS, FROSTED_JADE_OVERRIDES_CSS);
    let obsidian_sha = skins::skin_content_sha256(OBSIDIAN_GOLD_TOKENS_CSS, OBSIDIAN_GOLD_OVERRIDES_CSS);
    let diy_skill_body = "Guide the user in customizing PRX Web Console v2 via /api/console/diy/profile, /api/console/diy/patch, pure-asset skins, and Tier A sandboxed UI plugins.";
    let diy_skill_sha = sha256_hex(diy_skill_body.as_bytes());
    let wasm_sha = sha256_hex(b"prx-json-formatter-wasm:1.0.0");
    let mcp_sha = sha256_hex(b"prx-filesystem-mcp:1.0.0");

    vec![
        MarketItem {
            id: "prx-kanban-board".to_string(),
            kind: "ui-plugin".to_string(),
            name: "Kanban Task Board".to_string(),
            description: "Sandboxed Kanban board backed by isolated plugin KV storage via @prx/ui-sdk.".to_string(),
            version: "1.0.0".to_string(),
            author: "OpenPRX".to_string(),
            verified: true,
            tags: vec!["productivity".to_string(), "kanban".to_string(), "diy".to_string()],
            sha256: kanban_sha.clone(),
            installed: false,
            enabled: false,
            source_id: BUILTIN_SOURCE_ID.to_string(),
            permissions: vec![
                "ui:theme".to_string(),
                "ui:i18n".to_string(),
                "ui:toast".to_string(),
                "storage:plugin".to_string(),
            ],
            slots: vec!["sidebar.nav".to_string(), "overview.widget".to_string()],
            install_payload: json!({
                "id": "prx-kanban-board",
                "name": "Kanban Task Board",
                "description": "Sandboxed Kanban board backed by isolated plugin KV storage via @prx/ui-sdk.",
                "version": "1.0.0",
                "author": "OpenPRX",
                "tier": "sandbox",
                "slots": ["sidebar.nav", "overview.widget"],
                "permissions": ["ui:theme", "ui:i18n", "ui:toast", "storage:plugin"],
                "entry_html": KANBAN_PLUGIN_HTML,
                "expected_sha256": kanban_sha,
            }),
        },
        MarketItem {
            id: "prx-telemetry-widget".to_string(),
            kind: "ui-plugin".to_string(),
            name: "Live Telemetry Widget".to_string(),
            description: "Compact live gateway status, uptime, and token cost card powered by @prx/ui-sdk.".to_string(),
            version: "1.0.0".to_string(),
            author: "OpenPRX".to_string(),
            verified: true,
            tags: vec!["observability".to_string(), "telemetry".to_string(), "cost".to_string()],
            sha256: telemetry_sha.clone(),
            installed: false,
            enabled: false,
            source_id: BUILTIN_SOURCE_ID.to_string(),
            permissions: vec![
                "ui:theme".to_string(),
                "ui:i18n".to_string(),
                "read:status".to_string(),
                "read:cost".to_string(),
                "storage:plugin".to_string(),
            ],
            slots: vec!["overview.widget".to_string(), "statusBar".to_string()],
            install_payload: json!({
                "id": "prx-telemetry-widget",
                "name": "Live Telemetry Widget",
                "description": "Compact live gateway status, uptime, and token cost card powered by @prx/ui-sdk.",
                "version": "1.0.0",
                "author": "OpenPRX",
                "tier": "sandbox",
                "slots": ["overview.widget", "statusBar"],
                "permissions": ["ui:theme", "ui:i18n", "read:status", "read:cost", "storage:plugin"],
                "entry_html": TELEMETRY_WIDGET_HTML,
                "expected_sha256": telemetry_sha,
            }),
        },
        MarketItem {
            id: "frosted-jade".to_string(),
            kind: "skin".to_string(),
            name: "Frosted Jade".to_string(),
            description: "Pure-asset translucent jade skin extending the built-in Jade palette.".to_string(),
            version: "1.0.0".to_string(),
            author: "OpenPRX".to_string(),
            verified: true,
            tags: vec!["skin".to_string(), "jade".to_string(), "glass".to_string()],
            sha256: frosted_sha.clone(),
            installed: false,
            enabled: false,
            source_id: BUILTIN_SOURCE_ID.to_string(),
            permissions: Vec::new(),
            slots: Vec::new(),
            install_payload: json!({
                "id": "frosted-jade",
                "name": "Frosted Jade",
                "author": "OpenPRX",
                "version": "1.0.0",
                "mode": "dark",
                "extends": "jade",
                "tokens_css": FROSTED_JADE_TOKENS_CSS,
                "overrides_css": FROSTED_JADE_OVERRIDES_CSS,
                "preview_colors": ["#081214", "#112226", "#38F2C2", "#EDFBF7"],
                "expected_sha256": frosted_sha,
            }),
        },
        MarketItem {
            id: "obsidian-gold".to_string(),
            kind: "skin".to_string(),
            name: "Obsidian Gold".to_string(),
            description: "High-contrast sovereign obsidian and warm gold pure-asset skin.".to_string(),
            version: "1.0.0".to_string(),
            author: "OpenPRX".to_string(),
            verified: true,
            tags: vec!["skin".to_string(), "amber".to_string(), "gold".to_string()],
            sha256: obsidian_sha.clone(),
            installed: false,
            enabled: false,
            source_id: BUILTIN_SOURCE_ID.to_string(),
            permissions: Vec::new(),
            slots: Vec::new(),
            install_payload: json!({
                "id": "obsidian-gold",
                "name": "Obsidian Gold",
                "author": "OpenPRX",
                "version": "1.0.0",
                "mode": "dark",
                "extends": "amber",
                "tokens_css": OBSIDIAN_GOLD_TOKENS_CSS,
                "overrides_css": OBSIDIAN_GOLD_OVERRIDES_CSS,
                "preview_colors": ["#0F0D0A", "#1C1710", "#F3C15B", "#FBF6EB"],
                "expected_sha256": obsidian_sha,
            }),
        },
        MarketItem {
            id: "console-diy-architect".to_string(),
            kind: "skill".to_string(),
            name: "Console DIY Architect".to_string(),
            description:
                "Self-DIY agent skill for authoring safe skins, declarative patches, and sandboxed UI widgets."
                    .to_string(),
            version: "1.0.0".to_string(),
            author: "OpenPRX".to_string(),
            verified: true,
            tags: vec!["diy".to_string(), "skill".to_string(), "studio".to_string()],
            sha256: diy_skill_sha,
            installed: false,
            enabled: false,
            source_id: BUILTIN_SOURCE_ID.to_string(),
            permissions: Vec::new(),
            slots: Vec::new(),
            install_payload: json!({
                "name": "console-diy-architect",
                "description": "Self-DIY console customization workflow",
                "instructions": diy_skill_body,
            }),
        },
        MarketItem {
            id: "prx-json-formatter-wasm".to_string(),
            kind: "wasm-plugin".to_string(),
            name: "JSON & Schema Formatter (WASM)".to_string(),
            description: "Sandboxed WebAssembly tool plugin for deterministic JSON canonicalization and validation."
                .to_string(),
            version: "1.0.0".to_string(),
            author: "OpenPRX".to_string(),
            verified: true,
            tags: vec!["wasm".to_string(), "json".to_string(), "tools".to_string()],
            sha256: wasm_sha,
            installed: false,
            enabled: false,
            source_id: BUILTIN_SOURCE_ID.to_string(),
            permissions: vec!["proxy:wasm:prx-json-formatter-wasm".to_string()],
            slots: Vec::new(),
            install_payload: json!({
                "name": "prx-json-formatter-wasm",
                "runtime": "wasm-component",
                "install_route": "/api/plugins/install",
            }),
        },
        MarketItem {
            id: "prx-filesystem-mcp".to_string(),
            kind: "mcp-server".to_string(),
            name: "Workspace MCP Server".to_string(),
            description: "Model Context Protocol server template for structured repository inspection over stdio/HTTP."
                .to_string(),
            version: "1.0.0".to_string(),
            author: "OpenPRX".to_string(),
            verified: true,
            tags: vec!["mcp".to_string(), "filesystem".to_string(), "tools".to_string()],
            sha256: mcp_sha,
            installed: false,
            enabled: false,
            source_id: BUILTIN_SOURCE_ID.to_string(),
            permissions: Vec::new(),
            slots: Vec::new(),
            install_payload: json!({
                "name": "prx-filesystem-mcp",
                "transport": "stdio",
                "config_section": "mcp.servers",
            }),
        },
    ]
}

fn load_custom_sources(console_root: &Path) -> Result<Vec<MarketSource>, ApiError> {
    let path = console_root.join("market-sources.json");
    let Some(bytes) = read_file_bounded(&path, MAX_TEXT_FILE_BYTES)? else {
        return Ok(Vec::new());
    };
    serde_json::from_slice(&bytes).map_err(|_| storage_error("Corrupt market-sources.json"))
}

fn collect_all_sources(console_root: &Path) -> Result<Vec<MarketSource>, ApiError> {
    let mut sources = vec![builtin_source()];
    if console_root.join("local-market/index.json").is_file() {
        sources.push(MarketSource {
            id: LOCAL_MARKET_SOURCE_ID.to_string(),
            name: "Local Market Overlay".to_string(),
            url: "local://console/local-market/index.json".to_string(),
            enabled: true,
            status: "ready".to_string(),
        });
    }
    sources.extend(load_custom_sources(console_root)?);
    Ok(sources)
}

fn load_local_market_items(console_root: &Path) -> Result<Vec<MarketItem>, ApiError> {
    let path = console_root.join("local-market/index.json");
    let Some(bytes) = read_file_bounded(&path, MAX_TEXT_FILE_BYTES)? else {
        return Ok(Vec::new());
    };
    let parsed: Value = serde_json::from_slice(&bytes).map_err(|_| storage_error("Corrupt local-market/index.json"))?;
    let raw_items = if let Some(arr) = parsed.as_array() {
        arr.clone()
    } else if let Some(arr) = parsed.get("items").and_then(Value::as_array) {
        arr.clone()
    } else {
        return Ok(Vec::new());
    };
    let mut items = Vec::new();
    for value in raw_items {
        if let Ok(mut item) = serde_json::from_value::<MarketItem>(value) {
            if is_safe_id(&item.id) && ALLOWED_MARKET_KINDS.contains(&item.kind.as_str()) {
                if item.source_id.trim().is_empty() {
                    item.source_id = LOCAL_MARKET_SOURCE_ID.to_string();
                }
                items.push(item);
            }
        }
    }
    Ok(items)
}

fn is_valid_source_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("local://")
        || lower.starts_with("file://")
}

/// `GET /api/console/market/index`
pub(super) async fn get_index(
    State(state): State<AppState>,
    Query(query): Query<MarketIndexQuery>,
) -> Result<Json<Value>, ApiError> {
    let root = console_root(&state);
    let config = state.config.load_full();
    let sources = collect_all_sources(&root)?;

    let installed_skins: HashMap<String, bool> = skins::collect_installed_manifests(&root)?
        .into_iter()
        .map(|skin| (skin.id, true))
        .collect();
    let installed_ui_plugins: HashMap<String, bool> = ui_plugins::collect_installed_plugins(&root)?
        .into_iter()
        .map(|plugin| (plugin.id, plugin.enabled))
        .collect();

    let mut items = starter_catalog_items();
    for local_item in load_local_market_items(&root)? {
        if let Some(existing) = items.iter_mut().find(|item| item.id == local_item.id) {
            *existing = local_item;
        } else {
            items.push(local_item);
        }
    }

    for item in &mut items {
        match item.kind.as_str() {
            "ui-plugin" => {
                if let Some(&enabled) = installed_ui_plugins.get(&item.id) {
                    item.installed = true;
                    item.enabled = enabled;
                }
            }
            "skin" => {
                if installed_skins.contains_key(&item.id) {
                    item.installed = true;
                    item.enabled = true;
                }
            }
            "skill" => {
                let skill_dir = config.workspace_dir.join("skills").join(&item.id);
                if skill_dir.is_dir() {
                    item.installed = true;
                    item.enabled = true;
                }
            }
            "mcp-server" => {
                if config.mcp.servers.contains_key(&item.id) {
                    item.installed = true;
                    item.enabled = true;
                }
            }
            "wasm-plugin" => {
                let wasm_dir = root
                    .parent()
                    .map(|p| p.join("plugins").join(&item.id))
                    .is_some_and(|p| p.exists());
                if wasm_dir {
                    item.installed = true;
                    item.enabled = true;
                }
            }
            _ => {}
        }
    }

    let kind_filter = query.kind.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let source_filter = query.source.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let q_filter = query
        .q
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    items.retain(|item| {
        if let Some(kind) = kind_filter {
            if !item.kind.eq_ignore_ascii_case(kind) {
                return false;
            }
        }
        if let Some(source) = source_filter {
            if !item.source_id.eq_ignore_ascii_case(source) {
                return false;
            }
        }
        if let Some(needle) = &q_filter {
            let matches = item.id.to_ascii_lowercase().contains(needle)
                || item.name.to_ascii_lowercase().contains(needle)
                || item.description.to_ascii_lowercase().contains(needle)
                || item.author.to_ascii_lowercase().contains(needle)
                || item.tags.iter().any(|tag| tag.to_ascii_lowercase().contains(needle));
            if !matches {
                return false;
            }
        }
        true
    });

    Ok(Json(json!({
        "sources": sources,
        "items": items,
    })))
}

/// `GET /api/console/market/sources`
pub(super) async fn get_sources(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let sources = collect_all_sources(&console_root(&state))?;
    Ok(Json(json!({ "sources": sources })))
}

/// `POST /api/console/market/sources`
pub(super) async fn post_source(
    State(state): State<AppState>,
    Json(input): Json<MarketSourceInput>,
) -> Result<Json<Value>, ApiError> {
    authorize_operator_mutation(
        &state,
        "gateway_api:console_diy:market_source_write",
        ResourceRiskLevel::Low,
    )?;
    if !is_safe_id(&input.id) || input.id == BUILTIN_SOURCE_ID || input.id == LOCAL_MARKET_SOURCE_ID {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_source_id",
            "Market source id must be a safe non-reserved identifier",
        ));
    }
    if input.name.trim().is_empty() || input.name.len() > 120 {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_source_name",
            "Market source name must be 1..=120 characters",
        ));
    }
    if !is_valid_source_url(&input.url) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "invalid_source_url",
            "Market source URL must use https://, local://, file://, or loopback http://",
        ));
    }

    let root = console_root(&state);
    let _guard = acquire_write_lock(&root)?;
    let mut custom = load_custom_sources(&root)?;
    if custom.len() >= 32 && !custom.iter().any(|s| s.id == input.id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "too_many_sources",
            "Maximum of 32 custom market sources reached",
        ));
    }
    let source = MarketSource {
        id: input.id,
        name: input.name.trim().to_string(),
        url: input.url.trim().to_string(),
        enabled: input.enabled,
        status: "ready".to_string(),
    };
    if let Some(existing) = custom.iter_mut().find(|s| s.id == source.id) {
        *existing = source;
    } else {
        custom.push(source);
    }
    let bytes = serde_json::to_vec_pretty(&custom).map_err(|_| storage_error("Failed to serialize market sources"))?;
    atomic_write_file(&root.join("market-sources.json"), &bytes)?;
    let all = collect_all_sources(&root)?;
    Ok(Json(json!({ "sources": all })))
}
