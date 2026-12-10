//! Child publications captured from a live parent publication: ordinary and
//! operator children, the ordinary process launch and the execution-policy
//! proof carried into an issued child grant.
mod operator;
pub(crate) use operator::IndependentChildPublication;
mod ordinary_process;
pub(crate) use ordinary_process::OrdinaryProcessLaunch;

use crate::decision_engine::prediction::factory::{DecisionBackendFactory, FactoryDeps};
use crate::runtime::turn_context::OpenedTurn;
use crate::runtime::turn_context::validate_agent_turn_origin;
use crate::runtime::turn_publication::PublicationLoopRuntime;
use crate::runtime::turn_publication::TurnRuntimeService;
use crate::runtime::turn_publication::service::pinned_policy_version;
use crate::runtime::turn_source::TurnSourceProof;
use crate::tools::capability::catalog::CatalogScope;
use crate::tools::capability::contract::CapabilityRef;
use crate::tools::capability::turn_state::TurnSurfaceKind;
use crate::tools::execution::ToolExecutionService;
use crate::tools::traits::Tool;
use anyhow::Context;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Read-only provenance for ordinary disabled children. Retaining the actual
/// service preserves its catalog, PMM and runtime extension generation.
#[derive(Clone)]
pub(crate) struct OrdinaryChildPublication {
    inner: Arc<OrdinaryChildPublicationInner>,
    /// The selected child scope. A recursive derivation replaces only this
    /// half and keeps the authenticated parent half (`inner`) shared.
    scope: Arc<crate::tools::capability::child::VerifiedChildScope>,
}

struct OrdinaryChildPublicationInner {
    context: Arc<OpenedTurn>,
    authority: crate::runtime::child_source::ParentAuthority,
    service: Arc<TurnRuntimeService>,
    source: crate::runtime::turn_source::OwnedTurnSourceProof,
}

/// Why a recursive child scope could not be derived from the caller's
/// ordinary publication.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RecursiveDelegationRefused {
    #[error("recursive delegation requires the caller's own ordinary child publication")]
    ForeignParent,
    #[error("recursive delegation requires sessions_spawn in the sealed parent authority")]
    NoDelegator,
    #[error("recursive delegation refused: spawn depth is exhausted")]
    DepthExhausted,
    #[error("recursive child manifest refused: {0}")]
    Manifest(#[from] crate::tools::capability::child::ChildManifestError),
    #[error("recursive delegation caller verification failed: {0:#}")]
    Caller(#[source] anyhow::Error),
}

impl RecursiveDelegationRefused {
    /// The leaf reason when the derivation hit a real bound (no delegator in
    /// the sealed parent set, no strict subset left, or no depth left).
    /// `None` is an integrity failure, which is never masked.
    const fn bound_reason(&self) -> Option<&'static str> {
        match self {
            Self::NoDelegator => Some("no_delegator"),
            Self::DepthExhausted
            | Self::Manifest(crate::tools::capability::child::ChildManifestError::DepthExhausted) => {
                Some("spawn_depth_exhausted")
            }
            Self::Manifest(crate::tools::capability::child::ChildManifestError::NotStrictSubset) => {
                Some("not_strict_subset")
            }
            Self::ForeignParent | Self::Manifest(_) | Self::Caller(_) => None,
        }
    }
}

/// Whether a spawned ordinary child can itself spawn, as stated in the
/// `sessions_spawn` result and the `task.spawned` record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildDelegation {
    /// The child carries a recursive scope with `sessions_spawn`.
    Recursive,
    /// The caller passed `allow_delegation: false`.
    OptedOut,
    /// The flag was omitted and a bound refused the recursive scope.
    Leaf(&'static str),
}

