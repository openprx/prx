// Evolution CLI: all functions in this module print user-facing status/history output.
#![allow(clippy::print_stdout)]

use crate::config::Config;
use crate::self_system::evolution::{
    AsyncJsonlWriter, CircuitBreakerState, EvolutionAnalyzer, EvolutionConfig, EvolutionLayer, EvolutionLog,
    EvolutionMode, EvolutionPipeline, EvolutionResult, EvolutionRetentionConfig, EvolutionRuntimeConfig,
    EvolutionTrigger, JsonlRetentionPolicy, JsonlStoragePaths, MemoryAccessLog, PromptEvolutionEngine,
    new_shared_evolution_config,
};
use crate::{EvolutionCommands, EvolutionLayerArg, EvolutionTcbCommands};
use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::fs;

const DECISION_PROGRESS_THRESHOLD: usize = 800;
const MEMORY_PROGRESS_THRESHOLD: usize = 200;

#[derive(Debug, Serialize)]
struct StatusOutput {
    mode: EvolutionMode,
    data_progress: DataProgress,
    recent_cycles: Vec<CycleSummary>,
    circuit_breaker: CircuitBreakerState,
    layer_freeze: LayerFreezeStatus,
    tcb_sealed: bool,
    tcb_verified: bool,
}

#[derive(Debug, Serialize)]
struct DataProgress {
    decision_logs: usize,
    decision_threshold: usize,
    memory_access_logs: usize,
    memory_threshold: usize,
}

#[derive(Debug, Serialize)]
struct CycleSummary {
    timestamp: String,
    layer: EvolutionLayer,
    change: String,
    result: Option<EvolutionResult>,
}

#[derive(Debug, Serialize)]
struct LayerFreezeStatus {
    memory: bool,
    prompt: bool,
    policy: bool,
}

#[derive(Debug, Serialize)]
struct HistoryOutput {
    items: Vec<EvolutionLog>,
}

#[derive(Debug, Serialize)]
struct DigestOutput {
    date: String,
    digest: serde_json::Value,
}

#[derive(Debug, Serialize)]
struct ConfigOutput {
    source: String,
    exists: bool,
    config: EvolutionConfig,
}

#[derive(Debug, Serialize)]
struct TriggerOutput {
    config_path: String,
    layer: EvolutionLayer,
    report: crate::self_system::evolution::PipelineRunReport,
}

pub async fn handle_command(command: EvolutionCommands, as_json: bool, config: &Config) -> Result<()> {
    match command {
        EvolutionCommands::Status => handle_status(as_json, config).await,
        EvolutionCommands::History { limit } => handle_history(as_json, config, limit).await,
        EvolutionCommands::Digest { date } => handle_digest(as_json, config, date).await,
        EvolutionCommands::Config => handle_config(as_json, config).await,
        EvolutionCommands::Trigger { layer } => handle_trigger(as_json, config, layer).await,
        EvolutionCommands::Calibrate { apply } => handle_calibrate(as_json, config, apply).await,
        EvolutionCommands::Tcb { command } => handle_tcb(as_json, config, command),
    }
}

