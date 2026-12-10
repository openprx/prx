use super::{Deserialize, JsonSchema, Serialize, default_true};

// ── Secrets (encrypted credential store) ────────────────────────

/// Secrets encryption configuration (`[secrets]` section).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SecretsConfig {
    /// Enable encryption for API keys and tokens in config.toml
    #[serde(default = "default_true")]
    pub encrypt: bool,
}

impl Default for SecretsConfig {
    fn default() -> Self {
        Self { encrypt: true }
    }
}

/// Authentication configuration (`[auth]` section).
///
/// OAuth credentials (for example OpenAI Codex via Sign in with ChatGPT) are
/// obtained through interactive OAuth (`prx init --interactive` or
/// `prx auth login`) and stored in the encrypted auth profile store.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthConfig {}
