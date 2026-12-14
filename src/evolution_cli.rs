// Evolution CLI: all functions in this module print user-facing status/history output.
#![allow(clippy::print_stdout)]

use crate::config::Config;
use crate::self_system::evolution::{
    AsyncJsonlWriter, CircuitBreakerState, EvolutionAnalyzer, EvolutionConfig, EvolutionLayer, EvolutionLog,
    EvolutionMode, EvolutionPipeline, EvolutionResult, EvolutionRetentionConfig, EvolutionRuntimeConfig,
    EvolutionTrigger, JsonlRetentionPolicy, JsonlStoragePaths, MemoryAccessLog, PromptEvolutionEngine,
    new_shared_evolution_config,
};
use crate::{
    EvolutionCommands, EvolutionLayerArg, EvolutionLessonCommands, EvolutionNegativeCommands, LessonSourceArg,
    NegativeDomainArg, NegativeOutcomeKindArg,
};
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
        EvolutionCommands::ProposeCode {
            title,
            hypothesis,
            targets,
            evidence,
            repo_root,
            patch_file,
        } => {
            let patch_override = patch_file
                .map(|path| {
                    std::fs::read_to_string(&path).with_context(|| format!("failed reading --patch-file `{path}`"))
                })
                .transpose()?;
            let request = crate::self_system::evolution::CodeProposalRequest {
                title,
                hypothesis,
                target_files: targets,
                evidence,
                repo_root: repo_root.map_or_else(|| PathBuf::from("."), PathBuf::from),
                patch_override,
            };
            handle_propose_code(as_json, config, &request).await
        }
        EvolutionCommands::Proposals { limit } => handle_proposals(as_json, config, limit),
        EvolutionCommands::ShowProposal { proposal_id } => handle_show_proposal(as_json, config, &proposal_id),
        EvolutionCommands::Lessons { command } => handle_lessons(as_json, config, command),
        EvolutionCommands::Negatives { command } => handle_negatives(as_json, config, command),
        EvolutionCommands::Replay {
            transcript,
            candidate_transcript,
            candidate_label,
            candidate_prompt_file,
            use_model,
            record_negative,
        } => {
            handle_replay(
                as_json,
                config,
                &transcript,
                candidate_transcript.as_deref(),
                candidate_label,
                candidate_prompt_file.as_deref(),
                use_model,
                record_negative,
            )
            .await
        }
        EvolutionCommands::Replays { limit } => handle_replays(as_json, config, limit),
        EvolutionCommands::S8Loop {
            repo,
            title,
            goal,
            verify_cmd,
            max_rounds,
            diff_files,
            use_model,
        } => {
            let mut candidate_diffs = Vec::with_capacity(diff_files.len());
            for path in &diff_files {
                let raw =
                    std::fs::read_to_string(path).with_context(|| format!("failed reading --diff-file `{path}`"))?;
                candidate_diffs.push(raw);
            }
            let request = crate::self_system::evolution::S8SandboxLoopRequest {
                repo_root: PathBuf::from(repo),
                title,
                goal,
                verify_cmd,
                max_rounds,
                candidate_diffs,
                use_model,
                ..Default::default()
            };
            handle_s8_loop(as_json, config, &request).await
        }
        EvolutionCommands::Distill {
            task,
            failure,
            resolution,
            domain,
            tags,
        } => {
            let request = crate::self_system::evolution::DistillOutcomeRequest {
                task_summary: task,
                failure_trace: failure,
                resolution_summary: resolution,
                domain,
                tags,
                failure_occurrences: 1,
                pre_redacted: false,
            };
            handle_distill(as_json, config, &request)
        }
        EvolutionCommands::BenchmarkGate { suite, baseline_report } => {
            handle_benchmark_gate(as_json, config, &suite, baseline_report.as_deref())
        }
        EvolutionCommands::AutopilotTick {
            repo,
            suite,
            baseline_report,
            max_rounds,
            use_model,
            auto_rollback_strategy,
        } => {
            let request = crate::self_system::evolution::AutopilotTickRequest {
                repo_root: repo.map(PathBuf::from),
                suite_path: suite.map(PathBuf::from),
                baseline_report_path: baseline_report.map(PathBuf::from),
                max_s8_rounds: max_rounds,
                use_model,
                recurring_failure_threshold: 2,
                auto_rollback_strategy_on_regression: auto_rollback_strategy,
            };
            handle_autopilot_tick(as_json, config, &request).await
        }
        EvolutionCommands::StrategyStatus => handle_strategy_status(as_json, config),
        EvolutionCommands::StrategyActivate { version_id } => handle_strategy_activate(as_json, config, &version_id),
        EvolutionCommands::StrategyRollback { reason, run_id } => {
            handle_strategy_rollback(as_json, config, &reason, run_id.as_deref())
        }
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

