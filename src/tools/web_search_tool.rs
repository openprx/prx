use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use async_trait::async_trait;
use regex::Regex;
use serde_json::json;
use std::sync::LazyLock;
use std::time::Duration;

static RE_STRIP_TAGS: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| Regex::new(r"<[^>]+>"));
fn re_strip_tags() -> Result<&'static Regex, &'static regex::Error> {
    RE_STRIP_TAGS.as_ref()
}

/// Web search tool for searching the internet.
/// Supports multiple providers: DuckDuckGo (free), Brave (requires API key).
pub struct WebSearchTool {
    provider: String,
    brave_api_key: Option<String>,
    max_results: usize,
    timeout_secs: Option<u64>,
}

/// Limit on establishing a connection; not a limit on the search itself.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

impl WebSearchTool {
    /// `timeout_secs` is the optional total deadline of a search request; with
    /// `None` a request runs until it returns, fails or its turn is cancelled.
    pub fn new(
        provider: String,
        brave_api_key: Option<String>,
        max_results: usize,
        timeout_secs: impl Into<Option<u64>>,
    ) -> Self {
        Self {
            provider: provider.trim().to_lowercase(),
            brave_api_key,
            // Behavior-limits Phase 1: ceiling raised 10 -> 20 to leave headroom
            // above the schema default (15). Still a finite clamp (never 0).
            max_results: max_results.clamp(1, 20),
            timeout_secs: timeout_secs.into().map(|secs| secs.max(1)),
        }
    }

    /// A client builder with the connect limit, and the total deadline when
    /// the operator configured one.
    fn client_builder(&self) -> reqwest::ClientBuilder {
        let builder = reqwest::Client::builder().connect_timeout(CONNECT_TIMEOUT);
        match self.timeout_secs {
            Some(secs) => builder.timeout(Duration::from_secs(secs)),
            None => builder,
        }
    }

    async fn search_duckduckgo(&self, query: &str) -> anyhow::Result<String> {
        let encoded_query = urlencoding::encode(query);
        let search_url = format!("https://html.duckduckgo.com/html/?q={}", encoded_query);

        let client = self
            .client_builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36")
            .build()?;

        let response = client.get(&search_url).send().await?;
        self.parse_duckduckgo_response(response, query).await
    }

    async fn parse_duckduckgo_response(&self, response: reqwest::Response, query: &str) -> anyhow::Result<String> {
        if response.status() != reqwest::StatusCode::OK {
            anyhow::bail!("DuckDuckGo search failed with status: {}", response.status());
        }

        let html = response.text().await?;
        self.parse_duckduckgo_results(&html, query)
    }

