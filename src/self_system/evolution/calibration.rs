//! L1 causal threshold LCB calibration bridge.
//!
//! Reads non-sensitive observation summaries from `decision-engine.sqlite` and
//! `LedgerAnalyzerDataSource`, computes Wilson/normal LCB threshold updates via
//! [`CausalConfigService`], enforces [`SideEffectGate`], and commits strictly
//! through [`ConfigTransactions`].

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::config::manage::mutation::decision_engine::{
    CausalConfigService, CausalTelemetrySample, CausalThresholdCalibrationReport,
};
use crate::config::manage::{ConfigActor, ConfigTransactions};
use crate::decision_engine::contract::TurnResultClass;
use crate::decision_engine::observe::{SqliteTelemetryWriter, TELEMETRY_FILE};
use crate::security::SideEffectGate;
use crate::security::policy::ResourceRiskLevel;
use crate::self_system::evolution::analyzer::AnalyzerDataSource;
use crate::self_system::evolution::ledger_source::LedgerAnalyzerDataSource;
use crate::self_system::evolution::record::{
    ChangeType, DataBasis, EvolutionLayer, EvolutionLog, EvolutionResult, Outcome,
};
use crate::self_system::evolution::storage::AsyncJsonlWriter;
use crate::self_system::evolution::trace::generate_experiment_id;

const DEFAULT_SAMPLE_WINDOW: usize = 256;

/// Summary of one L1 causal calibration pass (dry-run or applied).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct L1CalibrationOutcome {
    pub causal: CausalThresholdCalibrationReport,
    #[cfg(feature = "llm-router")]
    pub router_weights: Option<crate::router::weights::RouterWeightsSnapshot>,
    pub router_weights_updated: bool,
    pub applied: bool,
    pub gate_denied: bool,
    pub gate_reason: Option<String>,
    pub record_id: Option<String>,
}

fn extract_analysis_confidence_and_candidates(values_json: &str) -> (Option<f64>, Option<usize>) {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(values_json) else {
        return (None, None);
    };
    let candidate_count = parsed
        .get("candidates")
        .and_then(serde_json::Value::as_array)
        .map(Vec::len);

    let mut confidences = Vec::new();
    if let Some(global) = parsed.get("global").and_then(serde_json::Value::as_object) {
        for value in global.values() {
            if let Some(conf) = value.get("confidence").and_then(serde_json::Value::as_f64)
                && conf.is_finite()
            {
                confidences.push(conf.clamp(0.0, 1.0));
            }
        }
    }
    if let Some(candidates) = parsed.get("candidates").and_then(serde_json::Value::as_array) {
        for item in candidates {
            if let Some(values) = item.get("values").and_then(serde_json::Value::as_object) {
                for value in values.values() {
                    if let Some(conf) = value.get("confidence").and_then(serde_json::Value::as_f64)
                        && conf.is_finite()
                    {
                        confidences.push(conf.clamp(0.0, 1.0));
                    }
                }
            }
        }
    }
    let avg_conf = if confidences.is_empty() {
        None
    } else {
        Some(confidences.iter().sum::<f64>() / confidences.len() as f64)
    };
    (avg_conf, candidate_count)
}