impl ChildDelegation {
    /// The sentence the `sessions_spawn` result carries after the run id.
    pub(crate) fn result_sentence(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Recursive => std::borrow::Cow::Borrowed("Child can spawn: yes."),
            Self::OptedOut => std::borrow::Cow::Borrowed("Child can spawn: no (allow_delegation=false)."),
            Self::Leaf(reason) => std::borrow::Cow::Owned(format!("Child can spawn: no ({reason}).")),
        }
    }

    /// The `child_delegation` code recorded on the `task.spawned` event.
    pub(crate) fn record_code(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Recursive => std::borrow::Cow::Borrowed("recursive"),
            Self::OptedOut => std::borrow::Cow::Borrowed("opted_out"),
            Self::Leaf(reason) => std::borrow::Cow::Owned(format!("leaf:{reason}")),
        }
    }
}

/// How a `sessions_spawn` call set `allow_delegation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DelegationRequest {
    /// The flag was omitted: recursive when it can be derived, otherwise a
    /// non-delegating child, so an omitted flag never fails where `false`
    /// succeeds.
    Omitted,
    /// An explicit value: `true` must derive, `false` never does.
    Explicit(bool),
}

impl std::fmt::Debug for OrdinaryChildPublication {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OrdinaryChildPublication")
    }
}

impl PartialEq for OrdinaryChildPublication {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner) && Arc::ptr_eq(&self.scope, &other.scope)
    }
}
impl Eq for OrdinaryChildPublication {}

impl OrdinaryChildPublication {
    pub(crate) fn watch_mailbox_children(&self) -> anyhow::Result<()> {
        let agent = self.inner.source.memory_scope().agent_partition.as_ref().map_or_else(
            || "main".to_owned(),
            |partition| crate::cost::types::RootAgent::from_partition(partition).name,
        );
        crate::runtime::mailbox_child::watch(
            Arc::clone(&self.inner.service),
            self.inner.source.owner_id().to_owned(),
            self.inner.source.session_key().to_owned(),
            agent,
        )
    }
    pub(crate) fn parent_authority(&self) -> &crate::runtime::child_source::ParentAuthority {
        &self.inner.authority
    }

    pub(crate) fn intercepts_writes(&self) -> bool {
        self.inner.source.intercepts_writes()
    }

    /// The run a child issued from this publication names as its parent.
    pub(crate) fn spawn_run_id(&self) -> &str {
        crate::runtime::child_source::parent::spawn_run_of(&self.inner.source)
    }

    pub(crate) fn dispatch_pin(
        &self,
        owner: &str,
        workspace: &str,
    ) -> Arc<crate::tools::capability::child::ChildDispatchPin> {
        crate::tools::capability::child::ChildDispatchPin::for_scope(
            &self.scope,
            Arc::clone(&self.inner.service.catalog),
            owner,
            workspace,
        )
    }

    pub(in crate::runtime) fn capture(
        service: &Arc<TurnRuntimeService>,
        context: &Arc<OpenedTurn>,
        source: &dyn TurnSourceProof,
        authority: crate::runtime::child_source::ParentAuthority,
        requested: &[CapabilityRef],
    ) -> anyhow::Result<Self> {
        let manifest = crate::tools::capability::child::ChildCapabilityManifest::derive_strict_subset(
            &authority.constraints,
            requested,
        )?;
        let scope = Arc::new(crate::tools::capability::child::VerifiedChildScope::new(
            manifest,
            &authority.constraints,
        )?);
        Ok(Self {
            inner: Arc::new(OrdinaryChildPublicationInner {
                context: Arc::clone(context),
                authority,
                service: Arc::clone(service),
                source: crate::runtime::turn_source::OwnedTurnSourceProof::capture(source),
            }),
            scope,
        })
    }

    /// The direct names a process child issued from this publication is
    /// sealed with (D5): `Some` only in a chat lineage.
    pub(crate) fn chat_lineage_direct_tools(&self) -> Option<Vec<String>> {
        self.inner.service.chat_lineage_direct_tools()
    }

