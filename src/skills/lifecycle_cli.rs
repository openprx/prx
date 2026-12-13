//! `prx skills lifecycle ...`: the operator CLI of the skill lifecycle.
//!
//! Every command goes through [`SkillsLifecycleService`] under the settings of
//! `[skills_lifecycle]`, the same policy owner the agent tool uses, so the mode
//! and publication policy apply here too: `draft_only` and `shadow` never
//! publish. `force-close` exists only here; no agent tool action reaches it.
//!
//! Script generation creates private, unreviewed artifacts. Publication uses
//! a separate explicit import bound to the complete bundle the operator reviewed.

mod experiment;

use crate::config::Config;
use crate::skills::lifecycle::{
    ForceClose, LifecycleStatus, ProposalSummary, RevisionId, ServiceError, SkillId, SkillsLifecycleService,
};
use crate::skills::lifecycle_runtime::open_service;
use crate::{ForceCloseArg, L3BundleKindArg, SkillLifecycleCommands};
use anyhow::{Context, Result, bail};
use std::fmt::Write as _;
use std::sync::Arc;

/// Runs a lifecycle command and prints its result.
pub async fn handle(command: SkillLifecycleCommands, config: &Config) -> Result<()> {
    if let SkillLifecycleCommands::SuiteDigest { source } = &command {
        let suite = read_suite(source).await?;
        println!(
            "{}",
            serde_json::json!({"skill_id":suite.suite().skill_id,"digest":suite.digest()})
        );
        return Ok(());
    }
    let service =
        open_service(&config.workspace_dir, &config.skills_lifecycle).context("the skill lifecycle could not start")?;
    let text = execute(command, service, config).await?;
    println!("{text}");
    Ok(())
}

