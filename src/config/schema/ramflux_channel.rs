//! `[channels_config.ramflux]` — local bridge to a ramflux agent-host.
//!
//! The socket is a same-user 0600 Unix socket. prx does not hold ramflux keys.
//! The effective autonomy is the lower of `authorization_mode` (default
//! `full`) and the optional `authorization` of `bridge.hello` (default `full`).

use super::{Deserialize, JsonSchema, Result, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

const fn default_max_in_flight() -> u8 {
    1
}

const fn default_encrypt_at_rest() -> bool {
    true
}

fn default_block_types() -> Vec<String> {
    [
        "Text",
        "Markdown",
        "Heading",
        "KeyValue",
        "Metric",
        "List",
        "TableFallback",
        "Form",
        "Input",
        "Select",
        "Progress",
        "LogStream",
        "Warning",
        "Error",
        "Success",
        "Approval",
        "ActionGroup",
        "FilePreview",
        "Fallback",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// prx's own autonomy ceiling for the bridge. The effective mode is the
/// lower of this value and `bridge.hello.authorization`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum RamfluxAuthorizationMode {
    /// Full unless the agent-host declares `supervised` in `bridge.hello`.
    #[default]
    Full,
    /// Always supervised, even when the agent-host declares full.
    Supervised,
}

impl RamfluxAuthorizationMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Supervised => "supervised",
        }
    }
}

/// What to do with a new inbound message while a turn for that conversation is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum RamfluxOnNewMessage {
    #[default]
    Queue,
    Interrupt,
}

/// Operator limits for `reply.surface` blocks and actions. Each is unset by
/// default (no limit); the structural schema checks apply either way.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RamfluxSurfaceLimits {
    #[serde(default)]
    pub max_blocks: Option<u32>,
    #[serde(default)]
    pub max_actions: Option<u32>,
    #[serde(default)]
    pub max_bytes: Option<u32>,
}

/// Operator options for `attachment.fetch`. Every attachment of a message is
/// fetched; there is no count limit and no deadline.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RamfluxAttachmentFetch {
    /// Operator cap sent as `max_bytes` for every fetch. Unset (the default)
    /// sends the attachment's declared `size`.
    #[serde(default)]
    pub max_bytes: Option<u64>,
}

/// Persona for one ramflux AI account. Missing fields fall back to the global agent.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct RamfluxAccountConfig {
    /// Path to a system-prompt file. Relative paths are resolved from the workspace.
    #[serde(default)]
    pub system_prompt_file: Option<PathBuf>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub scope_profile: Option<String>,
    /// Cross-conversation memory retrieval. Off unless the owner sets it.
    #[serde(default)]
    pub cross_conversation_retrieval: bool,
}

/// Local ramflux agent-host bridge (`[channels_config.ramflux]`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RamfluxConfig {
    /// Socket of an instance built without an account (library and test
    /// use). The daemon starts one instance per entry of `accounts`, each on
    /// `<workspace>/ramflux/run/<sha256-hex(account id)>.sock`, and does not
    /// use this key. The channel creates `ramflux` and `run` at mode `0700`.
    #[serde(default)]
    pub socket_path: Option<PathBuf>,
    #[serde(default)]
    pub authorization_mode: RamfluxAuthorizationMode,
    #[serde(default = "default_max_in_flight")]
    pub max_in_flight_per_conversation: u8,
    #[serde(default)]
    pub on_new_message: RamfluxOnNewMessage,
    /// Turn wall clock, in seconds. Unset (the default) means no wall clock:
    /// a turn runs until it finishes or is cancelled.
    #[serde(default)]
    pub turn_wall_clock_secs: Option<u64>,
    /// How long a supervised `approval.request` waits for its decision, in
    /// seconds. Unset (the default) waits without expiry; `expires_at_ms` is
    /// then `null` on the wire.
    #[serde(default)]
    pub approval_wait_secs: Option<u64>,
    #[serde(default)]
    pub surface_limits: RamfluxSurfaceLimits,
    #[serde(default = "default_block_types")]
    pub allowed_block_types: Vec<String>,
    #[serde(default)]
    pub attachment_fetch: RamfluxAttachmentFetch,
    #[serde(default = "default_encrypt_at_rest")]
    pub encrypt_at_rest: bool,
    /// One channel instance and one socket per entry. No entry: the daemon
    /// opens no socket.
    #[serde(default)]
    pub accounts: BTreeMap<String, RamfluxAccountConfig>,
}

impl Default for RamfluxConfig {
    fn default() -> Self {
        Self {
            socket_path: None,
            authorization_mode: RamfluxAuthorizationMode::Full,
            max_in_flight_per_conversation: default_max_in_flight(),
            on_new_message: RamfluxOnNewMessage::Queue,
            turn_wall_clock_secs: None,
            approval_wait_secs: None,
            surface_limits: RamfluxSurfaceLimits::default(),
            allowed_block_types: default_block_types(),
            attachment_fetch: RamfluxAttachmentFetch::default(),
            encrypt_at_rest: default_encrypt_at_rest(),
            accounts: BTreeMap::new(),
        }
    }
}

impl RamfluxConfig {
    /// Reject limits and account ids that cannot be enforced.
    ///
    /// # Errors
    ///
    /// Returns an error when a limit that is set is zero, the block allow-list
    /// is empty, or an account id is empty or contains `/`.
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.max_in_flight_per_conversation >= 1,
            "channels_config.ramflux.max_in_flight_per_conversation must be at least 1"
        );
        anyhow::ensure!(
            self.turn_wall_clock_secs.is_none_or(|secs| secs >= 1),
            "channels_config.ramflux.turn_wall_clock_secs must be at least 1 when set"
        );
        anyhow::ensure!(
            self.approval_wait_secs.is_none_or(|secs| secs >= 1),
            "channels_config.ramflux.approval_wait_secs must be at least 1 when set"
        );
        let limits = &self.surface_limits;
        anyhow::ensure!(
            [limits.max_blocks, limits.max_actions, limits.max_bytes]
                .iter()
                .all(|limit| limit.is_none_or(|value| value >= 1)),
            "channels_config.ramflux.surface_limits values must be at least 1 when set"
        );
        anyhow::ensure!(
            self.attachment_fetch.max_bytes.is_none_or(|max_bytes| max_bytes >= 1),
            "channels_config.ramflux.attachment_fetch.max_bytes must be at least 1 when set"
        );
        anyhow::ensure!(
            !self.allowed_block_types.is_empty(),
            "channels_config.ramflux.allowed_block_types must not be empty"
        );
        if let Some(path) = &self.socket_path {
            anyhow::ensure!(
                !path.as_os_str().is_empty(),
                "channels_config.ramflux.socket_path must not be empty"
            );
        }
        for account_id in self.accounts.keys() {
            anyhow::ensure!(
                !account_id.is_empty() && !account_id.contains('/') && !account_id.contains('\\'),
                "channels_config.ramflux.accounts key must be a non-empty account id without a path separator"
            );
        }
        Ok(())
    }

    /// Socket of an instance without an account. The default is
    /// `<workspace>/ramflux/run/ramflux.sock`.
    #[must_use]
    pub fn resolve_socket_path(&self, workspace_dir: &std::path::Path) -> PathBuf {
        if let Some(path) = &self.socket_path {
            return path.clone();
        }
        workspace_dir.join("ramflux").join("run").join("ramflux.sock")
    }
}
