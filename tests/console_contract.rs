//! W1 Solid Console source contracts (defense in depth, not a JS parser).
//!
//! W1 permits only documented chat, prompt and owner-file mutations.
//! Provider/model/routing forms return in W2; transaction/config/hooks and
//! decision-engine pages return in W3. At those milestones restore the
//! page-specific contracts from the pre-W0 suite: credential PUT bodies,
//! password clearing on submit/switch/unmount, masked-value filtering,
//! catalog constraints and stale-read protection, typed plan/apply only,
//! explicit revision-bound confirmation and rollback review, fail-closed raw
//! editing, reason-preserving refusals, no hook toggle and explicit loads.
//! Until then, the endpoint allowlist below prevents these writes from being
//! introduced silently. Gateway tests independently cover server enforcement.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const API: &str = "console/src/lib/api.ts";
const LIVE: &str = "console/src/lib/live.ts";
const ICON: &str = "console/src/components/ui/icon.tsx";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).unwrap_or_else(|error| panic!("read {path}: {error}"))
}

fn sources() -> Vec<(String, String)> {
    fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("test: source directory") {
            let path = entry.expect("test: directory entry").path();
            if path.is_dir() {
                collect(&path, files);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext, "ts" | "tsx" | "js" | "jsx" | "svelte" | "mjs" | "html"))
            {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    collect(&root().join("console/src"), &mut files);
    files.sort();
    assert!(!files.is_empty(), "no Console sources");
    files
        .into_iter()
        .map(|path| {
            let relative = path
                .strip_prefix(root())
                .expect("test: relative source")
                .to_string_lossy()
                .into_owned();
            (relative, fs::read_to_string(path).expect("test: source text"))
        })
        .collect()
}

fn compact(source: &str) -> String {
    source.chars().filter(|c| !c.is_whitespace()).collect()
}

#[test]
fn the_foundation_uses_solid_typescript() {
    let package: serde_json::Value = serde_json::from_str(&read("console/package.json")).expect("test: package JSON");
    assert!(
        package
            .get("dependencies")
            .and_then(|deps| deps.get("solid-js"))
            .is_some_and(serde_json::Value::is_string)
    );
    assert!(root().join("console/src/index.tsx").is_file());
    for (path, _) in sources() {
        assert!(!path.ends_with(".svelte"), "legacy component: {path}");
    }
}

#[test]
fn browser_storage_contains_only_preferences() {
    let mut stored = BTreeSet::new();
    for (path, source) in sources() {
        for forbidden in ["sessionStorage", "indexedDB"] {
            assert!(!source.contains(forbidden), "{path} uses {forbidden}");
        }
        for (index, _) in source.match_indices("localStorage.setItem(") {
            let key = source
                .get(index + "localStorage.setItem(".len()..)
                .expect("test: storage suffix")
                .split(',')
                .next()
                .expect("test: storage key")
                .trim();
            assert!(
                matches!(
                    key,
                    "\"prx.locale\""
                        | "\"prx.skin\""
                        | "\"prx.theme\""
                        | "\"prx.mode\""
                        | "\"prx.chat.detail\""
                        | "\"prx.chat.width\""
                        | "\"prx.chat.enter\""
                ),
                "{path}: unexpected storage key {key}"
            );
            stored.insert(key.to_owned());
        }
        if path != API {
            assert!(!source.contains("document.cookie"), "{path} accesses auth cookies");
        }
    }
    assert!(stored.contains("\"prx.locale\""), "locale persistence must be covered");
}

#[test]
fn only_the_shared_clients_perform_network_io() {
    for (path, source) in sources() {
        if path != API {
            assert!(
                !compact(&source).contains("fetch("),
                "{path} bypasses shared API client"
            );
        }
        if path != LIVE {
            assert!(!source.contains("new WebSocket"), "{path} bypasses shared live client");
        }
        assert!(!source.contains("XMLHttpRequest"), "{path} bypasses shared API client");
    }
    let live = read(LIVE);
    assert_eq!(live.matches("new WebSocket").count(), 4);
    assert!(
        live.contains("location.host")
            && live.contains("/api/sync/ws")
            && live.contains("/api/logs/stream")
            && live.contains("/api/browser/sessions/")
            && live.contains("/api/awareness/ws")
    );
    assert!(!live.contains("Authorization") && !live.contains("getToken"));
    for cleanup in ["clearInterval(", "clearTimeout(", ".abort()", ".close()"] {
        assert!(live.contains(cleanup), "live client missing {cleanup}");
    }
}

#[test]
fn api_mutations_are_scoped_and_authenticated_data_is_not_cached() {
    let api = compact(&read(API));
    assert!(api.contains("functionget<T>("));
    assert_eq!(api.matches("fetch(").count(), 1);
    assert!(api.contains("cache:\"no-store\""));
    assert!(api.contains("credentials:\"same-origin\""));
    assert!(api.contains("Authorization:"));
    assert!(api.contains("response.status===401"));
    for required in [
        "functionpost<T>(",
        "functionput<T>(",
        "functiondel<T>(",
        "mutationAllowed(method,url.pathname)",
        "redirect:\"error\"",
    ] {
        assert!(api.contains(required), "missing shared mutation guard: {required}");
    }
    assert!(api.contains("functionpatch<T>("));
    for (path, source) in sources() {
        for forbidden in [
            "/api/causal/",
            "resumeDecisionApproval",
            "DecisionInspectPage",
            "toggleHook",
        ] {
            assert!(!source.contains(forbidden), "{path} references retired {forbidden}");
        }
        assert!(
            !source
                .lines()
                .any(|line| line.contains("/approvals/") && line.contains("/resume")),
            "{path} references retired resume route"
        );
        if path != API && path != "console/src/lib/store.ts" {
            for (index, _) in source.match_indices("`/api/") {
                let endpoint = source
                    .get(index + 1..)
                    .and_then(|tail| tail.split('`').next())
                    .expect("test: dynamic endpoint");
                assert!(
                    matches!(
                        endpoint,
                        "/api/sessions/${encodeURIComponent(id)}"
                            | "/api/jobs/${encodeURIComponent(job.job_id)}/cancel"
                            | "/api/prompts/${encodeURIComponent(slug)}"
                            | "/api/owner-files/read?path=${encodeURIComponent(row.path)}"
                            | "/api/owner-files?path=${encodeURIComponent(row.path)}"
                            | "/api/agents/${encodeURIComponent(d.name)}"
                            | "/api/agents/${encodeURIComponent(a.name)}"
                            | "/api/agents/${encodeURIComponent(a.name)}/purge"
                            | "/api/providers/${encodeURIComponent(id)}"
                            | "/api/models/settings?provider=${encodeURIComponent(row.provider)}&model=${encodeURIComponent(row.model)}"
                            | "/api/routes/${encodeURIComponent(hint)}"
                            | "/api/routes/${encodeURIComponent(row.hint)}"
                            | "/api/channels/${encodeURIComponent(name)}/send"
                            | "/api/channels/config/${encodeURIComponent(name)}"
                            | "/api/channels/config/${encodeURIComponent(spec.name)}"
                            | "/api/chat-sessions/${encodeURIComponent(id)}"
                            | "/api/chat-sessions/${encodeURIComponent(id)}/assign"
                            | "/api/chat-sessions/results?after_seq=${after}"
                            | "/api/config/files/${encodeURIComponent(p.change.file)}"
                            | "/api/cost?window=${next}"
                            | "/api/cron/jobs/${encodeURIComponent(id)}/${action}"
                            | "/api/cron/jobs/${encodeURIComponent(job.id)}"
                            | "/api/cron/jobs/${encodeURIComponent(job.id)}/runs"
                            | "/api/hooks/${encodeURIComponent(row.id)}"
                            | "/api/plugins/${encodeURIComponent(name)}/${action}"
                            | "/api/plugins/${encodeURIComponent(p.name)}"
                            | "/api/runtime/tasks/${encodeURIComponent(id)}/kill?cascade=false"
                            | "/api/runtime/tasks/${encodeURIComponent(id)}/message"
                            | "/api/sessions/${encodeURIComponent(id)}/messages"
                            | "/api/sessions/${encodeURIComponent(id)}/messages/${encodeURIComponent(messageId)}/delete"
                            | "/api/sessions/${encodeURIComponent(sessionId)}/stream"
                            | "/api/sessions/${encodeURIComponent(sessionId)}/stream?protocol=ag-ui"
                            | "/api/sessions/${encodeURIComponent(row.session_id)}/approvals/${encodeURIComponent(id)}"
                            | "/api/sessions/${encodeURIComponent(sessionId)}/approvals/${encodeURIComponent(decisionId)}"
                            | "/api/sessions/approvals?cursor=${encodeURIComponent(after)}"
                            | "/api/sessions?limit=50&offset=${start}"
                            | "/api/sessions?search=${encodeURIComponent(row.session_id)}"
                            | "/api/skills/${encodeURIComponent(s.name)}"
                            | "/api/skills/${encodeURIComponent(s.name)}/toggle"
                            | "/api/skills/discover?query=${encodeURIComponent(query)}"
                            | "/api/skills/lifecycle/proposals/${encodeURIComponent(p.proposal_id)}/cancel"
                            | "/api/xin/${kind}/${encodeURIComponent(id)}"
                            | "/api/xin/${kind}/${encodeURIComponent(id)}/${action}"
                            | "/api/xin/goals/${encodeURIComponent(id)}/steps"
                            | "/api/xin/steps/${encodeURIComponent(step.id)}/retry"
                            | "/api/xin/steps/${encodeURIComponent(step.id)}/skip"
                            | "/api/console/skins/${encodeURIComponent(id)}"
                            | "/api/console/ui-plugins/${encodeURIComponent(id)}/toggle"
                            | "/api/console/ui-plugins/${encodeURIComponent(id)}"
                            | "/api/console/ui-plugins/${encodeURIComponent(id)}/kv"
                            | "/api/console/market/index?${suffix}"
                            | "/api/browser/sessions/${encodeURIComponent(id)}"
                            | "/api/browser/sessions/${encodeURIComponent(id)}/takeover"
                            | "/api/browser/sessions/${encodeURIComponent(id)}/release"
                            | "/api/browser/sessions/${encodeURIComponent(id)}/navigate"
                            | "/api/browser/sessions/${encodeURIComponent(id)}/ws"
                            | "/api/browser/sessions/${encodeURIComponent(id)}/record"
                            | "/api/browser/sessions/${encodeURIComponent(id)}/record/start"
                            | "/api/browser/sessions/${encodeURIComponent(id)}/record/stop"
                            | "/api/browser/sessions/${encodeURIComponent(id)}/record/save"
                            | "/api/connectors/${encodeURIComponent(id)}"
                    ),
                    "{path} adds an unreviewed dynamic endpoint: {endpoint}"
                );
            }
        }
        for (index, _) in source.match_indices("\"/api/") {
            let endpoint = source
                .get(index + 1..)
                .expect("test: endpoint suffix")
                .split('"')
                .next()
                .expect("test: endpoint");
            if path == API {
                continue; // Shared client path-prefix validation, not an endpoint.
            }
            assert!(
                matches!(
                    endpoint,
                    "/api/status"
                        | "/api/identity"
                        | "/api/console/bootstrap"
                        | "/api/cost?window=today"
                        | "/api/sync/ws"
                        | "/api/logs/stream"
                        | "/api/sessions"
                        | "/api/agents"
                        | "/api/models"
                        | "/api/models/settings"
                        | "/api/agents/catalog"
                        | "/api/gateway/targeted-agents"
                        | "/api/providers"
                        | "/api/providers/local/probe"
                        | "/api/defaults"
                        | "/api/routes"
                        | "/api/memory/search"
                        | "/api/memory/recall"
                        | "/api/memory/store"
                        | "/api/memory/forget"
                        | "/api/skills"
                        | "/api/prompts"
                        | "/api/owner-files"
                        | "/api/owner-files/write"
                        | "/api/runtime/tasks"
                        | "/api/jobs"
                        | "/api/channels/status"
                        | "/api/channels/config"
                        | "/api/chat-sessions"
                        | "/api/config"
                        | "/api/config?confirm_high_risk=true"
                        | "/api/config/apply"
                        | "/api/config/apply?confirm_high_risk=true"
                        | "/api/config/files"
                        | "/api/config/history"
                        | "/api/config/plans"
                        | "/api/config/reload"
                        | "/api/config/rollback"
                        | "/api/config/schema"
                        | "/api/config/secrets"
                        | "/api/cron/jobs"
                        | "/api/cron/status"
                        | "/api/decision-engine/analyses"
                        | "/api/decision-engine/backends"
                        | "/api/decision-engine/credential"
                        | "/api/decision-engine/outcomes"
                        | "/api/decision-engine/status"
                        | "/api/hooks"
                        | "/api/mcp/servers"
                        | "/api/plugins"
                        | "/api/plugins/install"
                        | "/api/plugins/refresh"
                        | "/api/plugins/update"
                        | "/api/runtime/pools"
                        | "/api/sessions/approvals"
                        | "/api/skills/install"
                        | "/api/skills/lifecycle/proposals"
                        | "/api/skills/lifecycle/rollback"
                        | "/api/skills/lifecycle/status"
                        | "/api/xin/goals"
                        | "/api/xin/tasks"
                        | "/api/console/diy/profile"
                        | "/api/console/diy/patch"
                        | "/api/console/diy/patch/revert"
                        | "/api/console/diy/reload"
                        | "/api/console/diy/events"
                        | "/api/console/diy/bundle/export"
                        | "/api/console/diy/bundle/import"
                        | "/api/console/skins"
                        | "/api/console/skins/install"
                        | "/api/console/ui-plugins"
                        | "/api/console/ui-plugins/install"
                        | "/api/console/market/index"
                        | "/api/console/market/sources"
                        | "/api/browser/sessions"
                        | "/api/connectors"
                        | "/api/connectors/composio/accounts"
                        | "/api/system/permissions"
                        | "/api/awareness/snapshot"
                        | "/api/awareness/ws"
                ),
                "{path} adds an endpoint outside W5: {endpoint}"
            );
        }
    }
}

#[test]
fn auth_cookie_is_scoped_and_sign_out_clears_it() {
    let api = compact(&read(API));
    for fragment in [
        "SameSite=Strict",
        "Path=/",
        "Max-Age=0",
        "location.protocol===\"https:\"",
        "Secure",
        "encodeURIComponent(token)",
        "setToken(\"\")",
        "location.replace(\"/sign-in\")",
    ] {
        assert!(api.contains(fragment), "auth contract missing {fragment}");
    }
}

#[test]
fn server_text_is_not_rendered_as_html() {
    for (path, source) in sources() {
        for forbidden in [
            "outerHTML",
            "insertAdjacentHTML",
            "{@html",
            "document.write(",
            "dangerouslySetInnerHTML",
        ] {
            assert!(!source.contains(forbidden), "{path} uses {forbidden}");
        }
        assert!(!source.contains("innerHTML"), "{path} renders raw HTML");
        if path == ICON {
            assert!(source.contains("createElement(icon,"));
            assert!(source.contains("host.replaceChildren(svg)"));
            assert!(source.contains("from \"lucide\""));
        }
    }
    assert!(root().join(ICON).is_file(), "DOM icon renderer must be checked");
}

#[test]
fn all_fifteen_console_locales_match_english_keys() {
    const LOCALES: [&str; 15] = [
        "en", "zh-CN", "zh-TW", "ja", "ko", "es", "fr", "de", "pt-BR", "ru", "ar", "hi", "id", "it", "tr",
    ];
    let en_raw = read("locales/console/en.json");
    let en_json: serde_json::Value = serde_json::from_str(&en_raw).expect("test: en.json JSON");
    let en_map = en_json.as_object().expect("test: en.json must be a JSON object");
    assert!(!en_map.is_empty(), "en.json must not be empty");
    let expected_keys: BTreeSet<&str> = en_map.keys().map(String::as_str).collect();

    for tag in LOCALES {
        let rel = format!("locales/console/{tag}.json");
        let raw = read(&rel);
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap_or_else(|error| panic!("parse {rel}: {error}"));
        let map = json
            .as_object()
            .unwrap_or_else(|| panic!("{rel} must be a JSON object"));
        let actual_keys: BTreeSet<&str> = map.keys().map(String::as_str).collect();
        assert_eq!(actual_keys, expected_keys, "{rel} key set diverges from en.json");
        assert!(
            actual_keys.iter().any(|key| key.starts_with("market.")),
            "{rel} missing market.* keys"
        );
        assert!(
            actual_keys.iter().any(|key| key.starts_with("diy.")),
            "{rel} missing diy.* keys"
        );
        for (key, value) in map {
            let text = value.as_str().unwrap_or_else(|| panic!("{rel}:{key} must be a string"));
            assert!(!text.trim().is_empty(), "{rel}:{key} must not be empty");
        }
    }
}

#[test]
fn w5_sandbox_bridge_slots_market_and_diy_contracts_hold() {
    let frame = read("console/src/sdk/SandboxPluginFrame.tsx");
    assert!(
        frame.contains("sandbox=\"allow-scripts allow-forms\""),
        "Tier A plugin iframe must lock sandbox to allow-scripts allow-forms"
    );
    assert!(
        frame.contains("referrerpolicy=\"no-referrer\""),
        "Tier A plugin iframe must set referrerpolicy=no-referrer"
    );
    for (path, source) in sources() {
        assert!(
            !source.contains("allow-same-origin"),
            "{path} must never grant allow-same-origin to sandboxed plugin iframes"
        );
    }

    let bridge = read("console/src/sdk/bridge.ts");
    for required in [
        "prx_rpc",
        "event.source !== iframe.contentWindow",
        "permission_denied",
        "theme_changed",
        "locale_changed",
    ] {
        assert!(bridge.contains(required), "sandbox bridge missing {required}");
    }
    assert!(
        !bridge.contains("prx_console_token") && !bridge.contains("document.cookie"),
        "sandbox bridge must never touch auth cookies or console tokens"
    );

    let shell = read("console/src/pages/shell.tsx");
    let routes = read("console/src/routes.tsx");
    let diy = read("console/src/pages/diy.tsx");
    let market = read("console/src/pages/market.tsx");
    let diy_api = read("console/src/lib/diy-api.ts");

    assert!(shell.contains("\"/market\": Market") && shell.contains("\"/diy\": Diy"));
    assert!(routes.contains("\"/plugin/:id\""));
    assert!(diy.contains("prx.console.bundle.v1") && diy_api.contains("prx.console.bundle.v1"));
    assert!(market.contains("ui-plugin") && market.contains("wasm-plugin") && market.contains("mcp-server"));

    for slot in [
        "sidebar.nav",
        "overview.widget",
        "chat.rightPanel",
        "chat.toolbar",
        "chat.messageAction",
        "session.dashboard",
        "commandPalette",
        "statusBar",
    ] {
        assert!(diy_api.contains(slot), "diy-api missing slot {slot}");
        assert!(
            read("console/src/slots/SlotHost.tsx").contains(slot),
            "SlotHost missing slot {slot}"
        );
    }

    let dist_assets = root().join("console/dist/assets");
    let bundle = fs::read_dir(&dist_assets)
        .expect("test: dist/assets")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("index-"))
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("js"))
        })
        .expect("test: built index-*.js bundle");
    let built_js = fs::read_to_string(bundle).expect("test: read built bundle");
    for needle in ["/market", "/diy", "prx.console.bundle.v1", "allow-scripts allow-forms"] {
        assert!(built_js.contains(needle), "built console bundle missing {needle}");
    }
}
