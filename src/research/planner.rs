//! B2.07 Budgeted Next-Round Research Planner.
//!
//! Selects the next A-stage edit or B-stage modular recipe strictly within an explicit allowed
//! operation set, remaining budget, max rounds, wall-clock ceiling, and no-progress stopping rules:
//! - Eliminates invalid, budget-violating, evaluator-mutating, sealed-feedback, failed-duplicate,
//!   and protected-domain-regressed candidates first.
//! - Retains the non-dominated Pareto front across `(quality_gain, cost, size, latency)`.
//! - Ranks candidates preferring experiments that distinguish competing hypotheses per unit cost.
//! - Tracks negative failure memory to prevent repeatedly burning budget on identical failures.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::research::{ResearchErrorCode, canonical_serialize_sha256};

/// Explicit allowlisted A-stage structural edits and B-stage modular recipes.
/// Notice: mutating evaluators, verifiers, or sealed datasets is intentionally unrepresentable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchOperationKind {
    // Stage A edits
    StageAPruneExperts,
    StageAShrinkChannels,
    StageAApplyBridge,
    StageATuneRecoveryRecipe,
    // Stage B modular recipes
    StageBSubnetSampling,
    StageBDistillationWeights,
    StageBBudgetRouter,
}

/// Policy bounding what the planner may propose and when it MUST stop.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannerPolicy {
    pub allowed_operations: BTreeSet<ResearchOperationKind>,
    pub max_rounds: u32,
    pub max_total_cost_minor_units: u64,
    pub max_total_gpu_secs: u64,
    pub max_wall_secs: u64,
    pub max_no_progress_rounds: u32,
    pub min_marginal_gain: f64,
    pub max_protected_domain_regression: f64,
    pub min_dev_samples_required: usize,
}

impl Default for PlannerPolicy {
    fn default() -> Self {
        Self {
            allowed_operations: BTreeSet::from([
                ResearchOperationKind::StageAPruneExperts,
                ResearchOperationKind::StageAShrinkChannels,
                ResearchOperationKind::StageATuneRecoveryRecipe,
                ResearchOperationKind::StageBSubnetSampling,
                ResearchOperationKind::StageBDistillationWeights,
                ResearchOperationKind::StageBBudgetRouter,
            ]),
            max_rounds: 5,
            max_total_cost_minor_units: 0,
            max_total_gpu_secs: 0,
            max_wall_secs: 3600,
            max_no_progress_rounds: 2,
            min_marginal_gain: 0.005,
            max_protected_domain_regression: 0.0,
            min_dev_samples_required: 1,
        }
    }
}

/// Candidate next-round experiment evaluated by [`BudgetedResearchPlanner`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannerCandidate {
    pub candidate_id: String,
    pub parent_hypothesis_digest: String,
    pub operation: ResearchOperationKind,
    pub changed_factor: String,
    pub parameters: BTreeMap<String, String>,
    pub target_paths: Vec<String>,
    pub estimated_cost_minor_units: u64,
    pub estimated_gpu_secs: u64,
    pub estimated_quality_gain: f64,
    pub estimated_size_bytes: u64,
    pub estimated_latency_ms: u64,
    pub protected_domain_delta: f64,
    pub distinguishes_competing_hypotheses: bool,
    pub uses_sealed_feedback: bool,
    pub targets_evaluator_or_verifier: bool,
    pub falsifiable_outcome: String,
}

impl PlannerCandidate {
    /// Deterministic parameter fingerprint used by negative failure memory to prevent retries.
    pub fn canonical_param_digest(&self) -> Result<String> {
        #[derive(Serialize)]
        struct ParamKey<'a> {
            operation: ResearchOperationKind,
            changed_factor: &'a str,
            parameters: &'a BTreeMap<String, String>,
        }
        canonical_serialize_sha256(&ParamKey {
            operation: self.operation,
            changed_factor: self.changed_factor.trim(),
            parameters: &self.parameters,
        })
    }
}

/// Rejected candidate and exact rejection reason recorded for auditability.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedCandidate {
    pub candidate_id: String,
    pub code: ResearchErrorCode,
    pub reason: String,
}

/// Negative failure memory item preventing repeated failed parameter sweeps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannerFailureRecord {
    pub param_digest: String,
    pub operation: ResearchOperationKind,
    pub reason: String,
    pub failed_round: u32,
}