/// Gather recent non-sensitive telemetry observations for L1 causal threshold calibration.
pub async fn collect_causal_telemetry_samples(
    config: &Config,
    writer: Option<&Arc<AsyncJsonlWriter>>,
    limit: usize,
) -> Result<Vec<CausalTelemetrySample>> {
    let cap = limit.clamp(1, 2_048);
    let telemetry_path = config.workspace_dir.join(TELEMETRY_FILE);
    let mut samples = Vec::new();

    if let Ok(Some(store)) = SqliteTelemetryWriter::open_existing(&telemetry_path) {
        let mut analysis_by_id: HashMap<String, (Option<f64>, Option<usize>)> = HashMap::new();
        if let Ok(analyses) = store.analyses(cap) {
            for record in analyses {
                analysis_by_id.insert(
                    record.decision_id().to_string(),
                    extract_analysis_confidence_and_candidates(record.values_json()),
                );
            }
        }
        if let Ok(outcomes) = store.outcomes(cap) {
            for outcome in outcomes {
                if matches!(outcome.result(), TurnResultClass::Cancelled) {
                    continue;
                }
                let (analysis_confidence, candidate_count) = outcome
                    .decision_id()
                    .and_then(|id| analysis_by_id.get(id).copied())
                    .unwrap_or((None, None));
                samples.push(CausalTelemetrySample {
                    completed: matches!(outcome.result(), TurnResultClass::Completed),
                    failed_or_refused: matches!(
                        outcome.result(),
                        TurnResultClass::Failed | TurnResultClass::Refused
                    ),
                    duration_ms: outcome.duration_ms(),
                    cost_micro_usd: outcome.cost_micro_usd(),
                    tool_count: outcome.tools().len(),
                    analysis_confidence,
                    candidate_count,
                });
            }
        }
    }

    if samples.len() < cap
        && let Some(writer) = writer
        && let Some(source) = LedgerAnalyzerDataSource::from_config(config, Arc::clone(writer))
    {
        let since = Utc::now() - Duration::days(30);
        if let Ok(decisions) = source.read_decisions_since(since).await {
            let remaining = cap.saturating_sub(samples.len());
            for row in decisions.into_iter().take(remaining) {
                let completed = matches!(row.outcome, Outcome::Success);
                let failed_or_refused = matches!(row.outcome, Outcome::Failure | Outcome::RolledBack);
                let tool_count = usize::from(row.action_taken.contains("tool") || row.tokens_used > 0);
                samples.push(CausalTelemetrySample {
                    completed,
                    failed_or_refused,
                    duration_ms: row.latency_ms,
                    cost_micro_usd: None,
                    tool_count,
                    analysis_confidence: None,
                    candidate_count: None,
                });
            }
        }
    }

    Ok(samples)
}


#[cfg(feature = "llm-router")]
async fn inspect_or_reconcile_router_weights(
    config: &Config,
    causal: &CausalThresholdCalibrationReport,
    apply_changes: bool,
) -> (Option<crate::router::weights::RouterWeightsSnapshot>, bool) {
    let memory_exists = config.workspace_dir.join("memory").exists() || apply_changes;
    if !memory_exists {
        return (Some(crate::router::weights::RouterWeightsSnapshot::from_base(&config.router)), false);
    }
    let Ok(memory) = crate::memory::create_memory_with_storage_and_routes(
        &config.memory,
        &config.embedding_routes_with_references(),
        Some(&config.storage.provider.config),
        &config.workspace_dir,
        crate::memory::EmbeddingRootCredential::from_config(config),
    ) else {
        return (Some(crate::router::weights::RouterWeightsSnapshot::from_base(&config.router)), false);
    };
    let mut snapshot = crate::router::weights::load_router_weights(memory.as_ref(), &config.router).await;
    if apply_changes && causal.sample_count >= crate::config::manage::mutation::decision_engine::MIN_CAUSAL_CALIBRATION_SAMPLES {
        let changed = snapshot.reconcile_from_lcb(
            &config.router,
            causal.completed_rate_lcb,
            causal.p90_duration_ms,
        );
        if changed && crate::router::weights::persist_router_weights(&snapshot, memory.as_ref()).await.is_ok() {
            return (Some(snapshot), true);
        }
    }
    (Some(snapshot), false)
}

