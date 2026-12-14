//! L1 causal threshold LCB calibration bridge.
//!
//! Reads non-sensitive observation summaries from `decision-engine.sqlite` and
//! `LedgerAnalyzerDataSource`, computes Wilson/normal LCB threshold updates via
//! [`CausalConfigService`], enforces [`SideEffectGate`], and commits strictly
//! through [`ConfigTransactions`].

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::config::manage::mutation::decision_engine::{
    CausalConfigService, CausalTelemetrySample, CausalThresholdCalibrationReport,
};
use crate::config::manage::{ConfigActor, ConfigTransactions};
use crate::decision_engine::contract::TurnResultClass;
use crate::decision_engine::observe::{SqliteTelemetryWriter, TELEMETRY_FILE};
use crate::security::SideEffectGate;
use crate::security::policy::ResourceRiskLevel;
use crate::self_system::evolution::ledger_source::LedgerAnalyzerDataSource;
use crate::self_system::evolution::record::{ChangeType, DataBasis, EvolutionLayer, EvolutionLog, Outcome};
use crate::self_system::evolution::storage::AsyncJsonlWriter;
use crate::self_system::evolution::trace::generate_experiment_id;

const DEFAULT_SAMPLE_WINDOW: usize = 256;
const FROZEN_BASELINE_FILENAME: &str = "l1_frozen_baseline.json";

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Immutable frozen L1 threshold configuration and baseline score reference preserved
/// alongside every calibration pass so threshold changes are always paired against
/// an explicit frozen-config baseline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrozenL1BaselineSnapshot {
    pub snapshot_id: String,
    pub captured_at: String,
    pub latency_budget_ms: u64,
    pub timeout_ms: u32,
    pub token_ratio_limit: f32,
    pub candidates: u32,
    pub max_candidates: u8,
    pub baseline_sample_count: usize,
    pub baseline_completed_rate_mean: f64,
    pub baseline_completed_rate_lcb: f64,
    pub baseline_confidence_lcb: Option<f64>,
    pub baseline_p90_duration_ms: u64,
    pub config_fingerprint: String,
}

/// Explicit paired comparison of calibrated L1 thresholds against the frozen baseline snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct L1BaselineComparison {
    pub baseline_snapshot_id: String,
    pub latency_budget_delta_ms: i64,
    pub timeout_delta_ms: i64,
    pub token_ratio_limit_delta: f64,
    pub candidates_delta: i64,
    pub max_candidates_delta: i16,
    pub completed_rate_lcb_delta: f64,
    pub p90_duration_delta_ms: i64,
}

/// Summary of one L1 causal calibration pass (dry-run or applied).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct L1CalibrationOutcome {
    pub causal: CausalThresholdCalibrationReport,
    /// Explicit frozen-config baseline snapshot paired against this calibration pass.
    #[serde(default)]
    pub frozen_baseline_snapshot: Option<FrozenL1BaselineSnapshot>,
    /// Explicit delta comparing calibrated thresholds & observed scores against `frozen_baseline_snapshot`.
    #[serde(default)]
    pub baseline_comparison: Option<L1BaselineComparison>,
    #[cfg(feature = "llm-router")]
    pub router_weights: Option<crate::router::weights::RouterWeightsSnapshot>,
    pub router_weights_updated: bool,
    pub applied: bool,
    pub gate_denied: bool,
    pub gate_reason: Option<String>,
    pub record_id: Option<String>,
}

/// Canonical workspace path storing the immutable frozen L1 baseline snapshot.
#[must_use]
pub fn frozen_l1_baseline_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("evolve").join(FROZEN_BASELINE_FILENAME)
}

fn compute_l1_config_fingerprint(
    latency_budget_ms: u64,
    timeout_ms: u32,
    token_ratio_limit: f32,
    candidates: u32,
    max_candidates: u8,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"prx-l1-frozen-baseline-v1\0");
    hasher.update(latency_budget_ms.to_be_bytes());
    hasher.update(timeout_ms.to_be_bytes());
    hasher.update(token_ratio_limit.to_bits().to_be_bytes());
    hasher.update(candidates.to_be_bytes());
    hasher.update([max_candidates]);
    hex::encode(hasher.finalize())
}

