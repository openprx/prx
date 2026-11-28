//! The agent roster keys (PRX-120): display metadata of an agent and the
//! per-tool approval preset. Both are data: the profile is opaque client
//! metadata, and a preset is consulted only where the policy would ask.
use super::{Deserialize, JsonSchema, Serialize};
use std::collections::BTreeMap;

/// The longest `profile.display_name`, in bytes.
pub const PROFILE_DISPLAY_NAME_MAX_BYTES: usize = 128;
/// The longest `profile.avatar`, in bytes.
pub const PROFILE_AVATAR_MAX_BYTES: usize = 2048;
/// The longest `profile.description`, in bytes.
pub const PROFILE_DESCRIPTION_MAX_BYTES: usize = 512;
/// The most entries `skills` may hold.
pub const AGENT_SKILLS_MAX: usize = 256;

/// An agent's display metadata (`agents.<name>.profile`, `agent.profile`).
/// PRX stores it as given and never fetches or renders the avatar.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentProfile {
    /// At most 128 bytes, no control characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// An opaque client reference (an asset id or URL), at most 2048 bytes,
    /// no control characters and nothing credential-shaped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// At most 512 bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// How a tool's call is approved when the policy would ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ToolApprovalMode {
    /// The client is asked (the default for every tool not listed).
    Ask,
    /// The call runs without a prompt.
    Allow,
}

/// A per-tool approval preset: tool public name to mode.
pub type ToolApprovals = BTreeMap<String, ToolApprovalMode>;
