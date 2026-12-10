//! Header transport selection (`x-api-key` vs `Authorization: Bearer`) for Anthropic credentials.

use serde::{Deserialize, Serialize};

const ANTHROPIC_API_KEY_PREFIX: &str = "sk-ant-api";

/// HTTP authentication header style used when calling Anthropic APIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AnthropicAuthKind {
    /// Platform API key transmitted in the `x-api-key` request header.
    ApiKey,
    /// Bearer credential transmitted in the `Authorization` request header.
    Authorization,
}

impl AnthropicAuthKind {
    /// Canonical string stored in profile metadata under `auth_kind`.
    pub const fn as_metadata_value(self) -> &'static str {
        match self {
            Self::ApiKey => "api-key",
            Self::Authorization => "authorization",
        }
    }

    /// Parse an operator-supplied or stored `auth_kind` label.
    pub fn from_metadata_value(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "api-key" | "x-api-key" | "apikey" => Some(Self::ApiKey),
            "authorization" | "bearer" | "auth-token" | "oauth" => Some(Self::Authorization),
            _ => None,
        }
    }
}

/// Infer the Anthropic authentication transport for `credential`, honoring a
/// recognized `explicit_override` first.
pub fn detect_auth_kind(credential: &str, explicit_override: Option<&str>) -> AnthropicAuthKind {
    if let Some(chosen) = explicit_override.and_then(AnthropicAuthKind::from_metadata_value) {
        return chosen;
    }

    let cleaned = credential.trim();
    if cleaned.bytes().filter(|&b| b == b'.').count() >= 2 {
        return AnthropicAuthKind::Authorization;
    }
    if cleaned.starts_with(ANTHROPIC_API_KEY_PREFIX) {
        return AnthropicAuthKind::ApiKey;
    }
    AnthropicAuthKind::ApiKey
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_aliases_map_to_expected_scheme() {
        assert_eq!(
            AnthropicAuthKind::from_metadata_value("authorization"),
            Some(AnthropicAuthKind::Authorization),
            "authorization alias must resolve to bearer transport"
        );
        assert_eq!(
            AnthropicAuthKind::from_metadata_value("x-api-key"),
            Some(AnthropicAuthKind::ApiKey),
            "x-api-key alias must resolve to api-key transport"
        );
        assert_eq!(
            AnthropicAuthKind::from_metadata_value("unknown-mode"),
            None,
            "unrecognized label must return None"
        );
    }

    #[test]
    fn explicit_hint_overrides_token_shape() {
        assert_eq!(
            detect_auth_kind("sk-ant-api-sample", Some("authorization")),
            AnthropicAuthKind::Authorization,
            "explicit override must take precedence over sk-ant-api prefix"
        );
    }

    #[test]
    fn three_segment_token_selects_authorization_header() {
        assert_eq!(
            detect_auth_kind("hdr.body.sig", None),
            AnthropicAuthKind::Authorization,
            "JWT-shaped token must select Authorization header"
        );
    }

    #[test]
    fn standard_key_prefix_selects_api_key_header() {
        assert_eq!(
            detect_auth_kind("sk-ant-api03-placeholder", None),
            AnthropicAuthKind::ApiKey,
            "platform API key prefix must select x-api-key header"
        );
    }
}
