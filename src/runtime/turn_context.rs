//! Per-turn runtime state that execution owns independently of the decision
//! plane. Built once per turn at opening from the values the opening path
//! already computes; the advisory driver and execution read it.
//!
//! [`TurnRuntimeHolder`] is the publication-scoped half: the recovery holder,
//! the recursive child allowances, the incoming child funding and the spend
//! ceiling inputs. Every [`TurnRuntimeContext`] opened by one publication
//! shares it.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::config::ConfigGeneration;
use crate::decision_engine::state::{ObservedState, RawRoutingInput};
use crate::providers::catalog::ReleaseCatalog;
use crate::providers::catalog::parameters::ResolvedParameters;
use crate::providers::parameter_capture::Capture;
use crate::runtime::child_source::recursive_allowance::{ContextAllowance, RecursiveAllowance, RunAllowances};
use crate::runtime::decision_accounting::AccountingScope;
use crate::runtime::ingress_recovery::RecoveryScope;
use crate::runtime::turn_publication::service::{AgentDecisionBudgetError, SendLimits, TurnModelError};
use crate::runtime::turn_source::TurnSourceProof;
use crate::security::decision_id::DecisionId;
use crate::security::runtime_key::DecisionKey;
use crate::tools::capability::catalog::ParityError;
use crate::tools::capability::catalog::{CapabilityCatalog, SurfacePolicy};
use crate::tools::capability::child::{ChildCapabilityManifest, ChildManifestError};
use crate::tools::capability::contract::{CapabilityRef, CatalogGeneration};
use crate::tools::capability::search_tool::DiscoveryState;
use crate::tools::capability::turn_state::TurnSurfaceKind;
use crate::tools::capability::turn_state::{TrustedParts, TurnBudgets};
use crate::tools::surface_owner::facts::PublicationFacts;

/// Live spend inputs of one provider send or called tool. `live` re-reads the
/// ledger and the incoming funding on every call, so a later boundary sees a
/// charge or a funding change made after the snapshot.
pub(crate) struct SpendCeiling {
    cost: crate::config::schema::CostConfig,
    workspace_dir: PathBuf,
    security_cents: u32,
    funding: Option<Arc<AtomicU64>>,
    manifest_micro: Option<u64>,
}

impl SpendCeiling {
    /// Minimum of the read-only daily, monthly and security remaining, the
    /// incoming child funding and the sealed child manifest cents x 10_000.
    pub(crate) fn live(&self) -> anyhow::Result<u64> {
        let remaining = crate::cost::tracker::remaining_micro_usd_read_only_with_security_ceiling(
            &self.cost,
            &self.workspace_dir,
            self.security_cents,
        )?;
        let remaining = self
            .funding
            .as_ref()
            .map_or(remaining, |money| remaining.min(money.load(Ordering::Acquire)));
        Ok(self
            .manifest_micro
            .map_or(remaining, |manifest| remaining.min(manifest)))
    }

    /// The daily limit (`[cost] daily_limit_usd` or the security policy's
    /// `max_cost_per_day_cents`) that today's spend has used up, if any.
    pub(crate) fn exhausted_daily(&self) -> anyhow::Result<Option<crate::cost::tracker::ExhaustedDailyBudget>> {
        crate::cost::tracker::exhausted_daily_budget_read_only(&self.cost, &self.workspace_dir, self.security_cents)
    }
}

/// Recovery inputs of a root publication: the cleanup owner.
pub(crate) struct RecoveryPreparation {
    pub(crate) owner: Arc<crate::runtime::turn_cleanup::CleanupTracker>,
}

/// Publication-scoped runtime state shared by every turn of one publication:
/// recovery holder, recursive child allowances, incoming child funding and the
/// spend-ceiling inputs pinned by the publication's configuration generation.
pub(crate) struct TurnRuntimeHolder {
    recovery: Arc<RecoveryScope>,
    recursive_allowances: RunAllowances,
    ordinary_money: Option<Arc<AtomicU64>>,
    cost: crate::config::schema::CostConfig,
    workspace_dir: PathBuf,
    security_cents: u32,
}

impl TurnRuntimeHolder {
    pub(crate) fn new(
        recovery: Arc<RecoveryScope>,
        ordinary_money: Option<Arc<AtomicU64>>,
        config: &crate::config::Config,
        security: &crate::security::SecurityPolicy,
    ) -> Self {
        Self {
            recovery,
            recursive_allowances: RunAllowances::default(),
            ordinary_money,
            cost: config.cost.clone(),
            workspace_dir: config.workspace_dir.clone(),
            security_cents: security.max_cost_per_day_cents,
        }
    }

