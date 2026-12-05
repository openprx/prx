use super::super::test_support::{TOKEN, at, serve_config_with_console};
use crate::security::policy::AutonomyLevel;
use reqwest::Method;
use serde_json::{Value, json};
use std::time::Duration;

#[tokio::test]
async fn bootstrap_requires_auth_and_is_available_in_read_only_mode() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let served = serve_config_with_console(|config| config.autonomy.level = AutonomyLevel::ReadOnly).await;
        let path = "/api/console/bootstrap";
        assert_eq!(
            served.call_anonymous(Method::GET, path, None).await.0,
            401,
            "bootstrap must require auth"
        );
        let before = served.disk();
        let (status, body) = served.call(Method::GET, path, None).await;
        assert_eq!(status, 200, "read-only autonomy permits bootstrap");
        let value: serde_json::Value = serde_json::from_str(&body).expect("test: bootstrap JSON");
        assert_eq!(
            value,
            serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "default_skin": "jade",
                "skins": ["jade", "cyber", "amber", "crimson", "mono"],
                "locales": crate::i18n::SHIPPED.map(|locale| locale.tag),
                "autonomy": "readonly",
                "diy_enabled": true,
                "override_active": false,
            }),
            "bootstrap contract must not expose other configuration"
        );
        assert_eq!(served.disk(), before, "bootstrap must not persist changes");
        assert_eq!(
            served.call(Method::POST, path, None).await.0,
            405,
            "bootstrap accepts no writes"
        );
    })
    .await
    .expect("test: bootstrap deadline");
}

#[cfg(unix)]
#[tokio::test]
async fn console_overlay_and_skin_assets_are_separate() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let served = serve_config_with_console(|_| {}).await;
        let root = served.dir.path().join("console");
        std::fs::create_dir_all(root.join("override/assets")).expect("test: override directory");
        std::fs::create_dir_all(root.join("skins/prx_test")).expect("test: skin directory");
        std::fs::write(root.join("override/index.html"), "override index").expect("test: override entry");
        std::fs::write(root.join("override/assets/app.js"), "override script").expect("test: override script");
        std::fs::write(
            root.join("skins/prx_test/tokens.css"),
            ":root { --color-accent: #123456; }",
        )
        .expect("test: skin CSS");
        std::fs::write(root.join("skins/prx_test/app.js"), "script").expect("test: disallowed skin extension");
        for (path, expected) in [
            ("/", "override index"),
            ("/overview", "override index"),
            ("/assets/app.js", "override script"),
            (
                "/console-assets/skins/prx_test/tokens.css",
                ":root { --color-accent: #123456; }",
            ),
        ] {
            assert_eq!(
                served.call_anonymous(Method::GET, path, None).await,
                (200, expected.into()),
                "asset route {path}"
            );
        }
        for path in [
            "/console-assets/skins/prx_test/app.js",
            "/console-assets/skins/prx_test/missing.css",
            "/console-assets/skins/prx_test",
            "/api/console/missing",
        ] {
            assert_eq!(
                served.call_anonymous(Method::GET, path, None).await.0,
                404,
                "missing or disallowed asset must not fall back: {path}"
            );
        }
        let (_, body) = served.call(Method::GET, "/api/console/bootstrap", None).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("test: bootstrap JSON");
        assert_eq!(
            value.get("override_active"),
            Some(&serde_json::Value::Bool(true)),
            "bootstrap reflects live override"
        );
    })
    .await
    .expect("test: console deadline");
}

