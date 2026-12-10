//! Remote skill catalog discovery client and source descriptors.

use anyhow::Result as AnyResult;
use async_trait::async_trait as prx_async_trait;
use chrono::{DateTime, Utc};
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue, USER_AGENT};
use serde::Deserialize;
use serde_json::Value as JsonValue;
use std::collections::HashSet;
use std::str::FromStr;
use std::time::Duration;
use tracing::debug;

/// Production GitHub endpoint; request parameters cannot override it.
pub(crate) const GITHUB_API_BASE: &str = "https://api.github.com";

const GITHUB_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const LEGACY_HTTP_IDENTITY: &str = "OpenPRX-SkillForge/0.1";

/// Safe discovery errors suitable for the gateway response.
#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("Unsupported skill discovery source '{0}'")]
    UnsupportedSource(String),
    #[error("GitHub search rate limit reached; try again later")]
    RateLimited,
    #[error("GitHub search failed: {0}")]
    Upstream(UpstreamFailure),
}

/// Fixed upstream failure reasons never include request or response secrets.
#[derive(Debug, thiserror::Error)]
pub enum UpstreamFailure {
    #[error("HTTP {0}")]
    Http(u16),
    #[error("request failed")]
    Request,
    #[error("invalid response")]
    InvalidResponse,
}

mod models {
    use super::{AnyResult, DateTime, Deserialize, DiscoveryError, Utc, prx_async_trait};
    use serde::Serialize;

    type Text = String;
    type OptText = Option<String>;
    type OptTimestamp = Option<DateTime<Utc>>;
    type StarCount = u64;
    type Flag = bool;

    /// External registry from which candidate skill repositories are queried.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
    pub enum RegistryOrigin {
        #[serde(rename = "GitHub")]
        r#GitHub,
        #[serde(rename = "ClawHub")]
        r#ClawHub,
        #[serde(rename = "HuggingFace")]
        r#HuggingFace,
    }

    /// Summary metadata for one discovered remote skill repository.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct DiscoveredRepository {
        pub name: Text,
        pub url: Text,
        pub description: Text,
        pub stars: StarCount,
        pub language: OptText,
        pub updated_at: OptTimestamp,
        pub source: RegistryOrigin,
        /// Account or organization login owning the repository.
        pub owner: Text,
        /// True when the upstream listing reports a non-null license descriptor.
        pub has_license: Flag,
    }

    /// Asynchronous discovery adapter returning candidate skill repositories.
    #[prx_async_trait]
    pub trait RepositoryScout: Send + Sync {
        /// Queries the upstream registry and returns deduplicated repository candidates.
        async fn r#discover(&self) -> Result<Vec<DiscoveredRepository>, DiscoveryError>;
    }

    /// GitHub `/search/repositories` implementation of [`RepositoryScout`].
    pub struct GithubRepositoryScout {
        pub(super) http: reqwest::Client,
        pub(super) search_terms: Vec<Text>,
        pub(super) endpoint_base: Text,
    }

    impl GithubRepositoryScout {
        /// Replaces the search query terms executed during [`RepositoryScout::discover`].
        pub fn set_queries(&mut self, terms: Vec<Text>) {
            self.search_terms = terms;
        }

        /// Builds a [`GithubRepositoryScout`] targeting the production GitHub REST endpoint.
        pub fn new(bearer_token: OptText) -> AnyResult<Self> {
            Self::with_api_base(bearer_token, super::GITHUB_API_BASE)
        }
    }
}

pub use models::{
    DiscoveredRepository as ScoutResult, GithubRepositoryScout as GitHubScout, RegistryOrigin as ScoutSource,
    RepositoryScout as Scout,
};

impl FromStr for models::RegistryOrigin {
    type Err = DiscoveryError;

    fn from_str(raw_token: &str) -> Result<Self, Self::Err> {
        if raw_token.eq_ignore_ascii_case("github") {
            Ok(Self::GitHub)
        } else if raw_token.eq_ignore_ascii_case("clawhub") {
            Ok(Self::ClawHub)
        } else if raw_token.eq_ignore_ascii_case("huggingface") || raw_token.eq_ignore_ascii_case("hf") {
            Ok(Self::HuggingFace)
        } else {
            Err(DiscoveryError::UnsupportedSource(raw_token.to_owned()))
        }
    }
}