    /// Prepare the recovery holder of a root publication
    /// and hold it with the publication's spend inputs.
    pub(crate) async fn prepare(
        generation: &crate::config::ConfigGeneration,
        memory: Arc<dyn crate::memory::Memory>,
        surface: crate::tools::capability::turn_state::TurnSurfaceKind,
        recovery: RecoveryPreparation,
        security: &crate::security::SecurityPolicy,
    ) -> anyhow::Result<Self> {
        let scope = RecoveryScope::prepare(generation, memory, surface, &recovery.owner).await?;
        Ok(Self::new(scope, None, &generation.effective, security))
    }

    /// Recovery retains its own pins and queues independently of any
    /// decision service.
    pub(crate) fn recovery_scope(&self) -> Arc<RecoveryScope> {
        Arc::clone(&self.recovery)
    }

    pub(in crate::runtime) const fn recursive_allowances(&self) -> &RunAllowances {
        &self.recursive_allowances
    }

    /// The money that funds this run's recursive children: the publication's
    /// own child budget, or the run's issued allowance.
    pub(crate) fn recursive_money(&self, proof: &dyn TurnSourceProof) -> Option<Arc<AtomicU64>> {
        if let Some(money) = &self.ordinary_money {
            return Some(Arc::clone(money));
        }
        self.recursive_allowances.lookup(proof).map(|owner| owner.money())
    }

    /// Remaining workspace money under the publication's pinned spend inputs
    /// (read-only daily and monthly ledger, security ceiling).
    pub(crate) fn workspace_remaining_micro_usd(&self) -> anyhow::Result<u64> {
        crate::cost::tracker::remaining_micro_usd_read_only_with_security_ceiling(
            &self.cost,
            &self.workspace_dir,
            self.security_cents,
        )
    }

    /// A child turn without incoming funding refuses: the workspace remaining
    /// alone never stands in for a child allowance.
    pub(crate) fn spend_ceiling(&self, proof: &dyn TurnSourceProof) -> Result<SpendCeiling, AgentDecisionBudgetError> {
        let funding = self.recursive_money(proof);
        let child = proof.child_scope();
        if child.is_some() && funding.is_none() {
            return Err(AgentDecisionBudgetError::ChildFunding);
        }
        let manifest_micro =
            child.map(|scope| u64::from(scope.gate_inputs().0.authority.max_cost_cents).saturating_mul(10_000));
        Ok(SpendCeiling {
            cost: self.cost.clone(),
            workspace_dir: self.workspace_dir.clone(),
            security_cents: self.security_cents,
            funding,
            manifest_micro,
        })
    }
}

/// The outgoing child manifest a turn sealed at opening, with the allowed
/// references of the parent it was derived from.
pub(crate) struct OutgoingDelegation {
    pub(crate) manifest: ChildCapabilityManifest,
    pub(crate) parent_allowed: BTreeSet<CapabilityRef>,
}

/// The execution-owned runtime context of one turn.
pub(crate) struct TurnRuntimeContext {
    pub(crate) decision_id: DecisionId,
    /// The trusted parts captured at opening (pinned turn scope). Terminal
    /// scope checks compare against this, never against a decision hop.
    pub(crate) trusted: TrustedParts,
    pub(crate) routing_input: RawRoutingInput,
    pub(crate) goal: RawRoutingInput,
    pub(crate) has_conversation_history: bool,
    pub(crate) observed: ObservedState,
    pub(crate) budgets: TurnBudgets,
    /// The one accounting scope of the turn: send admission, dispatch
    /// admission and the advisory driver all read and charge it.
    pub(crate) accounting: Option<Arc<AccountingScope>>,
    pub(crate) send_limits: SendLimits,
    pub(crate) catalog: Arc<CapabilityCatalog>,
    pub(crate) publication_policy: SurfacePolicy,
    pub(crate) catalog_generation: CatalogGeneration,
    /// The call context computed once at opening and carried to every tool
    /// call of the turn.
    pub(crate) call: Arc<crate::context::call::TurnCallContext>,
    pub(crate) admission: PublicationFacts,
    /// The surface published at opening by the execution rules (R28):
    /// publication authority only, rechecked at binding and dispatch.
    pub(crate) published: BTreeSet<CapabilityRef>,
    /// Discovery offers and admissions of this turn.
    pub(crate) discovery: DiscoveryState,
    /// The outgoing child manifest sealed at opening, if any.
    pub(crate) outgoing_delegation: Option<OutgoingDelegation>,
    /// The same key the service uses for `Ns8::of`.
    pub(crate) state_key: Arc<DecisionKey>,
    /// Publication-scoped holder shared with every turn of the publication.
    pub(crate) holder: Arc<TurnRuntimeHolder>,
    /// The provider release catalog pinned by the publication generation.
    pub(crate) model_catalog: Option<Arc<ReleaseCatalog>>,
    pub(crate) main_parameters: OnceLock<Capture>,
    pub(in crate::runtime) recursive_allowance: OnceLock<ContextAllowance>,
    /// The actual execution trace of this turn, created on first binding.
    pub(crate) execution_trace: OnceLock<crate::tools::capability::execution_trace::ExecutionTrace>,
    /// Set once at the terminal; later execution and discovery are refused.
    pub(crate) execution_closed: Arc<std::sync::atomic::AtomicBool>,
    /// Provider sends of the answered model rounds of this turn: the issued
    /// attempts of every round the provider answered. The terminal writes it
    /// to the turn's cost ledger row.
    pub(crate) provider_sends: AtomicU64,
}