#[tokio::test]
async fn diy_profile_get_put_and_custom_token_validation() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let served = serve_config_with_console(|_| {}).await;
        assert_eq!(
            served
                .call_anonymous(Method::GET, "/api/console/diy/profile", None)
                .await
                .0,
            401
        );

        let (status, body) = served.call(Method::GET, "/api/console/diy/profile", None).await;
        assert_eq!(status, 200);
        let initial: Value = serde_json::from_str(&body).expect("test: initial profile json");
        assert_eq!(at(&initial, "/revision"), 1);
        assert_eq!(at(&initial, "/active_skin"), "jade");
        assert_eq!(at(&initial, "/density"), "comfortable");
        assert_eq!(at(&initial, "/default_route"), "/overview");

        let valid_payload = json!({
            "active_skin": "cyber",
            "density": "zen",
            "default_route": "/chat",
            "brand": {
                "title": "My Studio",
                "subtitle": "Custom AI",
                "welcome_hero": "Welcome back"
            },
            "sidebar": {
                "hidden": ["/logs"],
                "pinned": ["/chat", "/diy"],
                "order": ["/chat", "/overview"]
            },
            "overview_widgets": [
                { "id": "builtin.status", "enabled": true, "order": 0, "span": 2 }
            ],
            "custom_tokens": {
                "--color-accent": "#38f2c2",
                "--radius-card": "14px",
                "--blur-glass": "10px"
            }
        });
        let (status, body) = served
            .call(Method::PUT, "/api/console/diy/profile", Some(valid_payload))
            .await;
        assert_eq!(status, 200, "valid profile PUT failed: {body}");
        let saved: Value = serde_json::from_str(&body).expect("test: saved profile json");
        assert_eq!(at(&saved, "/revision"), 2);
        assert_eq!(at(&saved, "/active_skin"), "cyber");
        assert_eq!(at(&saved, "/density"), "zen");
        assert_eq!(at(&saved, "/custom_tokens/--color-accent"), "#38f2c2");

        for bad_payload in [
            json!({
                "density": "comfortable",
                "custom_tokens": { "--color-accent": "url(https://evil.example/a.png)" }
            }),
            json!({
                "density": "comfortable",
                "custom_tokens": { "--color-accent": "expression(alert(1))" }
            }),
            json!({
                "density": "comfortable",
                "custom_tokens": { "--color-accent": "#fff; } body { background: red" }
            }),
            json!({
                "density": "comfortable",
                "custom_tokens": { "--evil-token": "#fff" }
            }),
            json!({
                "density": "ultra-wide"
            }),
            json!({
                "brand": { "title": "<script>alert(1)</script>" }
            }),
        ] {
            let (status, _) = served
                .call(Method::PUT, "/api/console/diy/profile", Some(bad_payload))
                .await;
            assert_eq!(status, 400, "unsafe DIY profile must be rejected");
        }
    })
    .await
    .expect("test: diy profile deadline");
}

#[tokio::test]
async fn diy_patch_put_invalid_toml_and_revert() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let served = serve_config_with_console(|_| {}).await;

        let (status, body) = served.call(Method::GET, "/api/console/diy/patch", None).await;
        assert_eq!(status, 200);
        let initial: Value = serde_json::from_str(&body).expect("test: initial patch json");
        assert_eq!(at(&initial, "/valid"), true);
        assert_eq!(at(&initial, "/has_backup"), false);

        let (status, _) = served.call(Method::POST, "/api/console/diy/patch/revert", None).await;
        assert_eq!(status, 404);

        let (status, body) = served
            .call(
                Method::PUT,
                "/api/console/diy/patch",
                Some(json!({ "toml": "[broken\nfoo = " })),
            )
            .await;
        assert_eq!(status, 400);
        let err: Value = serde_json::from_str(&body).expect("test: invalid toml json");
        assert_eq!(at(&err, "/error/code"), "invalid_toml");

        let v1 = "[brand]\ntitle = \"First\"\n";
        let (status, body) = served
            .call(Method::PUT, "/api/console/diy/patch", Some(json!({ "toml": v1 })))
            .await;
        assert_eq!(status, 200, "patch v1 failed: {body}");
        let res1: Value = serde_json::from_str(&body).expect("test: v1 json");
        assert_eq!(at(&res1, "/parsed/brand/title"), "First");
        assert_eq!(at(&res1, "/has_backup"), false);

        let v2 = "[brand]\ntitle = \"Second\"\n";
        let (status, body) = served
            .call(Method::PUT, "/api/console/diy/patch", Some(json!({ "toml": v2 })))
            .await;
        assert_eq!(status, 200);
        let res2: Value = serde_json::from_str(&body).expect("test: v2 json");
        assert_eq!(at(&res2, "/parsed/brand/title"), "Second");
        assert_eq!(at(&res2, "/has_backup"), true);

        let (status, body) = served.call(Method::POST, "/api/console/diy/patch/revert", None).await;
        assert_eq!(status, 200, "revert failed: {body}");
        let reverted: Value = serde_json::from_str(&body).expect("test: reverted json");
        assert_eq!(at(&reverted, "/toml"), v1);
        assert_eq!(at(&reverted, "/parsed/brand/title"), "First");
        assert_eq!(at(&reverted, "/has_backup"), false);
    })
    .await
    .expect("test: diy patch deadline");
}

