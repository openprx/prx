//! `prx research` CLI subcommands and end-to-end command dispatcher.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use clap::Subcommand;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::research::analysis::{ResearchReviewer, ReviewArtifact};
use crate::research::claims::{ClaimLedger, ClaimRecord};
use crate::research::contracts::verify_contract_chain_dir;
use crate::research::dashboard::build_and_write_dashboard_from_dir;
use crate::research::joint_regression::{JointDomainKind, JointRegressionOptions, run_and_write_joint_regression};
use crate::research::joint_regression_live::{LiveJointRegressionConfig, run_and_write_live_joint_regression};
use crate::research::lease::ResearchControlStore;
use crate::research::protocol::{FrozenStudyManifest, ModelStudyDraft, PreregisteredStudyContract};
use crate::research::reporting::{
    ReproductionBundle, citations_from_review, generate_research_report, reproduce_review_in_clean_dir,
};
use crate::research::runner::{
    SignedExecutionGrant, TvProcessExecutor, TvResearchRunner, load_attempt_receipts_from_dir,
};
use crate::research::sources::{HypothesisRecord, HypothesisRegistry, SourceCatalog, SourceRecord};
use crate::research::{read_json_value_strict, write_private_json_atomic};

/// `prx research` subcommands for scientific planning, freezing, execution, review,
/// reproduction, reporting, revocation, and contract verification.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
pub enum ResearchCommands {
    /// Validate anchored sources + hypothesis + protocol draft and write a normalized plan bundle.
    Plan {
        /// Path to source catalog JSON (`SourceRecord` or `{"sources": [...], "hypothesis": ...}`).
        #[arg(long)]
        source: PathBuf,
        /// Path to study protocol draft JSON (`ModelStudyDraft`).
        #[arg(long)]
        protocol: PathBuf,
        /// Output plan JSON path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Freeze a validated study plan into an immutable manifest with enumerated `expected_trials`.
    Freeze {
        /// Path to planned study JSON produced by `prx research plan` or a raw `ModelStudyDraft`.
        #[arg(long)]
        plan: PathBuf,
        /// Output frozen manifest JSON path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Execute a frozen study under a signed execution grant and Tensvode identity binding.
    Run {
        /// Path to frozen study manifest JSON.
        #[arg(long)]
        plan: PathBuf,
        /// Path to signed execution grant JSON.
        #[arg(long)]
        grant: PathBuf,
        /// Output directory for control store, isolated per-trial artifacts, and receipts.
        #[arg(long)]
        out: PathBuf,
        /// Certified Tensvode HTTP endpoint for J1 FormalEval probe (required for live execution).
        #[arg(long)]
        tv_endpoint: Option<String>,
        /// Tensvode CLI command (`tv` or `tv-train`) emitting structured execution JSON.
        #[arg(long)]
        tv_command: Option<String>,
        /// Runner worker identity recorded in attempt receipts.
        #[arg(long, default_value = "prx-research-runner")]
        runner: String,
        /// Expected Tensvode model generation.
        #[arg(long, default_value_t = 1)]
        generation: u64,
    },
    /// Independently reconcile trial receipts against a frozen plan and compute paired cluster stats.
    Review {
        /// Path to frozen study manifest JSON.
        #[arg(long)]
        plan: PathBuf,
        /// Directory containing per-trial `receipt.json` files.
        #[arg(long)]
        receipts: PathBuf,
        /// Output review artifact JSON path.
        #[arg(long)]
        out: PathBuf,
        /// Independent reviewer identity (must differ from proposer and all runners).
        #[arg(long)]
        reviewer: Option<String>,
    },
    /// Independently reproduce a review from raw receipt bytes into a clean output directory.
    Reproduce {
        /// Path to original `ReviewArtifact` JSON.
        #[arg(long)]
        review: PathBuf,
        /// Path to `replay_only` signed execution grant JSON.
        #[arg(long)]
        grant: PathBuf,
        /// Clean output directory for reproduction bundle and recomputed review.
        #[arg(long)]
        out: PathBuf,
        /// Path to frozen study manifest JSON (auto-discovered beside `--review` if omitted).
        #[arg(long)]
        plan: Option<PathBuf>,
        /// Directory containing raw `receipt.json` files (auto-discovered beside `--review` if omitted).
        #[arg(long)]
        receipts: Option<PathBuf>,
        /// Independent reproducer identity.
        #[arg(long, default_value = "independent-reproducer")]
        reproducer: String,
    },
    /// Generate an evidence-linked Markdown + JSON report bundle and claim ledger.
    Report {
        /// Path to verified `ReviewArtifact` JSON.
        #[arg(long)]
        review: PathBuf,
        /// Directory containing clean-directory reproduction bundle (`repro_manifest.json`).
        #[arg(long)]
        replay: PathBuf,
        /// Output directory for `report.md`, `report.json`, `claims_ledger.json`, and index.
        #[arg(long)]
        out: PathBuf,
        /// Optional existing `ClaimLedger` JSON to append to.
        #[arg(long)]
        ledger: Option<PathBuf>,
        /// Optional report identifier.
        #[arg(long, default_value = "research-report")]
        report_id: String,
    },
    /// Revoke a source, artifact, study, review, or claim digest and propagate revocation transitively.
    Revoke {
        /// Path to existing `ClaimLedger` JSON.
        #[arg(long)]
        ledger: PathBuf,
        /// 64-char SHA-256 hex digest of the revoked source, artifact, study, review, or claim.
        #[arg(long)]
        target: String,
        /// Human-readable audit reason for revocation.
        #[arg(long)]
        reason: String,
        /// Output path for updated ledger + revocation audit JSON.
        #[arg(long)]
        out: PathBuf,
        /// Actor identity recording the revocation.
        #[arg(long, default_value = "research-auditor")]
        actor: String,
    },
    /// Verify the 6-file canonical JSON SHA-256 contract chain (`component.json` .. `verdict.json`).
    #[command(name = "verify-contracts")]
    VerifyContracts {
        /// Directory containing `component.json`, `handoff.json`, `recipe.json`, `study.json`, `receipt.json`, `verdict.json`.
        #[arg(long)]
        dir: PathBuf,
    },
    /// Render a self-contained offline HTML5/SVG research dashboard and lineage viewer.
    Dashboard {
        /// Directory containing research report artifacts (`report.json`, `claims_ledger.json`, etc.).
        #[arg(long)]
        dir: PathBuf,
        /// Output HTML file path (e.g. `dashboard.html`).
        #[arg(long)]
        out: PathBuf,
        /// Optional directory containing the 6-file contract chain (`component.json` .. `verdict.json`).
        #[arg(long)]
        contracts: Option<PathBuf>,
    },
    /// Run the 8-domain PRX x Tensvode joint regression harness (with Six Clocks & Jev Decision Index).
    #[command(name = "joint-regression")]
    JointRegression {
        /// Output directory for per-domain `tv-evidence-v1` artifacts and `joint_regression_report.json`.
        #[arg(long)]
        out: PathBuf,
        /// Run offline deterministic fixtures without requiring a live GPU or external API keys.
        #[arg(long, default_value_t = false)]
        mock: bool,
        /// Live Tensvode HTTP endpoint (local `http://127.0.0.1:18080/v1` or remote Vast `https://.../v1`).
        #[arg(long)]
        tv_endpoint: Option<String>,
        /// Expected model ID on the live Tensvode endpoint (auto-discovered via `/v1/models` if omitted).
        #[arg(long)]
        model: Option<String>,
        /// Optional expected base weights SHA-256 digest for J1 identity binding.
        #[arg(long)]
        expected_base_sha256: Option<String>,
        /// Optional expected compose graph SHA-256 digest for J1 extended identity binding.
        #[arg(long)]
        expected_compose_graph_sha256: Option<String>,
        /// Optional expected JEV head SHA-256 digest for J1 extended identity binding.
        #[arg(long)]
        expected_jev_head_sha256: Option<String>,
        /// Optional expected quant codec identifier for J1 extended identity binding.
        #[arg(long)]
        expected_quant_codec: Option<String>,
        /// Optional expected abliteration patch SHA-256 digest for J1 extended identity binding.
        #[arg(long)]
        expected_abliteration_patch_sha256: Option<String>,
        /// Optional environment variable name holding a Bearer token for remote Vast `tv serve`.
        #[arg(long)]
        api_key_env: Option<String>,
        /// Allow Tier0 / demo models during smoke verification (formal scoring remains J1-gated).
        #[arg(long, default_value_t = false)]
        allow_demo_model: bool,
        /// Require `POST /v1/decisions` p95 latency < 8.0 ms (GPU Loop-1 gate) for `all_domains_passed`.
        #[arg(long, default_value_t = false)]
        enforce_loop1_latency_gate: bool,
        /// Per-request HTTP timeout in seconds for live probes (default: 60s).
        #[arg(long, default_value_t = 60)]
        timeout_secs: u64,
        /// Optional comma-separated subset of domains (defaults to all 8 domains).
        #[arg(long)]
        domains: Option<String>,
        /// Optional unified `tv-handoff/v1` manifest path to validate and bind into the report.
        #[arg(long)]
        handoff: Option<PathBuf>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PlannedStudyBundle {
    schema: String,
    sources: Vec<SourceRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hypothesis: Option<HypothesisRecord>,
    draft: ModelStudyDraft,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum SourceInputFile {
    Bundle {
        sources: Vec<SourceRecord>,
        #[serde(default)]
        hypothesis: Option<HypothesisRecord>,
    },
    List(Vec<SourceRecord>),
    Single(SourceRecord),
}

/// Dispatch a parsed [`ResearchCommands`] variant and return pretty JSON output for stdout.
pub async fn handle_command(command: ResearchCommands, config: &Config) -> Result<String> {
    match command {
        ResearchCommands::Plan { source, protocol, out } => handle_plan(&source, &protocol, &out),
        ResearchCommands::Freeze { plan, out } => handle_freeze(&plan, &out),
        ResearchCommands::Run {
            plan,
            grant,
            out,
            tv_endpoint,
            tv_command,
            runner,
            generation,
        } => {
            handle_run(
                config,
                &plan,
                &grant,
                &out,
                tv_endpoint,
                tv_command,
                &runner,
                generation,
            )
            .await
        }
        ResearchCommands::Review {
            plan,
            receipts,
            out,
            reviewer,
        } => handle_review(&plan, &receipts, &out, reviewer),
        ResearchCommands::Reproduce {
            review,
            grant,
            out,
            plan,
            receipts,
            reproducer,
        } => handle_reproduce(&review, &grant, &out, plan.as_deref(), receipts.as_deref(), &reproducer),
        ResearchCommands::Report {
            review,
            replay,
            out,
            ledger,
            report_id,
        } => handle_report(&review, &replay, &out, ledger.as_deref(), &report_id),
        ResearchCommands::Revoke {
            ledger,
            target,
            reason,
            out,
            actor,
        } => handle_revoke(&ledger, &target, &reason, &actor, &out),
        ResearchCommands::VerifyContracts { dir } => handle_verify_contracts(&dir),
        ResearchCommands::Dashboard { dir, out, contracts } => handle_dashboard(&dir, &out, contracts.as_deref()),
        ResearchCommands::JointRegression {
            out,
            mock,
            tv_endpoint,
            model,
            expected_base_sha256,
            expected_compose_graph_sha256,
            expected_jev_head_sha256,
            expected_quant_codec,
            expected_abliteration_patch_sha256,
            api_key_env,
            allow_demo_model,
            enforce_loop1_latency_gate,
            timeout_secs,
            domains,
            handoff,
        } => {
            handle_joint_regression(
                &out,
                mock,
                tv_endpoint,
                model,
                expected_base_sha256,
                expected_compose_graph_sha256,
                expected_jev_head_sha256,
                expected_quant_codec,
                expected_abliteration_patch_sha256,
                api_key_env,
                allow_demo_model,
                enforce_loop1_latency_gate,
                timeout_secs,
                domains.as_deref(),
                handoff.as_deref(),
            )
            .await
        }
    }
}

fn handle_plan(source_path: &Path, protocol_path: &Path, out_path: &Path) -> Result<String> {
    let source_val = read_json_value_strict(source_path)?;
    let parsed_sources: SourceInputFile = serde_json::from_value(source_val).context("failed parsing --source JSON")?;
    let (sources, hypothesis) = match parsed_sources {
        SourceInputFile::Bundle { sources, hypothesis } => (sources, hypothesis),
        SourceInputFile::List(sources) => (sources, None),
        SourceInputFile::Single(src) => (vec![src], None),
    };

    let mut catalog = SourceCatalog::new();
    let mut source_digests = Vec::new();
    for src in &sources {
        let digest = catalog.register(src.clone())?;
        source_digests.push(digest);
    }

    let mut draft: ModelStudyDraft = serde_json::from_value(read_json_value_strict(protocol_path)?)
        .context("failed parsing --protocol ModelStudyDraft JSON")?;
    if draft.source_digests.is_empty() {
        draft.source_digests = source_digests;
    }

    if let Some(ref hyp) = hypothesis {
        let mut reg = HypothesisRegistry::new();
        let hyp_digest = reg.register_for_confirmation(hyp.clone(), &catalog)?;
        if draft.hypothesis_digest.trim().is_empty() {
            draft.hypothesis_digest = hyp_digest;
        }
    }
    draft.validate()?;
    let expected_count = draft.enumerate_expected_trials().len();

    let bundle = PlannedStudyBundle {
        schema: "prx-research/planned-study/v1".to_owned(),
        sources,
        hypothesis,
        draft,
    };
    let plan_sha = write_private_json_atomic(out_path, &bundle)?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "status": "planned",
        "plan_path": out_path,
        "plan_sha256": plan_sha,
        "expected_trials_count": expected_count,
    }))?)
}

fn handle_freeze(plan_path: &Path, out_path: &Path) -> Result<String> {
    let val = read_json_value_strict(plan_path)?;
    let (draft, sources_opt, hyp_opt) = if let Ok(bundle) = serde_json::from_value::<PlannedStudyBundle>(val.clone()) {
        let mut catalog = SourceCatalog::new();
        for src in bundle.sources {
            catalog.register(src)?;
        }
        let hyp_reg = if let Some(hyp) = bundle.hypothesis {
            let mut reg = HypothesisRegistry::new();
            reg.register_for_confirmation(hyp, &catalog)?;
            Some(reg)
        } else {
            None
        };
        (bundle.draft, Some(catalog), hyp_reg)
    } else {
        let draft: ModelStudyDraft = serde_json::from_value(val).context("failed parsing --plan JSON")?;
        (draft, None, None)
    };

    let frozen = draft.freeze(Utc::now().to_rfc3339(), sources_opt.as_ref(), hyp_opt.as_ref())?;
    let file_sha = write_private_json_atomic(out_path, &frozen)?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "status": "frozen",
        "frozen_path": out_path,
        "file_sha256": file_sha,
        "study_digest": frozen.study_digest,
        "expected_trials_digest": frozen.expected_trials_digest,
        "expected_trials_count": frozen.expected_trials.len(),
    }))?)
}