async fn handle_status(as_json: bool, config: &Config) -> Result<()> {
    let (cfg, _path, _exists) = load_evolution_config(config).await?;
    let storage_root = resolve_storage_root(config, &cfg.runtime)?;

    let (decisions, memory) = if let Ok(writer) = AsyncJsonlWriter::new(
        JsonlStoragePaths::new(storage_root.clone()),
        retention_from_runtime(&cfg.runtime.retention),
        cfg.runtime.batch_size,
    )
    .await
    {
        let writer = Arc::new(writer);
        if let Some(source) = crate::self_system::evolution::LedgerAnalyzerDataSource::from_config(config, writer) {
            let since = Utc::now() - chrono::Duration::days(i64::from(cfg.runtime.retention.cold_days.max(30)));
            let dec = source.read_decisions_since(since).await.unwrap_or_default();
            let mem = source.read_memory_access_since(since).await.unwrap_or_default();
            (dec, mem)
        } else {
            (
                read_all_jsonl::<crate::self_system::evolution::DecisionLog>(&storage_root.join("decisions")).await?,
                read_all_jsonl::<MemoryAccessLog>(&storage_root.join("memory_access")).await?,
            )
        }
    } else {
        (
            read_all_jsonl::<crate::self_system::evolution::DecisionLog>(&storage_root.join("decisions")).await?,
            read_all_jsonl::<MemoryAccessLog>(&storage_root.join("memory_access")).await?,
        )
    };
    let mut evolution = read_all_jsonl::<EvolutionLog>(&storage_root.join("evolution")).await?;

    evolution.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    let recent_cycles = evolution
        .iter()
        .take(3)
        .map(|item| CycleSummary {
            timestamp: item.timestamp.clone(),
            layer: item.layer.clone(),
            change: debug_value(&item.change_type),
            result: item.result.clone(),
        })
        .collect::<Vec<_>>();

    let breaker_state = infer_circuit_state(&evolution, &cfg, Utc::now());
    let frozen = matches!(breaker_state, CircuitBreakerState::Open);
    let (tcb_sealed, tcb_verified) = match crate::self_system::tcb::verify_tcb_seal(&config.workspace_dir, None) {
        Ok(report) => (report.seal_present, report.verified),
        Err(_) => (true, false),
    };

    let payload = StatusOutput {
        mode: cfg.runtime.mode,
        data_progress: DataProgress {
            decision_logs: decisions.len(),
            decision_threshold: DECISION_PROGRESS_THRESHOLD,
            memory_access_logs: memory.len(),
            memory_threshold: MEMORY_PROGRESS_THRESHOLD,
        },
        recent_cycles,
        circuit_breaker: breaker_state,
        layer_freeze: LayerFreezeStatus {
            memory: frozen,
            prompt: frozen,
            policy: frozen,
        },
        tcb_sealed,
        tcb_verified,
    };

    if as_json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("Evolution Status");
    println!("==============");
    println!("Mode          : {:?}", payload.mode);
    println!(
        "DecisionLog   : {}/{}",
        payload.data_progress.decision_logs, payload.data_progress.decision_threshold
    );
    println!(
        "MemoryAccess  : {}/{}",
        payload.data_progress.memory_access_logs, payload.data_progress.memory_threshold
    );
    println!("CircuitBreaker: {:?}", payload.circuit_breaker);
    println!();

    println!("Recent Cycles");
    println!("-------------");
    if payload.recent_cycles.is_empty() {
        println!("(no evolution cycle logs found)");
    } else {
        println!("{:<26} {:<10} {:<12} Result", "Timestamp", "Layer", "Change");
        for row in &payload.recent_cycles {
            let result = row.result.as_ref().map_or_else(|| "unknown".to_string(), debug_value);
            println!(
                "{:<26} {:<10} {:<12} {}",
                row.timestamp,
                debug_value(&row.layer),
                row.change,
                result
            );
        }
    }

    println!();
    println!("Layer Freeze");
    println!("------------");
    println!("memory : {}", bool_flag(payload.layer_freeze.memory));
    println!("prompt : {}", bool_flag(payload.layer_freeze.prompt));
    println!("policy : {}", bool_flag(payload.layer_freeze.policy));
    println!(
        "l4_tcb : {} (verified: {})",
        if payload.tcb_sealed { "sealed" } else { "unsealed" },
        bool_flag(payload.tcb_verified)
    );

    Ok(())
}

async fn history_items(config: &Config, limit: usize) -> Result<Vec<EvolutionLog>> {
    let (cfg, _, _) = load_evolution_config(config).await?;
    let storage_root = resolve_storage_root(config, &cfg.runtime)?;

    let mut items = read_all_jsonl::<EvolutionLog>(&storage_root.join("evolution")).await?;
    items.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    items.truncate(limit.max(1));

    Ok(items)
}

async fn handle_history(as_json: bool, config: &Config, limit: usize) -> Result<()> {
    let items = history_items(config, limit).await?;
    let payload = HistoryOutput { items };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("Evolution History (limit={})", limit.max(1));
    println!("===========================");
    if payload.items.is_empty() {
        println!("(no history records found)");
        return Ok(());
    }

    println!(
        "{:<26} {:<10} {:<10} {:<10} Trigger",
        "Timestamp", "Layer", "Change", "Result"
    );
    for item in &payload.items {
        let result = item.result.as_ref().map_or_else(|| "unknown".to_string(), debug_value);
        println!(
            "{:<26} {:<10} {:<10} {:<10} {}",
            item.timestamp,
            debug_value(&item.layer),
            debug_value(&item.change_type),
            result,
            item.trigger_reason
        );
    }

    Ok(())
}

async fn handle_digest(as_json: bool, config: &Config, date: Option<String>) -> Result<()> {
    let target_date = date
        .as_deref()
        .map(parse_date)
        .transpose()?
        .unwrap_or_else(|| Utc::now().date_naive());

    let (cfg, _, _) = load_evolution_config(config).await?;
    let storage_root = resolve_storage_root(config, &cfg.runtime)?;
    let digest_path = storage_root
        .join("analysis")
        .join("daily")
        .join(format!("{target_date}.json"));

    let raw = fs::read_to_string(&digest_path)
        .await
        .with_context(|| format!("daily digest not found: {}", digest_path.display()))?;
    let digest_json = serde_json::from_str::<serde_json::Value>(&raw)?;

    let payload = DigestOutput {
        date: target_date.to_string(),
        digest: digest_json,
    };

    if as_json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("Daily Digest: {}", payload.date);
    println!("=================");
    println!("{}", serde_json::to_string_pretty(&payload.digest)?);
    Ok(())
}

async fn handle_config(as_json: bool, config: &Config) -> Result<()> {
    let (cfg, path, exists) = load_evolution_config(config).await?;
    let payload = ConfigOutput {
        source: path.display().to_string(),
        exists,
        config: cfg,
    };

    if as_json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("Evolution Config");
    println!("================");
    println!("source: {}", payload.source);
    println!("exists: {}", bool_flag(payload.exists));
    println!();
    println!("{}", toml::to_string_pretty(&payload.config)?);
    Ok(())
}