#[tokio::test]
async fn diy_reload_bumps_generation_and_delivers_sse_event() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let served = serve_config_with_console(|_| {}).await;

        assert_eq!(
            served
                .call_anonymous(Method::GET, "/api/console/diy/events", None)
                .await
                .0,
            401
        );

        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("test: sse http client");
        let mut sse_resp = client
            .get(format!("{}/api/console/diy/events", served.base))
            .bearer_auth(TOKEN)
            .send()
            .await
            .expect("test: connect sse");
        assert_eq!(sse_resp.status().as_u16(), 200);
        let content_type = sse_resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            content_type.contains("text/event-stream"),
            "unexpected SSE content-type: {content_type}"
        );

        let (status, body) = served.call(Method::POST, "/api/console/diy/reload", None).await;
        assert_eq!(status, 200, "reload failed: {body}");
        let reload_json: Value = serde_json::from_str(&body).expect("test: reload json");
        assert_eq!(at(&reload_json, "/generation"), 1);
        assert_eq!(at(&reload_json, "/skins_count"), 5);
        assert_eq!(at(&reload_json, "/ui_plugins_count"), 0);

        let mut collected = String::new();
        while !collected.contains("console_diy_reloaded") || !collected.contains("\"generation\":1") {
            let chunk = sse_resp
                .chunk()
                .await
                .expect("test: read sse chunk")
                .expect("test: sse stream ended unexpectedly");
            collected.push_str(&String::from_utf8_lossy(&chunk));
        }
        assert!(collected.contains("event: console_diy_reloaded"));
        assert!(collected.contains("\"generation\":1"));
    })
    .await
    .expect("test: sse deadline");
}

