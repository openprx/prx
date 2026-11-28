//! The [`ManagedChange::PutAgent`](super::ManagedChange::PutAgent) apply:
//! create a named agent, or replace every field its spec carries and keep
//! the rest.

use super::{AgentSpec, ConfigTransactionError, CredentialChange, ManageError, non_empty, provider_arg, validate};
use crate::config::Config;

/// Create `agent` in `next` (a copy of `current`), or replace every field
/// `spec` carries; the fields it does not carry (temperature, identity,
/// depth, memory scope, spawn flag) are kept. The credential reference is
/// kept, cleared or set as `spec.credential` says; setting one removes a
/// legacy inline `api_key`.
///
/// # Errors
///
/// An unconstructible provider, an empty model, a model without declared
/// capabilities, limits or an approval wait out of range, or a roster
/// refusal the change introduces (typed, for the route's closed codes).
pub(super) fn put_agent(current: &Config, next: &mut Config, agent: &str, spec: &AgentSpec) -> Result<(), ManageError> {
    let (provider, _) = provider_arg(&spec.provider)?;
    let model = non_empty(&spec.model, "the model")?;
    crate::providers::catalog::admission::check_declared(next, &provider, &model)
        .map_err(|error| ConfigTransactionError::Invalid(error.into()))?;
    let entry = next
        .agents
        .entry(agent.to_owned())
        .or_insert_with(|| crate::config::DelegateAgentConfig::on(provider.clone(), model.clone()));
    entry.provider = provider;
    entry.model = model;
    entry.system_prompt.clone_from(&spec.prompt);
    entry.autonomy = Some(spec.autonomy);
    entry.agentic = !spec.tools.is_empty();
    entry.allowed_tools.clone_from(&spec.tools);
    spec.limits
        .validate()
        .map_err(|message| ManageError::Invalid(message.to_owned()))?;
    if !(1..=86400).contains(&spec.approval_wait_secs) {
        return Err(ManageError::Invalid(
            "approval_wait_secs must be within 1..=86400".into(),
        ));
    }
    entry.approval_wait_secs = spec.approval_wait_secs;
    entry.limits = spec.limits.clone();
    entry.enabled = spec.enabled;
    entry.parent.clone_from(&spec.parent);
    // An empty profile (`{}`) is stored as unset, so it does not change the
    // agent's revision.
    entry.profile = spec
        .profile
        .clone()
        .filter(|profile| *profile != crate::config::schema::AgentProfile::default());
    entry.skills.clone_from(&spec.skills);
    entry.tool_approvals.clone_from(&spec.tool_approvals);
    match &spec.credential {
        CredentialChange::Keep => {}
        CredentialChange::Clear => entry.credential_ref = None,
        CredentialChange::Set(id) => {
            entry.credential_ref = Some(id.clone());
            entry.api_key = None;
        }
    }
    validate::agent_roster::check(Some(current), next)
        .map_err(|refusal| ConfigTransactionError::Invalid(refusal.into()))?;
    Ok(())
}