    fn parse_duckduckgo_results(&self, html: &str, query: &str) -> anyhow::Result<String> {
        let challenge = Regex::new(
            r#"(?i)<(?:form|div)[^>]*(?:id=["']challenge-form["']|class=["'][^"']*anomaly-modal|action=["'][^"']*/anomaly\.js)"#,
        )?;
        if challenge.is_match(html) {
            anyhow::bail!(
                "DuckDuckGo returned a bot challenge; try again later or configure web_search.provider = 'brave'"
            );
        }
        // Extract result links: <a class="result__a" href="...">Title</a>
        let link_regex = Regex::new(r#"<a[^>]*class="[^"]*result__a[^"]*"[^>]*href="([^"]+)"[^>]*>([\s\S]*?)</a>"#)?;

        // Extract snippets: <a class="result__snippet">...</a>
        let snippet_regex = Regex::new(r#"<a class="result__snippet[^"]*"[^>]*>([\s\S]*?)</a>"#)?;

        let link_matches: Vec<_> = link_regex.captures_iter(html).take(self.max_results + 2).collect();

        let snippet_matches: Vec<_> = snippet_regex.captures_iter(html).take(self.max_results + 2).collect();

        if link_matches.is_empty() {
            let no_results = Regex::new(r#"(?i)<div[^>]*class=["'][^"']*\bno-results(?:__message)?\b[^"']*["']"#)?;
            if no_results.is_match(html) {
                return Ok(format!("No results found for: {}", query));
            }
            anyhow::bail!(
                "DuckDuckGo returned an unrecognized page without search results; try again later or configure web_search.provider = 'brave'"
            );
        }

        let mut lines = vec![format!("Search results for: {} (via DuckDuckGo)", query)];

        let count = link_matches.len().min(self.max_results);

        for (i, caps) in link_matches.iter().take(count).enumerate() {
            let url_str = decode_ddg_redirect_url(caps.get(1).map(|m| m.as_str()).unwrap_or(""));
            let title = strip_tags(caps.get(2).map(|m| m.as_str()).unwrap_or(""))?;

            lines.push(format!("{}. {}", i + 1, title.trim()));
            lines.push(format!("   {}", url_str.trim()));

            // Add snippet if available
            if let Some(snippet_caps) = snippet_matches.get(i) {
                let snippet = strip_tags(snippet_caps.get(1).map(|m| m.as_str()).unwrap_or(""))?;
                let snippet = snippet.trim();
                if !snippet.is_empty() {
                    lines.push(format!("   {}", snippet));
                }
            }
        }

        Ok(lines.join("\n"))
    }

    async fn search_brave(&self, query: &str) -> anyhow::Result<String> {
        let api_key = self
            .brave_api_key
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Brave API key not configured"))?;

        let encoded_query = urlencoding::encode(query);
        let search_url = format!(
            "https://api.search.brave.com/res/v1/web/search?q={}&count={}",
            encoded_query, self.max_results
        );

        let client = self.client_builder().build()?;

        let response = client
            .get(&search_url)
            .header("Accept", "application/json")
            .header("X-Subscription-Token", api_key)
            .send()
            .await?;

        if !response.status().is_success() {
            anyhow::bail!("Brave search failed with status: {}", response.status());
        }

        let json: serde_json::Value = response.json().await?;
        self.parse_brave_results(&json, query)
    }

    fn parse_brave_results(&self, json: &serde_json::Value, query: &str) -> anyhow::Result<String> {
        let results = json
            .get("web")
            .and_then(|w| w.get("results"))
            .and_then(|r| r.as_array())
            .ok_or_else(|| anyhow::anyhow!("Invalid Brave API response"))?;

        if results.is_empty() {
            return Ok(format!("No results found for: {}", query));
        }

        let mut lines = vec![format!("Search results for: {} (via Brave)", query)];

        for (i, result) in results.iter().take(self.max_results).enumerate() {
            let title = result.get("title").and_then(|t| t.as_str()).unwrap_or("No title");
            let url = result.get("url").and_then(|u| u.as_str()).unwrap_or("");
            let description = result.get("description").and_then(|d| d.as_str()).unwrap_or("");

            lines.push(format!("{}. {}", i + 1, title));
            lines.push(format!("   {}", url));
            if !description.is_empty() {
                lines.push(format!("   {}", description));
            }
        }

        Ok(lines.join("\n"))
    }
}

fn decode_ddg_redirect_url(raw_url: &str) -> String {
    if let Some(index) = raw_url.find("uddg=") {
        let encoded = &raw_url[index + 5..];
        let encoded = encoded.split('&').next().unwrap_or(encoded);
        if let Ok(decoded) = urlencoding::decode(encoded) {
            return decoded.into_owned();
        }
    }

    raw_url.to_string()
}

fn strip_tags(content: &str) -> Result<String, &'static regex::Error> {
    strip_tags_with_pattern(content, re_strip_tags())
}
fn strip_tags_with_pattern(
    content: &str,
    pattern: Result<&Regex, &'static regex::Error>,
) -> Result<String, &'static regex::Error> {
    Ok(pattern?.replace_all(content, "").to_string())
}

fn search_pattern_gate(provider: &str, pattern: Result<&Regex, &'static regex::Error>) -> Option<ToolResult> {
    if matches!(provider, "duckduckgo" | "ddg")
        && let Err(error) = pattern
    {
        return Some(ToolResult {
            success: false,
            output: String::new(),
            error: Some(format!("search result pattern unavailable: {error}")),
        });
    }
    None
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str {
        "web_search_tool"
    }

    fn description(&self) -> &str {
        "Search the web for information. Returns relevant search results with titles, URLs, and descriptions. Use this to find current information, news, or research topics."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "The search query. Be specific for better results."
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let query = args
            .get("query")
            .and_then(|q| q.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: query"))?;

        if query.trim().is_empty() {
            anyhow::bail!("Search query cannot be empty");
        }

        if let Some(result) = search_pattern_gate(&self.provider, re_strip_tags()) {
            return Ok(result);
        }

        tracing::info!("Searching web for: {}", query);

        let result = match self.provider.as_str() {
            "duckduckgo" | "ddg" => self.search_duckduckgo(query).await?,
            "brave" => self.search_brave(query).await?,
            _ => anyhow::bail!(
                "Unknown search provider: '{}'. Set tools.web_search.provider to 'duckduckgo' or 'brave' in config.toml",
                self.provider
            ),
        };

        Ok(ToolResult {
            success: true,
            output: result,
            error: None,
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::WebBrowsing]
    }
}

#[allow(clippy::indexing_slicing)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_pattern_gate_rejects_ddg_pattern_error() {
        static ERROR: LazyLock<regex::Error> =
            LazyLock::new(|| regex::Error::Syntax("test: injected pattern failure".to_string()));
        for provider in ["ddg", "duckduckgo"] {
            let result =
                search_pattern_gate(provider, Err(&ERROR)).expect("test: broken search pattern refuses execution");
            assert!(
                !result.success,
                "broken search pattern must produce a failed ToolResult"
            );
            assert!(result.error.is_some(), "pattern refusal must explain the failure");
        }
        assert!(
            search_pattern_gate("brave", Err(&ERROR)).is_none(),
            "Brave does not use the HTML pattern"
        );
        assert!(
            search_pattern_gate("ddg", re_strip_tags()).is_none(),
            "valid pattern must permit search"
        );
    }

    #[test]
    fn test_tool_name() {
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 5, 15);
        assert_eq!(tool.name(), "web_search_tool");
    }