#[cfg(unix)]
#[tokio::test]
async fn pure_asset_skins_install_validate_serve_and_delete() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let served = serve_config_with_console(|_| {}).await;

        let (status, body) = served.call(Method::GET, "/api/console/skins", None).await;
        assert_eq!(status, 200);
        let list: Value = serde_json::from_str(&body).expect("test: skins list json");
        assert_eq!(list.get("skins").and_then(Value::as_array).map(Vec::len), Some(5));

        let tokens_css = ":root { --color-accent: #38f2c2; --color-bg: #081214; }";
        let overrides_css = ":root { --radius-card: 16px; }";
        let expected_sha = super::skins::skin_content_sha256(tokens_css, overrides_css);

        let (status, _) = served
            .call(
                Method::POST,
                "/api/console/skins/install",
                Some(json!({
                    "id": "evil-skin",
                    "name": "Evil",
                    "tokens_css": "@import url(https://evil.example/x.css);"
                })),
            )
            .await;
        assert_eq!(status, 400);

        let (status, body) = served
            .call(
                Method::POST,
                "/api/console/skins/install",
                Some(json!({
                    "id": "mint-glass",
                    "name": "Mint Glass",
                    "tokens_css": tokens_css,
                    "overrides_css": overrides_css,
                    "expected_sha256": "0000000000000000000000000000000000000000000000000000000000000000"
                })),
            )
            .await;
        assert_eq!(status, 400, "sha mismatch must fail: {body}");

        let (status, _) = served
            .call(
                Method::POST,
                "/api/console/skins/install",
                Some(json!({
                    "id": "jade",
                    "name": "Hijack Jade",
                    "tokens_css": tokens_css
                })),
            )
            .await;
        assert_eq!(status, 400);

        let (status, body) = served
            .call(
                Method::POST,
                "/api/console/skins/install",
                Some(json!({
                    "id": "mint-glass",
                    "name": "Mint Glass",
                    "author": "Community",
                    "version": "1.0.0",
                    "mode": "dark",
                    "extends": "jade",
                    "tokens_css": tokens_css,
                    "overrides_css": overrides_css,
                    "preview_colors": ["#081214", "#112226", "#38F2C2", "#EDFBF7"],
                    "expected_sha256": expected_sha
                })),
            )
            .await;
        assert!(status == 200 || status == 201, "skin install failed ({status}): {body}");
        let installed: Value = serde_json::from_str(&body).expect("test: installed skin json");
        assert_eq!(
            at(&installed, "/tokens_css_url"),
            "/console-assets/skins/mint-glass/tokens.css"
        );
        assert_eq!(
            at(&installed, "/overrides_css_url"),
            "/console-assets/skins/mint-glass/overrides.css"
        );

        let (status, served_css) = served
            .call_anonymous(Method::GET, "/console-assets/skins/mint-glass/tokens.css", None)
            .await;
        assert_eq!(status, 200);
        assert_eq!(served_css, tokens_css);

        let (status, _) = served.call(Method::DELETE, "/api/console/skins/jade", None).await;
        assert_eq!(status, 400);

        let (status, _) = served.call(Method::DELETE, "/api/console/skins/mint-glass", None).await;
        assert_eq!(status, 200);
        let (status, _) = served
            .call_anonymous(Method::GET, "/console-assets/skins/mint-glass/tokens.css", None)
            .await;
        assert_eq!(status, 404);
    })
    .await
    .expect("test: skins deadline");
}