    /// Both publications were captured from the same authenticated parent.
    pub(crate) fn same_parent(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Derive a child scope that keeps `sessions_spawn`, so the child can
    /// spawn its own children. The parent half stays shared; only the
    /// selected scope changes, and it is a strict subset of the parent.
    pub(crate) fn with_recursive_delegation(
        &self,
        caller: &crate::tools::ToolExecutionContext,
    ) -> Result<Self, RecursiveDelegationRefused> {
        if caller.ordinary_child_publication.as_ref() != Some(self) {
            return Err(RecursiveDelegationRefused::ForeignParent);
        }
        self.verify_caller(caller).map_err(RecursiveDelegationRefused::Caller)?;
        let constraints = &self.inner.authority.constraints;
        let delegator = self
            .inner
            .service
            .catalog
            .entry_for_public_name("sessions_spawn")
            .map(|entry| CapabilityRef {
                id: entry.id.clone(),
                fingerprint: entry.fingerprint,
                generation: entry.generation,
            })
            .filter(|reference| constraints.allowed.contains(reference))
            .ok_or(RecursiveDelegationRefused::NoDelegator)?;
        let mut requested: Vec<CapabilityRef> = self.scope.gate_inputs().0.allowed.iter().cloned().collect();
        if !requested.contains(&delegator) {
            requested.push(delegator);
        }
        let manifest =
            crate::tools::capability::child::ChildCapabilityManifest::derive_strict_subset(constraints, &requested)?;
        if manifest.authority.remaining_depth == 0 {
            return Err(RecursiveDelegationRefused::DepthExhausted);
        }
        let scope = crate::tools::capability::child::VerifiedChildScope::new(manifest, constraints)?;
        Ok(Self {
            inner: Arc::clone(&self.inner),
            scope: Arc::new(scope),
        })
    }

    /// The same selected capabilities at the centrally derived child level,
    /// sealed into its scope. The authenticated parent half stays shared.
    pub(crate) fn with_child_level(
        &self,
        level: crate::tools::capability::child::ChildLevel,
    ) -> Result<Self, crate::tools::capability::child::ChildManifestError> {
        if level == crate::tools::capability::child::ChildLevel::Parent {
            return Ok(self.clone());
        }
        let constraints = &self.inner.authority.constraints;
        let requested: Vec<CapabilityRef> = self.scope.gate_inputs().0.allowed.iter().cloned().collect();
        let manifest =
            crate::tools::capability::child::ChildCapabilityManifest::derive_at_level(constraints, &requested, level)?;
        let scope = crate::tools::capability::child::VerifiedChildScope::new(manifest, constraints)?;
        Ok(Self {
            inner: Arc::clone(&self.inner),
            scope: Arc::new(scope),
        })
    }

    /// The level a child issued from this publication runs at.
    pub(crate) fn level(&self) -> crate::security::AutonomyLevel {
        self.scope.gate_inputs().0.authority.level
    }

    /// The publication a `sessions_spawn` child issues from. An explicit
    /// `true` must derive the recursive scope; an explicit `false` keeps this
    /// captured object itself, unchanged. An omitted flag derives the
    /// recursive scope and, when a bound refuses it, keeps this object as
    /// `false` does. Integrity refusals are never masked.
    ///
    /// `delegator_served` states whether the child's own executor and surface
    /// can run `sessions_spawn` (its task registry holds the tool, and neither
    /// the inherited surface exclusions nor the named agent's allowance hide
    /// it). A child that could not run the delegator gets no recursive scope:
    /// the delegator is then absent for it ([`RecursiveDelegationRefused::NoDelegator`]).
    ///
    /// The returned [`ChildDelegation`] states whether the issued child can
    /// spawn and, for a bound fallback, why not.
    pub(crate) fn select_for_spawn(
        &self,
        caller: &crate::tools::ToolExecutionContext,
        request: DelegationRequest,
        delegator_served: bool,
    ) -> Result<(Self, ChildDelegation), RecursiveDelegationRefused> {
        match request {
            DelegationRequest::Explicit(false) => Ok((self.clone(), ChildDelegation::OptedOut)),
            DelegationRequest::Explicit(true) if !delegator_served => Err(RecursiveDelegationRefused::NoDelegator),
            DelegationRequest::Explicit(true) => self
                .with_recursive_delegation(caller)
                .map(|derived| (derived, ChildDelegation::Recursive)),
            DelegationRequest::Omitted if !delegator_served => {
                tracing::info!(
                    reason = "child_cannot_serve_sessions_spawn",
                    "omitted allow_delegation: issuing a non-delegating child"
                );
                Ok((self.clone(), ChildDelegation::Leaf("child_cannot_serve_sessions_spawn")))
            }
            DelegationRequest::Omitted => match self.with_recursive_delegation(caller) {
                Ok(derived) => Ok((derived, ChildDelegation::Recursive)),
                Err(refused) => match refused.bound_reason() {
                    Some(reason) => {
                        tracing::info!(%refused, reason, "omitted allow_delegation: issuing a non-delegating child");
                        Ok((self.clone(), ChildDelegation::Leaf(reason)))
                    }
                    None => Err(refused),
                },
            },
        }
    }

    /// A re-scoped publication must share the caller's authenticated parent
    /// and pass the ordinary caller verification for its selected scope.
    pub(crate) fn verify_derived_from(&self, caller: &crate::tools::ToolExecutionContext) -> anyhow::Result<()> {
        anyhow::ensure!(
            caller
                .ordinary_child_publication
                .as_ref()
                .is_some_and(|publication| publication.same_parent(self)),
            "re-scoped ordinary child publication belongs to another parent"
        );
        self.verify_caller(caller)
    }

    pub(crate) fn verify_caller(&self, caller: &crate::tools::ToolExecutionContext) -> anyhow::Result<()> {
        let source = &self.inner.source;
        let envelope = &caller.envelope;
        validate_agent_turn_origin(&self.inner.service.generation, self.inner.service.surface, source)?;
        anyhow::ensure!(
            !self.inner.context.runtime().execution_closed.load(Ordering::Acquire)
                && caller.execution_trace.as_ref() == self.inner.context.runtime().execution_trace.get()
                && envelope.workspace_id == source.workspace_id()
                && envelope.resolved_owner_id() == source.owner_id()
                && envelope.session_key == source.session_key()
                && envelope.run_id.as_deref() == Some(source.run_id())
                && envelope.task_id.as_deref() == source.task_id()
                && envelope.source_message_event_id.as_deref() == source.source_event_id()
                && envelope.config_generation_id == Some(source.config_generation_id())
                && envelope.config_source_revision.as_deref() == Some(source.config_source_revision())
                && envelope.channel.as_deref() == Some(source.policy_channel())
                && envelope.sender.as_deref() == Some(source.policy_sender())
                && caller.chat_type == source.policy_chat_type()
                && caller.execution_trace.as_ref().is_some_and(|trace| !trace.is_sealed()),
            "ordinary child publication differs from its live caller"
        );
        self.scope.validate_runtime(
            &self.inner.service.state_key,
            source.owner_id(),
            source.workspace_id(),
            *self.inner.service.catalog.generation(),
        )?;
        self.inner.service.check_live_parity()?;
        Ok(())
    }

    /// Check retained authority without accepting caller-supplied identities.
    /// A child cannot outlive the parent execution that selected its manifest.
    pub(in crate::runtime) fn verify_live(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.inner.context.runtime().execution_closed.load(Ordering::Acquire)
                && self
                    .inner
                    .context
                    .runtime()
                    .execution_trace
                    .get()
                    .is_some_and(|trace| !trace.is_sealed()),
            "ordinary child parent execution is closed"
        );
        self.scope.validate_runtime(
            &self.inner.service.state_key,
            self.inner.source.owner_id(),
            self.inner.source.workspace_id(),
            *self.inner.service.catalog.generation(),
        )?;
        self.inner.service.check_live_parity()?;
        Ok(())
    }