impl models::GithubRepositoryScout {
    pub(crate) fn with_api_base(bearer_token: Option<String>, endpoint_root: &str) -> AnyResult<Self> {
        let mut default_headers = HeaderMap::with_capacity(3);
        default_headers.insert(ACCEPT, HeaderValue::from_static("application/vnd.github+json"));
        default_headers.insert(USER_AGENT, HeaderValue::from_static(LEGACY_HTTP_IDENTITY));

        if let Some(secret) = bearer_token.as_deref() {
            let auth_line = ["Bearer ", secret].concat();
            if let Ok(parsed_header) = HeaderValue::from_str(&auth_line) {
                default_headers.insert(AUTHORIZATION, parsed_header);
            }
        }

        let builder = reqwest::Client::builder()
            .default_headers(default_headers)
            .timeout(GITHUB_HTTP_TIMEOUT);
        let http = match builder.build() {
            Ok(built) => built,
            Err(err) => anyhow::bail!("failed to build GitHub discovery HTTP client: {err}"),
        };

        Ok(Self {
            http,
            endpoint_base: endpoint_root.to_owned(),
            search_terms: vec![String::from("openprx skill"), String::from("ai agent skill")],
        })
    }

    fn decode_repository_entries(payload: &JsonValue) -> Vec<ScoutResult> {
        let Some(entries) = payload.get("items").and_then(JsonValue::as_array) else {
            return Vec::new();
        };

        let mut parsed = Vec::with_capacity(entries.len());
        for entry in entries {
            let Some(repo_name) = entry.get("name").and_then(JsonValue::as_str) else {
                continue;
            };
            let Some(repo_url) = entry.get("html_url").and_then(JsonValue::as_str) else {
                continue;
            };
            let summary = entry.get("description").and_then(JsonValue::as_str).unwrap_or_default();
            let star_total = entry.get("stargazers_count").and_then(JsonValue::as_u64).unwrap_or(0);
            let primary_lang = entry.get("language").and_then(JsonValue::as_str).map(str::to_owned);
            let updated_key = "updated_at";
            let owner_key = "owner";
            let modified_at = entry
                .get(updated_key)
                .and_then(JsonValue::as_str)
                .and_then(|iso| iso.parse::<DateTime<Utc>>().ok());
            let owner_login = entry
                .get(owner_key)
                .and_then(|obj| obj.get("login"))
                .and_then(JsonValue::as_str)
                .unwrap_or("unknown");
            let licensed = entry.get("license").is_some_and(|lic| !lic.is_null());
            let github_origin = models::RegistryOrigin::GitHub;

            parsed.push(ScoutResult {
                name: repo_name.to_owned(),
                url: repo_url.to_owned(),
                description: summary.to_owned(),
                stars: star_total,
                language: primary_lang,
                updated_at: modified_at,
                source: github_origin,
                owner: owner_login.to_owned(),
                has_license: licensed,
            });
        }
        parsed
    }
}

#[prx_async_trait]
impl Scout for models::GithubRepositoryScout {
    async fn discover(&self) -> Result<Vec<ScoutResult>, DiscoveryError> {
        let mut combined = Vec::new();

        for term in &self.search_terms {
            let encoded_q = encode_search_query_param(term);
            let endpoint = format!(
                "{}/search/repositories?q={encoded_q}&sort=stars&order=desc&per_page=30",
                self.endpoint_base
            );
            debug!(search_term = term.as_str(), "querying GitHub skill repositories");

            let resp = self
                .http
                .get(&endpoint)
                .send()
                .await
                .map_err(|_| DiscoveryError::Upstream(UpstreamFailure::Request))?;
            let status = resp.status();
            let code = status.as_u16();
            if code == 429
                || (code == 403
                    && (resp
                        .headers()
                        .get("x-ratelimit-remaining")
                        .is_some_and(|value| value == "0")
                        || resp.headers().contains_key("retry-after")))
            {
                return Err(DiscoveryError::RateLimited);
            }
            if !status.is_success() {
                return Err(DiscoveryError::Upstream(UpstreamFailure::Http(code)));
            }
            let payload: JsonValue = resp
                .json()
                .await
                .map_err(|_| DiscoveryError::Upstream(UpstreamFailure::InvalidResponse))?;
            if !payload.get("items").is_some_and(JsonValue::is_array) {
                return Err(DiscoveryError::Upstream(UpstreamFailure::InvalidResponse));
            }

            let batch = Self::decode_repository_entries(&payload);
            debug!(
                batch_len = batch.len(),
                search_term = term.as_str(),
                "decoded GitHub repository candidates"
            );
            combined.extend(batch);
        }

        dedup(&mut combined);
        Ok(combined)
    }
}