#[allow(clippy::too_many_arguments)]
async fn handle_run(
    config: &Config,
    plan_path: &Path,
    grant_path: &Path,
    out_dir: &Path,
    tv_endpoint: Option<String>,
    tv_command: Option<String>,
    runner_id: &str,
    generation: u64,
) -> Result<String> {
    let manifest: FrozenStudyManifest =
        serde_json::from_value(read_json_value_strict(plan_path)?).context("failed parsing frozen study manifest")?;
    manifest.verify_frozen_integrity()?;
    let grant: SignedExecutionGrant =
        serde_json::from_value(read_json_value_strict(grant_path)?).context("failed parsing signed execution grant")?;

    let now = Utc::now();
    grant.verify(
        &manifest.draft.tenant,
        &manifest.study_digest,
        &manifest.draft.backend,
        0,
        0,
        None,
        None,
        now,
    )?;

    let db_path = out_dir.join("research_control.db");
    let store = ResearchControlStore::open(&db_path)?;
    store.register_frozen_study(&manifest, now)?;

    let Some(command) = tv_command.filter(|c| !c.trim().is_empty()) else {
        bail!("--tv-command and --tv-endpoint are required to execute trials against a real Tensvode binary/endpoint");
    };
    let Some(endpoint) = tv_endpoint.filter(|e| !e.trim().is_empty()) else {
        bail!("--tv-endpoint is required for live J1 FormalEval binding verification");
    };

    let executor = TvProcessExecutor {
        config: config.clone(),
        tv_command: command,
        tv_endpoint: Some(endpoint),
        expected_generation: generation,
    };
    let runner = TvResearchRunner::new(&store, runner_id, None);
    let mut admitted_digests = BTreeSet::new();
    for trial in &manifest.expected_trials {
        let receipt = runner
            .run_trial(
                &manifest,
                &grant,
                trial,
                generation,
                &[],
                &admitted_digests,
                0,
                0,
                out_dir,
                &executor,
                None,
                Utc::now(),
            )
            .await?;
        admitted_digests.insert(receipt.receipt_digest);
    }

    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "status": "completed",
        "study_digest": manifest.study_digest,
        "admitted_trials": admitted_digests.len(),
        "out_dir": out_dir,
    }))?)
}

