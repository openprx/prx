//! Proxy configuration management tool backed by transactional configuration commits.

mod schema;
mod tool;

pub use self::schema::ProxyEnvError;
pub use self::tool::ProxyConfigTool;

use self::schema::{ok_json_result, serialize_proxy_view, snapshot_process_proxy_env};
use crate::config::manage::{ApplyOptions, ConfigActor, ConfigChange, ConfigChangeSummary, ConfigTransactions};
use crate::config::{Config, ConfigReloadTrigger, SharedConfig};
use crate::tools::traits::ToolResult;
use anyhow::Context;
use serde_json::json;
use std::sync::Arc;

/// Snapshot of a staged `proxy_config` mutation paired with its base revision token.
struct StagedProxyMutation {
    baseline: Config,
    candidate: Config,
    base_revision: Option<String>,
}

/// Reload on-disk configuration after losing an optimistic concurrency race.
async fn reload_config_after_conflict(shared: &SharedConfig) -> anyhow::Result<()> {
    let handle = Arc::clone(shared);
    crate::runtime::blocking::spawn_blocking(move || handle.reload_from_disk(ConfigReloadTrigger::Tool))
        .await
        .map_err(|join_err| anyhow::anyhow!("configuration reload worker failed: {join_err}"))?
        .map(|_| ())
        .context("Failed to reload the configuration after a concurrent write")
}

/// Persist `staged` through [`ConfigTransactions`] and render the structured activation report.
async fn commit_staged_proxy_mutation(
    shared: &SharedConfig,
    staged: &StagedProxyMutation,
    classified: &ConfigChangeSummary,
) -> anyhow::Result<ToolResult> {
    let desired_proxy = staged.candidate.proxy.clone();
    let tx_engine = ConfigTransactions::new(Arc::clone(shared));
    let expected_rev = staged.base_revision.as_deref();

    let tx_plan = tx_engine
        .plan(ConfigChange::Structured(Box::new(staged.candidate.clone())))
        .await
        .map_err(|plan_err| anyhow::anyhow!("{plan_err}"))?;

    let high_risk_confirmed = tx_plan
        .summary()
        .risk_reasons
        .iter()
        .all(|item| classified.risk_reasons.contains(item));

    let committed = tx_engine
        .apply(
            tx_plan,
            ConfigActor::AgentProxyConfig,
            ApplyOptions {
                expected_revision: expected_rev,
                confirm_high_risk: high_risk_confirmed,
                confirmed_revision: expected_rev,
            },
        )
        .await
        .map_err(anyhow::Error::from)?;

    let apply_report = &committed.report;
    let live_proxy = shared.load_full().proxy.clone();
    let needs_restart = apply_report.restart_required.iter().any(|key| key == "proxy");
    let status_note = if needs_restart {
        "Proxy configuration saved; process restart required before runtime activation"
    } else {
        "Proxy configuration updated and activated"
    };

    let body = serde_json::to_string_pretty(&json!({
        "message": status_note,
        "status": apply_report.status(),
        "active_generation": apply_report.active_generation.0,
        "restart_required": apply_report.restart_required,
        "desired_proxy": serialize_proxy_view(&desired_proxy),
        "active_runtime_proxy": serialize_proxy_view(&live_proxy),
        "environment": snapshot_process_proxy_env(),
        "risk": classified.risk,
        "risk_reasons": classified.risk_reasons,
        "record_id": committed.record_id,
    }))?;

    Ok(ok_json_result(body))
}
