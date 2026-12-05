//! Read-only console foundation metadata.
use super::AppState;
use axum::{Json, extract::State, http::header, response::IntoResponse};

pub(super) async fn bootstrap(State(state): State<AppState>) -> impl IntoResponse {
    let config = state.config.load_full();
    let root = crate::auth::state_dir_from_config(&config);
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "default_skin": crate::ui_theme::ThemeId::Jade.name(),
            "skins": crate::ui_theme::ThemeId::ALL.map(crate::ui_theme::ThemeId::name),
            "locales": crate::i18n::SHIPPED.map(|locale| locale.tag),
            "autonomy": config.autonomy.level,
            "diy_enabled": true,
            "override_active": crate::gateway::ui::override_active(&root),
        })),
    )
}

#[cfg(test)]
mod tests {
    use super::super::test_support::serve_config_with_console;
    use crate::security::policy::AutonomyLevel;
    use reqwest::Method;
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
}
