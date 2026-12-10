#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use super::network::PinError;
use super::transport::{
    HTTP_REQUEST_PROXY_SERVICE, extract_header_pairs, parse_http_verb, redact_request_headers_for_test,
    render_body_bytes,
};
use super::{
    HttpRequestTool, PinnedTarget, is_private_or_local_host, lookup_host, lookup_host_blocking, resolve_pinned_target,
    serve_one_request,
};
use crate::config::{ProxyConfig, ProxyScope};
use crate::security::{AutonomyLevel, SecurityPolicy};
use crate::tools::traits::Tool;
use serde_json::json;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

const STEP_DEADLINE: Duration = Duration::from_secs(10);
const QUIET_WINDOW: Duration = Duration::from_millis(300);
const FIXTURE_200_OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
const UNRESOLVABLE_PIN_HOST: &str = "pin-proof.invalid";

fn supervised_tool(domains: &[&str]) -> HttpRequestTool {
    let policy = Arc::new(SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    });
    HttpRequestTool::new(policy, domains.iter().map(|d| (*d).to_owned()).collect(), 1_000_000, 30)
}

fn v4_sock(octets: [u8; 4], port: u16) -> SocketAddr {
    SocketAddr::from((octets, port))
}

async fn with_deadline<T>(fut: impl Future<Output = T>) -> T {
    tokio::time::timeout(STEP_DEADLINE, fut)
        .await
        .expect("test: operation exceeded deadline")
}

async fn bind_loopback() -> (tokio::net::TcpListener, SocketAddr) {
    let listener = with_deadline(tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("test: bind loopback listener");
    let addr = listener.local_addr().expect("test: read local addr");
    (listener, addr)
}

fn make_pinned_proof(addr: SocketAddr) -> PinnedTarget {
    PinnedTarget {
        host: UNRESOLVABLE_PIN_HOST.to_owned(),
        addrs: vec![addr],
    }
}

fn build_proxy_cfg(scope: ProxyScope, selected: &[&str], proxy_addr: SocketAddr) -> ProxyConfig {
    ProxyConfig {
        http_proxy: Some(format!("http://{proxy_addr}")),
        scope,
        services: selected.iter().map(|s| (*s).to_owned()).collect(),
        ..ProxyConfig::default()
    }
}

#[test]
fn url_and_method_validation_enforce_scheme_syntax_allowlist_and_verbs() {
    let restricted = supervised_tool(&["example.com"]);
    assert_eq!(restricted.name(), "http_request");
    assert!(restricted.check_target_url("http://example.com").is_ok());
    assert!(restricted.check_target_url("https://api.example.com/v1").is_ok());

    assert!(
        restricted
            .check_target_url("")
            .unwrap_err()
            .to_string()
            .contains("empty")
    );
    assert!(
        restricted
            .check_target_url("https://example.com/with space")
            .unwrap_err()
            .to_string()
            .contains("whitespace")
    );
    assert!(
        restricted
            .check_target_url("ftp://example.com/file")
            .unwrap_err()
            .to_string()
            .contains("http://")
    );
    assert!(
        restricted
            .check_target_url("https://example.org/v1")
            .unwrap_err()
            .to_string()
            .contains("browser.allowed_domains")
    );

    let open_domains = supervised_tool(&[]);
    for internal_url in [
        "http://localhost:8080/admin",
        "http://127.0.0.1/admin",
        "http://10.0.0.1/admin",
        "http://169.254.169.254/latest/meta-data",
    ] {
        let err = open_domains
            .check_target_url(internal_url)
            .expect_err("test: internal target must be blocked below Full");
        assert!(
            err.to_string().contains("Blocked local/private host"),
            "{internal_url}: {err}"
        );
    }

    for verb in ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"] {
        assert!(parse_http_verb(verb).is_ok(), "{verb} must be accepted");
    }
    assert!(
        parse_http_verb("TRACE")
            .unwrap_err()
            .to_string()
            .contains("Unsupported HTTP method")
    );
}