fn calibration_gate_error(autonomy_level: &str, _gate_reason: Option<&str>) -> anyhow::Error {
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

async fn handle_propose_code(
    as_json: bool,
    config: &Config,
    request: &crate::self_system::evolution::CodeProposalRequest,
) -> Result<()> {
    let record = crate::self_system::evolution::create_code_proposal(config, request).await?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&record)?);
        return Ok(());
    }
    println!("S8 Controlled Source-Code Proposal Staged");
    println!("=========================================");
    println!("proposal_id : {}", record.proposal_id);
    println!(
        "status      : {} (human review & merge required)",
        record.status.as_str()
    );
    println!("title       : {}", record.title);
    println!("touched     : {}", record.touched_files.join(", "));
    println!("patch_sha   : {}", record.patch_sha256);
    println!("patch_path  : {}", record.patch_path);
    println!("pr_draft    : {}", record.pr_draft_path);
    println!(
        "verified    : dry_run_clean={}, live_repo_untouched={}",
        record.verification.dry_run_applies_cleanly, record.verification.live_repo_untouched
    );
    Ok(())
}

fn handle_proposals(as_json: bool, config: &Config, limit: usize) -> Result<()> {
    let records = crate::self_system::evolution::list_code_proposals(&config.workspace_dir, limit)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&records)?);
        return Ok(());
    }
    if records.is_empty() {
        println!("No S8 source-code proposals staged.");
        return Ok(());
    }
    println!("S8 Controlled Source-Code Proposals ({})", records.len());
    println!("=========================================");
    for rec in &records {
        println!(
            "- {} | {} | {} | files={} | sha={}",
            rec.proposal_id,
            rec.status.as_str(),
            rec.title,
            rec.touched_files.join(","),
            rec.patch_sha256.chars().take(12).collect::<String>()
        );
    }
    Ok(())
}

fn handle_show_proposal(as_json: bool, config: &Config, proposal_id: &str) -> Result<()> {
    let (record, patch) = crate::self_system::evolution::read_code_proposal(&config.workspace_dir, proposal_id)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "proposal": record,
                "patch": patch,
            }))?
        );
        return Ok(());
    }
    println!("Proposal : {} ({})", record.proposal_id, record.status.as_str());
    println!("Title    : {}", record.title);
    println!("Hypothesis: {}", record.hypothesis);
    println!("Touched  : {}", record.touched_files.join(", "));
    println!("PR Draft : {}", record.pr_draft_path);
    println!("--- candidate.patch ---\n{patch}");
    Ok(())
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

fn debug_value<T: Debug>(v: &T) -> String {
    format!("{v:?}").to_ascii_lowercase()
}

const fn map_lesson_source(arg: LessonSourceArg) -> crate::self_system::evolution::LessonSource {
    match arg {
        LessonSourceArg::Episode => crate::self_system::evolution::LessonSource::Episode,
        LessonSourceArg::Correction => crate::self_system::evolution::LessonSource::UserCorrection,
        LessonSourceArg::Retry => crate::self_system::evolution::LessonSource::RetryRecovery,
        LessonSourceArg::Skill => crate::self_system::evolution::LessonSource::SkillLifecycle,
        LessonSourceArg::Manual => crate::self_system::evolution::LessonSource::Manual,
    }
}