    fn allocate_child_budget(&self) -> anyhow::Result<(u32, Arc<super::recursive_allowance::RecursiveAllowance>)> {
        self.inner
            .authority
            .allowance
            .share_with_child(self.scope().gate_inputs().0.authority.max_cost_cents)
    }

    /// The exact live registry behind the pinned parent catalog.
    pub(crate) fn registry(&self) -> Arc<Vec<Box<dyn Tool>>> {
        Arc::clone(&self.inner.service.registry)
    }

    /// Derive an in-process worker from the actual parent publication. It
    /// borrows the parent's complete catalog and keeps its exact selected
    /// scope; it never creates a durable grant or loads a workspace key.
    ///
    /// `agent` is the named agent the child runs as: its direct tools are
    /// offered up front and its `tool_approvals` preset decides the child's
    /// calls. `None` keeps the parent's preset and offers no direct tools.
    pub(crate) fn child_service(
        &self,
        caller: &crate::tools::ToolExecutionContext,
        allowed_tools: Option<BTreeSet<String>>,
        registry: Option<Arc<Vec<Box<dyn Tool>>>>,
        agent: Option<&crate::config::DelegateAgentConfig>,
    ) -> anyhow::Result<Arc<TurnRuntimeService>> {
        self.verify_caller(caller)?;
        let direct_tools = agent.map_or(&[][..], |agent| agent.allowed_tools.as_slice());
        let presets = agent.map(|agent| &agent.tool_approvals);
        self.derive_child_service(allowed_tools, None, registry, &[], direct_tools, presets)
    }