#[test]
fn schema_and_header_helpers_preserve_contract_and_mask_secrets() {
    let tool = supervised_tool(&["example.com"]);
    let schema = tool.parameters_schema();

    assert!(
        crate::tools::schema::validate_tool_arguments(
            &schema,
            &json!({"url": "https://example.com", "method": "POST", "headers": {"x-req": "1"}})
        )
        .is_empty(),
        "valid POST arguments with string headers must pass schema validation"
    );
    assert!(
        !crate::tools::schema::validate_tool_arguments(
            &schema,
            &json!({"url": "https://example.com", "method": "TRACE"})
        )
        .is_empty(),
        "unsupported TRACE method must be rejected by schema"
    );
    assert!(
        !crate::tools::schema::validate_tool_arguments(
            &schema,
            &json!({"url": "https://example.com", "headers": {"x-req": 42}})
        )
        .is_empty(),
        "non-string header value must be rejected by schema"
    );

    assert_eq!(render_body_bytes(b"hello world", false), "hello world");
    let capped = render_body_bytes(b"hello worl", true);
    assert!(capped.contains("[Response truncated"));

    let raw_headers = json!({
        "Authorization": "Bearer secret",
        "Content-Type": "application/json",
        "X-API-Key": "k-1"
    });
    let pairs = extract_header_pairs(&raw_headers);
    assert_eq!(pairs.len(), 3);
    assert!(pairs.iter().any(|(k, v)| k == "Authorization" && v == "Bearer secret"));

    let display_input = vec![
        ("Authorization".to_owned(), "Bearer secret".to_owned()),
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("X-API-Key".to_owned(), "k-1".to_owned()),
        ("X-Secret-Token".to_owned(), "tok-9".to_owned()),
    ];
    let masked = redact_request_headers_for_test(&display_input);
    assert_eq!(
        display_input[0].1, "Bearer secret",
        "source slice must remain untouched"
    );
    assert!(
        masked
            .iter()
            .any(|(k, v)| k == "Authorization" && v == "***REDACTED***")
    );
    assert!(masked.iter().any(|(k, v)| k == "X-API-Key" && v == "***REDACTED***"));
    assert!(
        masked
            .iter()
            .any(|(k, v)| k == "X-Secret-Token" && v == "***REDACTED***")
    );
    assert!(
        masked
            .iter()
            .any(|(k, v)| k == "Content-Type" && v == "application/json")
    );
}

#[test]
fn ssrf_host_classifier_blocks_private_special_legacy_and_rebinding_hosts() {
    for blocked in [
        "127.0.0.1",
        "127.0.0.2",
        "127.255.255.255",
        "10.0.0.1",
        "10.255.255.255",
        "172.16.0.1",
        "172.31.255.255",
        "0.0.0.0",
        "224.0.0.1",
        "239.255.255.255",
        "255.255.255.255",
        "240.0.0.1",
        "250.1.2.3",
        "192.0.2.1",
        "198.51.100.1",
        "203.0.113.1",
        "198.18.0.1",
        "198.19.255.255",
        "100.64.0.1",
        "100.127.255.255",
        "::1",
        "[::1]",
        "::",
        "ff02::1",
        "fe80::1",
        "fd00::1",
        "2001:db8::1",
        "::ffff:127.0.0.1",
        "::ffff:192.168.1.1",
        "::ffff:10.0.0.1",
        "0177.0.0.1",
        "0x7f000001",
        "2130706433",
        "127.000.000.001",
        "evil.localhost",
        "a.b.localhost",
        "service.local",
        "rebind.test",
    ] {
        assert!(
            is_private_or_local_host(blocked),
            "{blocked} must be classified as non-global"
        );
    }

    for public in [
        "8.8.8.8",
        "1.1.1.1",
        "93.184.216.34",
        "100.63.0.1",
        "100.128.0.1",
        "2607:f8b0:4004:800::200e",
        "example.com",
        "api.example.com",
        "unlisted.test",
    ] {
        assert!(!is_private_or_local_host(public), "{public} must be allowed as public");
    }
}

#[tokio::test]
async fn resolver_and_pinned_target_use_fixture_table_and_reject_mixed_records() {
    let resolved = lookup_host("example.com", 443).await.expect("test: fixture entry");
    assert_eq!(resolved, vec![v4_sock([93, 184, 215, 14], 443)]);

    let v6_loopback = lookup_host("[::1]", 8080).await.expect("test: v6 literal");
    assert_eq!(v6_loopback.first().map(|a| a.ip().is_loopback()), Some(true));

    let missing_err = lookup_host("unlisted.test", 80)
        .await
        .expect_err("test: unknown host must fail");
    assert!(missing_err.to_string().contains("test resolver"));

    let sync_rebind = lookup_host_blocking("rebind.test", 80).expect("test: sync fixture entry");
    assert_eq!(sync_rebind[0].ip().to_string(), "10.0.0.1");

    let valid_addrs = vec![v4_sock([93, 184, 215, 14], 443), v4_sock([8, 8, 8, 8], 443)];
    let pin = PinnedTarget::from_resolved("example.com", valid_addrs.clone()).expect("test: public addresses pin");
    assert_eq!(pin.host, "example.com");
    assert_eq!(pin.addrs, valid_addrs);
    assert!(pin.pin(reqwest::Client::builder()).build().is_ok());

    let mixed_err = PinnedTarget::from_resolved(
        "mixed.test",
        vec![v4_sock([93, 184, 215, 14], 443), v4_sock([10, 0, 0, 1], 443)],
    )
    .expect_err("test: mixed public/private set must fail");
    assert!(matches!(
        &mixed_err,
        PinError::NonGlobal { host, address } if host == "mixed.test" && address.to_string() == "10.0.0.1"
    ));
    assert!(mixed_err.to_string().contains("Blocked local/private host"));

    assert!(matches!(
        PinnedTarget::from_resolved("unlisted.test", Vec::new()),
        Err(PinError::Unresolved { .. })
    ));

    let hop = with_deadline(resolve_pinned_target("https://example.com/v1", false))
        .await
        .expect("test: resolve public target");
    assert_eq!(hop.host, "example.com");
    assert_eq!(hop.addrs, vec![v4_sock([93, 184, 215, 14], 443)]);

    for blocked_url in [
        "https://mixed.test/",
        "https://rebind.test/",
        "http://10.0.0.1/secret",
        "http://127.0.0.1:8080/",
    ] {
        let err = with_deadline(resolve_pinned_target(blocked_url, false))
            .await
            .expect_err("test: non-global target must fail");
        assert!(matches!(err, PinError::NonGlobal { .. }), "{blocked_url}: {err:?}");
    }

    assert!(matches!(
        with_deadline(resolve_pinned_target("https://unlisted.test/", false)).await,
        Err(PinError::Lookup { .. })
    ));
    assert!(matches!(
        with_deadline(resolve_pinned_target("not a url", false)).await,
        Err(PinError::InvalidUrl(_))
    ));

    let send_err = with_deadline(supervised_tool(&[]).send_pinned_request(
        "http://mixed.test/",
        reqwest::Method::GET,
        Vec::new(),
        None,
    ))
    .await
    .expect_err("test: send_pinned_request must reject mixed DNS before connecting");
    assert!(send_err.to_string().contains("Blocked local/private host"));
}

