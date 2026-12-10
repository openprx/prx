//! In-memory data structures representing provider OAuth and static token profiles.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;

pub(super) const SCHEMA_VERSION_V1: u32 = 1;

/// Credential flavor stored inside an [`AuthProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthProfileKind {
    /// Refreshable or expiring OAuth 2.0 token bundle.
    OAuth,
    /// Static bearer token or API key.
    Token,
}

impl AuthProfileKind {
    pub(super) const fn wire_tag(self) -> &'static str {
        match self {
            Self::OAuth => "oauth",
            Self::Token => "token",
        }
    }

    pub(super) fn from_wire_tag(tag: &str) -> anyhow::Result<Self> {
        match tag {
            "oauth" => Ok(Self::OAuth),
            "token" => Ok(Self::Token),
            unknown => anyhow::bail!("Unsupported auth profile kind: {unknown}"),
        }
    }
}

/// OAuth 2.0 access/refresh/ID token bundle with optional UTC expiry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenSet {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

impl TokenSet {
    /// Return `true` when `expires_at` is present and falls at or before `now + window`.
    pub fn is_expiring_within(&self, window: Duration) -> bool {
        let Some(deadline) = self.expires_at else {
            return false;
        };
        let margin = chrono::Duration::from_std(window).unwrap_or_default();
        deadline <= Utc::now() + margin
    }
}

/// Decrypted authentication profile entry associated with a provider and profile name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthProfile {
    pub id: String,
    pub provider: String,
    pub profile_name: String,
    pub kind: AuthProfileKind,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub token_set: Option<TokenSet>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl AuthProfile {
    /// Build a new OAuth-backed profile stamped with the current UTC time.
    pub fn new_oauth(provider: &str, profile_name: &str, tokens: TokenSet) -> Self {
        let timestamp = Utc::now();
        Self {
            id: profile_id(provider, profile_name),
            provider: provider.to_owned(),
            profile_name: profile_name.to_owned(),
            kind: AuthProfileKind::OAuth,
            account_id: None,
            workspace_id: None,
            token_set: Some(tokens),
            token: None,
            metadata: BTreeMap::new(),
            created_at: timestamp,
            updated_at: timestamp,
        }
    }

    /// Build a new static-token profile stamped with the current UTC time.
    pub fn new_token(provider: &str, profile_name: &str, secret: String) -> Self {
        let timestamp = Utc::now();
        Self {
            id: profile_id(provider, profile_name),
            provider: provider.to_owned(),
            profile_name: profile_name.to_owned(),
            kind: AuthProfileKind::Token,
            account_id: None,
            workspace_id: None,
            token_set: None,
            token: Some(secret),
            metadata: BTreeMap::new(),
            created_at: timestamp,
            updated_at: timestamp,
        }
    }
}

/// Complete decrypted snapshot of `auth-profiles.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthProfilesData {
    pub schema_version: u32,
    pub updated_at: DateTime<Utc>,
    pub active_profiles: BTreeMap<String, String>,
    pub profiles: BTreeMap<String, AuthProfile>,
}

impl Default for AuthProfilesData {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION_V1,
            updated_at: Utc::now(),
            active_profiles: BTreeMap::new(),
            profiles: BTreeMap::new(),
        }
    }
}

/// Format the canonical `<provider>:<profile_name>` key for a profile entry.
pub fn profile_id(provider: &str, profile_name: &str) -> String {
    format!("{}:{}", provider.trim(), profile_name.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_profile_key_joins_trimmed_parts() {
        assert_eq!(
            profile_id("openai-codex", "default"),
            "openai-codex:default",
            "profile_id must join provider and profile name with a colon"
        );
    }

    #[test]
    fn expiry_window_detects_imminent_expiration() {
        let bundle = TokenSet {
            access_token: "acc".into(),
            refresh_token: Some("ref".into()),
            id_token: None,
            expires_at: Some(Utc::now() + chrono::Duration::seconds(10)),
            token_type: Some("Bearer".into()),
            scope: None,
        };

        assert!(
            bundle.is_expiring_within(Duration::from_secs(15)),
            "10s remaining must be considered expiring within a 15s skew"
        );
        assert!(
            !bundle.is_expiring_within(Duration::from_secs(1)),
            "10s remaining must not be considered expiring within a 1s skew"
        );
    }
}
