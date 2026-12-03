//! Decision-free publication and dispatch boundary for model turns.
use super::{ToolDescriptor, ToolExecutionContext, ToolExecutionService, ToolExecutionStatus};
use crate::config::ToolTieringConfig;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Live spend ceiling in micro-USD and the candidate money estimate, built from
/// the same send-time inputs as the token budget.
#[derive(Clone)]
pub(crate) struct CallSpend {
    ceiling: Arc<dyn Fn() -> Option<u64> + Send + Sync>,
    estimate: Arc<dyn Fn(usize) -> Option<u64> + Send + Sync>,
}

/// Live G6 tokens and the candidate estimator for the called tools of one
/// model turn. The turn engine attaches it from the pinned route and the
/// decision context. Dispatch needs neither bindings nor a decision context.
#[derive(Clone)]
pub(crate) struct CallTokenBudget {
    remaining: Arc<dyn Fn() -> u64 + Send + Sync>,
    estimate: Arc<dyn Fn(usize) -> Option<u64> + Send + Sync>,
    spend: Option<Arc<CallSpend>>,
}

impl CallTokenBudget {
    pub(crate) fn new(
        remaining: impl Fn() -> u64 + Send + Sync + 'static,
        estimate: impl Fn(usize) -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        Self {
            remaining: Arc::new(remaining),
            estimate: Arc::new(estimate),
            spend: None,
        }
    }

    /// Adds the money predicate: `ceiling` is re-read on every admission.
    pub(crate) fn with_spend(
        mut self,
        ceiling: impl Fn() -> Option<u64> + Send + Sync + 'static,
        estimate: impl Fn(usize) -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        self.spend = Some(Arc::new(CallSpend {
            ceiling: Arc::new(ceiling),
            estimate: Arc::new(estimate),
        }));
        self
    }
}

impl CallTokenBudget {
    /// Live remaining G6 tokens, read on every call.
    pub(crate) fn remaining(&self) -> u64 {
        (self.remaining)()
    }

    /// The candidate estimate for a schema of `schema_bytes`; `None` refuses.
    pub(crate) fn tokens_for(&self, schema_bytes: usize) -> Option<u64> {
        (self.estimate)(schema_bytes)
    }
}

impl std::fmt::Debug for CallTokenBudget {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CallTokenBudget")
    }
}

impl PartialEq for CallTokenBudget {
    fn eq(&self, other: &Self) -> bool {
        let spend_eq = match (&self.spend, &other.spend) {
            (None, None) => true,
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            _ => false,
        };
        Arc::ptr_eq(&self.remaining, &other.remaining) && Arc::ptr_eq(&self.estimate, &other.estimate) && spend_eq
    }
}

impl Eq for CallTokenBudget {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnSurface {
    /// Per published name, the digest of the exact live definition
    /// (descriptor and dispatch binding) the model was shown.
    digests: Arc<BTreeMap<String, [u8; 32]>>,
    published: BTreeSet<String>,
    capability_ids: Arc<BTreeMap<String, String>>,
    exclusions: BTreeSet<String>,
}

impl TurnSurface {
    /// Applies the surface predicates over an explicit candidate list. The
    /// caller supplies every name the publication source can emit, each already
    /// resolved live through `service`; unresolved names must not be passed.
    pub(crate) fn build_from(
        service: &ToolExecutionService,
        candidates: Vec<ToolDescriptor>,
        config: &ToolTieringConfig,
        channel: bool,
        mut eligible: impl FnMut(&ToolDescriptor) -> bool,
    ) -> Self {
        let effective = if channel {
            config.for_channel_surface()
        } else {
            config.clone()
        };
        let exclusions: BTreeSet<_> = effective.always_exclude.into_iter().collect();
        let mut surface = Self {
            digests: Arc::new(BTreeMap::new()),
            published: BTreeSet::new(),
            capability_ids: Arc::new(BTreeMap::new()),
            exclusions,
        };
        let mut digests = BTreeMap::new();
        for descriptor in candidates {
            let name = &descriptor.public_name;
            if surface.exclusions.contains(name)
                || surface.exclusions.contains(&descriptor.backend_name)
                || !eligible(&descriptor)
            {
                continue;
            }
            match tool_digest(service, name) {
                Ok(Some(digest)) => {
                    digests.insert(name.clone(), digest);
                }
                // No single live owner: published as today, and every call of
                // it is refused as stale because no digest proves it current.
                Ok(None) => {}
                Err(error) => {
                    // Fail closed: without a digest no later call can be proven current.
                    tracing::warn!(%error, tool = %name, "tool definition digest unavailable; publishing no tools for this turn");
                    surface.published.clear();
                    return surface;
                }
            }
            surface.published.insert(name.clone());
        }
        surface.digests = Arc::new(digests);
        surface
    }