#[tokio::test]
async fn pinned_client_connects_directly_unless_explicitly_listed_in_proxy_services() {
    // 1. Direct pinned connection preserves Host header without DNS lookup.
    {
        let (listener, addr) = bind_loopback().await;
        let server = tokio::spawn(async move { serve_one_request(&listener, FIXTURE_200_OK).await });
        let client = supervised_tool(&[])
            .build_client_for_target(&make_pinned_proof(addr), &ProxyConfig::default())
            .expect("test: build direct pinned client");

        let url = format!("http://{UNRESOLVABLE_PIN_HOST}:{}/probe", addr.port());
        let resp = with_deadline(client.get(&url).send())
            .await
            .expect("test: reach pinned socket");
        assert_eq!(resp.status().as_u16(), 200);

        let head = with_deadline(server)
            .await
            .expect("test: join server")
            .expect("test: read request head");
        assert!(head.starts_with("GET /probe HTTP/1.1\r\n"));
        assert!(
            head.to_ascii_lowercase()
                .contains(&format!("host: {UNRESOLVABLE_PIN_HOST}:{}\r\n", addr.port()))
        );
    }

    // 2. General `ProxyScope::Prx` and wildcard `tool.*` bypass proxy to preserve DNS pin.
    for proxy_case in [
        (ProxyScope::Prx, &[][..], "/direct"),
        (ProxyScope::Services, &["tool.*"][..], "/wildcard"),
    ] {
        let (target_listener, target_addr) = bind_loopback().await;
        let (proxy_listener, proxy_addr) = bind_loopback().await;
        let server = tokio::spawn(async move { serve_one_request(&target_listener, FIXTURE_200_OK).await });
        let cfg = build_proxy_cfg(proxy_case.0, proxy_case.1, proxy_addr);
        assert!(cfg.should_apply_to_service(HTTP_REQUEST_PROXY_SERVICE));

        let client = supervised_tool(&[])
            .build_client_for_target(&make_pinned_proof(target_addr), &cfg)
            .expect("test: build pinned client");
        let url = format!("http://{UNRESOLVABLE_PIN_HOST}:{}{}", target_addr.port(), proxy_case.2);
        with_deadline(client.get(&url).send())
            .await
            .expect("test: direct send succeeds");

        let head = with_deadline(server)
            .await
            .expect("test: join target server")
            .expect("test: target served request");
        assert!(head.starts_with(&format!("GET {} HTTP/1.1\r\n", proxy_case.2)));
        assert!(
            tokio::time::timeout(QUIET_WINDOW, proxy_listener.accept())
                .await
                .is_err(),
            "non-explicit proxy configuration must receive no connection"
        );
    }

    // 3. Explicit `tool.http_request` service selector routes through the configured proxy.
    {
        let (target_listener, target_addr) = bind_loopback().await;
        let (proxy_listener, proxy_addr) = bind_loopback().await;
        let proxy_server = tokio::spawn(async move { serve_one_request(&proxy_listener, FIXTURE_200_OK).await });
        let explicit_cfg = build_proxy_cfg(ProxyScope::Services, &[HTTP_REQUEST_PROXY_SERVICE], proxy_addr);

        let client = supervised_tool(&[])
            .build_client_for_target(&make_pinned_proof(target_addr), &explicit_cfg)
            .expect("test: build explicitly proxied client");
        let url = format!("http://{UNRESOLVABLE_PIN_HOST}:{}/via-proxy", target_addr.port());
        with_deadline(client.get(&url).send())
            .await
            .expect("test: proxied send succeeds");

        let head = with_deadline(proxy_server)
            .await
            .expect("test: join proxy server")
            .expect("test: proxy served request");
        assert!(head.starts_with(&format!("GET {url} HTTP/1.1\r\n")));
        assert!(
            tokio::time::timeout(QUIET_WINDOW, target_listener.accept())
                .await
                .is_err(),
            "explicit proxy routing must not connect directly to origin"
        );
    }
}
