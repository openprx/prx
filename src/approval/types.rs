//! Wire and audit data structures for interactive supervised-mode approvals.

use serde::{Deserialize, Serialize};

/// Optional severity classification attached by channel adapters to a pending prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalRisk {
    #[default]
    Low,
    Medium,
    High,
}

/// Payload describing a single tool invocation awaiting operator confirmation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub tool_name: String,
    pub arguments: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<ApprovalRisk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_hash: Option<String>,
}

impl ApprovalRequest {
    /// Construct a baseline prompt request without optional risk, deadline, or digest metadata.
    #[must_use]
    pub fn new(tool: impl Into<String>, payload: serde_json::Value) -> Self {
        Self {
            tool_name: tool.into(),
            arguments: payload,
            risk: None,
            expires_at_ms: None,
            args_hash: None,
        }
    }
}

/// Operator verdict returned from an interactive approval prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalResponse {
    /// Permit this single invocation.
    Yes,
    /// Reject this invocation.
    No,
    /// Permit this invocation and remember the tool name for the current session.
    Always,
}

/// Immutable audit record captured each time an interactive approval resolves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalLogEntry {
    pub timestamp: String,
    pub tool_name: String,
    pub arguments_summary: String,
    pub decision: ApprovalResponse,
    pub channel: String,
}
