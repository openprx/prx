#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use super::super::commit_staged_proxy_mutation;
use super::{ProxyConfigTool, ProxyEnvError};
use crate::config::manage::{ApplyOptions, ConfigActor, ConfigChange, ConfigTransactions};
use crate::config::{Config, ProxyScope, SharedConfig};
use crate::security::policy::{ApprovalGrant, RUNTIME_APPROVAL_GRANT_ARG};
use crate::security::{AutonomyLevel, SecurityPolicy};
use crate::tools::traits::Tool;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

const STEP_DEADLINE: Duration = Duration::from_secs(30);
const TRACKED_ENV_VARS: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

fn full_policy(tmp: &TempDir) -> Arc<SecurityPolicy> {
    Arc::new(SecurityPolicy {
        autonomy: AutonomyLevel::Full,
        workspace_dir: tmp.path().to_path_buf(),
        ..SecurityPolicy::default()
    })
}

fn supervised_policy(tmp: &TempDir) -> Arc<SecurityPolicy> {
    Arc::new(SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        workspace_dir: tmp.path().to_path_buf(),
        ..SecurityPolicy::default()
    })
}

async fn init_shared_config(tmp: &TempDir) -> SharedConfig {
    let cfg = Config {
        workspace_dir: tmp.path().join("workspace"),
        config_path: tmp.path().join("config.toml"),
        ..Config::default()
    };
    cfg.save().await.expect("test: save initial config");
    crate::config::new_shared(cfg)
}

fn read_proxy_env_state() -> Vec<Option<OsString>> {
    TRACKED_ENV_VARS.iter().map(std::env::var_os).collect()
}

async fn bounded<T>(fut: impl Future<Output = T>) -> T {
    tokio::time::timeout(STEP_DEADLINE, fut)
        .await
        .expect("test: async step exceeded deadline")
}

#[tokio::test]
async fn schema_and_action_tool_contracts_match_published_goldens() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let tool = ProxyConfigTool::new(crate::config::new_shared(Config::default()), full_policy(&tmp));

    crate::tools::schema::assert_flat_execution_contract(&tool, tool.execution_schema()).await;
    crate::tools::schema::action_contract::assert_action_tool_contract(
        tool.name(),
        tool.description(),
        tool.execution_schema(),
    );

    for alias in ["services", "service"] {
        assert!(
            !crate::tools::schema::validate_tool_arguments(
                tool.execution_schema(),
                &json!({"action": "set", "scope": alias})
            )
            .is_empty(),
            "missing services must fail validation for scope={alias}"
        );
        assert!(
            crate::tools::schema::validate_tool_arguments(
                tool.execution_schema(),
                &json!({"action": "set", "scope": alias, "services": ["provider.openai"]})
            )
            .is_empty(),
            "populated services must pass validation for scope={alias}"
        );
    }
}

#[tokio::test]
async fn list_services_and_conditional_schema_validation_behave_as_contracted() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let tool = ProxyConfigTool::new(bounded(init_shared_config(&tmp)).await, full_policy(&tmp));

    let listing = bounded(tool.execute(json!({"action": "list_services"})))
        .await
        .expect("test: list_services succeeds");
    assert!(listing.success);
    assert!(listing.output.contains("provider.openai"));
    assert!(listing.output.contains("tool.http_request"));

    let cfg_path = tool.shared_cfg.load().config_path.clone();
    let disk_before = fs::read(&cfg_path).expect("test: read config before invalid call");

    let arg_err = bounded(tool.execute(json!({
        "action": "set",
        "enabled": true,
        "scope": "services",
        "http_proxy": "http://127.0.0.1:7890",
        "services": []
    })))
    .await
    .expect_err("test: schema violation returns ToolArgumentError");

    let typed = arg_err
        .downcast_ref::<crate::tools::schema::ToolArgumentError>()
        .expect("test: downcast ToolArgumentError");
    assert!(typed.issues.iter().any(|item| item.path == "$.services"));
    assert!(typed.issues.iter().any(|item| item.path == "$.enabled"));
    assert_eq!(fs::read(&cfg_path).expect("test: read config"), disk_before);

    let accepted = bounded(tool.execute(json!({
        "action": "set",
        "scope": "services",
        "http_proxy": "http://127.0.0.1:7890",
        "services": ["provider.openai"]
    })))
    .await
    .expect("test: valid set succeeds");
    assert!(accepted.success, "{:?}", accepted.error);
}