    pub(crate) fn task_service(
        &self,
        task: Arc<super::ordinary_task::OrdinaryTaskAuthority>,
        registry: Arc<Vec<Box<dyn Tool>>>,
        allowed_tools: Option<BTreeSet<String>>,
        excluded_tools: &[String],
    ) -> anyhow::Result<Arc<TurnRuntimeService>> {
        anyhow::ensure!(self == task.publication(), "ordinary task publication differs");
        task.verify()?;
        // A child started for a named agent decides with that agent's preset;
        // an unnamed child keeps its parent's.
        let presets = crate::security::tool_approvals::named_agent_tool_approvals(
            &self.generation().effective,
            task.logical_scope().agent_id.as_deref(),
        );
        self.derive_child_service(allowed_tools, Some(task), Some(registry), excluded_tools, &[], presets)
    }

    fn derive_child_service(
        &self,
        allowed_tools: Option<BTreeSet<String>>,
        task: Option<Arc<super::ordinary_task::OrdinaryTaskAuthority>>,
        task_registry: Option<Arc<Vec<Box<dyn Tool>>>>,
        excluded_tools: &[String],
        direct_tools: &[String],
        presets: Option<&crate::config::schema::ToolApprovals>,
    ) -> anyhow::Result<Arc<TurnRuntimeService>> {
        let runtime = self.loop_runtime()?.clone();
        let parent = &self.inner.service;
        let with_presets = |policy: crate::security::SecurityPolicy| match presets {
            Some(presets) => crate::security::tool_approvals::with_tool_approvals(policy, presets),
            None => policy,
        };
        let security = Arc::new(with_presets(crate::security::SecurityPolicy {
            autonomy: self.level(),
            ..parent.security.as_ref().clone()
        }));
        let (registry, execution) = task_registry.map_or_else(
            || {
                // The exact parent executor; a named agent's preset replaces
                // only the effect policy's preset (its level stays the parent's).
                let execution = presets.map_or_else(
                    || Arc::clone(&parent.execution),
                    |_| {
                        Arc::new(
                            parent
                                .execution
                                .with_policy(Arc::new(crate::tools::SecurityEffectPolicy::new(Arc::new(
                                    with_presets(parent.security.as_ref().clone()),
                                )))),
                        )
                    },
                );
                (Arc::clone(&parent.registry), execution)
            },
            |registry| {
                // The task executor keeps the parent's durable idempotency
                // ledger, as every published executor does: a side-effecting
                // child tool is never refused for a missing ledger.
                let execution = Arc::new(
                    ToolExecutionService::from_shared_boxed_registry(
                        Arc::clone(&registry),
                        Arc::new(crate::tools::SecurityEffectPolicy::new(Arc::clone(&security))),
                        Arc::new(crate::tools::DenyApprovalStrategy),
                        Arc::new(crate::tools::AdapterOwnedPreparation),
                        Arc::new(crate::tools::TracingToolExecutionAudit),
                    )
                    .with_idempotency_memory(Arc::clone(&parent.memory)),
                );
                (registry, execution)
            },
        );
        let mut policy = parent.publication_policy.clone();
        policy.excluded_names.extend(excluded_tools.iter().cloned());
        if let Some(allowed_tools) = allowed_tools {
            policy.allowed_tools = Some(allowed_tools);
        }
        let parent_view = parent.catalog_view();
        if task.is_none() {
            // Explicitly named delegate tools are offered up front. Wildcard
            // members keep the parent's exposure, including deferred discovery.
            // Keep the exact parent catalog and executor for alias parity.
            for reference in &self.scope().gate_inputs().0.allowed {
                let entry = parent_view
                    .entry_any(&reference.id)
                    .context("ordinary delegate capability missing")?;
                if direct_tools.iter().any(|name| name.trim() == entry.public_name) {
                    policy.direct_names.insert(entry.public_name.clone());
                }
            }
        }
        // Only Full may narrow a child's publication at this stage. Below
        // Full, every sealed member must remain on both published surfaces.
        let view = parent.catalog.view(&CatalogScope::default()).with_surface(&policy);
        let full = self.scope().gate_inputs().0.authority.level == crate::security::AutonomyLevel::Full;
        for reference in &self.scope().gate_inputs().0.allowed {
            let entry = view
                .entry_any(&reference.id)
                .context("ordinary child capability missing")?;
            anyhow::ensure!(
                !parent_view.surface_excludes(entry) && (full || !view.surface_excludes(entry)),
                "ordinary child capability exceeds publication policy"
            );
        }
        parent.catalog.check_child_parity(&execution, self.scope())?;
        let policy_version =
            pinned_policy_version(&parent.generation.effective, &security, &policy, &parent.state_key)?;
        let factory = DecisionBackendFactory::from_config(
            &parent.generation.effective,
            FactoryDeps {
                catalog: &parent.provider_catalog,
                key: None,
                transports: &crate::decision_engine::prediction::compatible_http::HttpDecisionTransports,
                config_generation: parent.generation.id.0,
                events: Arc::clone(&parent.events),
            },
        )?
        .with_unproven_budget_gate();
        Ok(Arc::new(TurnRuntimeService {
            runtime: Arc::new(crate::runtime::turn_context::TurnRuntimeHolder::new(
                Arc::new(crate::runtime::ingress_recovery::RecoveryScope::unrecorded(
                    Arc::clone(&parent.memory),
                    parent.generation.effective.workspace_dir.clone(),
                    TurnSurfaceKind::Worker,
                )),
                Some(self.allocate_child_budget()?.1.money()),
                &parent.generation.effective,
                &security,
            )),
            // R9/R26: an enabled engine analyses the child's own turns on
            // the child's runtime context and accounting scope.
            advisory: crate::runtime::decision_advisory::DecisionAdvisory::for_publication(
                &parent.generation.effective,
                FactoryDeps {
                    catalog: &parent.provider_catalog,
                    key: Some(Arc::clone(&parent.state_key)),
                    transports: &crate::decision_engine::prediction::compatible_http::HttpDecisionTransports,
                    config_generation: parent.generation.id.0,
                    events: Arc::clone(&parent.events),
                },
            )?,
            memory_loader: None,
            loop_runtime: Some(runtime),
            publication_policy: policy,
            chat_lineage: parent.chat_lineage,
            ordinary_parent: task.is_none().then(|| self.clone()),
            operator_task: None,
            operator_process: None,
            ordinary_task: task,
            ordinary_process: None,
            service_id: uuid::Uuid::now_v7(),
            surface: TurnSurfaceKind::Worker,
            generation: Arc::clone(&parent.generation),
            catalog: Arc::clone(&parent.catalog),
            provider_catalog: parent.provider_catalog.clone(),
            factory,
            events: Arc::clone(&parent.events),
            state_key: Arc::clone(&parent.state_key),
            policy_version,
            recordable: false,
            registry,
            execution,
            memory: Arc::clone(&parent.memory),
            security: Arc::clone(&security),
            call_seed: None,
        }))
    }