#[cfg(unix)]
#[tokio::test]
async fn ui_plugin_lifecycle_sandbox_csp_and_kv_quota() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let served = serve_config_with_console(|_| {}).await;
        let html = "<!doctype html><html><body><h1>Widget</h1></body></html>";
        let sha = super::sha256_hex(html.as_bytes());

        let (status, _) = served
            .call(
                Method::POST,
                "/api/console/ui-plugins/install",
                Some(json!({
                    "id": "bad-slot-plugin",
                    "name": "Bad",
                    "slots": ["kernel.root"],
                    "permissions": ["ui:theme"],
                    "entry_html": html
                })),
            )
            .await;
        assert_eq!(status, 400);

        let (status, _) = served
            .call(
                Method::POST,
                "/api/console/ui-plugins/install",
                Some(json!({
                    "id": "bad-perm-plugin",
                    "name": "Bad",
                    "slots": ["overview.widget"],
                    "permissions": ["shell:exec"],
                    "entry_html": html
                })),
            )
            .await;
        assert_eq!(status, 400);

        let (status, body) = served
            .call(
                Method::POST,
                "/api/console/ui-plugins/install",
                Some(json!({
                    "id": "demo-widget",
                    "name": "Demo Widget",
                    "description": "Test widget",
                    "version": "1.0.0",
                    "author": "OpenPRX",
                    "tier": "sandbox",
                    "slots": ["overview.widget", "statusBar"],
                    "permissions": ["ui:theme", "storage:plugin", "proxy:wasm:formatter"],
                    "entry_html": html,
                    "expected_sha256": sha
                })),
            )
            .await;
        assert_eq!(status, 200, "plugin install failed: {body}");
        let plugin: Value = serde_json::from_str(&body).expect("test: plugin json");
        assert_eq!(
            at(&plugin, "/entry_url"),
            "/console-assets/ui-plugins/demo-widget/index.html"
        );
        assert_eq!(at(&plugin, "/enabled"), true);

        let client = reqwest::Client::builder().no_proxy().build().expect("test: client");
        let resp = client
            .get(format!("{}/console-assets/ui-plugins/demo-widget/index.html", served.base))
            .send()
            .await
            .expect("test: fetch plugin html");
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(
            resp.headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let csp = resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert_eq!(
            csp,
            "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'none'; form-action 'none'; frame-ancestors 'self'"
        );
        assert_eq!(resp.text().await.expect("test: plugin body"), html);

        let (status, body) = served
            .call(
                Method::PATCH,
                "/api/console/ui-plugins/demo-widget/toggle",
                Some(json!({ "enabled": false })),
            )
            .await;
        assert_eq!(status, 200);
        let toggled: Value = serde_json::from_str(&body).expect("test: toggle json");
        assert_eq!(at(&toggled, "/enabled"), false);

        let (status, body) = served
            .call(Method::GET, "/api/console/ui-plugins/demo-widget/kv", None)
            .await;
        assert_eq!(status, 200);
        let kv0: Value = serde_json::from_str(&body).expect("test: kv0 json");
        assert_eq!(at(&kv0, "/limit_bytes"), 1_048_576);

        let (status, body) = served
            .call(
                Method::PUT,
                "/api/console/ui-plugins/demo-widget/kv",
                Some(json!({ "entries": { "cards": [1, 2, 3] } })),
            )
            .await;
        assert_eq!(status, 200, "kv put failed: {body}");
        let (status, body) = served
            .call(Method::GET, "/api/console/ui-plugins/demo-widget/kv", None)
            .await;
        assert_eq!(status, 200);
        let kv1: Value = serde_json::from_str(&body).expect("test: kv1 json");
        assert_eq!(at(&kv1, "/entries/cards"), json!([1, 2, 3]));

        let oversized = "x".repeat(1_050_000);
        let (status, _) = served
            .call(
                Method::PUT,
                "/api/console/ui-plugins/demo-widget/kv",
                Some(json!({ "entries": { "blob": oversized } })),
            )
            .await;
        assert_eq!(status, 413, "KV > 1 MiB must return 413");

        let (status, _) = served
            .call(Method::DELETE, "/api/console/ui-plugins/demo-widget", None)
            .await;
        assert_eq!(status, 200);
        assert_eq!(
            served
                .call(Method::GET, "/api/console/ui-plugins/demo-widget/kv", None)
                .await
                .0,
            404
        );
        assert_eq!(
            served
                .call_anonymous(Method::GET, "/console-assets/ui-plugins/demo-widget/index.html", None)
                .await
                .0,
            404
        );
    })
    .await
    .expect("test: ui plugin deadline");
}