fn handle_review(
    plan_path: &Path,
    receipts_dir: &Path,
    out_path: &Path,
    reviewer_opt: Option<String>,
) -> Result<String> {
    let manifest: FrozenStudyManifest =
        serde_json::from_value(read_json_value_strict(plan_path)?).context("failed parsing frozen study manifest")?;
    let receipts = load_attempt_receipts_from_dir(receipts_dir)?;
    let reviewer_id = match reviewer_opt {
        Some(r) => r,
        None => manifest
            .draft
            .allowed_reviewers
            .first()
            .cloned()
            .context("frozen study has no allowed_reviewers; pass --reviewer explicitly")?,
    };
    let reviewer = ResearchReviewer::new(reviewer_id, BTreeSet::new());
    let review = reviewer.review(&manifest, &receipts, Utc::now().to_rfc3339())?;
    let file_sha = write_private_json_atomic(out_path, &review)?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "status": "reviewed",
        "review_path": out_path,
        "file_sha256": file_sha,
        "review_digest": review.review_digest,
        "conclusion": review.conclusion,
        "row_weighted_delta": review.row_weighted.point_estimate,
        "project_equal_weight_delta": review.project_equal_weight.point_estimate,
    }))?)
}

fn handle_reproduce(
    review_path: &Path,
    grant_path: &Path,
    out_dir: &Path,
    plan_opt: Option<&Path>,
    receipts_opt: Option<&Path>,
    reproducer: &str,
) -> Result<String> {
    let review: ReviewArtifact =
        serde_json::from_value(read_json_value_strict(review_path)?).context("failed parsing --review JSON")?;
    let grant: SignedExecutionGrant =
        serde_json::from_value(read_json_value_strict(grant_path)?).context("failed parsing --grant JSON")?;

    let base_dir = review_path.parent().unwrap_or_else(|| Path::new("."));
    let resolved_plan = plan_opt.map_or_else(
        || {
            let candidate = base_dir.join("frozen.json");
            if candidate.is_file() {
                candidate
            } else {
                base_dir.join("plan.json")
            }
        },
        Path::to_path_buf,
    );
    let resolved_receipts = receipts_opt.map_or_else(|| base_dir.join("attempts"), Path::to_path_buf);

    let manifest: FrozenStudyManifest = serde_json::from_value(read_json_value_strict(&resolved_plan)?)
        .with_context(|| format!("failed reading frozen plan at {}", resolved_plan.display()))?;
    let bundle = reproduce_review_in_clean_dir(
        &manifest,
        &review,
        &resolved_receipts,
        &grant,
        reproducer,
        out_dir,
        None,
        &BTreeSet::new(),
        Utc::now(),
    )?;
    Ok(serde_json::to_string_pretty(&bundle)?)
}