const fn map_negative_domain(arg: NegativeDomainArg) -> crate::self_system::evolution::NegativeDomain {
    match arg {
        NegativeDomainArg::L1 => crate::self_system::evolution::NegativeDomain::L1Calibration,
        NegativeDomainArg::L2 => crate::self_system::evolution::NegativeDomain::L2Skill,
        NegativeDomainArg::L3 => crate::self_system::evolution::NegativeDomain::L3Executable,
        NegativeDomainArg::S8 => crate::self_system::evolution::NegativeDomain::S8CodeProposal,
        NegativeDomainArg::Replay => crate::self_system::evolution::NegativeDomain::Replay,
    }
}

const fn map_negative_kind(arg: NegativeOutcomeKindArg) -> crate::self_system::evolution::NegativeOutcomeKind {
    match arg {
        NegativeOutcomeKindArg::Rejected => crate::self_system::evolution::NegativeOutcomeKind::Rejected,
        NegativeOutcomeKindArg::RolledBack => crate::self_system::evolution::NegativeOutcomeKind::RolledBack,
        NegativeOutcomeKindArg::QaFailed => crate::self_system::evolution::NegativeOutcomeKind::QaFailed,
        NegativeOutcomeKindArg::DryRunFailed => crate::self_system::evolution::NegativeOutcomeKind::DryRunFailed,
        NegativeOutcomeKindArg::Diverged => crate::self_system::evolution::NegativeOutcomeKind::Diverged,
    }
}

fn handle_lessons(as_json: bool, config: &Config, command: EvolutionLessonCommands) -> Result<()> {
    use crate::self_system::evolution::{
        RecordLessonInput, list_lessons, record_lesson, record_lesson_outcome, render_lesson_context,
    };

    match command {
        EvolutionLessonCommands::List { scope, all, limit } => {
            let items = list_lessons(&config.workspace_dir, scope.as_deref(), all, limit)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&items)?);
                return Ok(());
            }
            if items.is_empty() {
                println!("No lessons recorded yet.");
                return Ok(());
            }
            for item in &items {
                println!(
                    "{} | scope={} | active={} | score={:.0}% ({}/{}) | when {}: {}",
                    item.lesson_id,
                    item.scope_tag,
                    bool_flag(item.active),
                    item.effectiveness_score() * 100.0,
                    item.success_after_use,
                    item.use_count,
                    item.trigger,
                    item.guidance
                );
            }
        }
        EvolutionLessonCommands::Add {
            scope,
            trigger,
            guidance,
            source,
            evidence,
            ttl_days,
        } => {
            let entry = record_lesson(
                &config.workspace_dir,
                &RecordLessonInput {
                    scope_tag: scope,
                    source: map_lesson_source(source),
                    trigger,
                    guidance,
                    evidence_id: evidence,
                    ttl_days,
                },
            )?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&entry)?);
            } else {
                println!(
                    "Recorded lesson {} (scope={}, score={:.0}%)",
                    entry.lesson_id,
                    entry.scope_tag,
                    entry.effectiveness_score() * 100.0
                );
            }
        }
        EvolutionLessonCommands::Feedback { lesson_id, failed } => {
            let entry = record_lesson_outcome(&config.workspace_dir, &lesson_id, !failed)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&entry)?);
            } else {
                println!(
                    "Updated lesson {} (active={}, score={:.0}%, {}/{})",
                    entry.lesson_id,
                    bool_flag(entry.active),
                    entry.effectiveness_score() * 100.0,
                    entry.success_after_use,
                    entry.use_count
                );
            }
        }
        EvolutionLessonCommands::Context { tags, limit } => {
            let tag_refs: Vec<&str> = tags.iter().map(String::as_str).collect();
            let block = render_lesson_context(&config.workspace_dir, &tag_refs, limit, 4096)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({ "context": block }))?
                );
            } else if let Some(text) = block {
                print!("{text}");
            } else {
                println!("No active lessons match the requested tags.");
            }
        }
    }
    Ok(())
}