fn capture_frozen_l1_baseline_snapshot(
    config: &Config,
    causal: &CausalThresholdCalibrationReport,
) -> FrozenL1BaselineSnapshot {
    let de = &config.decision_engine;
    let config_fingerprint = compute_l1_config_fingerprint(
        de.latency_budget_ms,
        de.timeout_ms,
        de.token_ratio_limit,
        de.candidates,
        de.max_candidates,
    );
    let prefix: String = config_fingerprint.chars().take(12).collect();
    FrozenL1BaselineSnapshot {
        snapshot_id: format!("l1-base-{prefix}"),
        captured_at: Utc::now().to_rfc3339(),
        latency_budget_ms: de.latency_budget_ms,
        timeout_ms: de.timeout_ms,
        token_ratio_limit: de.token_ratio_limit,
        candidates: de.candidates,
        max_candidates: de.max_candidates,
        baseline_sample_count: causal.sample_count,
        baseline_completed_rate_mean: causal.completed_rate_mean,
        baseline_completed_rate_lcb: causal.completed_rate_lcb,
        baseline_confidence_lcb: causal.confidence_lcb,
        baseline_p90_duration_ms: causal.p90_duration_ms,
        config_fingerprint,
    }
}

/// Load a previously persisted frozen L1 baseline snapshot if present and valid.
#[must_use]
pub fn load_frozen_l1_baseline_snapshot(workspace_dir: &Path) -> Option<FrozenL1BaselineSnapshot> {
    let path = frozen_l1_baseline_path(workspace_dir);
    let raw = fs::read_to_string(&path).ok()?;
    serde_json::from_str::<FrozenL1BaselineSnapshot>(&raw).ok()
}

fn persist_frozen_l1_baseline_if_missing(workspace_dir: &Path, snapshot: &FrozenL1BaselineSnapshot) -> Result<()> {
    let path = frozen_l1_baseline_path(workspace_dir);
    if path.is_file() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("failed creating {}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
                .with_context(|| format!("failed setting 0700 on {}", parent.display()))?;
        }
    }
    let bytes = serde_json::to_vec_pretty(snapshot).context("failed serializing frozen L1 baseline snapshot")?;
    let tmp_path = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut file = fs::File::create(&tmp_path)
        .with_context(|| format!("failed creating temp frozen baseline {}", tmp_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", tmp_path.display()))?;
    }
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&tmp_path, &path).with_context(|| format!("failed atomically replacing {}", path.display()))
}

