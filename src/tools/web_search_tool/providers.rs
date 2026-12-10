//! DuckDuckGo HTML scraper and Brave Search REST API client helpers.

use crate::tools::traits::ToolResult;
use regex::Regex;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::sync::LazyLock;
use std::time::Duration;

const CONNECT_DEADLINE: Duration = Duration::from_secs(15);
const DDG_BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

static HTML_TAG_PATTERN: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| Regex::new(r"<[^>]+>"));
static DDG_CHALLENGE_PATTERN: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)<(?:form|div)[^>]*(?:id=["']challenge-form["']|class=["'][^"']*anomaly-modal|action=["'][^"']*/anomaly\.js)"#,
    )
});
static DDG_RESULT_LINK_PATTERN: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r#"<a[^>]*class="[^"]*result__a[^"]*"[^>]*href="([^"]+)"[^>]*>([\s\S]*?)</a>"#));
static DDG_SNIPPET_PATTERN: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r#"<a class="result__snippet[^"]*"[^>]*>([\s\S]*?)</a>"#));
static DDG_EMPTY_PATTERN: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r#"(?i)<div[^>]*class=["'][^"']*\bno-results(?:__message)?\b[^"']*["']"#));

/// JSON parameter schema published for `web_search_tool`.
pub(super) fn parameters_contract() -> Value {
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

pub(super) fn html_tag_regex() -> Result<&'static Regex, &'static regex::Error> {
    HTML_TAG_PATTERN.as_ref()
}

pub(super) fn strip_html_markup(raw_html: &str) -> Result<String, &'static regex::Error> {
    strip_markup_with(raw_html, html_tag_regex())
}

pub(super) fn strip_markup_with(
    raw_html: &str,
    compiled: Result<&Regex, &'static regex::Error>,
) -> Result<String, &'static regex::Error> {
    Ok(compiled?.replace_all(raw_html, "").into_owned())
}

pub(super) fn verify_provider_patterns(
    provider_id: &str,
    tag_pattern: Result<&Regex, &'static regex::Error>,
) -> Option<ToolResult> {
    if matches!(provider_id, "duckduckgo" | "ddg")
        && let Err(compile_err) = tag_pattern
    {
        return Some(ToolResult {
            success: false,
            output: String::new(),
            error: Some(format!("search result pattern unavailable: {compile_err}")),
        });
    }
    None
}

fn configure_http_client(request_timeout_secs: Option<u64>) -> reqwest::ClientBuilder {
    let base = reqwest::Client::builder().connect_timeout(CONNECT_DEADLINE);
    match request_timeout_secs {
        Some(secs) => base.timeout(Duration::from_secs(secs)),
        None => base,
    }
}

/// Extract the destination URL from a DuckDuckGo `/l/?uddg=...` redirect link.
pub(super) fn unwrap_ddg_redirect(href: &str) -> String {
    if let Some((_, after_key)) = href.split_once("uddg=") {
        let encoded_target = after_key.split('&').next().unwrap_or(after_key);
        if let Ok(unencoded) = urlencoding::decode(encoded_target) {
            return unencoded.into_owned();
        }
    }
    href.to_owned()
}

/// Execute a DuckDuckGo HTML search and render up to `result_limit` entries.
pub(super) async fn query_duckduckgo(
    query: &str,
    result_limit: usize,
    timeout_secs: Option<u64>,
) -> anyhow::Result<String> {
    let endpoint = format!("https://html.duckduckgo.com/html/?q={}", urlencoding::encode(query));
    let client = configure_http_client(timeout_secs)
        .user_agent(DDG_BROWSER_USER_AGENT)
        .build()?;
    let response = client.get(&endpoint).send().await?;
    decode_duckduckgo_http_response(response, query, result_limit).await
}

pub(super) async fn decode_duckduckgo_http_response(
    response: reqwest::Response,
    query: &str,
    result_limit: usize,
) -> anyhow::Result<String> {
    let status = response.status();
    if status != reqwest::StatusCode::OK {
        anyhow::bail!("DuckDuckGo search failed with status: {status}");
    }
    let page_html = response.text().await?;
    extract_duckduckgo_entries(&page_html, query, result_limit)
}

