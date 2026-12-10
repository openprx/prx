//! Per-tool approval presets and session allowances (PRX-120).
//!
//! Both only remove prompts. At the Full autonomy level the policy never asks,
//! so neither is consulted there; at Supervised a preset `allow` acts where the
//! call would ask, and the call then runs as an approved call, and a session
//! allowance answers a later rf approval of the same tool by itself. Neither
//! can refuse, gate or narrow a call, and ReadOnly refusals are not approvals,
//! so they are untouched.
use super::SecurityPolicy;
use super::policy::{AutonomyLevel, ToolDecision};
use crate::config::Config;
use crate::config::schema::{ToolApprovalMode, ToolApprovals};
use parking_lot::Mutex;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

/// Tools whose calls can require their own grant bound to one target
/// (`approval_operation::requires_explicit_grant`). Below Full such a tool
/// refuses a call that arrives without that grant, so a preset `allow` on it
/// would turn today's prompt into a refusal; the preset leaves it asking.
const GRANT_BOUND_TOOLS: [&str; 1] = ["skills_manage"];

/// The most tools one session may hold an allowance for (resource bound of
/// the in-memory table). A tool past the bound is asked as before.
const MAX_SESSION_ALLOWANCES: usize = 256;

/// The tools an agent's `tool_approvals` preset allows without a prompt where
/// the policy would ask. Empty (the default) changes nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolApprovalPreset {
    allowed: Arc<BTreeSet<String>>,
    /// Set only on the policy of an unattended scheduled run whose
    /// Supervised level is read as `read_only` (see
    /// [`with_unattended_tool_approvals`]).
    unattended: bool,
}

impl ToolApprovalPreset {
    /// True when the preset allows `tool` (a tool public name) without a prompt.
    #[must_use]
    pub fn allows(&self, tool: &str) -> bool {
        self.allowed.contains(tool)
    }
}

/// Returns `policy` with the approval preset built from one agent's
/// `tool_approvals` (Main's `agent.tool_approvals`, or a named agent's
/// `agents.<name>.tool_approvals`). The map replaces any earlier preset of
/// `policy` (a named agent's map is not merged with Main's).
///
/// Only `allow` entries have an effect: where a Supervised call to that tool
/// would ask, the call runs as an approved call instead (see
/// [`preset_approves`]). `ask` entries and tools not listed keep today's
/// behaviour. A key that names no tool matches no call, so it has no effect
/// and is no error.
#[must_use]
pub(crate) fn with_tool_approvals(mut policy: SecurityPolicy, approvals: &ToolApprovals) -> SecurityPolicy {
    let allowed = approvals
        .iter()
        .filter(|(tool, mode)| **mode == ToolApprovalMode::Allow && !GRANT_BOUND_TOOLS.contains(&tool.as_str()))
        .map(|(tool, _)| tool.clone())
        .collect();
    policy.tool_approvals = ToolApprovalPreset {
        allowed: Arc::new(allowed),
        unattended: false,
    };
    policy
}

/// [`with_tool_approvals`] for the policy of a named agent's scheduled run
/// whose Supervised level is read as `read_only` because nobody can answer a
/// prompt there. A call the preset allows, which a Supervised call would ask
/// for, runs as an approved call at Supervised (see
/// [`unattended_preset_approves`]); every other call is decided as before. A
/// policy at any other level gets the plain preset.
#[must_use]
pub(crate) fn with_unattended_tool_approvals(policy: SecurityPolicy, approvals: &ToolApprovals) -> SecurityPolicy {
    let read_only = policy.autonomy == AutonomyLevel::ReadOnly;
    let mut policy = with_tool_approvals(policy, approvals);
    policy.tool_approvals.unattended = read_only;
    policy
}

/// True when `policy` is an unattended scheduled run's `read_only` reading of
/// Supervised, its preset allows `public_name`, and the same call at
/// Supervised would ask. The call then runs as an approved call at
/// Supervised; nothing else changes (a scope-ACL refusal and a read-only tool
/// decide as before).
#[must_use]
pub(crate) fn unattended_preset_approves(
    policy: &SecurityPolicy,
    policy_name: &str,
    public_name: &str,
    sender: &str,
    channel: &str,
    chat_type: &str,
) -> bool {
    policy.autonomy == AutonomyLevel::ReadOnly
        && policy.tool_approvals.unattended
        && policy.tool_approvals.allows(public_name)
        && SecurityPolicy {
            autonomy: AutonomyLevel::Supervised,
            ..policy.clone()
        }
        .decide(policy_name, sender, channel, chat_type)
            == ToolDecision::Ask
}