fn handle_negatives(as_json: bool, config: &Config, command: EvolutionNegativeCommands) -> Result<()> {
    use crate::self_system::evolution::{RecordNegativeResultInput, list_negative_results, record_negative_result};

    match command {
        EvolutionNegativeCommands::List { domain, subject, limit } => {
            let items = list_negative_results(
                &config.workspace_dir,
                domain.map(map_negative_domain),
                subject.as_deref(),
                limit,
            )?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&items)?);
                return Ok(());
            }
            if items.is_empty() {
                println!("No negative results recorded yet.");
                return Ok(());
            }
            for item in &items {
                println!(
                    "{} | {} | {} x{} | subject={} | {} -> {}",
                    item.entry_id,
                    item.domain.as_str(),
                    item.outcome_kind.as_str(),
                    item.attempts_count,
                    item.subject,
                    item.hypothesis,
                    item.reason
                );
            }
        }
        EvolutionNegativeCommands::Add {
            domain,
            subject,
            hypothesis,
            kind,
            reason,
        } => {
            let entry = record_negative_result(
                &config.workspace_dir,
                &RecordNegativeResultInput {
                    domain: map_negative_domain(domain),
                    subject,
                    hypothesis,
                    outcome_kind: map_negative_kind(kind),
                    reason,
                },
            )?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&entry)?);
            } else {
                println!(
                    "Recorded negative result {} ({} / {} x{})",
                    entry.entry_id,
                    entry.domain.as_str(),
                    entry.outcome_kind.as_str(),
                    entry.attempts_count
                );
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_replay(
    as_json: bool,
    config: &Config,
    transcript_path: &str,
    candidate_transcript_path: Option<&str>,
    candidate_label: Option<String>,
    candidate_prompt_file: Option<&str>,
    use_model: bool,
    record_negative: bool,
) -> Result<()> {
    use crate::self_system::evolution::{
        ReplayRunOptions, load_candidate_transcript, load_replay_transcript, run_offline_transcript_replay,
    };

    let transcript = load_replay_transcript(Path::new(transcript_path))?;
    let candidate = candidate_transcript_path
        .map(|p| load_candidate_transcript(Path::new(p)))
        .transpose()?;
    let prompt_override = candidate_prompt_file
        .map(|p| std::fs::read_to_string(p).with_context(|| format!("failed reading --candidate-prompt-file `{p}`")))
        .transpose()?;

    let report = run_offline_transcript_replay(
        config,
        &transcript,
        candidate.as_ref(),
        &ReplayRunOptions {
            candidate_label,
            candidate_prompt_override: prompt_override,
            use_evolution_model: use_model,
            record_negative_on_regression: record_negative,
        },
    )
    .await?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Replay {} | transcript={} | candidate={} | verdict={} | baseline={}/{} | candidate={}/{} | matched_tools={} | diverged_tools={}",
            report.replay_id,
            report.transcript_id,
            report.candidate_label,
            report.verdict.as_str(),
            report.baseline_passed_turns,
            report.turns_total,
            report.candidate_passed_turns,
            report.turns_total,
            report.matched_tool_calls,
            report.diverged_tool_calls
        );
    }
    Ok(())
}

fn handle_replays(as_json: bool, config: &Config, limit: usize) -> Result<()> {
    let items = crate::self_system::evolution::list_replay_reports(&config.workspace_dir, limit)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }
    if items.is_empty() {
        println!("No offline replay reports recorded yet.");
        return Ok(());
    }
    for item in &items {
        println!(
            "{} | {} | {} | verdict={} | {}/{} -> {}/{} | diverged={}",
            item.replay_id,
            item.transcript_id,
            item.candidate_label,
            item.verdict.as_str(),
            item.baseline_passed_turns,
            item.turns_total,
            item.candidate_passed_turns,
            item.turns_total,
            item.diverged_tool_calls
        );
    }
    Ok(())
}