/// Runs a command against `service` (`None` when the lifecycle is disabled) and
/// returns what to print.
pub(crate) async fn execute(
    command: SkillLifecycleCommands,
    service: Option<Arc<SkillsLifecycleService>>,
    config: &Config,
) -> Result<String> {
    if let SkillLifecycleCommands::SuiteDigest { source } = &command {
        let suite = read_suite(source).await?;
        return Ok(serde_json::json!({"skill_id":suite.suite().skill_id,"digest":suite.digest()}).to_string());
    }
    let Some(service) = service else {
        // Disabled: nothing was opened. Status says so; the rest refuses.
        if matches!(command, SkillLifecycleCommands::Status) {
            return Ok(format!(
                "Skill lifecycle: disabled (configured mode: {:?}, owner scope: {}). Set [skills_lifecycle] enabled = true to use it.",
                config.skills_lifecycle.mode,
                config.skills_lifecycle.owner_scope.as_deref().unwrap_or("not set")
            ));
        }
        bail!("the skill lifecycle is disabled; set [skills_lifecycle] enabled = true");
    };
    match command {
        SkillLifecycleCommands::Experiment { command } => {
            Box::pin(experiment::dispatch(command, service, config)).await
        }
        SkillLifecycleCommands::SuiteDigest { source } => {
            let suite = read_suite(&source).await?;
            Ok(serde_json::json!({"skill_id":suite.suite().skill_id,"digest":suite.digest()}).to_string())
        }
        SkillLifecycleCommands::InstallSuite { source } => {
            let suite = read_suite(&source).await?;
            let digest = suite.digest().to_owned();
            blocking(&service, move |service| service.install_operator_suite(&suite)).await?;
            Ok(serde_json::json!({"installed_suite":digest}).to_string())
        }
        SkillLifecycleCommands::BootstrapSuite { skill, out, register } => {
            use crate::config::manage::{ApplyOptions, ConfigActor, ConfigChange, ConfigTransactions};
            use crate::config::skills_lifecycle::SkillSuiteRegistration;
            let skill_id = SkillId::parse(&skill).context("invalid --skill")?;
            let skill_for_gen = skill_id.clone();
            let frozen = blocking(&service, move |svc| svc.bootstrap_skill_suite(&skill_for_gen)).await?;
            let dest = out.map_or_else(
                || {
                    config
                        .workspace_dir
                        .join("self/suites")
                        .join(format!("{skill_id}.json"))
                },
                std::path::PathBuf::from,
            );
            let dest_for_write = dest.clone();
            let frozen_for_write = frozen.clone();
            crate::runtime::blocking::spawn_blocking(move || {
                crate::skills::lifecycle::write_suite_json_private(&dest_for_write, &frozen_for_write)
            })
            .await
            .context("suite write worker failed")??;

            let digest = frozen.digest().to_owned();
            let mut installed = false;
            if register {
                let mut updated = config.clone();
                if let Some(existing) = updated
                    .skills_lifecycle
                    .suites
                    .iter_mut()
                    .find(|entry| entry.skill_id == skill_id.as_str())
                {
                    existing.suite_digest.clone_from(&digest);
                } else {
                    updated.skills_lifecycle.suites.push(SkillSuiteRegistration {
                        skill_id: skill_id.to_string(),
                        suite_digest: digest.clone(),
                    });
                }
                let tx = ConfigTransactions::new(crate::config::new_shared(config.clone())).deferring_activation();
                let plan = tx.plan(ConfigChange::Structured(Box::new(updated.clone()))).await?;
                let revision = plan.planned_revision().map(str::to_owned);
                tx.apply(
                    plan,
                    ConfigActor::Cli,
                    ApplyOptions {
                        expected_revision: revision.as_deref(),
                        confirm_high_risk: true,
                        confirmed_revision: revision.as_deref(),
                    },
                )
                .await?;
                if let Some(refreshed_service) = open_service(&updated.workspace_dir, &updated.skills_lifecycle)? {
                    let frozen_install = frozen.clone();
                    blocking(&refreshed_service, move |svc| {
                        svc.install_operator_suite(&frozen_install)
                    })
                    .await?;
                    installed = true;
                }
            }
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "skill_id": skill_id,
                "suite_digest": digest,
                "path": dest.display().to_string(),
                "registered_in_config": register,
                "installed_in_store": installed,
                "validation_cases": frozen.cases_of(crate::skills::lifecycle::EvalSplit::Validation).count(),
                "holdout_cases": frozen.cases_of(crate::skills::lifecycle::EvalSplit::Holdout).count(),
            }))?)
        }
        SkillLifecycleCommands::Review { proposal_id } => {
            let review = blocking(&service, move |service| {
                service.review_source(&proposal_id, "PRXOperator")
            })
            .await?;
            Ok(serde_json::to_string_pretty(
                &serde_json::json!({"review":review.record,"proposal":review.proposal}),
            )?)
        }
        SkillLifecycleCommands::Evaluate { proposal_id } => {
            use crate::skills::lifecycle::{AccountingOwner, AgentCaseExecutor, EvalSplit, EvaluationPin};
            let id = proposal_id.clone();
            blocking(&service, move |service| {
                service.begin_evaluation(&id, "operator paired validation and holdout")
            })
            .await?;
            let scratch = tempfile::Builder::new()
                .prefix("prx-skill-eval-")
                .tempdir_in(&config.workspace_dir)?;
            let executor = AgentCaseExecutor::new(
                config.clone(),
                scratch.path().to_path_buf(),
                0.0,
                AccountingOwner::new(config.workspace_dir.clone()),
            );
            let cancel = tokio_util::sync::CancellationToken::new();
            let cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, cancel.clone())?;
            let mut evaluations = Vec::new();
            let outcome = cleanup
                .run(async {
                    let mut pins = Vec::new();
                    for split in [EvalSplit::Validation, EvalSplit::Holdout] {
                        let recorded = service.evaluate(&proposal_id, split, &executor, &cancel).await?;
                        pins.push(EvaluationPin {
                            evaluation_id: recorded.receipt.record_id.clone(),
                            receipt_digest: recorded.receipt_digest.clone(),
                        });
                        evaluations.push(
                            serde_json::json!({"receipt":recorded.receipt,"receipt_digest":recorded.receipt_digest}),
                        );
                    }
                    let id = proposal_id.clone();
                    blocking(&service, move |service| {
                        service.finish_evaluation(&id, "paired validation and holdout recorded")
                    })
                    .await?;
                    Ok::<_, anyhow::Error>(service.gate(&proposal_id, &pins, None, &cancel).await?)
                })
                .await?;
            Ok(serde_json::to_string_pretty(
                &serde_json::json!({"evaluations":evaluations,
                "gate":outcome.gate.decision,"gate_digest":outcome.gate.digest,"proposal":outcome.proposal,"published":false}),
            )?)
        }
        SkillLifecycleCommands::ProposeScript {
            source,
            script,
            instructions,
        } => {
            anyhow::ensure!(
                config.skills_lifecycle.allow_executable_proposals,
                "script proposals require skills_lifecycle.allow_executable_proposals = true"
            );
            let model = crate::runtime::evolution_model::EvolutionModel::from_config(
                config,
                crate::runtime::evolution_model::EvolutionPurpose::ScriptProposer,
            )?;
            let proposal =
                crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())?
                    .run(service.propose_script(source.into(), script, instructions, model.as_ref()))
                    .await?;
            Ok(serde_json::to_string_pretty(&proposal)?)
        }
        SkillLifecycleCommands::ImportExecutable { source, reviewed } => {
            let reviewed = RevisionId::parse(&reviewed).context("invalid --reviewed bundle hash")?;
            let outcome = blocking(&service, move |s| {
                s.import_executable(std::path::Path::new(&source), &reviewed)
            })
            .await?;
            Ok(format!(
                "Imported reviewed executable skill {} as revision {} at generation {}.",
                outcome.skill_id, outcome.revision_id, outcome.generation
            ))
        }
        SkillLifecycleCommands::SynthesizeExecutable {
            pattern,
            skill,
            kind,
            publish,
        } => {
            use crate::skills::lifecycle::{
                L3BundleKind, PatternId, l3_synthesis::synthesize_executable_skill_with_kind,
                run_l3_missing_skill_synthesis_cycle,
            };
            anyhow::ensure!(
                config.skills_lifecycle.allow_executable_proposals,
                "L3 executable synthesis requires `[skills_lifecycle] allow_executable_proposals = true`"
            );
            let bundle_kind = match kind {
                L3BundleKindArg::Script => L3BundleKind::Script,
                L3BundleKindArg::MultiFile => L3BundleKind::MultiFile,
                L3BundleKindArg::Mcp => L3BundleKind::Mcp,
            };
            if let Some(raw_id) = pattern {
                let pattern_id = PatternId::parse(&raw_id).context("invalid --pattern id")?;
                let loaded = blocking(&service, move |svc| svc.read_missing_skill_pattern(&pattern_id)).await?;
                let outcome = synthesize_executable_skill_with_kind(
                    config,
                    &service,
                    &loaded,
                    skill.as_deref(),
                    bundle_kind,
                    publish,
                )
                .await?;
                if outcome.gate_denied {
                    bail!(
                        "L3 executable synthesis blocked by autonomy SideEffectGate: {}",
                        outcome
                            .gate_reason
                            .unwrap_or_else(|| "high-risk operation denied".to_string())
                    );
                }
                if !outcome.qa_passed {
                    bail!(
                        "L3 executable synthesis rejected by xin/coord real-runtime qa_gate: {}",
                        outcome.qa_summary
                    );
                }
                Ok(serde_json::to_string_pretty(&outcome)?)
            } else if bundle_kind == L3BundleKind::Script {
                let cycle = run_l3_missing_skill_synthesis_cycle(config, &service, publish).await?;
                Ok(serde_json::to_string_pretty(&cycle)?)
            } else {
                let patterns = blocking(&service, move |svc| svc.active_missing_skill_patterns()).await?;
                let Some(first) = patterns.into_iter().next() else {
                    bail!(
                        "no eligible MissingSkill pattern found for `--kind {}` synthesis",
                        bundle_kind.as_str()
                    );
                };
                let outcome = synthesize_executable_skill_with_kind(
                    config,
                    &service,
                    &first,
                    skill.as_deref(),
                    bundle_kind,
                    publish,
                )
                .await?;
                if outcome.gate_denied {
                    bail!(
                        "L3 executable synthesis blocked by autonomy SideEffectGate: {}",
                        outcome
                            .gate_reason
                            .unwrap_or_else(|| "high-risk operation denied".to_string())
                    );
                }
                if !outcome.qa_passed {
                    bail!(
                        "L3 executable synthesis rejected by xin/coord real-runtime qa_gate: {}",
                        outcome.qa_summary
                    );
                }
                Ok(serde_json::to_string_pretty(&outcome)?)
            }
        }
        SkillLifecycleCommands::Tick => {
            let summary = crate::skills::lifecycle_runtime::run_scheduled_lifecycle_automation(config).await?;
            Ok(serde_json::to_string_pretty(&summary)?)
        }
        SkillLifecycleCommands::Status => {
            let status = blocking(&service, |s| s.status()).await?;
            Ok(render_status(&status))
        }
        SkillLifecycleCommands::List { skill } => {
            let skill = skill
                .map(|id| SkillId::parse(&id))
                .transpose()
                .context("invalid --skill")?;
            let proposals = blocking(&service, move |s| s.list_proposals(skill.as_ref())).await?;
            Ok(render_list(&proposals))
        }
        SkillLifecycleCommands::Inspect { proposal_id } => {
            let detail = blocking(&service, move |s| s.inspect_proposal(&proposal_id)).await?;
            Ok(serde_json::to_string_pretty(&detail)?)
        }
        SkillLifecycleCommands::Publish { proposal_id } => {
            let outcome = blocking(&service, move |s| s.publish(&proposal_id)).await?;
            Ok(format!(
                "Published proposal {} as revision {} at generation {}.",
                outcome.proposal.proposal_id,
                outcome.transaction.entry.candidate_revision_id,
                outcome.transaction.entry.new_generation
            ))
        }
        SkillLifecycleCommands::Cancel { proposal_id, reason } => {
            let reason = reason.unwrap_or_else(|| "cancelled by the operator".to_string());
            let proposal = blocking(&service, move |s| s.cancel(&proposal_id, &reason)).await?;
            Ok(format!(
                "Proposal {} is {}.",
                proposal.proposal_id,
                proposal.status.as_str()
            ))
        }
        SkillLifecycleCommands::Rollback {
            skill,
            revision,
            expected_generation,
        } => {
            let skill = SkillId::parse(&skill).context("invalid --skill")?;
            let revision = RevisionId::parse(&revision).context("invalid --revision")?;
            let outcome = blocking(&service, move |s| s.rollback(&skill, &revision, expected_generation)).await?;
            Ok(format!(
                "Rolled {} back to revision {} at generation {}{}.",
                outcome.entry.skill_id,
                outcome.entry.candidate_revision_id,
                outcome.entry.new_generation,
                if outcome.replayed { " (already done)" } else { "" }
            ))
        }
        SkillLifecycleCommands::ForceClose {
            proposal_id,
            reason,
            outcome,
        } => {
            let outcome = match outcome {
                ForceCloseArg::Failed => ForceClose::Failed,
                ForceCloseArg::Stale => ForceClose::Stale,
            };
            let proposal = blocking(&service, move |s| s.force_close(&proposal_id, &reason, outcome)).await?;
            if proposal.status == crate::skills::lifecycle::ProposalStatus::Committed {
                return Ok(format!(
                    "Proposal {} was already published; recorded Committed. The active binding was not changed.",
                    proposal.proposal_id
                ));
            }
            Ok(format!(
                "Proposal {} force-closed as {}. The active binding was not changed.",
                proposal.proposal_id,
                proposal.status.as_str()
            ))
        }
    }
}