#[tokio::test]
async fn market_index_filtering_local_overlay_and_sources() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let served = serve_config_with_console(|_| {}).await;

        let (status, body) = served.call(Method::GET, "/api/console/market/index", None).await;
        assert_eq!(status, 200);
        let index: Value = serde_json::from_str(&body).expect("test: market index json");
        let items = index
            .get("items")
            .and_then(Value::as_array)
            .expect("test: market items array");
        assert!(items.len() >= 7);
        for kind in ["ui-plugin", "skin", "skill", "wasm-plugin", "mcp-server"] {
            assert!(
                items.iter().any(|item| at(item, "/kind") == kind),
                "missing starter market kind: {kind}"
            );
        }

        let kanban_payload = items
            .iter()
            .find(|item| at(item, "/id") == "prx-kanban-board")
            .and_then(|item| item.get("install_payload"))
            .cloned()
            .expect("test: kanban install payload");
        let (status, body) = served
            .call(Method::POST, "/api/console/ui-plugins/install", Some(kanban_payload))
            .await;
        assert_eq!(status, 200, "kanban starter install failed: {body}");

        let skin_payload = items
            .iter()
            .find(|item| at(item, "/id") == "frosted-jade")
            .and_then(|item| item.get("install_payload"))
            .cloned()
            .expect("test: frosted-jade install payload");
        let (status, body) = served
            .call(Method::POST, "/api/console/skins/install", Some(skin_payload))
            .await;
        assert!(
            status == 200 || status == 201,
            "frosted-jade starter install failed: {body}"
        );

        let (status, body) = served
            .call(Method::GET, "/api/console/market/index?kind=ui-plugin&q=kanban", None)
            .await;
        assert_eq!(status, 200);
        let filtered: Value = serde_json::from_str(&body).expect("test: filtered market json");
        let filtered_items = filtered
            .get("items")
            .and_then(Value::as_array)
            .expect("test: filtered array");
        assert_eq!(filtered_items.len(), 1);
        assert_eq!(at(&filtered, "/items/0/id"), "prx-kanban-board");
        assert_eq!(at(&filtered, "/items/0/installed"), true);
        assert_eq!(at(&filtered, "/items/0/enabled"), true);

        let local_dir = served.dir.path().join("console/local-market");
        std::fs::create_dir_all(&local_dir).expect("test: local market dir");
        std::fs::write(
            local_dir.join("index.json"),
            serde_json::to_string(&json!({
                "items": [{
                    "id": "custom-local-skin",
                    "kind": "skin",
                    "name": "Custom Local Skin",
                    "description": "Loaded from local-market/index.json",
                    "version": "0.1.0",
                    "author": "Operator"
                }]
            }))
            .expect("test: local market serialize"),
        )
        .expect("test: write local market");

        let (status, body) = served
            .call(Method::GET, "/api/console/market/index?source=local-market", None)
            .await;
        assert_eq!(status, 200);
        let local_res: Value = serde_json::from_str(&body).expect("test: local market res");
        assert_eq!(local_res.get("items").and_then(Value::as_array).map(Vec::len), Some(1));
        assert_eq!(at(&local_res, "/items/0/id"), "custom-local-skin");

        let (status, _) = served
            .call(
                Method::POST,
                "/api/console/market/sources",
                Some(json!({
                    "id": "bad-scheme",
                    "name": "Bad",
                    "url": "javascript:alert(1)"
                })),
            )
            .await;
        assert_eq!(status, 400);

        let (status, body) = served
            .call(
                Method::POST,
                "/api/console/market/sources",
                Some(json!({
                    "id": "community-mirror",
                    "name": "Community Mirror",
                    "url": "https://market.example.org/index.json"
                })),
            )
            .await;
        assert_eq!(status, 200, "source add failed: {body}");
        let sources_json: Value = serde_json::from_str(&body).expect("test: sources json");
        assert!(
            sources_json
                .get("sources")
                .and_then(Value::as_array)
                .expect("test: sources array")
                .iter()
                .any(|src| at(src, "/id") == "community-mirror")
        );
    })
    .await
    .expect("test: market deadline");
}