async fn handle_calibrate(as_json: bool, config: &Config, apply: bool) -> Result<()> {
    let (cfg, _, _) = load_evolution_config(config).await?;
    let storage_root = resolve_storage_root(config, &cfg.runtime)?;
    let writer = AsyncJsonlWriter::new(
        JsonlStoragePaths::new(storage_root),
        retention_from_runtime(&cfg.runtime.retention),
        cfg.runtime.batch_size,
    )
    .await
    .ok()
    .map(Arc::new);

    let outcome = crate::self_system::evolution::run_l1_causal_calibration(
        config,
        None,
        apply,
        crate::config::manage::ConfigActor::Cli,
        writer.as_ref(),
    )
    .await?;

    let autonomy_level = serde_json::to_value(config.autonomy.level)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "supervised".to_string());

    if as_json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
        if outcome.gate_denied {
            return Err(calibration_gate_error(&autonomy_level, outcome.gate_reason.as_deref()));
        }
        return Ok(());
    }

    println!("L1 Causal Threshold LCB Calibration");
    println!("===================================");
    println!("samples            : {}", outcome.causal.sample_count);
    println!(
        "completion_rate    : {:.3} (LCB {:.3})",
        outcome.causal.completed_rate_mean, outcome.causal.completed_rate_lcb
    );
    println!("p90_duration_ms    : {}", outcome.causal.p90_duration_ms);
    println!(
        "latency_budget_ms  : {} -> {}",
        outcome.causal.current_latency_budget_ms, outcome.causal.recommended_latency_budget_ms
    );
    println!(
        "timeout_ms         : {} -> {}",
        outcome.causal.current_timeout_ms, outcome.causal.recommended_timeout_ms
    );
    println!(
        "token_ratio_limit  : {:.3} -> {:.3}",
        outcome.causal.current_token_ratio_limit, outcome.causal.recommended_token_ratio_limit
    );
    println!(
        "candidates         : {} -> {} (max {} -> {})",
        outcome.causal.current_candidates,
        outcome.causal.recommended_candidates,
        outcome.causal.current_max_candidates,
        outcome.causal.recommended_max_candidates
    );
    println!(
        "changed_keys       : {}",
        if outcome.causal.changed_keys.is_empty() {
            "(none)".to_string()
        } else {
            outcome.causal.changed_keys.join(", ")
        }
    );
    println!("router_updated     : {}", bool_flag(outcome.router_weights_updated));
    println!("applied            : {}", bool_flag(outcome.applied));
    for item in &outcome.causal.rationale {
        println!("rationale          : {item}");
    }
    #[cfg(feature = "llm-router")]
    if let Some(weights) = &outcome.router_weights {
        println!();
        println!("Router Online Bandit Weights (updates={})", weights.total_updates);
        println!("-----------------------------------------");
        for (intent, arm) in &weights.arms {
            println!(
                "{:<14} alpha={:.3} beta={:.3} gamma={:.3} delta={:.3} epsilon={:.3} samples={} ema_r={:.3}",
                intent, arm.alpha, arm.beta, arm.gamma, arm.delta, arm.epsilon, arm.samples, arm.ema_reward
            );
        }
    }
    if outcome.gate_denied {
        return Err(calibration_gate_error(&autonomy_level, outcome.gate_reason.as_deref()));
    }
    Ok(())
}

async fn handle_trigger(as_json: bool, config: &Config, layer: Option<EvolutionLayerArg>) -> Result<()> {
    crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())?
        .run(handle_trigger_owned(as_json, config, layer))
        .await
}