    /// Validate frozen scope and live backend bindings for an already issued
    /// task. The task authority separately checks its own cancellation lease.
    pub(crate) fn verify_task_scope(&self) -> anyhow::Result<()> {
        self.scope.validate_runtime(
            &self.inner.service.state_key,
            self.inner.source.owner_id(),
            self.inner.source.workspace_id(),
            *self.inner.service.catalog.generation(),
        )?;
        self.inner
            .service
            .catalog
            .check_child_parity(&self.inner.service.execution, self.scope())?;
        Ok(())
    }

    pub(crate) fn allows_tool(&self, name: &str) -> bool {
        self.inner
            .service
            .catalog
            .entry_for_public_name(name)
            .is_some_and(|entry| {
                self.scope()
                    .gate_inputs()
                    .0
                    .allowed
                    .contains(&crate::tools::capability::contract::CapabilityRef {
                        id: entry.id.clone(),
                        fingerprint: entry.fingerprint,
                        generation: entry.generation,
                    })
            })
    }

    pub(crate) const fn scope(&self) -> &Arc<crate::tools::capability::child::VerifiedChildScope> {
        &self.scope
    }

    pub(crate) fn generation(&self) -> &Arc<crate::config::ConfigGeneration> {
        &self.inner.service.generation
    }

    /// Inherit the actual model pinned for this parent turn, including a
    /// terminal model/provider switch or a resolved route. Shared tool defaults
    /// may still describe the gateway's startup selection.
    pub(crate) fn model_source(&self) -> (&str, &str, &crate::providers::credentials::CredentialRef) {
        let binding = self.inner.source.model_binding();
        (
            binding.pinned_provider_label(),
            binding.pinned_model(),
            binding.credential_reference(),
        )
    }

    pub(crate) fn provider_catalog(&self) -> &crate::providers::catalog::CatalogView {
        &self.inner.service.provider_catalog
    }

    pub(crate) fn loop_runtime(&self) -> anyhow::Result<&PublicationLoopRuntime> {
        self.inner
            .service
            .loop_runtime
            .as_ref()
            .context("ordinary child parent loop runtime missing")
    }

    pub(crate) fn security(&self) -> &Arc<crate::security::SecurityPolicy> {
        &self.inner.service.security
    }

    pub(crate) fn memory(&self) -> &Arc<dyn crate::memory::Memory> {
        &self.inner.service.memory
    }

    pub(crate) fn source_fabric(&self) -> crate::memory::MemoryFabric {
        crate::memory::MemoryFabric::new(Arc::clone(self.memory()), self.inner.source.workspace_id())
            .with_event_recording(self.generation().effective.memory.event_recording_config())
    }

    pub(crate) fn memory_scope(&self) -> &crate::memory::principal::MemoryWriteContext {
        self.inner.source.memory_scope()
    }
}
