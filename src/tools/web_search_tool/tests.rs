#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use super::super::providers::{
    decode_duckduckgo_http_response, extract_brave_entries, extract_duckduckgo_entries, html_tag_regex,
    strip_html_markup, strip_markup_with, verify_provider_patterns,
};
use super::WebSearchTool;
use crate::tools::traits::{Tool, ToolCategory, ToolTier};
use serde_json::json;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const TEST_DEADLINE: Duration = Duration::from_secs(5);
const MAX_REQUEST_LINE_BYTES: u64 = 4096;

#[test]
fn tool_metadata_schema_and_limit_clamping_hold() {
    let tool = WebSearchTool::new("duckduckgo".to_owned(), None, 5, 15);
    assert_eq!(tool.name(), "web_search_tool");
    assert!(tool.description().contains("Search the web"));
    assert_eq!(tool.tier(), ToolTier::Standard);
    assert_eq!(tool.categories(), &[ToolCategory::WebBrowsing]);

    let schema = tool.parameters_schema();
    assert_eq!(schema["type"], "object");
    assert!(schema["properties"]["query"].is_object());

    assert_eq!(
        WebSearchTool::new("duckduckgo".to_owned(), None, 0, 1).result_limit,
        1,
        "zero max_results must clamp to floor 1"
    );
    assert_eq!(
        WebSearchTool::new("duckduckgo".to_owned(), None, 15, 1).result_limit,
        15,
        "default 15 must pass through unclamped"
    );
    assert_eq!(
        WebSearchTool::new("duckduckgo".to_owned(), None, 500, 1).result_limit,
        20,
        "values above 20 must clamp to ceiling 20"
    );
}

#[test]
fn pattern_gate_and_tag_stripper_handle_valid_and_broken_regexes() {
    static INJECTED_ERR: LazyLock<regex::Error> =
        LazyLock::new(|| regex::Error::Syntax("test: simulated regex error".to_owned()));

    assert!(html_tag_regex().is_ok(), "compiled tag stripper must succeed");
    assert_eq!(
        strip_html_markup("<b>Rust</b> <i>Async</i>").expect("test: strip tags"),
        "Rust Async"
    );
    assert!(
        strip_markup_with("<b>text</b>", Err(&INJECTED_ERR)).is_err(),
        "strip_markup_with must surface injected regex failure"
    );

    for ddg_alias in ["ddg", "duckduckgo"] {
        let refusal =
            verify_provider_patterns(ddg_alias, Err(&INJECTED_ERR)).expect("test: DDG must refuse broken tag pattern");
        assert!(!refusal.success);
        assert!(refusal.error.is_some());
    }
    assert!(
        verify_provider_patterns("brave", Err(&INJECTED_ERR)).is_none(),
        "Brave JSON backend does not depend on HTML tag stripping"
    );
    assert!(verify_provider_patterns("ddg", html_tag_regex()).is_none());
}