async fn handle_trigger_owned(as_json: bool, config: &Config, layer: Option<EvolutionLayerArg>) -> Result<()> {
    let selected_layer = map_layer(layer)?;
    let lifecycle = crate::skills::lifecycle_runtime::open_service(&config.workspace_dir, &config.skills_lifecycle)?
        .context("evolution proposes through the skills lifecycle; enable [skills_lifecycle] to run it")?;
    let (cfg, cfg_path, _exists) = load_evolution_config(config).await?;
    let shared = new_shared_evolution_config(cfg.clone());

    let storage_root = resolve_storage_root(config, &cfg.runtime)?;
    let writer = Arc::new(
        AsyncJsonlWriter::new(
            JsonlStoragePaths::new(storage_root.clone()),
            retention_from_runtime(&cfg.runtime.retention),
            cfg.runtime.batch_size,
        )
        .await?,
    );

    let mut analyzer_inner = EvolutionAnalyzer::new(writer.clone(), storage_root.join("analysis"));
    if let Some(source) = crate::self_system::evolution::LedgerAnalyzerDataSource::from_config(config, writer.clone()) {
        analyzer_inner = analyzer_inner.with_data_source(source);
    }
    let analyzer = Arc::new(analyzer_inner);
    let writer_for_engine = writer.clone();

    // FIX-P0-40: the manual `prx evolution trigger` path is a production entry
    // point that drives the same engines (config/strategy/prompt writes +
    // `append_evolution`) as the daemon scheduler. It MUST pass every commit
    // through the same `SideEffectGate`; otherwise a manual trigger fully bypasses
    // the autonomy gate the daemon enforces. Build the runtime security policy from
    // config exactly like `daemon::build_evolution_scheduler` (honouring
    // `security.audit`, FIX-P1-31) and install it on the pipeline so the engine is
    // never reached on a deny decision.
    let security_policy = crate::runtime::bootstrap::build_security_policy(config);
    let judge: Arc<dyn crate::self_system::evolution::judge::JudgeScoringModel> =
        match crate::runtime::evolution_model::EvolutionModel::from_config(
            config,
            crate::runtime::evolution_model::EvolutionPurpose::Judge,
        ) {
            Ok(model) => Arc::new(crate::self_system::evolution::judge::ManagedJudge(model)),
            Err(_) => Arc::new(crate::self_system::evolution::judge::MockJudgeModel),
        };
    let pipeline = EvolutionPipeline::with_judge_model(shared.clone(), analyzer, writer, &config.workspace_dir, judge)
        .with_security_policy(security_policy)
        .with_judge_timeout(std::time::Duration::from_secs(
            config.self_system.evolution_judge_timeout_secs,
        ));

    let report = match selected_layer {
        EvolutionLayer::Prompt => {
            let mut engine = PromptEvolutionEngine::new(shared, &config.workspace_dir, Some(writer_for_engine.clone()))
                .with_debug_raw(config.self_system.evolution_debug_raw)
                .with_lifecycle(Some(lifecycle));
            if let Ok(model) = crate::runtime::evolution_model::EvolutionModel::from_config(
                config,
                crate::runtime::evolution_model::EvolutionPurpose::Proposer,
            ) {
                engine = engine.with_proposer(model);
            }
            #[cfg(test)]
            {
                engine = engine.with_proposer(crate::self_system::evolution::prompt_evolution::test_proposer());
            }
            pipeline
                .run_for_layer(
                    EvolutionTrigger::Manual,
                    EvolutionLayer::Prompt,
                    &mut engine,
                    Utc::now(),
                )
                .await?
        }
        other => anyhow::bail!("manual trigger only supports L2, got: {other:?}"),
    };

    // FIX-P0-40: the side-effect gate may have denied this commit (e.g. Supervised
    // autonomy gating a medium/high-risk op with no runtime grant). The
    // one-shot CLI has no interactive approval manager to issue a grant, so the
    // only correct behaviour is to surface the denial clearly and exit non-zero —
    // never silently report a "completed" trigger that actually applied nothing.
    let gate_denied = report.gate_denied;
    let tcb_detail = report
        .gate_rejections
        .iter()
        .find(|rejection| rejection.reason == "l4_tcb_integrity_violation")
        .map(|rejection| rejection.details.clone());
    let gate_detail = report
        .gate_rejections
        .iter()
        .find(|rejection| rejection.reason == "side_effect_gate_denied")
        .map(|rejection| rejection.details.clone());
    // Render the configured autonomy level as its config-file string (lowercase
    // serde) so the remediation hint matches what the user would type in config.
    let autonomy_level = serde_json::to_value(config.autonomy.level)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "supervised".to_string());

    let payload = TriggerOutput {
        config_path: cfg_path.display().to_string(),
        layer: selected_layer,
        report,
    };

    if as_json {
        // Emit the full report first so programmatic callers can read
        // `gate_denied`/`gate_rejections`, then signal failure via a non-zero exit.
        println!("{}", serde_json::to_string_pretty(&payload)?);
        if gate_denied {
            if let Some(detail) = tcb_detail.as_deref() {
                return Err(tcb_denied_error(detail));
            }
            return Err(gate_denied_error(&autonomy_level));
        }
        return Ok(());
    }

    println!("Manual Evolution Trigger");
    println!("========================");
    println!("config : {}", payload.config_path);
    println!("layer  : {}", debug_value(&payload.layer));
    println!("id     : {}", payload.report.experiment_id);
    println!("shadow : {}", bool_flag(payload.report.shadow_mode));
    println!("commit : {:?}", payload.report.commit);
    if !payload.report.errors.is_empty() {
        println!("errors : {}", payload.report.errors.join(" | "));
    }

    if gate_denied {
        println!();
        if let Some(detail) = tcb_detail.as_deref() {
            println!("status : BLOCKED by L4 TCB immutable kernel seal");
            println!("reason : {detail}");
            println!("note   : no change was applied — self-modification failed closed before touching disk.");
            println!("how to resolve:");
            println!("         - Run `prx evolution tcb verify` to inspect tampered or unsealed entries.");
            println!("         - Restore unauthorized modifications, or re-seal an intentional operator");
            println!("           upgrade with `prx evolution tcb freeze --rotate`.");
            return Err(tcb_denied_error(detail));
        }
        println!("status : BLOCKED by autonomy side-effect gate");
        if let Some(detail) = &gate_detail {
            println!("reason : {detail}");
        }
        println!("note   : no change was applied — the evolution engine never ran and nothing was written to disk.");
        println!("         Current autonomy level is `{autonomy_level}`, which gates self-modifications.");
        println!("how to allow:");
        println!("         - Raise the autonomy level to `full` in config ([autonomy] level = \"full\"),");
        println!("           then re-run `prx evolution trigger`.");
        println!("         - The daemon scheduler applies the same gate; this denial is by design (fail-closed).");
        return Err(gate_denied_error(&autonomy_level));
    }

    Ok(())
}