fn build_baseline_comparison(
    frozen: &FrozenL1BaselineSnapshot,
    report: &CausalThresholdCalibrationReport,
) -> L1BaselineComparison {
    let rec_latency = i64::try_from(report.recommended_latency_budget_ms).unwrap_or(i64::MAX);
    let base_latency = i64::try_from(frozen.latency_budget_ms).unwrap_or(i64::MAX);
    let rec_p90 = i64::try_from(report.p90_duration_ms).unwrap_or(i64::MAX);
    let base_p90 = i64::try_from(frozen.baseline_p90_duration_ms).unwrap_or(i64::MAX);

    L1BaselineComparison {
        baseline_snapshot_id: frozen.snapshot_id.clone(),
        latency_budget_delta_ms: rec_latency.saturating_sub(base_latency),
        timeout_delta_ms: i64::from(report.recommended_timeout_ms) - i64::from(frozen.timeout_ms),
        token_ratio_limit_delta: f64::from(report.recommended_token_ratio_limit) - f64::from(frozen.token_ratio_limit),
        candidates_delta: i64::from(report.recommended_candidates) - i64::from(frozen.candidates),
        max_candidates_delta: i16::from(report.recommended_max_candidates) - i16::from(frozen.max_candidates),
        completed_rate_lcb_delta: report.completed_rate_lcb - frozen.baseline_completed_rate_lcb,
        p90_duration_delta_ms: rec_p90.saturating_sub(base_p90),
    }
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
                    failed_or_refused: matches!(outcome.result(), TurnResultClass::Failed | TurnResultClass::Refused),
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
        return (
            Some(crate::router::weights::RouterWeightsSnapshot::from_base(&config.router)),
            false,
        );
    }
    let Ok(memory) = crate::memory::create_memory_with_storage_and_routes(
        &config.memory,
        &config.embedding_routes_with_references(),
        Some(&config.storage.provider.config),
        &config.workspace_dir,
        crate::memory::EmbeddingRootCredential::from_config(config),
    ) else {
        return (
            Some(crate::router::weights::RouterWeightsSnapshot::from_base(&config.router)),
            false,
        );
    };
    let mut snapshot = crate::router::weights::load_router_weights(memory.as_ref(), &config.router).await;
    if apply_changes
        && causal.sample_count >= crate::config::manage::mutation::decision_engine::MIN_CAUSAL_CALIBRATION_SAMPLES
    {
        let changed = snapshot.reconcile_from_lcb(&config.router, causal.completed_rate_lcb, causal.p90_duration_ms);
        if changed
            && crate::router::weights::persist_router_weights(&snapshot, memory.as_ref())
                .await
                .is_ok()
        {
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
    let frozen_baseline_snapshot = load_frozen_l1_baseline_snapshot(&config.workspace_dir)
        .unwrap_or_else(|| capture_frozen_l1_baseline_snapshot(config, &causal));
    let preview_comparison = build_baseline_comparison(&frozen_baseline_snapshot, &causal);

    if !apply_requested {
        #[cfg(feature = "llm-router")]
        let (router_weights, _) = inspect_or_reconcile_router_weights(config, &causal, false).await;
        return Ok(L1CalibrationOutcome {
            causal,
            frozen_baseline_snapshot: Some(frozen_baseline_snapshot),
            baseline_comparison: Some(preview_comparison),
            #[cfg(feature = "llm-router")]
            router_weights,
            router_weights_updated: false,
            applied: false,
            gate_denied: false,
            gate_reason: None,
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
            frozen_baseline_snapshot: Some(frozen_baseline_snapshot),
            baseline_comparison: Some(preview_comparison),
            #[cfg(feature = "llm-router")]
            router_weights,
            router_weights_updated: false,
            applied: false,
            gate_denied: true,
            gate_reason: Some(reason),
            record_id: None,
        });
    }

    // Persist the pre-mutation frozen baseline snapshot once (never overwritten by subsequent runs)
    // so every L1 adjustment retains its immutable frozen-config reference.
    if !mutations.is_empty() {
        persist_frozen_l1_baseline_if_missing(&config.workspace_dir, &frozen_baseline_snapshot)?;
    }

    let transactions = shared_config.map_or_else(
        || ConfigTransactions::new(crate::config::new_shared(config.clone())).deferring_activation(),
        ConfigTransactions::new,
    );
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
    if applied {
        persist_frozen_l1_baseline_if_missing(&config.workspace_dir, &frozen_baseline_snapshot)?;
    }
    let baseline_comparison = build_baseline_comparison(&frozen_baseline_snapshot, &applied_report);

    if applied && let Some(writer) = writer {
        let mut metrics = HashMap::new();
        metrics.insert("completed_rate_mean".to_string(), applied_report.completed_rate_mean);
        metrics.insert("completed_rate_lcb".to_string(), applied_report.completed_rate_lcb);
        metrics.insert("p90_duration_ms".to_string(), applied_report.p90_duration_ms as f64);
        metrics.insert(
            "frozen_baseline_completed_rate_lcb".to_string(),
            frozen_baseline_snapshot.baseline_completed_rate_lcb,
        );
        metrics.insert(
            "frozen_baseline_latency_budget_ms".to_string(),
            frozen_baseline_snapshot.latency_budget_ms as f64,
        );
        if let Some(conf_lcb) = applied_report.confidence_lcb {
            metrics.insert("confidence_lcb".to_string(), conf_lcb);
        }

        let before_value = format!(
            "latency_budget_ms={},timeout_ms={},token_ratio_limit={:.3},candidates={},max_candidates={},frozen_baseline_id={}",
            applied_report.current_latency_budget_ms,
            applied_report.current_timeout_ms,
            applied_report.current_token_ratio_limit,
            applied_report.current_candidates,
            applied_report.current_max_candidates,
            frozen_baseline_snapshot.snapshot_id,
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
            trigger_reason: format!("l1_causal_lcb_calibration: {}", applied_report.changed_keys.join(",")),
            data_basis: DataBasis {
                sample_count: u32::try_from(applied_report.sample_count).unwrap_or(u32::MAX),
                time_range_days: 30,
                key_metrics: metrics,
                patterns_found: applied_report.rationale.clone(),
            },
            // Outcome remains unknown (`None`) until post-change empirical evaluation against the frozen baseline.
            result: None,
        };
        let _ = writer.append_evolution(&log).await;
        let _ = writer.flush().await;
    }

    Ok(L1CalibrationOutcome {
        causal: applied_report,
        frozen_baseline_snapshot: Some(frozen_baseline_snapshot),
        baseline_comparison: Some(baseline_comparison),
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
            global.insert(
                "route_confidence".to_string(),
                IntentValue::Score {
                    distribution: vec![0.2, 0.8],
                    expected: 0.8,
                    confidence: 0.55,
                },
            );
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
            let outcome =
                TurnOutcome::new(Some(decision_id), vec!["file_read".into()], result, Some(200), 1_900).unwrap();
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
        let frozen = applied
            .frozen_baseline_snapshot
            .as_ref()
            .expect("frozen baseline snapshot must be preserved");
        assert_eq!(frozen.latency_budget_ms, base.decision_engine.latency_budget_ms);
        assert!(frozen_l1_baseline_path(&workspace).is_file());
    }

    #[tokio::test]
    async fn l1_calibration_preserves_frozen_baseline_snapshot_across_adjustments() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let config_path = temp.path().join("config.toml");

        let mut base = Config::default();
        base.workspace_dir = workspace.clone();
        base.config_path = config_path.clone();
        base.autonomy.level = crate::security::AutonomyLevel::Full;
        let original_latency_budget_ms = base.decision_engine.latency_budget_ms;
        std::fs::write(&config_path, toml::to_string_pretty(&base).unwrap()).unwrap();

        let mut writer = SqliteTelemetryWriter::open(&workspace.join(TELEMETRY_FILE)).unwrap();
        for idx in 0..16 {
            let decision_id = format!("freeze-dec-{idx:02}");
            let outcome = TurnOutcome::new(
                Some(decision_id),
                vec!["file_read".into()],
                if idx < 6 {
                    TurnResultClass::Completed
                } else {
                    TurnResultClass::Failed
                },
                Some(200),
                1_900,
            )
            .unwrap();
            writer.append_fifo(TelemetryRecord::Outcome(outcome), 100).unwrap();
        }

        // Dry-run returns frozen baseline preview without persisting to disk.
        let dry = run_l1_causal_calibration(&base, None, false, ConfigActor::Cli, None)
            .await
            .unwrap();
        assert!(!dry.applied);
        assert!(dry.frozen_baseline_snapshot.is_some());
        assert!(dry.baseline_comparison.is_some());
        assert!(!frozen_l1_baseline_path(&workspace).is_file());

        // First apply persists the frozen pre-mutation baseline snapshot.
        let first = run_l1_causal_calibration(&base, None, true, ConfigActor::Cli, None)
            .await
            .unwrap();
        assert!(first.applied);
        let first_frozen = first
            .frozen_baseline_snapshot
            .clone()
            .expect("first apply must carry frozen baseline");
        assert_eq!(first_frozen.latency_budget_ms, original_latency_budget_ms);
        let first_cmp = first
            .baseline_comparison
            .as_ref()
            .expect("first apply must carry baseline comparison");
        assert_eq!(first_cmp.baseline_snapshot_id, first_frozen.snapshot_id);
        assert!(first_cmp.latency_budget_delta_ms > 0);

        // Reload mutated config and run a second calibration pass: frozen baseline MUST stay immutable.
        let mut mutated: Config = toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        mutated.workspace_dir = workspace.clone();
        mutated.config_path = config_path.clone();
        assert_ne!(mutated.decision_engine.latency_budget_ms, original_latency_budget_ms);

        let second = run_l1_causal_calibration(&mutated, None, false, ConfigActor::Cli, None)
            .await
            .unwrap();
        let second_frozen = second
            .frozen_baseline_snapshot
            .expect("second pass must still reference original frozen baseline");
        assert_eq!(second_frozen.snapshot_id, first_frozen.snapshot_id);
        assert_eq!(second_frozen.config_fingerprint, first_frozen.config_fingerprint);
        assert_eq!(second_frozen.latency_budget_ms, original_latency_budget_ms);
        assert_eq!(
            second_frozen.baseline_completed_rate_lcb,
            first_frozen.baseline_completed_rate_lcb
        );
    }
}