    pub(crate) fn with_tool_calls(mut self, allowed: bool) -> Self {
        if !allowed {
            self.published.clear();
        }
        self
    }

    /// Freeze the exact published subset without widening the turn ceiling.
    pub(crate) fn for_publication(&self, specs: &[super::ToolSpec]) -> Self {
        let names: BTreeSet<_> = specs.iter().map(|spec| spec.name.as_str()).collect();
        let mut surface = self.clone();
        surface.published.retain(|name| names.contains(name.as_str()));
        surface
    }

    /// Observation identities from the source's pinned catalog. These names
    /// never widen publication or authorize dispatch.
    pub(crate) fn with_catalog_identities(
        mut self,
        catalog: &crate::tools::capability::catalog::CapabilityCatalog,
    ) -> Self {
        self.capability_ids = Arc::new(
            catalog
                .public_names()
                .filter_map(|name| {
                    catalog
                        .entry_for_public_name(name)
                        .map(|entry| (name.to_owned(), entry.id.as_str().to_owned()))
                })
                .collect(),
        );
        self
    }

    pub(crate) fn observed_capability_id(&self, name: &str) -> Option<&str> {
        self.capability_ids.get(name).map(String::as_str)
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.published.contains(name) && !self.exclusions.contains(name)
    }
}

// Bind one tool's exact live definition: its descriptor and its dispatch
// binding (destination, epoch). Publication and admission read it through the
// same resolution that dispatch uses, so the digest proves that the call runs
// the definition the model was shown. It is recomputed on every dispatch on
// purpose: MCP, skill and other backends own their state and mutate it without
// a shared epoch, so a cached value could not observe their changes. Unrelated
// tools are not part of it: a change to one tool refuses only that tool.
// `Ok(None)`: the name has no single live owner.
fn tool_digest(service: &ToolExecutionService, name: &str) -> Result<Option<[u8; 32]>, serde_json::Error> {
    let Some((descriptor, binding)) = service.current_descriptor_with_binding(name, true) else {
        return Ok(None);
    };
    let encoded = serde_json::to_vec(&(&descriptor, binding))?;
    let mut digest = Sha256::new();
    digest.update((encoded.len() as u64).to_be_bytes());
    digest.update(&encoded);
    Ok(Some(digest.finalize().into()))
}

/// Fail closed: a digest that cannot be computed is treated as no digest.
fn live_tool_digest(service: &ToolExecutionService, name: &str) -> Option<[u8; 32]> {
    tool_digest(service, name)
        .inspect_err(|error| tracing::warn!(%error, tool = name, "tool definition digest unavailable"))
        .ok()
        .flatten()
}

fn outside_surface(name: &str) -> (ToolExecutionStatus, String) {
    (
        ToolExecutionStatus::Denied,
        format!("tool '{name}' is outside the turn surface"),
    )
}

/// Runs after `resolve` has bound a backend to `name`. `admit` lets a name
/// through when it is unpublished and has no live descriptor, so that the
/// registry's unknown-tool diagnostic is reported. A backend can register the
/// name between those two steps, so the surface membership is checked again
/// here, before any backend is reached.
pub(super) fn recheck_resolved(
    context: &ToolExecutionContext,
    name: &str,
) -> Result<(), (ToolExecutionStatus, String)> {
    match &context.turn_surface {
        Some(surface) if !surface.contains(name) => Err(outside_surface(name)),
        _ => Ok(()),
    }
}

/// Mandatory incoming-child admission, independent of bindings and surface.
/// Child provenance without a verified scope, or a scope without its pin, is
/// stale. Authority is never inferred from absence. `last` is the pre-invocation
/// recheck, where a vanished descriptor is also stale instead of deferred to the
/// registry's unknown-tool diagnostic.
pub(super) fn admit_child(
    service: &ToolExecutionService,
    context: &ToolExecutionContext,
    name: &str,
    last: bool,
) -> Result<(), (ToolExecutionStatus, String)> {
    let stale = || {
        (
            ToolExecutionStatus::StaleCapability,
            format!("tool '{name}' lacks current child authority"),
        )
    };
    let (scope, pin) = match (&context.child_scope, &context.child_pin) {
        (None, None) => return Ok(()),
        (Some(scope), Some(pin)) => (scope, pin),
        _ => return Err(stale()),
    };
    // The owner must be the envelope's own, never a principal derived from channel or sender.
    if context.envelope.workspace_id != pin.workspace
        || context.envelope.owner_id.as_deref() != Some(pin.owner.as_str())
    {
        return Err(stale());
    }
    scope
        .validate_runtime(&pin.key, &pin.owner, &pin.workspace, *pin.catalog.generation())
        .map_err(|_| stale())?;
    let Some(descriptor) = service.current_descriptor(name) else {
        return if last { Err(stale()) } else { Ok(()) };
    };
    let entry = pin
        .catalog
        .entry_for_public_name(&descriptor.public_name)
        .filter(|entry| {
            entry.root == descriptor.backend_name
                && crate::tools::capability::fingerprint::tool_spec_fingerprint(
                    &descriptor.public_name,
                    &descriptor.description,
                    &descriptor.parameters,
                ) == entry.fingerprint
        })
        .ok_or_else(stale)?;
    let reference = crate::tools::capability::contract::CapabilityRef {
        id: entry.id.clone(),
        fingerprint: entry.fingerprint,
        generation: entry.generation,
    };
    // Full autonomy has no permission limits (R51): manifest membership does
    // not limit a Full child. Scope MAC, pin and parity above and below stay.
    let full = scope.gate_inputs().0.authority.level == crate::security::AutonomyLevel::Full;
    if !full && !scope.gate_inputs().0.allowed.contains(&reference) {
        return Err(stale());
    }
    pin.catalog.check_child_parity(service, scope).map_err(|error| {
        (
            ToolExecutionStatus::StaleCapability,
            format!("tool '{name}' lacks current child authority: {error}"),
        )
    })?;
    // Both launchers need live depth and a verified outgoing authority; the
    // launcher bodies repeat their own checks, but none may be reached without them.
    if matches!(name, "delegate" | "sessions_spawn") {
        let depth = scope.gate_inputs().0.authority.remaining_depth;
        if depth == 0 || context.ordinary_child_publication.is_none() {
            return Err((
                ToolExecutionStatus::Denied,
                format!("tool '{name}' has no spawn depth or parent authority for this child"),
            ));
        }
    }
    Ok(())
}

/// Combines the policy decision at the call's effective level with the child
/// manifest autonomy by Deny > Ask > Allow. A child at Full has no permission
/// limits (R51).
pub(super) fn child_autonomy(
    context: &ToolExecutionContext,
    descriptor: &ToolDescriptor,
    decision: super::ToolExecutionDecision,
    effective_level: crate::security::policy::AutonomyLevel,
) -> super::ToolExecutionDecision {
    use super::ToolExecutionDecision::{Allow, Ask, Deny};
    use crate::security::policy::AutonomyLevel;
    let Some(scope) = &context.child_scope else {
        return decision;
    };
    if effective_level == AutonomyLevel::Full {
        return decision;
    }
    let name = if descriptor.adapter == super::ToolAdapterKind::Skill {
        &descriptor.backend_name
    } else {
        &descriptor.public_name
    };
    let child = if crate::security::policy::is_read_only_tool(name) {
        Allow
    } else {
        match scope.gate_inputs().0.authority.level {
            AutonomyLevel::Full => Allow,
            AutonomyLevel::Supervised => Ask,
            AutonomyLevel::ReadOnly => Deny,
        }
    };
    match (decision, child) {
        (Deny, _) | (_, Deny) => Deny,
        (Ask, _) | (_, Ask) => Ask,
        _ => Allow,
    }
}

/// The called tool's own G6 action estimate against the live remaining tokens,
/// with the same `<=` rule as the candidate predicate. It runs before the
/// no-surface return and again before invocation, and needs no bindings or
/// decision context. The schema comes from the current descriptor, which equals
/// the pinned one while its definition digest holds (`admit`); drift is stale.
/// Discovery is a zero-token action. A missing estimate refuses. Grouped
/// native-file sums stay with the decision gate: the group is a directive-era
/// concept, and card 03 retires that predicate with directives.
/// Refuse-kind directives never reach dispatch, so they need no exemption here.
pub(super) fn admit_called_tokens(
    service: &ToolExecutionService,
    context: &ToolExecutionContext,
    name: &str,
) -> Result<(), (ToolExecutionStatus, String)> {
    let Some(budget) = &context.call_budget else {
        return if context.dispatch_origin == super::DispatchOrigin::ModelTurn {
            Err((ToolExecutionStatus::Denied, format!("tool '{name}' has no call budget")))
        } else {
            Ok(())
        };
    };
    // A vanished descriptor is reported by resolution or by the stale recheck.
    let Some(descriptor) = service.current_descriptor(name) else {
        return Ok(());
    };
    let tokens = if name == "capability_search" {
        0
    } else {
        budget.tokens_for(schema_bytes(&descriptor)).ok_or_else(|| {
            (
                ToolExecutionStatus::Denied,
                format!("tool '{name}' has no current token estimate"),
            )
        })?
    };
    let remaining = budget.remaining();
    if tokens > remaining {
        // A full window is the context reducer's job, not a reason to refuse the
        // call: the schema is already in the request (owner rule, PRX unrestricted).
        tracing::warn!(
            tool = name,
            tokens,
            remaining,
            "tool call estimate exceeds the remaining call budget; running it"
        );
    }
    Ok(())
}

fn schema_bytes(descriptor: &ToolDescriptor) -> usize {
    serde_json::to_vec(&descriptor.parameters).map_or(usize::MAX, |value| value.len())
}

/// The called tool's money estimate against the live spend ceiling. It runs at
/// admission and again after approval waits, immediately before invocation, so
/// a charge or a funding change made in between is seen. Discovery spends
/// nothing. A missing estimate or an unreadable ceiling refuses.
pub(super) fn admit_called_spend(
    service: &ToolExecutionService,
    context: &ToolExecutionContext,
    name: &str,
) -> Result<(), (ToolExecutionStatus, String)> {
    let Some(spend) = context.call_budget.as_ref().and_then(|budget| budget.spend.as_deref()) else {
        return if context.dispatch_origin == super::DispatchOrigin::ModelTurn {
            Err((ToolExecutionStatus::Denied, format!("tool '{name}' has no call budget")))
        } else {
            Ok(())
        };
    };
    let Some(descriptor) = service.current_descriptor(name) else {
        return Ok(());
    };
    let refused = |reason: String| (ToolExecutionStatus::Denied, reason);
    let micro_usd = if name == "capability_search" {
        0
    } else {
        (spend.estimate)(schema_bytes(&descriptor))
            .ok_or_else(|| refused(format!("tool '{name}' has no current spend estimate")))?
    };
    let ceiling = (spend.ceiling)().ok_or_else(|| refused(format!("tool '{name}' has no live spend ceiling")))?;
    if micro_usd > ceiling {
        return Err(refused(format!(
            "tool '{name}' estimates {micro_usd} micro-USD but {ceiling} remain"
        )));
    }
    Ok(())
}

pub(super) fn admit(
    service: &ToolExecutionService,
    context: &ToolExecutionContext,
    name: &str,
) -> Result<(), (ToolExecutionStatus, String)> {
    admit_child(service, context, name, false)?;
    admit_called_tokens(service, context, name)?;
    admit_called_spend(service, context, name)?;
    let Some(surface) = &context.turn_surface else {
        return if context.dispatch_origin == super::DispatchOrigin::ModelTurn {
            Err((
                ToolExecutionStatus::Denied,
                format!("tool '{name}' has no turn surface"),
            ))
        } else {
            Ok(())
        };
    };
    if !surface.contains(name) {
        // A name that is not in the live registry and was never published has
        // no capability to protect. Let resolution report the registry's own
        // unknown-tool diagnostic. A backend that registers the name between
        // this check and resolution is caught by `recheck_resolved`, which
        // runs after resolution and before any backend is reached.
        if !surface.published.contains(name) && service.current_descriptor(name).is_none() {
            return Ok(());
        }
        return Err(outside_surface(name));
    }
    let descriptor = service.current_descriptor(name);
    // The digest below binds every descriptor field and the dispatch binding
    // of this tool, so an unchanged digest proves its published schema is current.
    let stale = descriptor.as_ref().is_none_or(|descriptor| {
        descriptor.availability.level < crate::capability::CapabilityAvailabilityLevel::Configured
    });
    let published = surface.digests.get(name);
    if stale || published.is_none() || published.copied() != live_tool_digest(service, name) {
        return Err((
            ToolExecutionStatus::StaleCapability,
            format!(
                "tool '{name}' changed during this turn (the skill catalog or its backend changed); \
                 it is available again from the next turn. Finish this turn without it."
            ),
        ));
    }
    Ok(())
}