/// FIX-P0-40: build the error returned when the side-effect gate denied a manual
/// evolution trigger. Surfacing an `Err` from the command handler gives the
/// process a non-zero exit code so scripts and callers can detect that no
/// self-modification was applied, instead of treating a denied trigger as success.
fn gate_denied_error(autonomy_level: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "evolution trigger blocked by autonomy side-effect gate (autonomy level `{autonomy_level}`); \
         no change was applied. Raise autonomy to `full` ([autonomy] level = \"full\") to allow \
         manual evolution."
    )
}

fn tcb_denied_error(reason: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "evolution blocked by L4 TCB immutable kernel seal ({reason}); no change was applied. \
         Inspect mismatches with `prx evolution tcb verify` or re-seal an intentional operator \
         upgrade with `prx evolution tcb freeze --rotate`."
    )
}

fn calibration_gate_error(autonomy_level: &str, gate_reason: Option<&str>) -> anyhow::Error {
    if let Some(reason) = gate_reason
        && reason.contains("l4_tcb_integrity_violation")
    {
        return tcb_denied_error(reason);
    }
    anyhow::anyhow!(
        "L1 calibration blocked by autonomy side-effect gate (autonomy level `{autonomy_level}`); \
         no change was applied. Raise autonomy to `full` ([autonomy] level = \"full\") to allow \
         `prx evolution calibrate --apply`."
    )
}

#[derive(Debug, thiserror::Error)]
#[error("evolution layer {0} was removed; evolution proposes prompts through the skills lifecycle (L2)")]
struct RemovedEvolutionLayer(&'static str);

fn map_layer(layer: Option<EvolutionLayerArg>) -> Result<EvolutionLayer> {
    match layer {
        Some(EvolutionLayerArg::L1) => Err(RemovedEvolutionLayer("L1").into()),
        Some(EvolutionLayerArg::L3) => Err(RemovedEvolutionLayer("L3").into()),
        Some(EvolutionLayerArg::L2) | None => Ok(EvolutionLayer::Prompt),
    }
}

const fn retention_from_runtime(retention: &EvolutionRetentionConfig) -> JsonlRetentionPolicy {
    JsonlRetentionPolicy {
        hot_days: retention.hot_days,
        warm_days: retention.warm_days,
        cold_days: retention.cold_days,
    }
}

async fn load_evolution_config(config: &Config) -> Result<(EvolutionConfig, PathBuf, bool)> {
    let path = discover_evolution_config_path(config);
    let exists = fs::metadata(&path).await.is_ok();
    if exists {
        let cfg = EvolutionConfig::load_from_path(&path).await?;
        Ok((cfg, path, true))
    } else {
        Ok((EvolutionConfig::default(), path, false))
    }
}

fn discover_evolution_config_path(config: &Config) -> PathBuf {
    if let Some(raw) = config.self_system.evolution_config_path.as_deref() {
        let p = PathBuf::from(raw);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }

    let candidates = [
        config.workspace_dir.join("evolution_config.toml"),
        PathBuf::from("evolution_config.toml"),
        PathBuf::from("config/evolution_config.toml"),
    ];

    for path in &candidates {
        if path.exists() {
            return path.clone();
        }
    }

    candidates[0].clone()
}

fn resolve_storage_root(config: &Config, runtime: &EvolutionRuntimeConfig) -> anyhow::Result<PathBuf> {
    let root = runtime.resolve_storage_root(&config.workspace_dir);
    let self_dir = config.workspace_dir.join("self");
    if root.starts_with(&self_dir) {
        crate::util::create_private_dir_all(&self_dir)?;
    }
    Ok(root)
}

fn infer_circuit_state(
    evolution_logs: &[EvolutionLog],
    cfg: &EvolutionConfig,
    now: DateTime<Utc>,
) -> CircuitBreakerState {
    let threshold = cfg.rollback.circuit_breaker_threshold.max(1) as usize;
    let cooldown_secs = cfg.rollback.cooldown_after_rollback_hours.max(1) * 3600;

    // A deferred cycle wrote nothing and says nothing about regression
    // (D-046); it neither counts nor ends a failure streak.
    let failures = evolution_logs
        .iter()
        .filter(|item| item.result != Some(EvolutionResult::Deferred))
        .take_while(|item| {
            matches!(
                item.result,
                Some(EvolutionResult::Regressed | EvolutionResult::Rejected)
            )
        })
        .take(threshold)
        .collect::<Vec<_>>();

    if failures.len() < threshold {
        return CircuitBreakerState::Closed;
    }

    let opened_at = failures
        .last()
        .and_then(|item| parse_ts(&item.timestamp))
        .unwrap_or(now);

    if now.signed_duration_since(opened_at).num_seconds() < cooldown_secs as i64 {
        CircuitBreakerState::Open
    } else {
        CircuitBreakerState::HalfOpen
    }
}

fn parse_ts(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|item| item.with_timezone(&Utc))
}

fn parse_date(raw: &str) -> Result<NaiveDate> {
    Ok(NaiveDate::parse_from_str(raw, "%Y-%m-%d")?)
}

