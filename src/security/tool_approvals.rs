//! Per-tool approval presets and session allowances (PRX-120).
//!
//! Both only remove prompts. At the Full autonomy level the policy never asks,
//! so neither is consulted there; at Supervised a preset `allow` turns the
//! policy's `Ask` into `Allow`, and a session allowance answers a later rf
//! approval of the same tool by itself. Neither can refuse, gate or narrow a
//! call, and ReadOnly refusals are not approvals, so they are untouched.
use super::SecurityPolicy;
use crate::config::schema::{ToolApprovalMode, ToolApprovals};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Tools whose calls can require their own grant bound to one target
/// (`approval_operation::requires_explicit_grant`). Below Full such a tool
/// refuses a call that arrives without that grant, so a preset `allow` on it
/// would turn today's prompt into a refusal; the preset leaves it asking.
const GRANT_BOUND_TOOLS: [&str; 1] = ["skills_manage"];

/// The tools an agent's `tool_approvals` preset allows without a prompt where
/// the policy would ask. Empty (the default) changes nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolApprovalPreset {
    allowed: Arc<BTreeSet<String>>,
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
/// Only `allow` entries have an effect: below Full the policy then allows that
/// tool where it would ask, and its own risk grant gates accept the call as
/// approved. `ask` entries and tools not listed keep today's behaviour. A key
/// that names no tool matches no call, so it has no effect and is no error.
#[must_use]
pub(crate) fn with_tool_approvals(mut policy: SecurityPolicy, approvals: &ToolApprovals) -> SecurityPolicy {
    let allowed = approvals
        .iter()
        .filter(|(tool, mode)| **mode == ToolApprovalMode::Allow && !GRANT_BOUND_TOOLS.contains(&tool.as_str()))
        .map(|(tool, _)| tool.clone())
        .collect();
    policy.tool_approvals = ToolApprovalPreset {
        allowed: Arc::new(allowed),
    };
    policy
}