async fn handle_s8_loop(
    as_json: bool,
    config: &Config,
    request: &crate::self_system::evolution::S8SandboxLoopRequest,
) -> Result<()> {
    let report = crate::self_system::evolution::run_s8_sandbox_loop(config, request).await?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("S8 Isolated-Worktree Sandbox Loop");
    println!("=================================");
    println!("run_id              : {}", report.run_id);
    println!("verified            : {}", bool_flag(report.verified));
    println!("rounds_used         : {}", report.rounds_used);
    println!(
        "proposal_id         : {}",
        report.proposal_id.as_deref().unwrap_or("(none)")
    );
    println!("live_repo_untouched : {}", bool_flag(report.live_repo_untouched));
    println!("negatives_recorded  : {}", report.negative_entries_recorded);
    for round in &report.rounds {
        println!(
            "  round {} | applied={} | exit={:?} | verify_passed={} | sha={}",
            round.round,
            bool_flag(round.applied_cleanly),
            round.verify_exit_code,
            bool_flag(round.verify_passed),
            round.diff_sha256.chars().take(12).collect::<String>()
        );
    }
    Ok(())
}

fn handle_distill(
    as_json: bool,
    config: &Config,
    request: &crate::self_system::evolution::DistillOutcomeRequest,
) -> Result<()> {
    let report = crate::self_system::evolution::distill_turn_outcome(&config.workspace_dir, request)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("Distilled Turn Outcome");
    println!("======================");
    println!("lesson_id   : {}", report.lesson_id.as_deref().unwrap_or("(none)"));
    println!("negative_id : {}", report.negative_id.as_deref().unwrap_or("(none)"));
    println!("redacted    : {}", bool_flag(report.redacted));
    Ok(())
}

fn handle_benchmark_gate(
    as_json: bool,
    config: &Config,
    suite_path: &str,
    baseline_report_path: Option<&str>,
) -> Result<()> {
    let suite = crate::self_system::evolution::load_benchmark_suite(Path::new(suite_path))?;
    let baseline = baseline_report_path
        .map(|p| crate::self_system::evolution::load_baseline_results(Path::new(p)))
        .transpose()?;
    let report = crate::self_system::evolution::run_benchmark_gate(&config.workspace_dir, &suite, baseline.as_ref())?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("Quantitative Holdout Benchmark Gate");
    println!("===================================");
    println!("suite_id            : {}", report.suite_id);
    println!("gate_passed         : {}", bool_flag(report.gate_passed));
    println!(
        "baseline_passed     : {}/{} ({:.1}%)",
        report.baseline_passed,
        report.total_cases,
        report.baseline_pass_rate * 100.0
    );
    println!(
        "candidate_passed    : {}/{} ({:.1}%)",
        report.candidate_passed,
        report.total_cases,
        report.candidate_pass_rate * 100.0
    );
    println!("delta_pass_rate     : {:+.1}%", report.delta_pass_rate * 100.0);
    println!("duration_ms         : {}", report.total_duration_ms);
    if !report.improved_cases.is_empty() {
        println!("improved_cases      : {}", report.improved_cases.join(", "));
    }
    if !report.regressed_cases.is_empty() {
        println!("regressed_cases     : {}", report.regressed_cases.join(", "));
    }
    Ok(())
}