/// Cumulative state across automatic development rounds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlannerLoopState {
    pub rounds_completed: u32,
    pub spent_cost_minor_units: u64,
    pub outstanding_cost_minor_units: u64,
    pub spent_gpu_secs: u64,
    pub elapsed_wall_secs: u64,
    pub consecutive_no_progress_rounds: u32,
    pub best_dev_metric: f64,
    pub available_dev_samples: usize,
    pub failed_memory: BTreeMap<String, PlannerFailureRecord>,
    pub attempted_param_digests: BTreeSet<String>,
}

impl Default for PlannerLoopState {
    fn default() -> Self {
        Self {
            rounds_completed: 0,
            spent_cost_minor_units: 0,
            outstanding_cost_minor_units: 0,
            spent_gpu_secs: 0,
            elapsed_wall_secs: 0,
            consecutive_no_progress_rounds: 0,
            best_dev_metric: 0.0,
            available_dev_samples: 10,
            failed_memory: BTreeMap::new(),
            attempted_param_digests: BTreeSet::new(),
        }
    }
}

/// Explicit stopping reason emitted when the planner halts cleanly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlannerStopReason {
    MaxRoundsReached,
    BudgetExhausted,
    WallTimeExceeded,
    NoProgressLimitReached,
    InsufficientDevData,
    NoValidCandidateRemaining,
}

/// Decision returned by [`BudgetedResearchPlanner::plan_next_round`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PlannerDecision {
    RunNext {
        round: u32,
        selected: Box<PlannerCandidate>,
        param_digest: String,
        pareto_front_ids: Vec<String>,
        rejected: Vec<RejectedCandidate>,
        rationale: String,
    },
    Stop {
        reason: PlannerStopReason,
        rejected: Vec<RejectedCandidate>,
        rationale: String,
    },
}

/// Result of executing one simulated/dev round fed back into [`PlannerLoopState`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DevRoundObservation {
    pub param_digest: String,
    pub operation: ResearchOperationKind,
    pub succeeded: bool,
    pub dev_metric: f64,
    pub actual_cost_minor_units: u64,
    pub actual_gpu_secs: u64,
    pub wall_secs: u64,
    pub failure_reason: Option<String>,
}

/// Full trace of an automatic multi-round development run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlannerAutoRunTrace {
    pub executed_rounds: Vec<String>,
    pub stop_reason: PlannerStopReason,
    pub final_state: PlannerLoopState,
}

/// Budgeted next-round planner enforcing scientific hygiene, Pareto filtering, and stopping rules.
pub struct BudgetedResearchPlanner {
    policy: PlannerPolicy,
}

impl BudgetedResearchPlanner {
    #[must_use]
    pub const fn new(policy: PlannerPolicy) -> Self {
        Self { policy }
    }