pub(super) fn extract_duckduckgo_entries(page_html: &str, query: &str, result_limit: usize) -> anyhow::Result<String> {
    let challenge_re = DDG_CHALLENGE_PATTERN
        .as_ref()
        .map_err(|err| anyhow::anyhow!("challenge regex unavailable: {err}"))?;
    if challenge_re.is_match(page_html) {
        anyhow::bail!(
            "DuckDuckGo returned a bot challenge; try again later or configure web_search.provider = 'brave'"
        );
    }

    let link_re = DDG_RESULT_LINK_PATTERN
        .as_ref()
        .map_err(|err| anyhow::anyhow!("result link regex unavailable: {err}"))?;
    let snippet_re = DDG_SNIPPET_PATTERN
        .as_ref()
        .map_err(|err| anyhow::anyhow!("result snippet regex unavailable: {err}"))?;

    let scan_window = result_limit.saturating_add(2);
    let links: Vec<_> = link_re.captures_iter(page_html).take(scan_window).collect();
    let snippets: Vec<_> = snippet_re.captures_iter(page_html).take(scan_window).collect();

    if links.is_empty() {
        let empty_re = DDG_EMPTY_PATTERN
            .as_ref()
            .map_err(|err| anyhow::anyhow!("empty-result regex unavailable: {err}"))?;
        if empty_re.is_match(page_html) {
            return Ok(format!("No results found for: {query}"));
        }
        anyhow::bail!(
            "DuckDuckGo returned an unrecognized page without search results; try again later or configure web_search.provider = 'brave'"
        );
    }

    let mut rendered = format!("Search results for: {query} (via DuckDuckGo)");
    for (idx, link_cap) in links.iter().take(result_limit).enumerate() {
        let raw_href = link_cap.get(1).map_or("", |m| m.as_str());
        let raw_title = link_cap.get(2).map_or("", |m| m.as_str());

        let target_url = unwrap_ddg_redirect(raw_href);
        let clean_title =
            strip_html_markup(raw_title).map_err(|err| anyhow::anyhow!("html tag regex unavailable: {err}"))?;

        let rank = idx.saturating_add(1);
        let _ = write!(rendered, "\n{rank}. {}\n   {}", clean_title.trim(), target_url.trim());

        if let Some(snippet_cap) = snippets.get(idx) {
            let raw_snippet = snippet_cap.get(1).map_or("", |m| m.as_str());
            let clean_snippet =
                strip_html_markup(raw_snippet).map_err(|err| anyhow::anyhow!("html tag regex unavailable: {err}"))?;
            let trimmed_snippet = clean_snippet.trim();
            if !trimmed_snippet.is_empty() {
                let _ = write!(rendered, "\n   {trimmed_snippet}");
            }
        }
    }

    Ok(rendered)
}

/// Execute a Brave Web Search API query and render up to `result_limit` entries.
pub(super) async fn query_brave_search(
    query: &str,
    subscription_key: Option<&str>,
    result_limit: usize,
    timeout_secs: Option<u64>,
) -> anyhow::Result<String> {
    let token = subscription_key.ok_or_else(|| anyhow::anyhow!("Brave API key not configured"))?;
    let endpoint = format!(
        "https://api.search.brave.com/res/v1/web/search?q={}&count={result_limit}",
        urlencoding::encode(query)
    );

    let client = configure_http_client(timeout_secs).build()?;
    let response = client
        .get(&endpoint)
        .header("Accept", "application/json")
        .header("X-Subscription-Token", token)
        .send()
        .await?;

    let status = response.status();
    if !status.is_success() {
        anyhow::bail!("Brave search failed with status: {status}");
    }

    let payload: Value = response.json().await?;
    extract_brave_entries(&payload, query, result_limit)
}

pub(super) fn extract_brave_entries(payload: &Value, query: &str, result_limit: usize) -> anyhow::Result<String> {
    let entries = payload
        .get("web")
        .and_then(|web| web.get("results"))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("Invalid Brave API response"))?;

    if entries.is_empty() {
        return Ok(format!("No results found for: {query}"));
    }

    let mut rendered = format!("Search results for: {query} (via Brave)");
    for (idx, item) in entries.iter().take(result_limit).enumerate() {
        let title = item.get("title").and_then(Value::as_str).unwrap_or("No title");
        let url = item.get("url").and_then(Value::as_str).unwrap_or("");
        let summary = item.get("description").and_then(Value::as_str).unwrap_or("");

        let rank = idx.saturating_add(1);
        let _ = write!(rendered, "\n{rank}. {title}\n   {url}");
        if !summary.is_empty() {
            let _ = write!(rendered, "\n   {summary}");
        }
    }

    Ok(rendered)
}