async fn handle_autopilot_tick(
    as_json: bool,
    config: &Config,
    request: &crate::self_system::evolution::AutopilotTickRequest,
) -> Result<()> {
    let report = crate::self_system::evolution::run_autopilot_tick(config, &config.workspace_dir, request).await?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("Evolution Autopilot Tick");
    println!("========================");
    println!("tick_id             : {}", report.tick_id);
    println!("timestamp           : {}", report.timestamp);
    println!("status              : {}", report.status);
    println!(
        "active_strategy     : {} ({})",
        report.active_strategy_version.as_deref().unwrap_or("(disabled)"),
        report
            .active_strategy_digest
            .as_deref()
            .map(|d| d.chars().take(12).collect::<String>())
            .unwrap_or_else(|| "none".to_string())
    );
    println!("recurring_failures  : {}", report.recurring_failures.len());
    for item in &report.recurring_failures {
        println!("  - {item}");
    }
    if let Some(ref bench) = report.benchmark_report {
        println!(
            "benchmark_gate      : suite={} passed={} ({}/{}, delta={:+.1}%)",
            bench.suite_id,
            bool_flag(bench.gate_passed),
            bench.candidate_passed,
            bench.total_cases,
            bench.delta_pass_rate * 100.0
        );
        if !bench.regressed_cases.is_empty() {
            println!("regressed_cases     : {}", bench.regressed_cases.join(", "));
        }
    }
    if let Some(ref s8) = report.s8_report {
        println!(
            "s8_sandbox_loop     : run_id={} verified={} rounds={} proposal={}",
            s8.run_id,
            bool_flag(s8.verified),
            s8.rounds_used,
            s8.proposal_id.as_deref().unwrap_or("(none)")
        );
    }
    for note in &report.notes {
        println!("note                : {note}");
    }
    Ok(())
}

fn handle_strategy_status(as_json: bool, config: &Config) -> Result<()> {
    let snapshot = crate::self_system::evolution::autopilot::strategy_status_snapshot(&config.workspace_dir)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&snapshot)?);
        return Ok(());
    }
    println!("Strategy Version Status");
    println!("=======================");
    println!("component           : {}", snapshot.component.as_str());
    println!("initialized         : {}", bool_flag(snapshot.initialized));
    println!("enabled             : {}", bool_flag(snapshot.enabled));
    println!(
        "active_version      : {}",
        snapshot.active_version_id.as_deref().unwrap_or("(none)")
    );
    println!(
        "previous_active     : {}",
        snapshot.previous_active_version_id.as_deref().unwrap_or("(none)")
    );
    if let Some(ref receipt) = snapshot.last_load_receipt {
        println!(
            "last_load_receipt   : version={} enabled={} pid={} run={} digest={} loaded_at={}",
            receipt.loaded_version_id,
            bool_flag(receipt.enabled),
            receipt.process_pid,
            receipt.run_id,
            receipt.strategy_digest_sha256.chars().take(12).collect::<String>(),
            receipt.loaded_at
        );
    } else {
        println!("last_load_receipt   : (none)");
    }
    println!();
    println!("Generations ({})", snapshot.versions.len());
    println!("-----------");
    if snapshot.versions.is_empty() {
        println!("(no strategy generations registered)");
    } else {
        for ver in &snapshot.versions {
            println!(
                "- {} | status={} | parent={} | run={} | sha={}",
                ver.version_id,
                ver.status.as_str(),
                ver.parent_version_id.as_deref().unwrap_or("(root)"),
                ver.run_id,
                ver.strategy_digest_sha256.chars().take(12).collect::<String>()
            );
        }
    }
    Ok(())
}

fn handle_strategy_activate(as_json: bool, config: &Config, version_id: &str) -> Result<()> {
    let record = crate::self_system::evolution::autopilot::activate_strategy_version(
        &config.workspace_dir,
        version_id,
        Utc::now(),
    )?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&record)?);
        return Ok(());
    }
    println!("Activated Strategy Generation");
    println!("=============================");
    println!("version_id          : {}", record.version_id);
    println!(
        "parent_version_id   : {}",
        record.parent_version_id.as_deref().unwrap_or("(root)")
    );
    println!("status              : {}", record.status.as_str());
    println!("digest              : {}", record.strategy_digest_sha256);
    Ok(())
}