async fn read_all_jsonl<T>(base: &Path) -> Result<Vec<T>>
where
    T: serde::de::DeserializeOwned,
{
    let mut out = Vec::new();
    for tier in ["hot", "warm", "cold"] {
        let dir = base.join(tier);
        if fs::metadata(&dir).await.is_err() {
            continue;
        }

        let mut rd = fs::read_dir(&dir).await?;
        while let Some(entry) = rd.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|v| v.to_str()) != Some("jsonl") {
                continue;
            }

            let raw = fs::read_to_string(path).await?;
            for line in raw.lines().filter(|line| !line.trim().is_empty()) {
                if let Ok(parsed) = serde_json::from_str::<T>(line) {
                    out.push(parsed);
                }
            }
        }
    }
    Ok(out)
}

const fn bool_flag(v: bool) -> &'static str {
    if v { "yes" } else { "no" }
}

fn handle_tcb(as_json: bool, config: &Config, command: EvolutionTcbCommands) -> Result<()> {
    use crate::self_system::tcb::{
        TCB_IMMUTABLE_SOURCE_PREFIXES, TCB_PROTECTED_WORKSPACE_PATHS, freeze_tcb, verify_tcb_seal,
    };

    match command {
        EvolutionTcbCommands::Status => {
            let report = verify_tcb_seal(&config.workspace_dir, None)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "report": report,
                        "immutable_source_prefixes": TCB_IMMUTABLE_SOURCE_PREFIXES,
                        "protected_workspace_paths": TCB_PROTECTED_WORKSPACE_PATHS,
                    }))?
                );
            } else {
                println!("L4 TCB Kernel Seal Status");
                println!("=========================");
                println!("seal_path       : {}", report.seal_path);
                println!("seal_present    : {}", bool_flag(report.seal_present));
                println!("verified        : {}", bool_flag(report.verified));
                println!("binary_matched  : {}", bool_flag(report.binary_matched));
                println!("checked_entries : {}", report.checked_entries);
                println!("actual_digest   : {}", report.aggregate_digest_actual);
                if let Some(exp) = &report.aggregate_digest_expected {
                    println!("expected_digest : {exp}");
                }
                if !report.mismatched_entries.is_empty() {
                    println!("mismatches      : {}", report.mismatched_entries.join(", "));
                }
            }
        }
        EvolutionTcbCommands::Freeze { rotate, source_root } => {
            let root_buf = source_root.map(PathBuf::from);
            let seal = freeze_tcb(&config.workspace_dir, root_buf.as_deref(), "operator-cli", rotate)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&seal)?);
            } else {
                println!(
                    "Frozen L4 TCB seal ({} entries, digest {}) at {}.",
                    seal.entries.len(),
                    seal.aggregate_digest,
                    crate::self_system::tcb::tcb_seal_path(&config.workspace_dir).display()
                );
            }
        }
        EvolutionTcbCommands::Verify {
            require_seal,
            source_root,
        } => {
            let root_buf = source_root.map(PathBuf::from);
            let report = verify_tcb_seal(&config.workspace_dir, root_buf.as_deref())?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "L4 TCB verification: seal_present={}, verified={}, checked_entries={}, digest={}",
                    bool_flag(report.seal_present),
                    bool_flag(report.verified),
                    report.checked_entries,
                    report.aggregate_digest_actual
                );
            }
            if require_seal && !report.seal_present {
                anyhow::bail!(
                    "L4 TCB freeze seal is required (`--require-seal`) but missing at {}",
                    report.seal_path
                );
            }
            if !report.verified {
                anyhow::bail!(
                    "L4 TCB kernel verification failed: mismatched entries [{}]",
                    report.mismatched_entries.join(", ")
                );
            }
        }
    }
    Ok(())
}