impl TurnRuntimeContext {
    /// Add the issued attempts of one answered model round.
    pub(crate) fn record_provider_sends(&self, sends: u64) {
        // The update always yields a value, so it never reports a failure.
        let _ = self
            .provider_sends
            .try_update(Ordering::AcqRel, Ordering::Acquire, |total| {
                Some(total.saturating_add(sends))
            });
    }

    /// Provider sends of the answered model rounds recorded so far.
    pub(crate) fn provider_sends(&self) -> u64 {
        self.provider_sends.load(Ordering::Acquire)
    }

    /// Close execution and seal the turn's execution trace (R25 terminal row).
    pub(crate) fn terminal_execution_trace(&self) -> crate::tools::capability::execution_trace::ExecutionTraceSnapshot {
        crate::runtime::turn_terminal::execution_close::terminal_execution_trace(
            &self.execution_closed,
            &self.discovery,
            &self.execution_trace,
        )
    }

    /// Canonical ids of every capability this turn could execute: the issued
    /// references and those admitted by discovery without an approval.
    pub(crate) fn executable_capability_ids(&self) -> BTreeSet<String> {
        let mut ids: BTreeSet<String> = self
            .published
            .iter()
            .map(|reference| reference.id.as_str().to_owned())
            .collect();
        ids.extend(self.discovery.unprompted_ids());
        ids
    }

    /// Remaining G6 tokens: the opening slice narrowed by everything the
    /// turn's accounting scope has already charged.
    pub(crate) fn remaining_g6_tokens(&self) -> u64 {
        self.accounting.as_ref().map_or(self.budgets.tokens, |scope| {
            self.budgets.tokens.min(scope.remaining_budgets().tokens)
        })
    }

    /// Remaining money of the turn's sends, as admitted at opening and
    /// narrowed by the accounting scope.
    pub(crate) fn remaining_micro_usd(&self) -> u64 {
        self.accounting
            .as_ref()
            .map_or(self.send_limits.remaining_micro_usd, |scope| {
                self.send_limits
                    .remaining_micro_usd
                    .min(scope.remaining_budgets().micro_usd)
            })
    }

    pub(crate) fn model_catalog(&self) -> Option<&ReleaseCatalog> {
        self.model_catalog.as_deref()
    }

    pub(crate) fn capture_main_parameters(&self, enabled: bool) -> Capture {
        self.main_parameters.get_or_init(|| Capture::new(enabled)).clone()
    }

    pub(crate) fn prepared_main_parameters(&self) -> Vec<ResolvedParameters> {
        self.main_parameters.get().map_or_else(Vec::new, Capture::snapshot)
    }

    /// The recursive allowance this turn already retained or issued.
    pub(crate) fn recursive_allowance(&self) -> Option<&RecursiveAllowance> {
        self.recursive_allowance.get().map(|owner| &***owner)
    }

    /// Retain (or issue once) the allowance that funds this run's recursive
    /// children. The turn's accounting scope, the publication's child money or the turn's opening
    /// money does.
    pub(crate) fn issue_recursive_allowance(&self, proof: &dyn TurnSourceProof) -> Option<Arc<RecursiveAllowance>> {
        Some(Arc::clone(self.recursive_allowance.get_or_init(|| {
            let money = self.accounting.as_ref().map_or_else(
                || {
                    self.holder
                        .recursive_money(proof)
                        .unwrap_or_else(|| Arc::new(AtomicU64::new(self.budgets.micro_usd)))
                },
                |scope| scope.money_owner(),
            );
            self.holder.recursive_allowances().issue(proof, money)
        })))
    }

    pub(crate) fn retire_recursive_allowance(&self) {
        if let Some(owner) = self.recursive_allowance.get() {
            owner.retire();
        }
    }
}