#[tokio::test]
async fn portable_bundle_export_dry_run_import_and_secret_rejection() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let served = serve_config_with_console(|_| {}).await;

        assert_eq!(
            served
                .call(
                    Method::PUT,
                    "/api/console/diy/profile",
                    Some(json!({
                        "active_skin": "amber",
                        "density": "compact",
                        "default_route": "/chat"
                    }))
                )
                .await
                .0,
            200
        );
        assert_eq!(
            served
                .call(
                    Method::PUT,
                    "/api/console/diy/patch",
                    Some(json!({ "toml": "[layout]\ndensity = \"compact\"\n" }))
                )
                .await
                .0,
            200
        );
        let (skin_status, _) = served
            .call(
                Method::POST,
                "/api/console/skins/install",
                Some(json!({
                    "id": "export-skin",
                    "name": "Export Skin",
                    "tokens_css": ":root { --color-accent: #f5b951; }"
                })),
            )
            .await;
        assert!(skin_status == 200 || skin_status == 201);
        assert_eq!(
            served
                .call(
                    Method::POST,
                    "/api/prompts",
                    Some(json!({
                        "slug": "daily-brief",
                        "title": "Daily Brief",
                        "content": "Summarize active runs."
                    }))
                )
                .await
                .0,
            200
        );

        let (status, body) = served.call(Method::POST, "/api/console/diy/bundle/export", None).await;
        assert_eq!(status, 200, "bundle export failed: {body}");
        let bundle: Value = serde_json::from_str(&body).expect("test: exported bundle json");
        assert_eq!(at(&bundle, "/schema"), "prx.console.bundle.v1");
        assert_eq!(at(&bundle, "/profile/active_skin"), "amber");
        assert_eq!(
            bundle.get("installed_skins").and_then(Value::as_array).map(Vec::len),
            Some(1)
        );
        assert_eq!(bundle.get("prompts").and_then(Value::as_array).map(Vec::len), Some(1));

        let mut with_secret_key = bundle.clone();
        with_secret_key
            .as_object_mut()
            .expect("test: object")
            .insert("api_key".to_string(), json!("not-allowed"));
        let (status, body) = served
            .call(
                Method::POST,
                "/api/console/diy/bundle/import",
                Some(json!({ "bundle": with_secret_key, "dry_run": true })),
            )
            .await;
        assert_eq!(status, 400, "secret key must be rejected: {body}");

        let mut with_secret_val = bundle.clone();
        if let Some(hero) = with_secret_val.pointer_mut("/profile/brand/welcome_hero") {
            *hero = json!("sk-live-secret-123456");
        }
        let (status, _) = served
            .call(
                Method::POST,
                "/api/console/diy/bundle/import",
                Some(json!({ "bundle": with_secret_val, "dry_run": true })),
            )
            .await;
        assert_eq!(status, 400, "secret prefix must be rejected");

        let mut with_traversal = bundle.clone();
        if let Some(skin_id) = with_traversal.pointer_mut("/installed_skins/0/id") {
            *skin_id = json!("../escape");
        }
        let (status, _) = served
            .call(
                Method::POST,
                "/api/console/diy/bundle/import",
                Some(json!({ "bundle": with_traversal, "dry_run": true })),
            )
            .await;
        assert_eq!(status, 400, "path traversal must be rejected");

        let target = serve_config_with_console(|_| {}).await;
        let (status, body) = target
            .call(
                Method::POST,
                "/api/console/diy/bundle/import",
                Some(json!({ "bundle": bundle.clone(), "dry_run": true })),
            )
            .await;
        assert_eq!(status, 200, "dry run import failed: {body}");
        let preview: Value = serde_json::from_str(&body).expect("test: dry run json");
        assert_eq!(at(&preview, "/valid"), true);
        assert_eq!(at(&preview, "/summary/skins"), 1);
        assert_eq!(at(&preview, "/summary/prompts"), 1);
        assert_eq!(at(&preview, "/summary/has_patch"), true);

        let (_, target_prof_before) = target.call(Method::GET, "/api/console/diy/profile", None).await;
        let target_prof_before: Value = serde_json::from_str(&target_prof_before).expect("test: target prof before");
        assert_eq!(at(&target_prof_before, "/active_skin"), "jade");

        let (status, body) = target
            .call(
                Method::POST,
                "/api/console/diy/bundle/import",
                Some(json!({ "bundle": bundle, "dry_run": false })),
            )
            .await;
        assert_eq!(status, 200, "full bundle import failed: {body}");
        let (_, target_prof_after) = target.call(Method::GET, "/api/console/diy/profile", None).await;
        let target_prof_after: Value = serde_json::from_str(&target_prof_after).expect("test: target prof after");
        assert_eq!(at(&target_prof_after, "/active_skin"), "amber");
        assert_eq!(at(&target_prof_after, "/density"), "compact");

        let (_, target_prompts) = target.call(Method::GET, "/api/prompts", None).await;
        let target_prompts: Value = serde_json::from_str(&target_prompts).expect("test: target prompts");
        assert_eq!(at(&target_prompts, "/0/slug"), "daily-brief");
    })
    .await
    .expect("test: bundle deadline");
}