fn handle_report(
    review_path: &Path,
    replay_dir: &Path,
    out_dir: &Path,
    ledger_opt: Option<&Path>,
    report_id: &str,
) -> Result<String> {
    let review: ReviewArtifact =
        serde_json::from_value(read_json_value_strict(review_path)?).context("failed parsing --review JSON")?;
    let repro_path = replay_dir.join("repro_manifest.json");
    let repro: Option<ReproductionBundle> = if repro_path.is_file() {
        Some(
            serde_json::from_value(read_json_value_strict(&repro_path)?)
                .context("failed parsing repro_manifest.json")?,
        )
    } else {
        None
    };

    let mut ledger = if let Some(path) = ledger_opt {
        serde_json::from_value(read_json_value_strict(path)?).context("failed parsing --ledger JSON")?
    } else {
        ClaimLedger::new()
    };

    let citations = citations_from_review(&review);
    let claim = ClaimRecord::build(
        format!("claim-{}", review.revision),
        &review.study_digest,
        Some(review.review_digest.clone()),
        review.conclusion,
        format!(
            "Study revision {} evaluated {} paired rows across {} project clusters.",
            review.revision, review.paired_rows_count, review.project_clusters_count
        ),
        citations,
        Vec::new(),
        review.receipt_digests.clone(),
        Vec::new(),
        review.reasons.clone(),
        &review.reviewer_id,
        Utc::now().to_rfc3339(),
    )?;
    ledger.record_claim(claim, Some(&review))?;

    let generated = generate_research_report(
        report_id,
        &review,
        repro.as_ref(),
        &mut ledger,
        &[],
        &BTreeSet::new(),
        out_dir,
    )?;
    Ok(serde_json::to_string_pretty(&generated)?)
}