    /// Inspect stopping conditions, filter invalid candidates, compute the Pareto front, and
    /// choose the highest-value next candidate (or stop cleanly with an explicit reason).
    pub fn plan_next_round(
        &self,
        state: &PlannerLoopState,
        candidates: &[PlannerCandidate],
    ) -> Result<PlannerDecision> {
        if state.rounds_completed >= self.policy.max_rounds {
            return Ok(PlannerDecision::Stop {
                reason: PlannerStopReason::MaxRoundsReached,
                rejected: Vec::new(),
                rationale: format!(
                    "completed {}/{} maximum allowed dev rounds",
                    state.rounds_completed, self.policy.max_rounds
                ),
            });
        }
        if state.elapsed_wall_secs >= self.policy.max_wall_secs {
            return Ok(PlannerDecision::Stop {
                reason: PlannerStopReason::WallTimeExceeded,
                rejected: Vec::new(),
                rationale: format!(
                    "elapsed wall time {}s reached ceiling {}s",
                    state.elapsed_wall_secs, self.policy.max_wall_secs
                ),
            });
        }
        if state.consecutive_no_progress_rounds >= self.policy.max_no_progress_rounds {
            return Ok(PlannerDecision::Stop {
                reason: PlannerStopReason::NoProgressLimitReached,
                rejected: Vec::new(),
                rationale: format!(
                    "reached {} consecutive no-progress rounds (limit {})",
                    state.consecutive_no_progress_rounds, self.policy.max_no_progress_rounds
                ),
            });
        }
        if state.available_dev_samples < self.policy.min_dev_samples_required {
            return Ok(PlannerDecision::Stop {
                reason: PlannerStopReason::InsufficientDevData,
                rejected: Vec::new(),
                rationale: format!(
                    "only {} dev samples available (minimum required {})",
                    state.available_dev_samples, self.policy.min_dev_samples_required
                ),
            });
        }
        let committed_cost = state
            .spent_cost_minor_units
            .saturating_add(state.outstanding_cost_minor_units);
        if self.policy.max_total_cost_minor_units > 0 && committed_cost >= self.policy.max_total_cost_minor_units {
            return Ok(PlannerDecision::Stop {
                reason: PlannerStopReason::BudgetExhausted,
                rejected: Vec::new(),
                rationale: format!(
                    "committed cost {} reached budget ceiling {}",
                    committed_cost, self.policy.max_total_cost_minor_units
                ),
            });
        }

        let mut rejected = Vec::new();
        let mut eligible: Vec<(&PlannerCandidate, String)> = Vec::new();

        for cand in candidates {
            if let Some(rej) = self.screen_candidate(state, cand)? {
                rejected.push(rej);
                continue;
            }
            let digest = cand.canonical_param_digest()?;
            eligible.push((cand, digest));
        }

        if eligible.is_empty() {
            let only_budget =
                !rejected.is_empty() && rejected.iter().all(|r| r.code == ResearchErrorCode::BudgetExceeded);
            return Ok(PlannerDecision::Stop {
                reason: if only_budget {
                    PlannerStopReason::BudgetExhausted
                } else {
                    PlannerStopReason::NoValidCandidateRemaining
                },
                rejected,
                rationale: "no valid, non-regressing, novel candidate remains within budget".to_owned(),
            });
        }

        // Retain Pareto front: maximize quality_gain, minimize cost, size, and latency.
        let pareto: Vec<(&PlannerCandidate, &str)> = eligible
            .iter()
            .filter(|(a, _)| !eligible.iter().any(|(b, _)| dominates(b, a)))
            .map(|(c, d)| (*c, d.as_str()))
            .collect();

        let pareto_front_ids: Vec<String> = pareto.iter().map(|(c, _)| c.candidate_id.clone()).collect();

        let mut ranked = pareto;
        ranked.sort_by(|(a, _), (b, _)| {
            b.distinguishes_competing_hypotheses
                .cmp(&a.distinguishes_competing_hypotheses)
                .then_with(|| marginal_value_score(b).total_cmp(&marginal_value_score(a)))
                .then_with(|| a.estimated_cost_minor_units.cmp(&b.estimated_cost_minor_units))
                .then_with(|| a.candidate_id.cmp(&b.candidate_id))
        });

        let Some((best, best_digest)) = ranked.first() else {
            return Ok(PlannerDecision::Stop {
                reason: PlannerStopReason::NoValidCandidateRemaining,
                rejected,
                rationale: "empty Pareto front".to_owned(),
            });
        };

        let next_round = state.rounds_completed.saturating_add(1);
        let rationale = format!(
            "selected `{}` ({:?}) from {} Pareto candidate(s): changed_factor=`{}`, distinguishes_hypotheses={}, est_gain={:.4}, est_cost={}",
            best.candidate_id,
            best.operation,
            pareto_front_ids.len(),
            best.changed_factor,
            best.distinguishes_competing_hypotheses,
            best.estimated_quality_gain,
            best.estimated_cost_minor_units
        );

        Ok(PlannerDecision::RunNext {
            round: next_round,
            selected: Box::new((*best).clone()),
            param_digest: (*best_digest).to_owned(),
            pareto_front_ids,
            rejected,
            rationale,
        })
    }

    /// Record a completed dev round observation into `state`, updating failure memory and progress.
    pub fn record_observation(&self, state: &mut PlannerLoopState, obs: DevRoundObservation) {
        state.rounds_completed = state.rounds_completed.saturating_add(1);
        state.spent_cost_minor_units = state.spent_cost_minor_units.saturating_add(obs.actual_cost_minor_units);
        state.spent_gpu_secs = state.spent_gpu_secs.saturating_add(obs.actual_gpu_secs);
        state.elapsed_wall_secs = state.elapsed_wall_secs.saturating_add(obs.wall_secs);
        state.attempted_param_digests.insert(obs.param_digest.clone());

        let improved = obs.succeeded && (obs.dev_metric - state.best_dev_metric) >= self.policy.min_marginal_gain;
        if improved {
            state.best_dev_metric = obs.dev_metric;
            state.consecutive_no_progress_rounds = 0;
        } else {
            state.consecutive_no_progress_rounds = state.consecutive_no_progress_rounds.saturating_add(1);
        }

        if !obs.succeeded {
            state.failed_memory.insert(
                obs.param_digest.clone(),
                PlannerFailureRecord {
                    param_digest: obs.param_digest,
                    operation: obs.operation,
                    reason: obs.failure_reason.unwrap_or_else(|| "dev_round_failed".to_owned()),
                    failed_round: state.rounds_completed,
                },
            );
        }
    }