/// Runs a blocking service call on the blocking pool and words a refusal for
/// the operator.
async fn blocking<T, F>(service: &Arc<SkillsLifecycleService>, call: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&SkillsLifecycleService) -> Result<T, ServiceError> + Send + 'static,
{
    let service = Arc::clone(service);
    let result = crate::runtime::blocking::spawn_blocking(move || call(&service))
        .await
        .context("the lifecycle worker failed")?;
    result.map_err(|error| {
        if error.is_retryable() {
            anyhow::anyhow!("{error} (retryable: another PRX process holds the lifecycle lock)")
        } else {
            anyhow::anyhow!("{error}")
        }
    })
}

fn render_status(status: &LifecycleStatus) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Skill lifecycle: {} (mode: {}, owner scope: {})",
        if status.enabled { "enabled" } else { "disabled" },
        status.mode,
        status.owner_scope
    );
    match &status.publication_block {
        Some(reason) => {
            let _ = writeln!(out, "Publication: blocked, {reason}");
        }
        None => {
            let _ = writeln!(out, "Publication: allowed under the configured policy");
        }
    }
    let _ = writeln!(out, "Registered suites: {}", status.registered_suites);
    let _ = writeln!(
        out,
        "Limits: {} concurrent evaluation(s), {} proposal(s) per cycle, {} edit tokens, {:.0}% edit fraction",
        status.limits.max_concurrent_evaluations,
        status.limits.max_proposals_per_cycle,
        status.limits.max_edit_tokens,
        status.limits.max_edit_fraction * 100.0
    );
    if status.proposals_by_status.is_empty() {
        let _ = writeln!(out, "Proposals: none");
    } else {
        let counts: Vec<String> = status
            .proposals_by_status
            .iter()
            .map(|(state, count)| format!("{state}={count}"))
            .collect();
        let _ = writeln!(out, "Proposals: {}", counts.join(", "));
    }
    if status.unreadable_proposals > 0 {
        let _ = writeln!(out, "Unreadable proposal records: {}", status.unreadable_proposals);
    }
    match &status.last_startup {
        None => {
            let _ = writeln!(
                out,
                "Startup recovery: not run in this process (the daemon runs it at start)"
            );
        }
        Some(startup) => {
            let _ = writeln!(
                out,
                "Startup recovery: {} committed, {} aborted, {} finalized, {} interrupted, {} skipped",
                startup.transactions_committed,
                startup.transactions_aborted,
                startup.finalized_proposals,
                startup.interrupted_proposals,
                startup.skipped_total
            );
            for skipped in &startup.skipped {
                let _ = writeln!(out, "  skipped {}: {}", skipped.proposal_id, skipped.reason);
            }
            for warning in &startup.warnings {
                let _ = writeln!(out, "  warning: {warning}");
            }
        }
    }
    out.trim_end().to_string()
}

fn render_list(proposals: &[ProposalSummary]) -> String {
    if proposals.is_empty() {
        return "No proposals.".to_string();
    }
    let mut out = String::new();
    for proposal in proposals {
        let _ = write!(
            out,
            "{}  {}  {}  next: {}",
            proposal.proposal_id, proposal.skill_id, proposal.status, proposal.next
        );
        if let Some(blocked) = &proposal.blocked_by {
            let _ = write!(out, "  blocked: {blocked}");
        }
        out.push('\n');
    }
    out.trim_end().to_string()
}

async fn read_suite(source: &str) -> Result<crate::skills::lifecycle::FrozenSuite> {
    let source = source.to_owned();
    tokio::task::spawn_blocking(move || -> Result<_> {
        use std::io::Read;
        let file = std::fs::File::open(source)?;
        let mut bytes = Vec::new();
        file.take(204_801).read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() <= 204_800, "suite exceeds 200 KiB");
        let suite: crate::skills::lifecycle::EvalSuite = serde_json::from_slice(&bytes)?;
        Ok(suite.freeze()?)
    })
    .await?
}