    #[test]
    fn test_tool_description() {
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 5, 15);
        assert!(tool.description().contains("Search the web"));
    }

    #[test]
    fn test_parameters_schema() {
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 5, 15);
        let schema = tool.parameters_schema();
        assert_eq!(schema["type"], "object");
        assert!(schema["properties"]["query"].is_object());
    }

    #[test]
    fn test_strip_tags() {
        let html = "<b>Hello</b> <i>World</i>";
        assert_eq!(strip_tags(html).expect("test: strip tags"), "Hello World");
    }

    #[test]
    fn test_parse_duckduckgo_results_empty() {
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 5, 15);
        let result = tool
            .parse_duckduckgo_results(r#"<div class="no-results__message">No results found</div>"#, "test")
            .unwrap();
        assert!(result.contains("No results found"));
    }

    #[test]
    fn duckduckgo_rejects_challenges_and_unrecognized_pages() {
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 5, 15);
        for html in ["", "<html>No results here</html>", "<html>Service unavailable</html>"] {
            let error = tool.parse_duckduckgo_results(html, "test").unwrap_err();
            assert!(error.to_string().contains("unrecognized page"));
        }
        for html in [
            r#"<form id="challenge-form" action="/anomaly.js">challenge</form>"#,
            r#"<div class="anomaly-modal__modal">challenge</div>"#,
            r#"<form action="//duckduckgo.com/anomaly.js?fixture=1">challenge</form>"#,
        ] {
            // A challenge must win even if the page also carries a result link.
            let html = format!(r#"{html}<a class="result__a" href="https://example.com">Title</a>"#);
            let error = tool.parse_duckduckgo_results(&html, "test").unwrap_err();
            assert!(error.to_string().contains("bot challenge"));
        }
    }

    #[tokio::test]
    async fn duckduckgo_requires_http_200_before_parsing_results() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 5, 15);
        for status in [200, 202, 204, 429, 500] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = BufReader::new(&mut socket);
                loop {
                    let mut line = String::new();
                    assert!(request.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let body = r#"<a class="result__a" href="https://example.com">Title</a>"#;
                let response = format!(
                    "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            });
            let response = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap()
                .get(format!("http://{address}/html/"))
                .send()
                .await
                .unwrap();
            let result = tool.parse_duckduckgo_response(response, "test").await;
            server.await.unwrap();
            if status == 200 {
                assert!(result.unwrap().contains("https://example.com"));
            } else {
                assert!(result.unwrap_err().to_string().contains(&format!("status: {status}")));
            }
        }
    }

    #[test]
    fn test_parse_duckduckgo_results_with_data() {
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 5, 15);
        let html = r#"
            <a class="result__a" href="https://example.com">Example Title</a>
            <a class="result__snippet">This is a description</a>
        "#;
        let result = tool.parse_duckduckgo_results(html, "test").unwrap();
        assert!(result.contains("Example Title"));
        assert!(result.contains("https://example.com"));
    }

    #[test]
    fn test_parse_duckduckgo_results_decodes_redirect_url() {
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 5, 15);
        let html = r#"
            <a class="result__a" href="https://duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fpath%3Fa%3D1&amp;rut=test">Example Title</a>
            <a class="result__snippet">This is a description</a>
        "#;
        let result = tool.parse_duckduckgo_results(html, "test").unwrap();
        assert!(result.contains("https://example.com/path?a=1"));
        assert!(!result.contains("rut=test"));
    }

    #[test]
    fn test_constructor_clamps_web_search_limits() {
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 0, 0);
        let html = r#"
            <a class="result__a" href="https://example.com">Example Title</a>
            <a class="result__snippet">This is a description</a>
        "#;
        let result = tool.parse_duckduckgo_results(html, "test").unwrap();
        assert!(result.contains("Example Title"));

        // Behavior-limits Phase 1: lower bound stays 1 (0 -> 1), upper ceiling
        // raised 10 -> 20 to leave headroom above the schema default (15).
        assert_eq!(
            WebSearchTool::new("duckduckgo".to_string(), None, 0, 1).max_results,
            1,
            "max_results must clamp up to the floor of 1"
        );
        assert_eq!(
            WebSearchTool::new("duckduckgo".to_string(), None, 15, 1).max_results,
            15,
            "schema default (15) must pass through unclamped"
        );
        assert_eq!(
            WebSearchTool::new("duckduckgo".to_string(), None, 1000, 1).max_results,
            20,
            "max_results must clamp down to the Phase 1 ceiling of 20"
        );
    }

    #[tokio::test]
    async fn test_execute_missing_query() {
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 5, 15);
        let result = tool.execute(json!({})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_execute_empty_query() {
        let tool = WebSearchTool::new("duckduckgo".to_string(), None, 5, 15);
        let result = tool.execute(json!({"query": ""})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_execute_brave_without_api_key() {
        let tool = WebSearchTool::new("brave".to_string(), None, 5, 15);
        let result = tool.execute(json!({"query": "test"})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("API key"));
    }

    #[test]
    fn web_search_tool_hardcoded_patterns_compile() {
        assert!(re_strip_tags().is_ok(), "hardcoded re_strip_tags must compile");
    }

    #[test]
    fn strip_tags_propagates_pattern_error() {
        static ERROR: LazyLock<regex::Error> =
            LazyLock::new(|| regex::Error::Syntax("test: injected pattern failure".to_string()));
        assert!(
            strip_tags_with_pattern("<b>text</b>", Err(&ERROR)).is_err(),
            "broken tag stripper must reject unprocessed output"
        );
    }
}