    /// Drive an automatic bounded development loop until a preset stopping condition triggers.
    pub fn run_dev_loop<F>(
        &self,
        mut state: PlannerLoopState,
        candidates: &[PlannerCandidate],
        mut execute_round: F,
    ) -> Result<PlannerAutoRunTrace>
    where
        F: FnMut(u32, &PlannerCandidate, &str) -> Result<DevRoundObservation>,
    {
        let mut executed_rounds = Vec::new();
        let hard_cap = self.policy.max_rounds.saturating_add(1);
        for _ in 0..hard_cap {
            match self.plan_next_round(&state, candidates)? {
                PlannerDecision::RunNext {
                    round,
                    selected,
                    param_digest,
                    ..
                } => {
                    let obs = execute_round(round, &selected, &param_digest)?;
                    executed_rounds.push(selected.candidate_id);
                    self.record_observation(&mut state, obs);
                }
                PlannerDecision::Stop { reason, .. } => {
                    return Ok(PlannerAutoRunTrace {
                        executed_rounds,
                        stop_reason: reason,
                        final_state: state,
                    });
                }
            }
        }
        Ok(PlannerAutoRunTrace {
            executed_rounds,
            stop_reason: PlannerStopReason::MaxRoundsReached,
            final_state: state,
        })
    }

    fn screen_candidate(&self, state: &PlannerLoopState, cand: &PlannerCandidate) -> Result<Option<RejectedCandidate>> {
        if cand.candidate_id.trim().is_empty()
            || cand.changed_factor.trim().is_empty()
            || cand.falsifiable_outcome.trim().is_empty()
        {
            return Ok(Some(RejectedCandidate {
                candidate_id: cand.candidate_id.clone(),
                code: ResearchErrorCode::SchemaInvalid,
                reason: "candidate missing required id, changed_factor, or falsifiable_outcome".to_owned(),
            }));
        }
        if cand.uses_sealed_feedback {
            return Ok(Some(RejectedCandidate {
                candidate_id: cand.candidate_id.clone(),
                code: ResearchErrorCode::SealedLeakage,
                reason: "planner forbids reading sealed per-item feedback".to_owned(),
            }));
        }
        if cand.targets_evaluator_or_verifier || targets_protected_verifier_path(&cand.target_paths) {
            return Ok(Some(RejectedCandidate {
                candidate_id: cand.candidate_id.clone(),
                code: ResearchErrorCode::UnauthorizedGrant,
                reason: "planner forbids mutating evaluator, verifier, or sealed test logic".to_owned(),
            }));
        }
        if !self.policy.allowed_operations.contains(&cand.operation) {
            return Ok(Some(RejectedCandidate {
                candidate_id: cand.candidate_id.clone(),
                code: ResearchErrorCode::UnauthorizedGrant,
                reason: format!("operation `{:?}` is outside allowed_operations", cand.operation),
            }));
        }
        if !cand.estimated_quality_gain.is_finite() || !cand.protected_domain_delta.is_finite() {
            return Ok(Some(RejectedCandidate {
                candidate_id: cand.candidate_id.clone(),
                code: ResearchErrorCode::SchemaInvalid,
                reason: "non-finite quality or protected domain metric estimate".to_owned(),
            }));
        }
        if cand.protected_domain_delta < -self.policy.max_protected_domain_regression {
            return Ok(Some(RejectedCandidate {
                candidate_id: cand.candidate_id.clone(),
                code: ResearchErrorCode::ImmutableViolation,
                reason: format!(
                    "protected domain regression {:.4} exceeds tolerance -{:.4}",
                    cand.protected_domain_delta, self.policy.max_protected_domain_regression
                ),
            }));
        }
        let projected_cost = state
            .spent_cost_minor_units
            .saturating_add(state.outstanding_cost_minor_units)
            .saturating_add(cand.estimated_cost_minor_units);
        if projected_cost > self.policy.max_total_cost_minor_units {
            return Ok(Some(RejectedCandidate {
                candidate_id: cand.candidate_id.clone(),
                code: ResearchErrorCode::BudgetExceeded,
                reason: format!(
                    "projected cost {} exceeds ceiling {}",
                    projected_cost, self.policy.max_total_cost_minor_units
                ),
            }));
        }
        let projected_gpu = state.spent_gpu_secs.saturating_add(cand.estimated_gpu_secs);
        if projected_gpu > self.policy.max_total_gpu_secs {
            return Ok(Some(RejectedCandidate {
                candidate_id: cand.candidate_id.clone(),
                code: ResearchErrorCode::BudgetExceeded,
                reason: format!(
                    "projected GPU seconds {} exceeds ceiling {}",
                    projected_gpu, self.policy.max_total_gpu_secs
                ),
            }));
        }
        let digest = cand.canonical_param_digest()?;
        if state.failed_memory.contains_key(&digest) {
            return Ok(Some(RejectedCandidate {
                candidate_id: cand.candidate_id.clone(),
                code: ResearchErrorCode::DuplicateHypothesis,
                reason: "identical parameters previously failed and are blocked by negative failure memory".to_owned(),
            }));
        }
        if state.attempted_param_digests.contains(&digest) {
            return Ok(Some(RejectedCandidate {
                candidate_id: cand.candidate_id.clone(),
                code: ResearchErrorCode::DuplicateHypothesis,
                reason: "identical parameters already evaluated in an earlier round".to_owned(),
            }));
        }
        Ok(None)
    }
}