fn handle_strategy_rollback(as_json: bool, config: &Config, reason: &str, run_id: Option<&str>) -> Result<()> {
    let resolved_run_id = run_id.map_or_else(
        || format!("cli-rb-{}", uuid::Uuid::new_v4().simple()),
        ToString::to_string,
    );
    let outcome = crate::self_system::evolution::autopilot::rollback_strategy_version(
        &config.workspace_dir,
        reason,
        &resolved_run_id,
    )?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
        return Ok(());
    }
    println!("Rolled Back Strategy Generation");
    println!("===============================");
    println!("rolled_back         : {}", outcome.rolled_back_version_id);
    println!(
        "restored_version    : {}",
        outcome.restored_version_id.as_deref().unwrap_or("(disabled)")
    );
    println!("enabled             : {}", bool_flag(outcome.enabled));
    println!("reason              : {}", outcome.reason);
    println!("receipt_version     : {}", outcome.receipt.loaded_version_id);
    println!("receipt_digest      : {}", outcome.receipt.strategy_digest_sha256);
    Ok(())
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

    #[tokio::test]
    async fn strategy_cli_commands_status_activate_and_rollback_work_end_to_end() {
        use crate::self_system::evolution::autopilot::{
            RepairStrategyConfig, StrategyApprovalRecord, StrategyGenerationRecord, approve_strategy_version,
            read_strategy_load_receipt, read_strategy_registry, stage_strategy_version,
        };

        let tmp = TempDir::new().expect("test: tempdir");
        let mut config = Config::default();
        config.workspace_dir = tmp.path().to_path_buf();

        // Status on fresh workspace succeeds read-only without initializing state.
        handle_command(EvolutionCommands::StrategyStatus, true, &config)
            .await
            .expect("test: strategy-status uninitialized");
        assert!(
            read_strategy_registry(&config.workspace_dir)
                .expect("test: read registry")
                .is_none(),
            "strategy-status must stay read-only"
        );

        // Stage + approve G1, then activate via CLI subcommand.
        let mut g1_rules = RepairStrategyConfig::default();
        g1_rules.max_focus_items = 2;
        let g1 =
            StrategyGenerationRecord::new("G1", Some("G0".to_string()), "cli-stage", g1_rules).expect("test: build G1");
        let g1_digest = g1.strategy_digest_sha256.clone();
        stage_strategy_version(&config.workspace_dir, g1).expect("test: stage G1");
        let now = Utc::now();
        approve_strategy_version(
            &config.workspace_dir,
            "G1",
            StrategyApprovalRecord {
                approval_id: "cli-appr-1".to_string(),
                approved_by: "cli-owner".to_string(),
                approved_at: (now - ChronoDuration::minutes(1)).to_rfc3339(),
                expires_at: (now + ChronoDuration::hours(1)).to_rfc3339(),
                approved_digest_sha256: g1_digest,
            },
        )
        .expect("test: approve G1");

        handle_command(
            EvolutionCommands::StrategyActivate {
                version_id: "G1".to_string(),
            },
            true,
            &config,
        )
        .await
        .expect("test: strategy-activate G1");
        let reg = read_strategy_registry(&config.workspace_dir)
            .expect("test: read reg")
            .expect("test: reg exists");
        assert_eq!(reg.active_version_id.as_deref(), Some("G1"));

        // Duplicate CLI activate is rejected.
        assert!(
            handle_command(
                EvolutionCommands::StrategyActivate {
                    version_id: "G1".to_string(),
                },
                false,
                &config,
            )
            .await
            .is_err()
        );

        // Rollback via CLI subcommand restores G0 and writes matching load receipt.
        handle_command(
            EvolutionCommands::StrategyRollback {
                reason: "cli regression check".to_string(),
                run_id: Some("cli-rb-test".to_string()),
            },
            false,
            &config,
        )
        .await
        .expect("test: strategy-rollback");
        let receipt = read_strategy_load_receipt(&config.workspace_dir)
            .expect("test: read receipt")
            .expect("test: receipt exists");
        assert!(receipt.enabled);
        assert_eq!(receipt.loaded_version_id, "G0");
        assert_eq!(receipt.run_id, "cli-rb-test");

        handle_command(EvolutionCommands::StrategyStatus, false, &config)
            .await
            .expect("test: strategy-status after rollback");
    }
}