#[tokio::test]
async fn supervised_set_requires_grant_and_round_trips_settings_and_clears() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let shared = bounded(init_shared_config(&tmp)).await;

    let supervised = ProxyConfigTool::new(Arc::clone(&shared), supervised_policy(&tmp));
    let before = fs::read_to_string(tmp.path().join("config.toml")).expect("test: read config");
    let denied = bounded(supervised.execute(json!({
        "action": "set",
        "http_proxy": "http://127.0.0.1:7890"
    })))
    .await
    .expect("test: denied supervised set returns ToolResult");
    assert!(!denied.success);
    assert!(denied.error.unwrap_or_default().contains("runtime approval grant"));
    assert_eq!(
        fs::read_to_string(tmp.path().join("config.toml")).expect("test: read config"),
        before
    );

    let grant = ApprovalGrant::for_resource_operation("proxy_config", "proxy_config:set", "test", None);
    let granted = bounded(supervised.execute(json!({
        "action": "set",
        "http_proxy": "http://127.0.0.1:7890",
        (RUNTIME_APPROVAL_GRANT_ARG): serde_json::to_value(grant).expect("test: serialize grant")
    })))
    .await
    .expect("test: approved supervised set succeeds");
    assert!(granted.success, "{:?}", granted.error);

    let full = ProxyConfigTool::new(Arc::clone(&shared), full_policy(&tmp));
    let scoped = bounded(full.execute(json!({
        "action": "set",
        "scope": "services",
        "http_proxy": "http://127.0.0.1:7890",
        "services": ["provider.openai", "tool.http_request"]
    })))
    .await
    .expect("test: scoped set succeeds");
    assert!(scoped.success, "{:?}", scoped.error);
    let doc: Value = serde_json::from_str(&scoped.output).expect("test: parse set output");
    assert_eq!(doc["status"], "restart_required");
    assert_eq!(doc["restart_required"], json!(["proxy"]));
    assert!(doc["message"].as_str().unwrap_or_default().contains("restart required"));
    assert_eq!(doc["desired_proxy"]["configured"], true);

    for reset_val in [json!(null), json!("")] {
        bounded(full.execute(json!({"action": "set", "http_proxy": "http://127.0.0.1:7890"})))
            .await
            .expect("test: populate http_proxy");
        let cleared = bounded(full.execute(json!({"action": "set", "http_proxy": reset_val})))
            .await
            .expect("test: clear http_proxy");
        assert!(cleared.success, "{reset_val}: {:?}", cleared.error);
        assert_eq!(full.shared_cfg.desired().config.proxy.http_proxy, None);

        let inspected = bounded(full.execute(json!({"action": "get"})))
            .await
            .expect("test: get after clear");
        let parsed: Value = serde_json::from_str(&inspected.output).expect("test: parse get output");
        assert!(parsed["proxy"]["http_proxy"].is_null());
        assert!(parsed["runtime_proxy"]["http_proxy"].is_null());
    }
}

#[tokio::test]
async fn environment_mutations_and_environment_scope_are_refused_without_side_effects() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let tool = ProxyConfigTool::new(bounded(init_shared_config(&tmp)).await, full_policy(&tmp));
    let cfg_path = tool.shared_cfg.load().config_path.clone();
    let disk_before = fs::read(&cfg_path).expect("test: read config");
    let env_before = read_proxy_env_state();

    for env_action in ["apply_env", "clear_env"] {
        let res = bounded(tool.execute(json!({"action": env_action})))
            .await
            .expect("test: env action returns structured refusal");
        assert!(!res.success);
        let msg = res.error.unwrap_or_default();
        assert!(msg.contains(env_action) && msg.contains("does not modify the process environment"));
    }
    assert_eq!(
        ProxyConfigTool::refuse_env_action("apply_env"),
        ProxyEnvError::RuntimeMutationUnsupported { action: "apply_env" }
    );

    for bad_scope in ["environment", "env"] {
        let res = bounded(tool.execute(json!({
            "action": "set",
            "scope": bad_scope,
            "http_proxy": "http://proxy-fixture.example:3128"
        })))
        .await
        .expect("test: environment scope returns structured refusal");
        assert!(!res.success);
        let err_text = res.error.unwrap_or_default();
        assert_eq!(err_text, ProxyEnvError::EnvironmentScopeUnsupported.to_string());
        assert!(err_text.contains("nothing was changed"));
    }

    assert_eq!(fs::read(&cfg_path).expect("test: read config"), disk_before);
    assert_ne!(tool.shared_cfg.desired().config.proxy.scope, ProxyScope::Environment);
    assert!(tool.shared_cfg.desired().config.proxy.http_proxy.is_none());
    assert_eq!(read_proxy_env_state(), env_before);
}

