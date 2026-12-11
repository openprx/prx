//! Evolution scheduling enters the same owner-scoped proposal store as manual
//! lifecycle work. The general evolution judge cannot publish these drafts.

use super::{ServiceError, SkillProposal, SkillsLifecycleService};
use crate::skills::lifecycle::{
    MAX_PROPOSAL_PATTERNS, ProposeOutcome, ProposeRequest, ProposerBudget, ProposerModel, propose_revision,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// A display name authenticated by an active binding's pinned revision.
pub(crate) struct ManagedPromptTarget {
    pub(crate) name: String,
}

impl SkillsLifecycleService {
    /// Discover eligible prompts in the store's stable skill-id order.
    pub(crate) fn managed_prompt_targets(&self) -> Result<Vec<ManagedPromptTarget>, ServiceError> {
        self.require_enabled()?;
        let (proposals, _) = self.store.list_proposals_lenient()?;
        let patterns = self.store.active_patterns()?;
        let mut targets = Vec::new();
        for binding in self.store.list_active_bindings()? {
            if !binding.enabled
                || self.settings.suites.suite_for(&binding.skill_id).is_none()
                || proposals
                    .iter()
                    .any(|p| p.skill_id == binding.skill_id && p.status.is_live())
                || !patterns
                    .iter()
                    .any(|p| p.skill_id.as_ref() == Some(&binding.skill_id) && p.usable_for_proposal())
            {
                continue;
            }
            let revision =
                self.store
                    .pinned_revision_record(&binding.skill_id, &binding.revision_id, &binding.record_digest)?;
            targets.push(ManagedPromptTarget {
                name: revision.display_name,
            });
        }
        Ok(targets)
    }

    /// Retain terminal recording and the physical/cleanup owners across a
    /// dropped foreground call. Both ordinary evolution and M1 use this seam.
    pub(super) async fn owned_propose_revision(
        &self,
        request: ProposeRequest,
        model: Arc<dyn ProposerModel>,
        cancel: &CancellationToken,
    ) -> Result<ProposeOutcome, ServiceError> {
        Ok(if let Some(owner) = crate::runtime::turn_cleanup::current_tracker() {
            // Retain the proposal until its cancelled or completed record is
            // durable, even if the foreground caller is dropped.
            let child_cancel = cancel.child_token();
            let _cancel_on_drop = child_cancel.clone().drop_guard();
            let ticket = owner
                .register(child_cancel.clone())
                .map_err(|error| ServiceError::Worker(error.to_string()))?;
            let store = Arc::clone(&self.store);
            let envelope = crate::runtime::evolution_model::current_envelope();
            let experiment_stage = crate::runtime::experiment_stage::current();
            tokio::spawn(async move {
                let outcome = crate::runtime::evolution_model::retain_envelope(
                    envelope,
                    crate::runtime::experiment_stage::retain(
                        experiment_stage,
                        owner.scope(propose_revision(store, request, model.as_ref(), &child_cancel)),
                    ),
                )
                .await;
                ticket.finish(outcome.is_ok());
                outcome
            })
            .await
            .map_err(|error| ServiceError::Worker(error.to_string()))??
        } else {
            propose_revision(Arc::clone(&self.store), request, model.as_ref(), cancel).await?
        })
    }

    /// Stage a revision of a managed instruction document using verified
    /// lifecycle evidence. The supplied projection must still match the
    /// authoritative baseline before any model call is made.
    pub(crate) async fn propose_prompt_revision(
        &self,
        name: &str,
        expected_content: &str,
        request_id: String,
        budget: ProposerBudget,
        model: Arc<dyn ProposerModel>,
        cancel: &CancellationToken,
    ) -> Result<(SkillProposal, String), ServiceError> {
        self.require_enabled()?;
        if cancel.is_cancelled() {
            return Err(ServiceError::Settings(
                "evolution proposal cancelled before preparation".into(),
            ));
        }
        let store = Arc::clone(&self.store);
        let name = name.to_string();
        let expected = expected_content.to_string();
        let request = crate::runtime::blocking::spawn_blocking(move || {
            let (binding, _) = store
                .find_binding_by_name(&name)?
                .ok_or_else(|| super::LifecycleError::ProposalRefused("the prompt is not a managed skill".into()))?;
            let baseline =
                store.read_revision(&binding.skill_id, &binding.revision_id, Some(&binding.record_digest))?;
            if baseline.bundle.file("SKILL.md").map(|file| file.bytes()) != Some(expected.as_bytes()) {
                return Err(super::LifecycleError::ProposalRefused(
                    "the prompt projection differs from its active revision; repair it before proposing".into(),
                ));
            }
            let pattern_ids = store
                .active_patterns()?
                .into_iter()
                .filter(|pattern| pattern.skill_id.as_ref() == Some(&binding.skill_id) && pattern.usable_for_proposal())
                .take(MAX_PROPOSAL_PATTERNS)
                .map(|pattern| pattern.pattern_id)
                .collect();
            Ok(ProposeRequest {
                request_id,
                skill_id: binding.skill_id,
                pattern_ids,
                budget,
            })
        })
        .await
        .map_err(|error| ServiceError::Worker(error.to_string()))??;
        let outcome = self.owned_propose_revision(request, model, cancel).await?;
        let proposal = match outcome {
            ProposeOutcome::Staged(proposal) | ProposeOutcome::Reused(proposal)
                if proposal.candidate_revision.is_some() =>
            {
                proposal
            }
            other => {
                return Err(ServiceError::Settings(match other {
                    ProposeOutcome::Suppressed { .. } => "equivalent lifecycle proposal suppressed".into(),
                    ProposeOutcome::Failed(proposal)
                    | ProposeOutcome::Cancelled(proposal)
                    | ProposeOutcome::Stale(proposal)
                    | ProposeOutcome::Staged(proposal)
                    | ProposeOutcome::Reused(proposal) => format!(
                        "lifecycle proposal {} ended {}; inspect its durable record",
                        proposal.proposal_id,
                        proposal.status.as_str()
                    ),
                }));
            }
        };
        let store = Arc::clone(&self.store);
        let id = proposal.proposal_id.clone();
        let content = crate::runtime::blocking::spawn_blocking(move || {
            let bundle = store.read_candidate_bundle(&id)?;
            let file = bundle.file("SKILL.md").ok_or_else(|| {
                super::LifecycleError::ProposalRefused("candidate has no instruction document".into())
            })?;
            String::from_utf8(file.bytes().to_vec())
                .map_err(|_| super::LifecycleError::ProposalRefused("candidate instructions are not UTF-8".into()))
        })
        .await
        .map_err(|error| ServiceError::Worker(error.to_string()))??;
        Ok((proposal, content))
    }

    /// Synthesize and freeze a deterministic 6-case (`3 Validation + 3 Holdout`)
    /// evaluation suite from the skill's active revision and consolidated patterns.
    pub fn bootstrap_skill_suite(
        &self,
        skill_id: &crate::skills::lifecycle::SkillId,
    ) -> Result<crate::skills::lifecycle::FrozenSuite, ServiceError> {
        self.require_enabled()?;
        let seed = crate::skills::lifecycle::SuiteSeedSpec::from_store(&self.store, skill_id)?;
        Ok(crate::skills::lifecycle::synthesize_frozen_suite(&seed)?)
    }

    /// Scan `<workspace>/self/suites/*.json` and `<workspace>/suites/*.json`,
    /// automatically installing any suite whose frozen SHA-256 digest matches
    /// the operator-registered `[skills_lifecycle.suites]` entry for its skill.
    pub fn sync_registered_workspace_suites(&self, workspace_dir: &std::path::Path) -> Result<usize, ServiceError> {
        self.require_enabled()?;
        if self.settings.suites.is_empty() {
            return Ok(0);
        }
        let mut installed = 0_usize;
        for path in crate::skills::lifecycle::discover_workspace_suite_files(workspace_dir) {
            let frozen = match crate::skills::lifecycle::read_frozen_suite_file(&path) {
                Ok(suite) => suite,
                Err(error) => {
                    tracing::warn!(
                        path = %path.display(),
                        %error,
                        "skipped invalid workspace evaluation suite JSON"
                    );
                    continue;
                }
            };
            let skill = &frozen.suite().skill_id;
            if self.settings.suites.suite_for(skill) != Some(frozen.digest()) {
                continue;
            }
            if self.store.read_suite(frozen.digest()).is_ok() {
                continue;
            }
            self.install_operator_suite(&frozen)?;
            installed += 1;
        }
        Ok(installed)
    }

    /// Run one bounded automatic experience-to-pattern consolidation pass.
    pub fn auto_consolidate_experiences(&self) -> Result<crate::skills::lifecycle::AutoConsolidationReport, ServiceError> {
        self.require_enabled()?;
        Ok(self.store.auto_consolidate_experiences()?)
    }

    /// Run deterministic source review on newly staged `Draft` proposals (up to
    /// `limits.max_proposals_per_cycle`), and transition reviewed proposals into
    /// `Evaluating` when `mode >= Shadow` and the governing suite is installed.
    pub fn auto_advance_draft_reviews(&self) -> Result<usize, ServiceError> {
        self.require_enabled()?;
        let limit = usize::try_from(self.settings.limits.max_proposals_per_cycle.max(1)).unwrap_or(1);
        let (proposals, _) = self.store.list_proposals_lenient()?;
        let mut reviewed = 0_usize;

        for proposal in proposals
            .into_iter()
            .filter(|item| item.status == crate::skills::lifecycle::ProposalStatus::Draft && item.candidate_revision.is_some())
            .take(limit)
        {
            let outcome = match self.review_source(&proposal.proposal_id, "auto_lifecycle_tick") {
                Ok(outcome) => outcome,
                Err(error) => {
                    tracing::warn!(
                        proposal_id = %proposal.proposal_id,
                        %error,
                        "automatic source review deferred"
                    );
                    continue;
                }
            };
            reviewed += 1;

            if outcome.record.passed
                && self.settings.mode >= super::LifecycleMode::Shadow
                && let Some(suite_digest) = self.settings.suites.suite_for(&proposal.skill_id)
                && self.store.read_suite(suite_digest).is_ok()
            {
                if let Err(error) = self.begin_evaluation(&proposal.proposal_id, "auto_lifecycle_tick") {
                    tracing::debug!(
                        proposal_id = %proposal.proposal_id,
                        %error,
                        "proposal remained in SourceReviewed awaiting evaluation capacity"
                    );
                }
            }
        }

        Ok(reviewed)
    }

    /// Monitor published `Auto`-mode revisions against post-publication task terminals,
    /// rolling back to `baseline_revision` when a newly published revision accumulates
    /// at least 3 attributable failures across 2+ distinct tasks with >= 75% failure rate.
    pub fn auto_rollback_regressed_publications(&self) -> Result<usize, ServiceError> {
        use crate::skills::lifecycle::{ExperienceOutcome, ProposalStatus};

        if self.settings.publication_block().is_some() {
            return Ok(0);
        }
        let experiences = self.store.list_learning_experiences()?;
        if experiences.len() < 3 {
            return Ok(0);
        }
        let (proposals, _) = self.store.list_proposals_lenient()?;
        let mut rolled_back = 0_usize;

        for binding in self.store.list_active_bindings()? {
            if !binding.enabled {
                continue;
            }
            let Some(published_proposal) = proposals.iter().rev().find(|proposal| {
                proposal.skill_id == binding.skill_id
                    && matches!(proposal.status, ProposalStatus::Committed | ProposalStatus::Monitored)
                    && proposal
                        .publication
                        .as_ref()
                        .is_some_and(|pub_rec| pub_rec.revision_id == binding.revision_id)
                    && proposal.baseline_revision.is_some()
            }) else {
                continue;
            };
            let Some(baseline_rev) = published_proposal.baseline_revision.as_ref() else {
                continue;
            };
            let committed_at = published_proposal
                .publication
                .as_ref()
                .map(|pub_rec| pub_rec.committed_at);

            let mut post_failures = 0_usize;
            let mut post_successes = 0_usize;
            let mut failed_tasks = std::collections::BTreeSet::new();

            for exp in &experiences {
                if !exp.used_skills().contains(&&binding.skill_id) {
                    continue;
                }
                let Some(terminal) = exp.terminal.as_ref() else {
                    continue;
                };
                if let Some(since) = committed_at
                    && terminal.joined_at < since
                {
                    continue;
                }
                let hydrated_current = exp
                    .hydration_receipts
                    .iter()
                    .any(|r| r.skill_id == binding.skill_id && r.revision_id == binding.revision_id);
                if !hydrated_current {
                    continue;
                }
                match terminal.outcome {
                    ExperienceOutcome::Success => post_successes += 1,
                    ExperienceOutcome::Failure
                        if terminal.facts.failure_attributable_to(&binding.skill_id, &binding.revision_id) =>
                    {
                        post_failures += 1;
                        failed_tasks.insert(exp.task_id.clone());
                    }
                    _ => {}
                }
            }

            let total = post_failures + post_successes;
            if post_failures >= 3 && failed_tasks.len() >= 2 && post_failures * 4 >= total * 3 {
                match self.rollback(&binding.skill_id, baseline_rev, binding.generation) {
                    Ok(_) => {
                        if published_proposal.status == ProposalStatus::Committed {
                            let _ = self.store.advance_proposal(
                                &published_proposal.proposal_id,
                                ProposalStatus::Monitored,
                                "entered post-publication regression monitor",
                            );
                        }
                        let _ = self.store.advance_proposal(
                            &published_proposal.proposal_id,
                            ProposalStatus::RolledBack,
                            "auto_rollback: attributable post-publication failure rate exceeded 75%",
                        );
                        tracing::warn!(
                            skill_id = %binding.skill_id,
                            regressed_revision = %binding.revision_id,
                            restored_revision = %baseline_rev,
                            post_failures,
                            post_successes,
                            "rolled back regressed skill revision to verified baseline"
                        );
                        rolled_back += 1;
                    }
                    Err(error) => {
                        tracing::warn!(
                            skill_id = %binding.skill_id,
                            %error,
                            "automatic regression rollback deferred"
                        );
                    }
                }
            }
        }

        Ok(rolled_back)
    }
}