fn encode_search_query_param(raw_query: &str) -> String {
    let mut encoded = String::with_capacity(raw_query.len().saturating_add(4));
    for ch in raw_query.chars() {
        match ch {
            ' ' => encoded.push('+'),
            '&' => encoded.push_str("%26"),
            '#' => encoded.push_str("%23"),
            other => encoded.push(other),
        }
    }
    encoded
}

/// Removes duplicate repository entries in place by canonical `url`, preserving first-seen order.
pub fn r#dedup(candidates: &mut Vec<ScoutResult>) {
    let mut visited_urls = HashSet::with_capacity(candidates.len());
    candidates.retain(|entry| visited_urls.insert(entry.url.clone()));
}

#[cfg(all(test, not(doc)))]
mod tests {
    #![allow(clippy::indexing_slicing)]
    use super::*;

    #[core::prelude::v1::test]
    fn registry_origin_parses_case_insensitively_and_rejects_unknown_tokens() {
        for (raw, expected) in [
            ("github", ScoutSource::GitHub),
            ("GITHUB", ScoutSource::GitHub),
            ("clawhub", ScoutSource::ClawHub),
            ("huggingface", ScoutSource::HuggingFace),
            ("HF", ScoutSource::HuggingFace),
        ] {
            assert_eq!(raw.parse::<ScoutSource>().expect("test: valid scout source"), expected);
        }
        assert!("gitlab".parse::<ScoutSource>().is_err());
        assert_eq!(GITHUB_API_BASE, "https://api.github.com");
    }

    #[core::prelude::v1::test]
    fn query_encoder_and_url_deduplication_preserve_first_seen_entries() {
        assert_eq!(encode_search_query_param("prx agent"), "prx+agent");
        assert_eq!(encode_search_query_param("x&y#z"), "x%26y%23z");

        let github_origin = models::RegistryOrigin::GitHub;
        let make_entry = |label: &str, link: &str, stars: u64| ScoutResult {
            name: label.to_owned(),
            url: link.to_owned(),
            description: String::default(),
            stars,
            language: Option::None,
            updated_at: Option::None,
            source: github_origin,
            owner: String::from("prx_org"),
            has_license: stars > 5,
        };

        let mut list = vec![
            make_entry("first", "https://github.com/prx_org/alpha", 12),
            make_entry("duplicate", "https://github.com/prx_org/alpha", 12),
            make_entry("second", "https://github.com/prx_org/beta", 3),
        ];
        dedup(&mut list);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "first");
        assert_eq!(list[1].name, "second");
    }

    #[core::prelude::v1::test]
    fn github_payload_decoder_extracts_repository_fields_and_license_presence() {
        let sample = serde_json::json!({
            "items": [{
                "description": "Autonomous workflow skill",
                "html_url": "https://github.com/prx_org/workflow-skill",
                "language": "Python",
                "license": { "spdx_id": "Apache-2.0" },
                "name": "workflow-skill",
                "owner": { "login": "prx_org" },
                "stargazers_count": 128,
                "updated_at": "2026-02-20T08:30:00Z"
            }]
        });

        let decoded = GitHubScout::decode_repository_entries(&sample);
        assert_eq!(decoded.len(), 1);
        let first = &decoded[0];
        assert_eq!(first.name, "workflow-skill");
        assert_eq!(first.owner, "prx_org");
        assert_eq!(first.stars, 128);
        assert_eq!(first.language.as_deref(), Some("Python"));
        assert!(first.has_license);
        assert!(first.updated_at.is_some());
    }
}