fn handle_revoke(ledger_path: &Path, target: &str, reason: &str, actor: &str, out_path: &Path) -> Result<String> {
    let mut ledger: ClaimLedger =
        serde_json::from_value(read_json_value_strict(ledger_path)?).context("failed parsing --ledger JSON")?;
    let audit = ledger.revoke(target, reason, actor, Utc::now().to_rfc3339())?;
    let ledger_sha = write_private_json_atomic(out_path, &ledger)?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "status": "revoked",
        "out_path": out_path,
        "ledger_sha256": ledger_sha,
        "audit": audit,
    }))?)
}

fn handle_verify_contracts(dir: &Path) -> Result<String> {
    let summary = verify_contract_chain_dir(dir)?;
    Ok(serde_json::to_string_pretty(&summary)?)
}

fn handle_dashboard(dir: &Path, out: &Path, contracts: Option<&Path>) -> Result<String> {
    let summary = build_and_write_dashboard_from_dir(dir, out, contracts)?;
    Ok(serde_json::to_string_pretty(&summary)?)
}

#[allow(clippy::too_many_arguments)]
async fn handle_joint_regression(
    out: &Path,
    mock: bool,
    tv_endpoint: Option<String>,
    model: Option<String>,
    expected_base_sha256: Option<String>,
    expected_compose_graph_sha256: Option<String>,
    expected_jev_head_sha256: Option<String>,
    expected_quant_codec: Option<String>,
    expected_abliteration_patch_sha256: Option<String>,
    api_key_env: Option<String>,
    allow_demo_model: bool,
    enforce_loop1_latency_gate: bool,
    timeout_secs: u64,
    domains_csv: Option<&str>,
    handoff: Option<&Path>,
) -> Result<String> {
    let domains = match domains_csv.map(str::trim).filter(|s| !s.is_empty()) {
        Some(csv) => csv.split(',').map(JointDomainKind::parse).collect::<Result<Vec<_>>>()?,
        None => JointDomainKind::ALL.to_vec(),
    };
    if mock {
        let options = JointRegressionOptions {
            mock_mode: true,
            domains,
            ..JointRegressionOptions::default()
        };
        let report = run_and_write_joint_regression(out, &options, handoff)?;
        return Ok(serde_json::to_string_pretty(&report)?);
    }
    let endpoint = tv_endpoint
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var(crate::providers::tensvode::TENSVODE_BASE_URL_ENV)
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            std::env::var(crate::providers::tensvode::TENSVODE_BASE_URL_FALLBACK_ENV)
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "live joint-regression requires --tv-endpoint (or PRX_TENSVODE_BASE_URL); pass --mock for offline verification"
            )
        })?;
    let defaults = JointRegressionOptions::default();
    let cfg = LiveJointRegressionConfig {
        run_id: defaults.run_id,
        endpoint,
        expected_model_id: model,
        expected_base_sha256,
        expected_compose_graph_sha256,
        expected_jev_head_sha256,
        expected_quant_codec,
        expected_abliteration_patch_sha256,
        api_key_env,
        allow_demo_model,
        enforce_loop1_latency_gate,
        timeout_secs,
        domains,
        handoff_digest: None,
        repo_commit: defaults.repo_commit,
    };
    let report = run_and_write_live_joint_regression(out, &cfg, handoff).await?;
    Ok(serde_json::to_string_pretty(&report)?)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::research::analysis::tests::make_admitted_receipts;
    use crate::research::protocol::ModelStudyArm;
    use crate::research::protocol::tests::sample_study_draft;
    use crate::research::runner::ExecutionGrantScope;
    use crate::research::sources::{
        ClaimOrigin, FalsificationCriterion, MinimalExperimentSpec, SourceAnchor, SourceScope, StoppingCondition,
    };

    #[tokio::test]
    async fn end_to_end_research_cli_plan_freeze_review_reproduce_report_revoke() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg = Config::default();

        // 1. Write source + hypothesis + protocol draft.
        let src = SourceRecord::build(
            "src-cli-1",
            "tenant-alpha",
            "v1",
            "https://example.org/src",
            "MIT",
            SourceScope::DevAllowed,
            vec![SourceAnchor::new("Sec 1", "Verbatim anchor text").expect("anchor")],
            "2026-12-15T10:00:00Z",
        )
        .expect("src");
        let hyp = HypothesisRecord::build(
            "hyp-cli-1",
            "tenant-alpha",
            "CLI test hypothesis",
            ClaimOrigin::AuthorClaim,
            vec![src.content_digest.clone()],
            "Does candidate improve pass@1?",
            vec!["No effect / noise".to_owned()],
            vec![FalsificationCriterion {
                metric: "project_equal_weight_delta".to_owned(),
                direction: "lt".to_owned(),
                threshold: "0.0".to_owned(),
                disconfirming_observation: "CI crosses below 0".to_owned(),
            }],
            vec![StoppingCondition {
                kind: "max_rounds".to_owned(),
                limit_description: "3 rounds".to_owned(),
            }],
            MinimalExperimentSpec {
                control_arm: "parent".to_owned(),
                treatment_arm: "pruned".to_owned(),
                single_changed_factor: "pruning".to_owned(),
                expected_observable: "pass@1".to_owned(),
            },
            "2026-12-15T10:05:00Z",
        )
        .expect("hyp");
        let mut draft = sample_study_draft();
        draft.source_digests = vec![src.content_digest.clone()];
        draft.hypothesis_digest = hyp.canonical_content_digest.clone();

        let source_path = tmp.path().join("sources.json");
        let protocol_path = tmp.path().join("study.json");
        let plan_path = tmp.path().join("plan.json");
        let frozen_path = tmp.path().join("frozen.json");
        let attempts_dir = tmp.path().join("attempts");
        let review_path = tmp.path().join("review.json");
        let grant_path = tmp.path().join("replay-only.json");
        let replay_dir = tmp.path().join("replay");
        let report_dir = tmp.path().join("research");
        let revoked_path = tmp.path().join("revoked-ledger.json");

        write_private_json_atomic(&source_path, &serde_json::json!({"sources": [src], "hypothesis": hyp}))
            .expect("write source");
        write_private_json_atomic(&protocol_path, &draft).expect("write protocol");

        // 2. prx research plan
        let plan_out = handle_command(
            ResearchCommands::Plan {
                source: source_path,
                protocol: protocol_path,
                out: plan_path.clone(),
            },
            &cfg,
        )
        .await
        .expect("plan");
        assert!(plan_out.contains("\"planned\""));

        // 3. prx research freeze
        let freeze_out = handle_command(
            ResearchCommands::Freeze {
                plan: plan_path,
                out: frozen_path.clone(),
            },
            &cfg,
        )
        .await
        .expect("freeze");
        assert!(freeze_out.contains("\"frozen\""));

        let frozen: FrozenStudyManifest =
            serde_json::from_value(read_json_value_strict(&frozen_path).expect("read frozen")).expect("parse frozen");

        // Seed verified receipts into attempts/
        let receipts = make_admitted_receipts(&frozen, "worker-cli", |t| t.arm == ModelStudyArm::Candidate);
        for (i, r) in receipts.iter().enumerate() {
            write_private_json_atomic(&attempts_dir.join(format!("t-{i}")).join("receipt.json"), r).expect("write");
        }

        // 4. prx research review
        let review_out = handle_command(
            ResearchCommands::Review {
                plan: frozen_path.clone(),
                receipts: attempts_dir.clone(),
                out: review_path.clone(),
                reviewer: Some("independent-reviewer".to_owned()),
            },
            &cfg,
        )
        .await
        .expect("review");
        assert!(review_out.contains("\"SUPPORTED\""));

        // 5. prx research reproduce
        let replay_grant = SignedExecutionGrant::sign_hmac(
            "grant-replay-cli",
            &frozen.draft.tenant,
            &frozen.study_digest,
            ExecutionGrantScope::ReplayOnly,
            vec!["metal".to_owned()],
            0,
            0,
            300,
            "operator",
            "2099-01-01T00:00:00Z",
            b"cli-test-key",
        )
        .expect("grant");
        write_private_json_atomic(&grant_path, &replay_grant).expect("write grant");

        let repro_out = handle_command(
            ResearchCommands::Reproduce {
                review: review_path.clone(),
                grant: grant_path,
                out: replay_dir.clone(),
                plan: None,
                receipts: None,
                reproducer: "independent-reproducer".to_owned(),
            },
            &cfg,
        )
        .await
        .expect("reproduce");
        assert!(repro_out.contains("\"matches_original\": true"));

        // 6. prx research report
        let report_out = handle_command(
            ResearchCommands::Report {
                review: review_path,
                replay: replay_dir,
                out: report_dir.clone(),
                ledger: None,
                report_id: "cli-rep-1".to_owned(),
            },
            &cfg,
        )
        .await
        .expect("report");
        assert!(report_out.contains("\"release_eligible\": true"));

        // 7. prx research revoke
        let revoke_out = handle_command(
            ResearchCommands::Revoke {
                ledger: report_dir.join("claims_ledger.json"),
                target: frozen.study_digest.clone(),
                reason: "audit test revocation".to_owned(),
                out: revoked_path.clone(),
                actor: "auditor".to_owned(),
            },
            &cfg,
        )
        .await
        .expect("revoke");
        assert!(revoke_out.contains("\"revoked\""));
        assert!(revoked_path.is_file());
    }
}