// ---- Turn-origin and agent-turn types rehomed from the decision service (R24).

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("turn origin does not match the pinned decision service")]
pub(crate) struct TurnOriginMismatch;

/// A source-owned proof is still checked against this service's pinned
/// generation and surface. Neither a public envelope nor a caller-supplied
/// generation number can replace the proof.
pub(crate) fn validate_agent_turn_origin(
    generation: &ConfigGeneration,
    surface: TurnSurfaceKind,
    proof: &dyn TurnSourceProof,
) -> Result<(), TurnOriginMismatch> {
    if surface != proof.surface()
        || (surface == TurnSurfaceKind::Worker
            && proof.child_scope().is_none()
            && proof.operator_task_authority_id().is_none()
            && proof.operator_process_authority_id().is_none())
        || (surface != TurnSurfaceKind::Worker && proof.child_scope().is_some())
        || proof.config_generation_id() != generation.id.0
        || proof.config_source_revision() != generation.source_revision.fingerprint_sha256
        || proof.workspace_id() != generation.effective.workspace_dir.to_string_lossy()
    {
        return Err(TurnOriginMismatch);
    }
    Ok(())
}

/// Join a selected decision to the exact source-owned CLI turn before any
/// content read. Matching text and catalog generation do not establish the
/// owner, session, run, or event that supplied the decision's policy inputs.
pub(crate) fn validate_agent_retrieval_provenance(
    proof: &dyn TurnSourceProof,
    trusted: &TrustedParts,
    model_ref: &str,
    policy_version: &str,
    exclusions: &[Arc<str>],
) -> Result<(), TurnOriginMismatch> {
    if trusted.owner_isolated() != proof.owner_isolated()
        || trusted.surface != proof.surface()
        || trusted.channel.is_some()
        || trusted.workspace_id.as_ref() != proof.workspace_id()
        || trusted.owner_id.as_deref() != Some(proof.owner_id())
        || trusted.session_key.as_deref() != Some(proof.session_key())
        || trusted.run_id.as_deref() != Some(proof.run_id())
        || trusted.task_id.as_deref() != proof.task_id()
        || trusted.source_event_id.as_deref() != proof.source_event_id()
        || trusted.resolved_model.as_ref() != model_ref
        || trusted.policy_version.as_ref() != policy_version
        || trusted.exclusions != exclusions
        || trusted
            .constraints
            .iter()
            .any(|code| code.as_str() == "intercepts_writes")
            != proof.intercepts_writes()
    {
        return Err(TurnOriginMismatch);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentTurnKind {
    SingleShot,
    Repl,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum AgentDecisionError {
    #[error("decision cancelled")]
    Cancelled,
    #[error(transparent)]
    Model(#[from] TurnModelError),
    #[error(transparent)]
    Budget(#[from] AgentDecisionBudgetError),
    #[error(transparent)]
    Parity(#[from] ParityError),
    #[error(transparent)]
    ChildManifest(#[from] ChildManifestError),
    #[error("decision deadline cannot be represented")]
    Deadline,
    #[error("ordinary delegation scope could not be verified")]
    DelegationScope(#[source] anyhow::Error),
    #[error("durable ingress recovery is not ready")]
    IngressRecovery(#[source] anyhow::Error),

    #[error("previous segment observation could not be verified")]
    SegmentObservation(#[source] anyhow::Error),
    #[error("pending approval could not be persisted")]
    PendingApproval(#[source] anyhow::Error),
}

pub(crate) fn selected_custom_memory_read_scope(
    write_scope: &crate::memory::principal::MemoryWriteContext,
    workspace: &str,
    owner: &str,
) -> anyhow::Result<crate::memory::principal::MemoryWriteContext> {
    anyhow::ensure!(
        !workspace.is_empty()
            && !owner.is_empty()
            && write_scope.workspace_id.as_deref() == Some(workspace)
            && write_scope.owner_id.as_deref().is_none_or(|present| present == owner),
        "selected custom retrieval scope differs from its source"
    );
    let mut scope = write_scope.clone();
    scope.owner_id = Some(owner.to_owned());
    scope.require_owner_match = true;
    Ok(scope)
}

#[cfg(test)]
mod selected_custom_memory_scope_tests;

#[cfg(test)]
mod tests;

mod call_approval;
mod child_scope;
mod execution_binding;
mod opened_turn;
mod opening;
mod owner_filesystem;
mod tool_fit;
pub(crate) mod publication_scope;
pub(crate) mod surface_binding;

pub(crate) use opened_turn::OpenedTurn;
pub(crate) use publication_scope::LiveRegistry;