/// The `tool_approvals` map of the named agent `agent`, when `config` holds
/// that agent. `None` (no name, or a name the config does not hold) leaves the
/// caller's own preset in place: an unnamed child keeps its parent's preset.
#[must_use]
pub(crate) fn named_agent_tool_approvals<'a>(config: &'a Config, agent: Option<&str>) -> Option<&'a ToolApprovals> {
    agent
        .and_then(|name| config.agents.get(name))
        .map(|agent| &agent.tool_approvals)
}

/// The `tool_approvals` map a process worker's calls are decided with: the
/// worker's named agent's, else the agent of the partition the worker's parent
/// writes to (an unnamed child keeps its parent agent's preset), else Main's.
/// Read from the worker's own loaded configuration.
#[must_use]
pub(crate) fn worker_tool_approvals<'a>(
    config: &'a Config,
    agent: Option<&str>,
    parent_partition: Option<&crate::memory::AgentPartition>,
) -> &'a ToolApprovals {
    let parent_agent = parent_partition.and_then(|partition| match &partition.key {
        crate::memory::PartitionKey::Named { name, .. } => Some(name.as_str()),
        crate::memory::PartitionKey::Main => None,
    });
    named_agent_tool_approvals(config, agent)
        .or_else(|| named_agent_tool_approvals(config, parent_agent))
        .unwrap_or(&config.agent.tool_approvals)
}

/// True when `decision` is the prompt of a Supervised call to a tool that the
/// policy's preset allows. The caller then runs the call as an approved call:
/// it supplies the grant an approval would have produced, so every gate of the
/// tool passes as it would after an answer. Full and ReadOnly never ask and a
/// scope-ACL refusal is `Deny`, so a preset changes nothing there.
#[must_use]
pub(crate) fn preset_approves(policy: &SecurityPolicy, decision: ToolDecision, tool: &str) -> bool {
    decision == ToolDecision::Ask && policy.autonomy == AutonomyLevel::Supervised && policy.tool_approvals.allows(tool)
}

/// The root session an allowance is bound to. Every field comes from the
/// server-side approval root, never from a client body.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AllowanceScope {
    pub(crate) owner: String,
    pub(crate) session: String,
    pub(crate) agent: String,
    pub(crate) incarnation: String,
}

/// "Allow for this session" answers, in memory: a restart ends them (pending
/// approvals are cancelled on restart as well), and a new incarnation of the
/// same session and agent replaces the old incarnation's allowances.
///
/// Each allowance remembers the approval whose `"scope":"session"` answer
/// created it, so a decision the allowance gives can name that approval.
#[derive(Default)]
pub(crate) struct SessionAllowances {
    scopes: Mutex<HashMap<AllowanceScope, HashMap<String, String>>>,
}

impl SessionAllowances {
    /// True when `scope` holds an allowance for `tool`.
    pub(crate) fn allows(&self, scope: &AllowanceScope, tool: &str) -> bool {
        self.scopes
            .lock()
            .get(scope)
            .is_some_and(|tools| tools.contains_key(tool))
    }

    /// The approval whose session answer created the allowance `scope` holds
    /// for `tool`, if it holds one.
    pub(crate) fn origin(&self, scope: &AllowanceScope, tool: &str) -> Option<String> {
        self.scopes.lock().get(scope).and_then(|tools| tools.get(tool).cloned())
    }

    /// Records an allowance for `tool` in `scope`, created by the session
    /// answer to approval `origin`. An allowance already held keeps its first
    /// origin. Past the per-session bound the allowance is not stored and the
    /// tool is asked as before.
    pub(crate) fn grant(&self, scope: &AllowanceScope, tool: &str, origin: &str) {
        let mut scopes = self.scopes.lock();
        scopes.retain(|held, _| {
            held.owner != scope.owner
                || held.session != scope.session
                || held.agent != scope.agent
                || held.incarnation == scope.incarnation
        });
        let tools = scopes.entry(scope.clone()).or_default();
        if tools.contains_key(tool) {
            return;
        }
        if tools.len() >= MAX_SESSION_ALLOWANCES {
            tracing::warn!(
                limit = MAX_SESSION_ALLOWANCES,
                "session approval allowance table is full; the tool is asked per call"
            );
            return;
        }
        tools.insert(tool.to_owned(), origin.to_owned());
    }

    /// Removes every allowance `owner` holds in root session `session`, for
    /// every agent and incarnation. Idempotent; pending approvals are not
    /// touched (they keep their own lifecycle).
    pub(crate) fn end_session(&self, owner: &str, session: &str) {
        self.scopes
            .lock()
            .retain(|held, _| held.owner != owner || held.session != session);
    }

    /// Removes every allowance `owner` holds for `agent`, in every session.
    /// Idempotent; other agents and other owners keep theirs.
    pub(crate) fn end_agent(&self, owner: &str, agent: &str) {
        self.scopes
            .lock()
            .retain(|held, _| held.owner != owner || held.agent != agent);
    }
}
