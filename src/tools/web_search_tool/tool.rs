//! `WebSearchTool` configuration clamping and `Tool` trait implementation.

use super::providers::{
    html_tag_regex, parameters_contract, query_brave_search, query_duckduckgo, verify_provider_patterns,
};
use crate::tools::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use async_trait::async_trait;
use serde_json::Value;

const TOOL_NAME: &str = "web_search_tool";
const TOOL_DESCRIPTION: &str = "Search the web for information. Returns relevant search results with titles, URLs, and descriptions. Use this to find current information, news, or research topics.";
const TOOL_CATEGORIES: &[ToolCategory] = &[ToolCategory::WebBrowsing];

const MIN_SEARCH_RESULTS: usize = 1;
const MAX_SEARCH_RESULTS: usize = 20;

/// Web search tool dispatching queries to DuckDuckGo or Brave Search.
pub struct WebSearchTool {
    provider_id: String,
    brave_token: Option<String>,
    pub(super) result_limit: usize,
    request_timeout_secs: Option<u64>,
}

impl WebSearchTool {
    /// Construct a `WebSearchTool` with clamped result count (`1..=20`) and optional timeout.
    #[must_use]
    pub fn new(
        provider: String,
        brave_api_key: Option<String>,
        max_results: usize,
        timeout_secs: impl Into<Option<u64>>,
    ) -> Self {
        Self {
            provider_id: provider.trim().to_lowercase(),
            brave_token: brave_api_key,
            result_limit: max_results.clamp(MIN_SEARCH_RESULTS, MAX_SEARCH_RESULTS),
            request_timeout_secs: timeout_secs.into().map(|secs| secs.max(1)),
        }
    }
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        TOOL_DESCRIPTION
    }

    fn parameters_schema(&self) -> Value {
        parameters_contract()
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let search_query = args
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: query"))?;

        if search_query.trim().is_empty() {
            anyhow::bail!("Search query cannot be empty");
        }

        if let Some(refusal) = verify_provider_patterns(&self.provider_id, html_tag_regex()) {
            return Ok(refusal);
        }

        tracing::info!("Searching web for: {}", search_query);

        let formatted = match self.provider_id.as_str() {
            "duckduckgo" | "ddg" => {
                query_duckduckgo(search_query, self.result_limit, self.request_timeout_secs).await?
            }
            "brave" => {
                query_brave_search(
                    search_query,
                    self.brave_token.as_deref(),
                    self.result_limit,
                    self.request_timeout_secs,
                )
                .await?
            }
            unknown => anyhow::bail!(
                "Unknown search provider: '{unknown}'. Set tools.web_search.provider to 'duckduckgo' or 'brave' in config.toml"
            ),
        };

        Ok(ToolResult {
            success: true,
            output: formatted,
            error: None,
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        TOOL_CATEGORIES
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