/// Run L1 `DecisionEngineConfig` causal threshold LCB calibration, optionally applying
/// the transaction under [`SideEffectGate`] and recording an auditable [`EvolutionLog`].
pub async fn run_l1_causal_calibration(
    config: &Config,
    shared_config: Option<crate::config::SharedConfig>,
    apply_requested: bool,
    actor: ConfigActor,
    writer: Option<&Arc<AsyncJsonlWriter>>,
) -> Result<L1CalibrationOutcome> {
    let samples = collect_causal_telemetry_samples(config, writer, DEFAULT_SAMPLE_WINDOW).await?;
    let (causal, mutations) = CausalConfigService::calibrate_thresholds_lcb(config, &samples);

    if !apply_requested {
        #[cfg(feature = "llm-router")]
        let (router_weights, _) = inspect_or_reconcile_router_weights(config, &causal, false).await;
        return Ok(L1CalibrationOutcome {
            causal,
            #[cfg(feature = "llm-router")]
            router_weights,
            router_weights_updated: false,
            applied: false,
            gate_denied: false,
            gate_reason: None,
            record_id: None,
        });
    }

    if let Err(tcb_err) = crate::self_system::tcb::enforce_tcb_for_workspace(&config.workspace_dir) {
        #[cfg(feature = "llm-router")]
        let (router_weights, _) = inspect_or_reconcile_router_weights(config, &causal, false).await;
        return Ok(L1CalibrationOutcome {
            causal,
            #[cfg(feature = "llm-router")]
            router_weights,
            router_weights_updated: false,
            applied: false,
            gate_denied: true,
            gate_reason: Some(format!("l4_tcb_integrity_violation: {tcb_err}")),
            record_id: None,
        });
    }

    let experiment_id = generate_experiment_id();
    let security_policy = crate::runtime::bootstrap::build_security_policy(config);
    let gate_op = format!("evolution:policy:{experiment_id}");
    if let Err(reason) = SideEffectGate::new(security_policy.as_ref()).authorize_resource_operation(
        "evolution",
        &gate_op,
        ResourceRiskLevel::Medium,
        None,
    ) {
        #[cfg(feature = "llm-router")]
        let (router_weights, _) = inspect_or_reconcile_router_weights(config, &causal, false).await;
        return Ok(L1CalibrationOutcome {
            causal,
            #[cfg(feature = "llm-router")]
            router_weights,
            router_weights_updated: false,
            applied: false,
            gate_denied: true,
            gate_reason: Some(reason),
            record_id: None,
        });
    }

    let transactions = match shared_config {
        Some(shared) => ConfigTransactions::new(shared),
        None => ConfigTransactions::new(crate::config::new_shared(config.clone())).deferring_activation(),
    };
    let (applied_report, tx_outcome) = if mutations.is_empty() {
        (causal, None)
    } else {
        let service = CausalConfigService::new(transactions);
        service.apply_threshold_calibration(&samples, actor).await?
    };
    #[cfg(feature = "llm-router")]
    let (router_weights, router_weights_updated) =
        inspect_or_reconcile_router_weights(config, &applied_report, true).await;
    #[cfg(not(feature = "llm-router"))]
    let router_weights_updated = false;
    let applied = tx_outcome.is_some() || router_weights_updated;
    let record_id = tx_outcome.and_then(|item| item.record_id);

    if applied && let Some(writer) = writer {
        let mut metrics = HashMap::new();
        metrics.insert("completed_rate_mean".to_string(), applied_report.completed_rate_mean);
        metrics.insert("completed_rate_lcb".to_string(), applied_report.completed_rate_lcb);
        metrics.insert("p90_duration_ms".to_string(), applied_report.p90_duration_ms as f64);
        if let Some(conf_lcb) = applied_report.confidence_lcb {
            metrics.insert("confidence_lcb".to_string(), conf_lcb);
        }

        let before_value = format!(
            "latency_budget_ms={},timeout_ms={},token_ratio_limit={:.3},candidates={},max_candidates={}",
            applied_report.current_latency_budget_ms,
            applied_report.current_timeout_ms,
            applied_report.current_token_ratio_limit,
            applied_report.current_candidates,
            applied_report.current_max_candidates,
        );
        let after_value = format!(
            "latency_budget_ms={},timeout_ms={},token_ratio_limit={:.3},candidates={},max_candidates={}",
            applied_report.recommended_latency_budget_ms,
            applied_report.recommended_timeout_ms,
            applied_report.recommended_token_ratio_limit,
            applied_report.recommended_candidates,
            applied_report.recommended_max_candidates,
        );

        let log = EvolutionLog {
            experiment_id,
            timestamp: Utc::now().to_rfc3339(),
            layer: EvolutionLayer::Policy,
            change_type: ChangeType::Tune,
            before_value,
            after_value,
            trigger_reason: format!(
                "l1_causal_lcb_calibration: {}",
                applied_report.changed_keys.join(",")
            ),
            data_basis: DataBasis {
                sample_count: u32::try_from(applied_report.sample_count).unwrap_or(u32::MAX),
                time_range_days: 30,
                key_metrics: metrics,
                patterns_found: applied_report.rationale.clone(),
            },
            result: Some(EvolutionResult::Improved),
        };
        let _ = writer.append_evolution(&log).await;
        let _ = writer.flush().await;
    }

    Ok(L1CalibrationOutcome {
        causal: applied_report,
        #[cfg(feature = "llm-router")]
        router_weights,
        router_weights_updated,
        applied,
        gate_denied: false,
        gate_reason: None,
        record_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision_engine::contract::{AnalysisRecord, IntentAnalysis, IntentValue, TelemetryRecord, TurnOutcome};
    use crate::decision_engine::observe::{SqliteTelemetryWriter, TelemetryWriter};
    use std::collections::BTreeMap;

    #[tokio::test]
    async fn l1_calibration_reads_telemetry_and_respects_supervised_gate() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let config_path = temp.path().join("config.toml");

        let mut base = Config::default();
        base.workspace_dir = workspace.clone();
        base.config_path = config_path.clone();
        base.autonomy.level = crate::security::AutonomyLevel::Supervised;
        std::fs::write(&config_path, toml::to_string_pretty(&base).unwrap()).unwrap();

        let mut writer = SqliteTelemetryWriter::open(&workspace.join(TELEMETRY_FILE)).unwrap();
        for idx in 0..16 {
            let decision_id = format!("dec-{idx:02}");
            let mut global = BTreeMap::new();
            global.insert("route_confidence".to_string(), IntentValue::Score {
                distribution: vec![0.2, 0.8],
                expected: 0.8,
                confidence: 0.55,
            });
            let analysis = IntentAnalysis {
                decision_id: decision_id.clone(),
                global,
                candidates: BTreeMap::new(),
            };
            let record = AnalysisRecord::new(&analysis, "brief".into(), 1_700_000_000_000 + idx, 5).unwrap();
            writer.append_fifo(TelemetryRecord::Analysis(record), 100).unwrap();

            let result = if idx < 6 {
                TurnResultClass::Completed
            } else {
                TurnResultClass::Failed
            };
            let outcome = TurnOutcome::new(Some(decision_id), vec!["file_read".into()], result, Some(200), 1_900).unwrap();
            writer.append_fifo(TelemetryRecord::Outcome(outcome), 100).unwrap();
        }

        // Supervised mode denies autonomous self-modification fail-closed.
        let denied = run_l1_causal_calibration(&base, None, true, ConfigActor::Cli, None)
            .await
            .unwrap();
        assert!(denied.gate_denied);
        assert!(!denied.applied);

        // Full autonomy applies the calibration transaction atomically to config.toml.
        base.autonomy.level = crate::security::AutonomyLevel::Full;
        std::fs::write(&config_path, toml::to_string_pretty(&base).unwrap()).unwrap();
        let applied = run_l1_causal_calibration(&base, None, true, ConfigActor::Cli, None)
            .await
            .unwrap();
        assert!(!applied.gate_denied);
        assert!(applied.applied);
        assert!(applied.causal.recommended_latency_budget_ms > 500);
        let reloaded: Config = toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        assert_eq!(
            reloaded.decision_engine.latency_budget_ms,
            applied.causal.recommended_latency_budget_ms
        );
    }
}