#[tokio::test]
async fn credentials_are_redacted_in_views_risk_is_classified_and_transactions_prevent_revert() {
    const SECRET_PASS: &str = "sentinel-proxy-secret-99";
    let tmp = TempDir::new().expect("test: create temp dir");
    let shared = bounded(init_shared_config(&tmp)).await;
    let tool = ProxyConfigTool::new(Arc::clone(&shared), full_policy(&tmp));

    // 1. Userinfo redaction + High-risk endpoint classification.
    let high_set = bounded(tool.execute(json!({
        "action": "set",
        "http_proxy": format!("http://acct:{SECRET_PASS}@127.0.0.1:7890"),
        "https_proxy": format!("http://acct:{SECRET_PASS}@127.0.0.1:7890"),
        "all_proxy": format!("socks5://acct:{SECRET_PASS}@127.0.0.1:7891"),
    })))
    .await
    .expect("test: set credentialed proxy URLs");
    assert!(high_set.success, "{:?}", high_set.error);
    assert!(!high_set.output.contains(SECRET_PASS));
    assert!(high_set.output.contains("http://[redacted]@127.0.0.1:7890"));

    let high_doc: Value = serde_json::from_str(&high_set.output).expect("test: parse high_set");
    assert_eq!(high_doc["risk"], json!("high"));
    assert!(high_doc["record_id"].is_string());
    assert!(high_doc["risk_reasons"].to_string().contains("endpoint_changed"));

    let get_out = bounded(tool.execute(json!({"action": "get"})))
        .await
        .expect("test: get credentialed proxy");
    assert!(!get_out.output.contains(SECRET_PASS));
    assert!(get_out.output.contains("socks5://[redacted]@127.0.0.1:7891"));
    assert_eq!(
        shared.desired().config.proxy.http_proxy.as_deref(),
        Some(format!("http://acct:{SECRET_PASS}@127.0.0.1:7890").as_str())
    );

    // 2. Low-risk `no_proxy` change + automatic reload retry after out-of-band file edit.
    let low_set = bounded(tool.execute(json!({"action": "set", "no_proxy": ["localhost"]})))
        .await
        .expect("test: low-risk no_proxy set");
    let low_doc: Value = serde_json::from_str(&low_set.output).expect("test: parse low_set");
    assert_eq!(low_doc["risk"], json!("low"));

    let toml_path = tmp.path().join("config.toml");
    let manual_edit = format!(
        "{}\n# external comment\n",
        fs::read_to_string(&toml_path).expect("test: read config.toml")
    );
    fs::write(&toml_path, manual_edit).expect("test: write external edit");
    let retried = bounded(tool.execute(json!({
        "action": "set",
        "no_proxy": ["localhost", "internal.invalid"]
    })))
    .await
    .expect("test: conflict retry reloads and commits");
    assert!(retried.success, "{:?}", retried.error);

    // 3. Stale staged commit detects revision conflict without reverting interleaved writer.
    let staged = tool
        .stage_proxy_set(&json!({"no_proxy": ["localhost"]}))
        .expect("test: stage mutation");
    let (_, staged_summary) =
        ProxyConfigTool::classify_set_risk(&staged.baseline, &staged.candidate).expect("test: classify staged");

    let snap = shared.desired();
    let mut concurrent_cfg = snap.config.as_ref().clone();
    concurrent_cfg.default_temperature = 0.42;
    let tx = ConfigTransactions::new(Arc::clone(&shared));
    let base_rev = ConfigTransactions::base_revision(&snap);
    let plan = bounded(tx.plan(ConfigChange::Structured(Box::new(concurrent_cfg))))
        .await
        .expect("test: plan concurrent write");
    bounded(tx.apply(
        plan,
        ConfigActor::GatewayConfigApi,
        ApplyOptions {
            expected_revision: base_rev.as_deref(),
            ..ApplyOptions::default()
        },
    ))
    .await
    .expect("test: apply concurrent write");

    let stale_commit = bounded(commit_staged_proxy_mutation(&shared, &staged, &staged_summary)).await;
    assert!(stale_commit.is_err(), "stale snapshot commit must fail with conflict");
    assert!((shared.desired().config.default_temperature - 0.42).abs() < 1e-9);
    assert!(
        fs::read_to_string(&toml_path)
            .expect("test: read config.toml")
            .contains("default_temperature = 0.42")
    );
}