fn debug_value<T: Debug>(v: &T) -> String {
    format!("{v:?}").to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn private_state_dir_evolution_root_under_group_umask() {
        const TEST: &str = "evolution_cli::tests::private_state_dir_evolution_root_under_group_umask";
        if crate::util::test_helpers::run_in_isolated_process(TEST, "PRX_TEST_PRIVATE_SELF_CHILD") {
            return;
        }
        use std::os::unix::fs::PermissionsExt as _;
        rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o002));
        let temp = tempfile::tempdir().expect("test: temp root");
        let mut config = crate::config::Config::default();
        config.workspace_dir = temp.path().join("fresh-workspace");
        let mut runtime = EvolutionRuntimeConfig::default();
        let root = resolve_storage_root(&config, &runtime).expect("test: default evolution root");
        assert!(
            root.starts_with(config.workspace_dir.join("self")),
            "default evolution root must be under self"
        );
        for (path, mode) in [
            (config.workspace_dir.join("self"), 0o700),
            (config.workspace_dir.clone(), 0o775),
        ] {
            assert_eq!(
                std::fs::metadata(&path)
                    .expect("test: root metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                mode,
                "creation mode for {}",
                path.display()
            );
        }
        crate::security::runtime_key::DecisionKey::load_or_create(&config.workspace_dir)
            .expect("test: decision key loads after evolution root creation");
        config.workspace_dir = temp.path().join("outside-workspace");
        for outside in [
            "external-storage".to_owned(),
            temp.path().join("absolute-storage").display().to_string(),
        ] {
            runtime.storage_dir = outside;
            resolve_storage_root(&config, &runtime).expect("test: external evolution root");
            assert!(
                !config.workspace_dir.join("self").exists(),
                "external storage must leave self uncreated"
            );
        }
    }

    use super::*;
    use crate::self_system::evolution::DecisionLog;
    use crate::self_system::evolution::record::{
        Actor, AnnotationSource, DecisionType, MemoryAction, Outcome, TaskType,
    };
    use chrono::Duration as ChronoDuration;
    use tempfile::TempDir;

    /// Build a minimal `Config` whose workspace points into `tmp`, with autonomy
    /// explicitly set to `Supervised`, under which medium/high-risk side effects
    /// require a runtime grant — exactly the policy that must DENY a manual
    /// evolution trigger (the one-shot CLI has no approval manager to issue one).
    fn supervised_config(tmp: &TempDir) -> Config {
        let mut config = Config {
            workspace_dir: tmp.path().join("workspace"),
            config_path: tmp.path().join("config.toml"),
            ..Config::default()
        };
        config.skills_lifecycle.enabled = true;
        config.skills_lifecycle.owner_scope = Some("owner:ws:cli:prx_user".into());
        config.autonomy.level = crate::security::AutonomyLevel::Supervised;
        std::fs::create_dir_all(&config.workspace_dir).expect("test: create workspace dir");
        let _service =
            crate::skills::lifecycle::test_support::managed_prompt_fixture(&config.workspace_dir, &[("a", true)]);
        std::fs::write(
            config.workspace_dir.join("evolution_config.toml"),
            "[prompt]\nmutable_files = [\"skills/a/SKILL.md\"]\n",
        )
        .unwrap();
        config
    }

    /// Seed decision + memory-access logs into the same storage root the manual
    /// trigger resolves, so the analyzer deterministically produces a candidate
    /// and the pipeline actually reaches the side-effect gate.
    async fn seed_candidate_inputs(storage_root: &Path, now: DateTime<Utc>) {
        let writer = Arc::new(
            AsyncJsonlWriter::new(
                JsonlStoragePaths::new(storage_root.to_path_buf()),
                JsonlRetentionPolicy::default(),
                1,
            )
            .await
            .expect("test: build writer"),
        );
        for offset in 0..3 {
            let ts = (now - ChronoDuration::days(offset)).to_rfc3339();
            writer
                .append_decision(&DecisionLog {
                    timestamp: ts.clone(),
                    experiment_id: "exp-seed".to_string(),
                    trace_id: "trace-seed".to_string(),
                    decision_type: DecisionType::ToolSelection,
                    task_type: TaskType::ToolCall,
                    risk_level: 1,
                    actor: Actor::Agent,
                    input_context: "ctx".to_string(),
                    action_taken: "act".to_string(),
                    outcome: Outcome::Failure,
                    tokens_used: 1,
                    latency_ms: 1,
                    user_correction: Some("please do X instead".to_string()),
                    config_snapshot_hash: "cfg".to_string(),
                })
                .await
                .expect("test: append decision");
            writer
                .append_memory_access(&MemoryAccessLog {
                    timestamp: ts,
                    experiment_id: "exp-seed".to_string(),
                    trace_id: "trace-seed".to_string(),
                    action: MemoryAction::Read,
                    memory_id: "m1".to_string(),
                    task_context: "ctx".to_string(),
                    task_type: TaskType::ToolCall,
                    actor: Actor::Agent,
                    was_useful: Some(false),
                    useful_annotation_source: Some(AnnotationSource::AutoEvaluator),
                    annotation_confidence: Some(0.8),
                    tokens_consumed: 1,
                })
                .await
                .expect("test: append memory access");
        }
        writer.flush().await.expect("test: flush writer");
    }

    /// Count evolution JSONL lines written under `storage_root/evolution/*`.
    /// FIX-P0-40: a denied manual trigger must leave this at zero.
    async fn evolution_log_lines(storage_root: &Path) -> usize {
        let evo_root = storage_root.join("evolution");
        let mut lines = 0usize;
        for tier in ["hot", "warm", "cold"] {
            let tier_dir = evo_root.join(tier);
            if let Ok(mut rd) = fs::read_dir(&tier_dir).await {
                while let Ok(Some(entry)) = rd.next_entry().await {
                    if entry.path().extension().and_then(|v| v.to_str()) == Some("jsonl") {
                        let raw = fs::read_to_string(entry.path()).await.unwrap_or_default();
                        lines += raw.lines().filter(|line| !line.trim().is_empty()).count();
                    }
                }
            }
        }
        lines
    }

    /// FIX-P0-40 (manual path, hard acceptance): `prx evolution trigger` under the
    /// explicit Supervised autonomy must be DENIED by the side-effect gate, return a
    /// non-zero (Err) result, and never append an evolution log to disk. This
    /// proves the manual entry point is gated identically to the daemon scheduler
    /// and cannot bypass the autonomy gate.
    #[tokio::test]
    async fn manual_trigger_supervised_is_denied_and_writes_nothing() {
        let tmp = TempDir::new().expect("test: tempdir");
        let config = supervised_config(&tmp);

        // The manual trigger resolves storage as workspace_dir/<runtime.storage_dir>
        // (default "self/evolution"). Seed inputs there so a candidate is produced.
        let storage_root = config.workspace_dir.join("self/evolution");
        let now = Utc::now();
        seed_candidate_inputs(&storage_root, now).await;

        // Pre-compute digests so the three-day trend yields a candidate.
        let writer = Arc::new(
            AsyncJsonlWriter::new(
                JsonlStoragePaths::new(storage_root.clone()),
                JsonlRetentionPolicy::default(),
                1,
            )
            .await
            .expect("test: writer"),
        );
        let analyzer = EvolutionAnalyzer::new(writer, storage_root.join("analysis"));
        for offset in (0..3).rev() {
            let _ = analyzer.generate_daily_digest(now - ChronoDuration::days(offset)).await;
        }

        // Sanity: the fixture explicitly selects the gating policy under test.
        assert_eq!(
            config.autonomy.level,
            crate::security::AutonomyLevel::Supervised,
            "test fixture must select Supervised autonomy"
        );

        let result = handle_trigger(false, &config, Some(EvolutionLayerArg::L2)).await;

        // The manual trigger must fail (non-zero exit) because the gate denied it.
        let err = result.expect_err("supervised manual trigger must be denied by the side-effect gate");
        let msg = err.to_string();
        assert!(
            msg.contains("side-effect gate") || msg.contains("blocked"),
            "deny error must explain the gate blocked the trigger: {msg}"
        );

        let lifecycle = crate::skills::lifecycle_runtime::open_service(&config.workspace_dir, &config.skills_lifecycle)
            .unwrap()
            .unwrap();
        assert_eq!(lifecycle.list_proposals(None).unwrap().len(), 0);

        // Fail-closed: no evolution log line may have been written.
        assert_eq!(
            evolution_log_lines(&storage_root).await,
            0,
            "a denied manual trigger must not append any evolution log line"
        );
    }

    /// FIX-P0-40: with the gate disabled (autonomy `Full`), the same manual
    /// trigger is allowed to proceed (it returns Ok), proving the deny in the test
    /// above is caused by the gate and not by a setup error that fails every path.
    #[tokio::test]
    async fn manual_trigger_full_autonomy_is_allowed() {
        let tmp = TempDir::new().expect("test: tempdir");
        let mut config = supervised_config(&tmp);
        config.autonomy.level = crate::security::AutonomyLevel::Full;

        let storage_root = config.workspace_dir.join("self/evolution");
        let now = Utc::now();
        seed_candidate_inputs(&storage_root, now).await;

        let result = handle_trigger(false, &config, Some(EvolutionLayerArg::L2)).await;

        // Full autonomy does not gate medium-risk commits, so the trigger runs to
        // completion (Ok) regardless of whether a candidate was ultimately applied.
        assert!(
            result.is_ok(),
            "Full autonomy must not be blocked by the side-effect gate: {:?}",
            result.err()
        );
    }
    #[tokio::test]
    async fn manual_trigger_refuses_without_the_skills_lifecycle() {
        let tmp = TempDir::new().unwrap();
        let mut config = supervised_config(&tmp);
        config.skills_lifecycle.enabled = false;
        let error = handle_trigger(false, &config, None).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("evolution proposes through the skills lifecycle; enable [skills_lifecycle] to run it")
        );
        assert_eq!(
            evolution_log_lines(&config.workspace_dir.join("self/evolution")).await,
            0
        );
    }

    #[tokio::test]
    async fn trigger_layer_l1_and_l3_are_refused_as_removed() {
        let tmp = TempDir::new().unwrap();
        let mut config = supervised_config(&tmp);
        config.autonomy.level = crate::security::AutonomyLevel::Full;
        for (layer, name) in [(EvolutionLayerArg::L1, "L1"), (EvolutionLayerArg::L3, "L3")] {
            let error = handle_trigger(false, &config, Some(layer)).await.unwrap_err();
            assert!(error.downcast_ref::<RemovedEvolutionLayer>().is_some());
            assert!(error.to_string().contains(&format!("{name} was removed")));
        }
        assert_eq!(map_layer(None).unwrap(), EvolutionLayer::Prompt);
    }

    #[tokio::test]
    async fn history_lists_legacy_memory_and_policy_layer_rows() {
        let tmp = TempDir::new().unwrap();
        let config = supervised_config(&tmp);
        let folder = config.workspace_dir.join("self/evolution/evolution/hot");
        std::fs::create_dir_all(&folder).unwrap();
        let mut raw = String::new();
        for layer in ["memory", "policy"] {
            raw.push_str(&serde_json::json!({"experiment_id": layer, "timestamp": Utc::now().to_rfc3339(), "layer": layer,
                "change_type": "update", "before_value": "a", "after_value": "b", "trigger_reason": "legacy",
                "data_basis": {"sample_count": 1, "time_range_days": 1, "key_metrics": {}, "patterns_found": []}, "result": null}).to_string());
            raw.push('\n');
        }
        std::fs::write(folder.join("legacy.jsonl"), raw).unwrap();
        let rows = history_items(&config, 10).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row.layer == EvolutionLayer::Memory));
        assert!(rows.iter().any(|row| row.layer == EvolutionLayer::Policy));
        handle_history(true, &config, 10).await.unwrap();
    }
}