#[test]
fn duckduckgo_parser_handles_entries_redirects_empty_results_and_challenges() {
    let empty_msg = extract_duckduckgo_entries(
        r#"<div class="no-results__message">No results found</div>"#,
        "rustls",
        5,
    )
    .expect("test: explicit no-results marker succeeds");
    assert!(empty_msg.contains("No results found"));

    let sample_html = r#"
        <a class="result__a" href="https://duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdocs%3Fv%3D2&amp;rut=abc">Example <b>Docs</b></a>
        <a class="result__snippet">Reference <i>manual</i></a>
    "#;
    let parsed = extract_duckduckgo_entries(sample_html, "docs", 5).expect("test: parse valid html");
    assert!(parsed.contains("Example Docs"));
    assert!(parsed.contains("https://example.com/docs?v=2"));
    assert!(!parsed.contains("rut=abc"));
    assert!(parsed.contains("Reference manual"));

    for unknown_page in ["", "<html><body>Maintenance</body></html>"] {
        let err = extract_duckduckgo_entries(unknown_page, "docs", 5).expect_err("test: unrecognized page must fail");
        assert!(err.to_string().contains("unrecognized page"));
    }

    for bot_gate in [
        r#"<form id="challenge-form" action="/anomaly.js">gate</form>"#,
        r#"<div class="anomaly-modal__modal">gate</div>"#,
        r#"<form action="//duckduckgo.com/anomaly.js?x=1">gate</form>"#,
    ] {
        let combined = format!(r#"{bot_gate}<a class="result__a" href="https://example.com">Hit</a>"#);
        let err = extract_duckduckgo_entries(&combined, "docs", 5)
            .expect_err("test: challenge page must fail even when links exist");
        assert!(err.to_string().contains("bot challenge"));
    }
}

#[test]
fn brave_parser_formats_web_results_and_handles_empty_list() {
    let empty_doc = json!({"web": {"results": []}});
    let empty_out = extract_brave_entries(&empty_doc, "prx", 5).expect("test: empty brave array");
    assert!(empty_out.contains("No results found"));

    let populated = json!({
        "web": {
            "results": [{
                "title": "Example Entry",
                "url": "https://example.com/item",
                "description": "Concise summary"
            }]
        }
    });
    let text = extract_brave_entries(&populated, "prx", 5).expect("test: brave results");
    assert!(text.contains("Example Entry"));
    assert!(text.contains("https://example.com/item"));
    assert!(text.contains("Concise summary"));
}

#[tokio::test]
async fn duckduckgo_response_decoder_accepts_only_http_200() {
    for code in [200_u16, 202, 204, 429, 500] {
        let listener = tokio::time::timeout(TEST_DEADLINE, tokio::net::TcpListener::bind("127.0.0.1:0"))
            .await
            .expect("test: bind within deadline")
            .expect("test: bind loopback");
        let addr = listener.local_addr().expect("test: listener addr");

        let responder = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("test: accept connection");
            let mut reader = BufReader::new((&mut stream).take(MAX_REQUEST_LINE_BYTES));
            loop {
                let mut line = String::new();
                let count = reader.read_line(&mut line).await.expect("test: read request line");
                if count == 0 || line == "\r\n" {
                    break;
                }
            }
            let html = r#"<a class="result__a" href="https://example.com">Hit</a>"#;
            let frame = format!(
                "HTTP/1.1 {code} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                html.len()
            );
            stream.write_all(frame.as_bytes()).await.expect("test: write response");
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(TEST_DEADLINE)
            .build()
            .expect("test: build client");
        let resp = tokio::time::timeout(TEST_DEADLINE, client.get(format!("http://{addr}/html/")).send())
            .await
            .expect("test: request within deadline")
            .expect("test: receive fixture response");
        let outcome = tokio::time::timeout(TEST_DEADLINE, decode_duckduckgo_http_response(resp, "probe", 5))
            .await
            .expect("test: decode within deadline");
        tokio::time::timeout(TEST_DEADLINE, responder)
            .await
            .expect("test: join server within deadline")
            .expect("test: server task clean");

        if code == 200 {
            assert!(outcome.expect("test: 200 OK parses").contains("https://example.com"));
        } else {
            let err = outcome.expect_err("test: non-200 status must error");
            assert!(err.to_string().contains(&format!("status: {code}")));
        }
    }
}

#[tokio::test]
async fn execute_validates_query_presence_and_brave_credentials() {
    let ddg = WebSearchTool::new("duckduckgo".to_owned(), None, 5, 15);
    assert!(ddg.execute(json!({})).await.is_err());
    assert!(ddg.execute(json!({"query": "   "})).await.is_err());

    let brave_no_key = WebSearchTool::new("brave".to_owned(), None, 5, 15);
    let err = brave_no_key
        .execute(json!({"query": "rust"}))
        .await
        .expect_err("test: brave without api key must fail");
    assert!(err.to_string().contains("API key"));
}