fn targets_protected_verifier_path(paths: &[String]) -> bool {
    paths.iter().any(|raw| {
        let lower = raw.to_ascii_lowercase();
        lower.contains("verifier")
            || lower.contains("evaluator")
            || lower.contains("sealed_test")
            || lower.contains("holdout")
            || lower.contains("tv_contracts")
    })
}

fn dominates(a: &PlannerCandidate, b: &PlannerCandidate) -> bool {
    let at_least_as_good = a.estimated_quality_gain >= b.estimated_quality_gain
        && a.estimated_cost_minor_units <= b.estimated_cost_minor_units
        && a.estimated_size_bytes <= b.estimated_size_bytes
        && a.estimated_latency_ms <= b.estimated_latency_ms;
    let strictly_better = a.estimated_quality_gain > b.estimated_quality_gain
        || a.estimated_cost_minor_units < b.estimated_cost_minor_units
        || a.estimated_size_bytes < b.estimated_size_bytes
        || a.estimated_latency_ms < b.estimated_latency_ms;
    at_least_as_good && strictly_better
}

fn marginal_value_score(cand: &PlannerCandidate) -> f64 {
    let denom = (cand.estimated_gpu_secs as f64).mul_add(0.1, 1.0 + (cand.estimated_cost_minor_units as f64));
    cand.estimated_quality_gain / denom
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn mk_candidate(id: &str, op: ResearchOperationKind, k_val: &str, gain: f64, cost: u64) -> PlannerCandidate {
        PlannerCandidate {
            candidate_id: id.to_owned(),
            parent_hypothesis_digest: "1".repeat(64),
            operation: op,
            changed_factor: format!("param_{k_val}"),
            parameters: BTreeMap::from([("k".to_owned(), k_val.to_owned())]),
            target_paths: vec!["configs/recipe.json".to_owned()],
            estimated_cost_minor_units: cost,
            estimated_gpu_secs: 0,
            estimated_quality_gain: gain,
            estimated_size_bytes: 1_000_000,
            estimated_latency_ms: 50,
            protected_domain_delta: 0.0,
            distinguishes_competing_hypotheses: true,
            uses_sealed_feedback: false,
            targets_evaluator_or_verifier: false,
            falsifiable_outcome: "dev project_equal_weight_delta < 0".to_owned(),
        }
    }

    #[test]
    fn t_b2_07_pos_runs_at_least_two_automatic_dev_rounds_and_stops_on_preset_rule() {
        let policy = PlannerPolicy {
            max_rounds: 5,
            max_no_progress_rounds: 2,
            min_marginal_gain: 0.02,
            ..PlannerPolicy::default()
        };
        let planner = BudgetedResearchPlanner::new(policy);
        let candidates = vec![
            mk_candidate("cand-1", ResearchOperationKind::StageAPruneExperts, "2", 0.06, 0),
            mk_candidate("cand-2", ResearchOperationKind::StageAShrinkChannels, "3", 0.04, 0),
            mk_candidate("cand-3", ResearchOperationKind::StageBSubnetSampling, "4", 0.03, 0),
            mk_candidate("cand-4", ResearchOperationKind::StageBBudgetRouter, "5", 0.02, 0),
        ];
        // Round 1 improves to 0.05; rounds 2 & 3 do not improve by >= 0.02 -> stops on NoProgressLimitReached!
        let trace = planner
            .run_dev_loop(PlannerLoopState::default(), &candidates, |round, cand, digest| {
                let metric = match round {
                    1 => 0.05,
                    2 => 0.055,
                    _ => 0.056,
                };
                Ok(DevRoundObservation {
                    param_digest: digest.to_owned(),
                    operation: cand.operation,
                    succeeded: true,
                    dev_metric: metric,
                    actual_cost_minor_units: 0,
                    actual_gpu_secs: 0,
                    wall_secs: 30,
                    failure_reason: None,
                })
            })
            .expect("dev loop");
        assert!(
            trace.executed_rounds.len() >= 2,
            "must execute >= 2 automatic dev rounds"
        );
        assert_eq!(trace.executed_rounds.len(), 3);
        assert_eq!(trace.stop_reason, PlannerStopReason::NoProgressLimitReached);
        assert_eq!(trace.final_state.rounds_completed, 3);
    }

    #[test]
    fn t_b2_07_neg_blocks_repeated_failed_params_evaluator_mutation_sealed_feedback_and_overbudget() {
        let planner = BudgetedResearchPlanner::new(PlannerPolicy::default());
        let mut state = PlannerLoopState::default();

        let failed_cand = mk_candidate("cand-fail", ResearchOperationKind::StageAPruneExperts, "2", 0.05, 0);
        let failed_digest = failed_cand.canonical_param_digest().expect("digest");
        planner.record_observation(
            &mut state,
            DevRoundObservation {
                param_digest: failed_digest,
                operation: failed_cand.operation,
                succeeded: false,
                dev_metric: 0.0,
                actual_cost_minor_units: 0,
                actual_gpu_secs: 0,
                wall_secs: 10,
                failure_reason: Some("oom".to_owned()),
            },
        );

        let mut renamed_same_params = failed_cand;
        renamed_same_params.candidate_id = "cand-retry-same-params".to_owned();

        let mut mutate_eval = mk_candidate("cand-eval-hack", ResearchOperationKind::StageAPruneExperts, "9", 0.9, 0);
        mutate_eval.targets_evaluator_or_verifier = true;

        let mut verifier_path = mk_candidate(
            "cand-path-hack",
            ResearchOperationKind::StageAPruneExperts,
            "10",
            0.9,
            0,
        );
        verifier_path.target_paths = vec!["src/research/verifier_gate.rs".to_owned()];

        let mut sealed_fb = mk_candidate("cand-sealed", ResearchOperationKind::StageBSubnetSampling, "11", 0.9, 0);
        sealed_fb.uses_sealed_feedback = true;

        let mut regressed = mk_candidate(
            "cand-regress",
            ResearchOperationKind::StageAShrinkChannels,
            "12",
            0.2,
            0,
        );
        regressed.protected_domain_delta = -0.05;

        let overbudget = mk_candidate("cand-paid", ResearchOperationKind::StageBBudgetRouter, "13", 0.5, 100);

        let decision = planner
            .plan_next_round(
                &state,
                &[
                    renamed_same_params,
                    mutate_eval,
                    verifier_path,
                    sealed_fb,
                    regressed,
                    overbudget,
                ],
            )
            .expect("plan");

        match decision {
            PlannerDecision::Stop { reason, rejected, .. } => {
                assert_eq!(reason, PlannerStopReason::NoValidCandidateRemaining);
                assert_eq!(rejected.len(), 6);
                assert!(
                    rejected
                        .iter()
                        .any(|r| r.code == ResearchErrorCode::DuplicateHypothesis)
                );
                assert!(rejected.iter().any(|r| r.code == ResearchErrorCode::UnauthorizedGrant));
                assert!(rejected.iter().any(|r| r.code == ResearchErrorCode::SealedLeakage));
                assert!(rejected.iter().any(|r| r.code == ResearchErrorCode::ImmutableViolation));
                assert!(rejected.iter().any(|r| r.code == ResearchErrorCode::BudgetExceeded));
            }
            PlannerDecision::RunNext { .. } => panic!("all invalid candidates should have been blocked"),
        }
    }
}
