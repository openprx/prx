use super::*;

#[test]
fn sanitize_short_prefix_then_real_key() {
    let input = "error with sk- prefix and key sk-1234567890";
    let result = sanitize_api_error(input);
    assert!(!result.contains("sk-1234567890"));
    assert!(result.contains("[REDACTED]"));
}

#[test]
fn sanitize_sk_proj_comment_then_real_key() {
    let input = "note: sk- then sk-proj-abc123def456";
    let result = sanitize_api_error(input);
    assert!(!result.contains("sk-proj-abc123def456"));
    assert!(result.contains("[REDACTED]"));
}

#[test]
fn sanitize_keeps_bare_prefix() {
    let input = "only prefix sk- present";
    let result = sanitize_api_error(input);
    assert!(result.contains("sk-"));
}

#[test]
fn sanitize_handles_json_wrapped_key() {
    let input = r#"{"error":"invalid key sk-abc123xyz"}"#;
    let result = sanitize_api_error(input);
    assert!(!result.contains("sk-abc123xyz"));
}

#[test]
fn sanitize_handles_delimiter_boundaries() {
    let input = "bad token xoxb-abc123}; next";
    let result = sanitize_api_error(input);
    assert!(!result.contains("xoxb-abc123"));
    assert!(result.contains("};"));
}

#[test]
fn sanitize_truncates_long_error() {
    let long = "a".repeat(400);
    let result = sanitize_api_error(&long);
    assert!(result.len() <= 203);
    assert!(result.ends_with("..."));
}

#[test]
fn sanitize_truncates_after_scrub() {
    let input = format!("{} sk-abcdef123456 {}", "a".repeat(190), "b".repeat(190));
    let result = sanitize_api_error(&input);
    assert!(!result.contains("sk-abcdef123456"));
    assert!(result.len() <= 203);
}

#[test]
fn sanitize_preserves_unicode_boundaries() {
    let input = format!("{} sk-abcdef123", "hello🙂".repeat(80));
    let result = sanitize_api_error(&input);
    assert!(std::str::from_utf8(result.as_bytes()).is_ok());
    assert!(!result.contains("sk-abcdef123"));
}

#[test]
fn sanitize_no_secret_no_change() {
    let input = "simple upstream timeout";
    let result = sanitize_api_error(input);
    assert_eq!(result, input);
}

#[test]
fn scrub_github_personal_access_token() {
    let input = "auth failed with token ghp_abc123def456";
    let result = crate::security::redaction::redact_secrets(input);
    assert_eq!(result, "auth failed with token [REDACTED]");
}

#[test]
fn scrub_github_oauth_token() {
    let input = "Bearer gho_1234567890abcdef";
    let result = crate::security::redaction::redact_secrets(input);
    assert_eq!(result, "Bearer [REDACTED]");
}

#[test]
fn scrub_github_user_token() {
    let input = "token ghu_sessiontoken123";
    let result = crate::security::redaction::redact_secrets(input);
    assert_eq!(result, "token [REDACTED]");
}

#[test]
fn scrub_github_fine_grained_pat() {
    let input = "failed: github_pat_11AABBC_xyzzy789";
    let result = crate::security::redaction::redact_secrets(input);
    assert_eq!(result, "failed: [REDACTED]");
}

fn reliability_with_keys(keys: Vec<String>) -> crate::config::ReliabilityConfig {
    crate::config::ReliabilityConfig {
        api_keys: keys,
        ..crate::config::ReliabilityConfig::default()
    }
}

#[test]
fn extra_api_keys_filters_empty_dupes_and_primary() {
    let reliability = reliability_with_keys(vec![
        "  ".into(),         // empty after trim → skipped
        "sk-primary".into(), // equals primary → skipped
        " sk-two ".into(),   // trimmed and kept
        "sk-two".into(),     // duplicate of the above → skipped
        "sk-three".into(),
    ]);
    let extras = extra_api_keys(&reliability, Some("sk-primary"));
    assert_eq!(extras, vec!["sk-two", "sk-three"]);
}

#[test]
fn extra_api_keys_handles_no_primary() {
    let reliability = reliability_with_keys(vec!["sk-a".into(), "sk-a".into(), "sk-b".into()]);
    let extras = extra_api_keys(&reliability, None);
    assert_eq!(extras, vec!["sk-a", "sk-b"]);
}

#[test]
fn extra_api_keys_empty_when_unset() {
    let reliability = crate::config::ReliabilityConfig::default();
    assert!(
        extra_api_keys(&reliability, Some("sk-primary")).is_empty(),
        "expected an empty value"
    );
}

#[test]
fn resilient_provider_builds_rotation_instances_for_extra_keys() {
    // With two distinct extra keys, the primary provider chain should
    // include the primary instance plus one instance per distinct extra key.
    // We assert construction succeeds (the rotation instances are built from
    // the same provider factory as the primary).
    let reliability = reliability_with_keys(vec![
        "openai-extra-1".into(),
        "openai-extra-2".into(),
        "openai-extra-2".into(),
    ]);
    let config = factory_config("openai", "gpt-4o", Some("openai-primary"), None, reliability);
    let provider = create_provider_from_test_config(&config, &ProviderRuntimeOptions::default());
    assert!(
        provider.is_ok(),
        "resilient provider with rotation keys should build: {:?}",
        provider.err()
    );
}

/// A credential-shaped sentinel. Not a real secret.
const BYO_SENTINEL_KEY: &str = "byo-secret";

/// A BYO endpoint name with a fixed port, used only for string-level
/// identity assertions: nothing connects to it.
const BYO_ENDPOINT_NAME: &str = "custom:http://127.0.0.1:18086/v1";

/// A bare model alias, the shape a BYO endpoint advertises.
const BYO_BARE_MODEL: &str = "byo-test-model";

/// A slash-qualified model id whose org prefix is not the provider name.
const BYO_SLASH_MODEL: &str = "exampleorg/byo-test-model";

/// The canned assistant reply the loopback endpoint returns.
const BYO_LOOPBACK_REPLY: &str = "byo-loopback-ok";

fn byo_reliability_without_fallbacks() -> crate::config::ReliabilityConfig {
    crate::config::ReliabilityConfig {
        provider_retries: 0,
        provider_backoff_ms: 0,
        fallback_providers: Vec::new(),
        acknowledge_single_provider_risk: false,
        api_keys: Vec::new(),
        model_fallbacks: std::collections::HashMap::new(),
        circuit_breaker: Default::default(),
        channel_initial_backoff_secs: 2,
        channel_max_backoff_secs: 60,
        scheduler_poll_secs: 15,
        scheduler_retries: 2,
        ..crate::config::ReliabilityConfig::default()
    }
}

/// Runtime options rooted in a fresh temp directory, so credential
/// resolution reads an empty auth-profile store and never touches the
/// operator's real configuration.
fn byo_isolated_options(temp: &TempDir) -> ProviderRuntimeOptions {
    ProviderRuntimeOptions {
        default_temperature: None,
        model_settings: Default::default(),
        auth_profile_override: None,
        openprx_dir: Some(temp.path().to_path_buf()),
        secrets_encrypt: false,
        codex_auth_json_path: Some(temp.path().join("absent-codex-auth.json")),
        codex_auth_json_auto_import: false,
        reasoning_enabled: None,
        codex_stream_idle_timeout_secs: None,
        codex_reasoning_effort: None,
        ollama_num_ctx: None,
        ollama_model_num_ctx: Vec::new(),
        // No declarations: a BYO endpoint keeps the undeclared defaults
        // (`Raw` schemas, native tool calls only) these tests assume.
        tool_schema_dialects: Vec::new(),
        tool_call_dialects: Vec::new(),
        cost_ceiling_configured: true,
        app_identification: true,
        endpoint_headers: Default::default(),
    }
}

/// A loopback OpenAI-compatible endpoint owned by the test. It requires no
/// authentication and records the headers of every request it answers.
struct ByoLoopbackEndpoint {
    addr: std::net::SocketAddr,
    recorded: std::sync::Arc<Mutex<Vec<Vec<(String, String)>>>>,
    server: tokio::task::JoinHandle<()>,
}

impl ByoLoopbackEndpoint {
    fn provider_name(&self) -> String {
        format!("custom:http://{}/v1", self.addr)
    }

    fn requests(&self) -> Vec<Vec<(String, String)>> {
        self.recorded
            .lock()
            .map_or_else(|poisoned| poisoned.into_inner().clone(), |guard| guard.clone())
    }

    fn shutdown(self) {
        self.server.abort();
    }
}

async fn spawn_byo_loopback() -> ByoLoopbackEndpoint {
    use tokio::io::AsyncReadExt;
    use tokio::io::AsyncWriteExt;

    let body = format!(
        r#"{{"id":"chatcmpl-byo","object":"chat.completion","created":1,"model":"{BYO_BARE_MODEL}","choices":[{{"index":0,"message":{{"role":"assistant","content":"{BYO_LOOPBACK_REPLY}"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}}}"#
    );
    let sse_body = format!(
        "data: {{\"id\":\"chatcmpl-byo\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"{BYO_BARE_MODEL}\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{BYO_LOOPBACK_REPLY}\"}},\"finish_reason\":null}}]}}\n\ndata: [DONE]\n\n"
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind loopback");
    let addr = listener.local_addr().expect("test: loopback address");
    let recorded: std::sync::Arc<Mutex<Vec<Vec<(String, String)>>>> = std::sync::Arc::new(Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&recorded);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _peer)) = listener.accept().await else {
                return;
            };
            let sink = std::sync::Arc::clone(&sink);
            let body = body.clone();
            let sse_body = sse_body.clone();
            tokio::spawn(async move {
                let mut buffer: Vec<u8> = Vec::with_capacity(4096);
                let mut chunk = [0_u8; 2048];
                let head_end = loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                    }
                    if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                        break position + 4;
                    }
                    if buffer.len() > 262_144 {
                        return;
                    }
                };

                let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
                let mut headers: Vec<(String, String)> = Vec::new();
                let mut content_length: usize = 0;
                for line in head.split("\r\n").skip(1) {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        let name = name.trim().to_ascii_lowercase();
                        let value = value.trim().to_string();
                        if name == "content-length" {
                            content_length = value.parse().unwrap_or(0);
                        }
                        headers.push((name, value));
                    }
                }

                let mut body_read = buffer.len().saturating_sub(head_end);
                while body_read < content_length {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => body_read += read,
                    }
                }

                let streaming = headers
                    .iter()
                    .any(|(name, value)| name == "accept" && value.contains("text/event-stream"));

                if let Ok(mut guard) = sink.lock() {
                    guard.push(headers);
                }

                let (content_type, payload) = if streaming {
                    ("text/event-stream", sse_body.as_str())
                } else {
                    ("application/json", body.as_str())
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            });
        }
    });

    ByoLoopbackEndpoint { addr, recorded, server }
}

/// A credential-shaped sentinel configured for one provider. Not a real
/// secret.
const ROOT_SENTINEL_KEY: &str = "root-secret";

/// The root connection is configured for one provider. Another provider
/// gets nothing at all — neither the credential nor the base URL — so one
/// vendor's secret can never be presented to another.
#[test]
fn root_connection_is_not_released_to_a_different_provider() {
    let connection = configured_connection_for(
        "anthropic",
        "openai",
        Some(ROOT_SENTINEL_KEY),
        Some("https://api.openai.com/v1"),
    );
    assert_eq!(connection.api_key, None);
    assert_eq!(connection.api_url, None);
}

#[test]
fn default_provider_keeps_its_connection() {
    let connection = configured_connection_for(
        "openai",
        "openai",
        Some(ROOT_SENTINEL_KEY),
        Some("https://api.openai.com/v1"),
    );
    assert_eq!(connection.api_key, Some(ROOT_SENTINEL_KEY));
    assert_eq!(connection.api_url, Some("https://api.openai.com/v1"));
}

/// Alias canonicalization is the reason this resolver exists rather than a
/// plain case-insensitive string comparison: `claude-code` and `anthropic`
/// are one provider, and withholding a credential from its own alias is a
/// usability defect the four existing precedents all carry.
#[test]
fn an_alias_of_the_default_provider_keeps_its_connection() {
    let same = configured_connection_for("claude-code", "anthropic", Some(ROOT_SENTINEL_KEY), None);
    assert_eq!(same.api_key, Some(ROOT_SENTINEL_KEY));

    let other = configured_connection_for("claude-code", "openai", Some(ROOT_SENTINEL_KEY), None);
    assert_eq!(other.api_key, None);
}

/// A bring-your-own endpoint is identified by the endpoint it addresses,
/// so a different port is a different provider and gets nothing.
#[test]
fn byo_endpoints_compare_by_endpoint_identity() {
    let same = configured_connection_for(
        "CUSTOM:http://127.0.0.1:18086/v1",
        BYO_ENDPOINT_NAME,
        Some(BYO_SENTINEL_KEY),
        None,
    );
    assert_eq!(same.api_key, Some(BYO_SENTINEL_KEY));

    let other = configured_connection_for(
        "custom:http://127.0.0.1:19999/v1",
        BYO_ENDPOINT_NAME,
        Some(BYO_SENTINEL_KEY),
        None,
    );
    assert_eq!(other.api_key, None, "a different endpoint is a different provider");

    // The two dialects are not interchangeable either, even on one URL.
    let crossed = configured_connection_for(
        "anthropic-custom:http://127.0.0.1:18086/v1",
        BYO_ENDPOINT_NAME,
        Some(BYO_SENTINEL_KEY),
        None,
    );
    assert_eq!(crossed.api_key, None);
}

/// The classifier is the single source of provider identity. Aliases
/// collapse to the canonical catalog name, both BYO dialects resolve to
/// their endpoint, and anything unresolvable — including a BYO prefix
/// whose URL is rejected — is `Unknown`.
#[test]
fn classify_provider_separates_catalog_entries_from_byo_endpoints() {
    assert_eq!(classify_provider("openai"), ProviderIdentity::Catalog("openai"));
    assert_eq!(classify_provider("claude-code"), ProviderIdentity::Catalog("anthropic"));
    assert_eq!(
        classify_provider("  OpenRouter "),
        ProviderIdentity::Catalog("openrouter")
    );
    assert_eq!(
        classify_provider(BYO_ENDPOINT_NAME),
        ProviderIdentity::ByoEndpoint {
            dialect: ByoDialect::OpenAiCompatible,
            base_url: "http://127.0.0.1:18086/v1".to_string(),
        }
    );
    assert_eq!(
        classify_provider("anthropic-custom:https://api.example.com"),
        ProviderIdentity::ByoEndpoint {
            dialect: ByoDialect::AnthropicCompatible,
            base_url: "https://api.example.com".to_string(),
        }
    );
    assert_eq!(classify_provider("custom:not-a-url"), ProviderIdentity::Unknown);
    assert_eq!(classify_provider("custom:ftp://example.com"), ProviderIdentity::Unknown);
    assert_eq!(classify_provider("custom:"), ProviderIdentity::Unknown);
    assert_eq!(classify_provider("nonexistent"), ProviderIdentity::Unknown);
}

/// SPLASH F1. A BYO endpoint owns its own model catalog, so PRX cannot
/// reject an `org/model` id the endpoint advertises. Every other identity
/// keeps the catalog comparison it has today, including the `hint:`
/// hardening and the Kimi Code allowlist.
///
/// RED at `ae3ca634`: the first three assertions fail with
/// `model '<id>' is not compatible with provider '<name>'`.
#[test]
fn custom_endpoint_accepts_slash_qualified_model_id() {
    assert!(validate_provider_model(BYO_ENDPOINT_NAME, BYO_SLASH_MODEL).is_ok());
    assert!(validate_provider_model("anthropic-custom:https://api.example.com", BYO_SLASH_MODEL).is_ok());
    // A bare alias was already accepted and must stay accepted.
    assert!(validate_provider_model(BYO_ENDPOINT_NAME, BYO_BARE_MODEL).is_ok());

    // Known constrained providers keep strict validation.
    assert!(validate_provider_model("anthropic", BYO_SLASH_MODEL).is_err());
    assert!(validate_provider_model("openai", "mistralai/mistral-7b").is_err());
    assert!(validate_provider_model("kimi-code", "k3").is_ok());
    assert!(validate_provider_model("kimi_coding", "kimi-for-coding").is_ok());
    assert!(validate_provider_model("kimi-code", "kimi-for-coding-highspeed").is_ok());
    assert!(validate_provider_model("kimi-code", "k3.1-pro").is_ok());
    assert!(validate_provider_model("kimi-code", "k3.1-pro-highspeed").is_ok());
    assert!(validate_provider_model("kimi-code", "k3-256k").is_ok());
    assert!(validate_provider_model("kimi-code", "kimi-k2.7-code").is_err());
    assert!(validate_provider_model("kimi-code", "definitely-not-a-real-model").is_err());

    // d04 §9.2: an unresolved hint stays a non-match in front of the new
    // BYO arm, not behind it.
    assert!(!provider_matches_model_prefix(BYO_ENDPOINT_NAME, "hint:anything"));

    // An unparseable BYO string is not silently promoted to "accepts
    // anything": it has no endpoint identity at all.
    assert!(validate_provider_model("custom:not-a-url", BYO_SLASH_MODEL).is_err());
}

/// SPLASH F5, S4 case A. A keyless BYO endpoint configured as the default
/// provider must start. The refusal it replaces was pre-transport, so the
/// endpoint must still see no request before the first turn.
///
/// RED at `ae3ca634`: `Err(... missing credential/api key)`.
#[tokio::test]
async fn keyless_byo_endpoint_starts_without_a_credential() {
    let endpoint = spawn_byo_loopback().await;
    let temp = TempDir::new().expect("test: temp config dir");
    let options = byo_isolated_options(&temp);
    let reliability = byo_reliability_without_fallbacks();
    let provider_name = endpoint.provider_name();
    let config = factory_config(&provider_name, BYO_BARE_MODEL, None, None, reliability.clone());
    let outcome = create_provider_from_test_config(&config, &options);

    assert!(
        reliability.fallback_providers.is_empty(),
        "an available fallback would mask the primary's refusal"
    );
    assert!(
        outcome.is_ok(),
        "a keyless BYO endpoint must start: {:?}",
        outcome.err().map(|error| format!("{error:#}"))
    );
    assert_eq!(
        endpoint.requests().len(),
        0,
        "provider construction must not touch the endpoint"
    );
    endpoint.shutdown();
}

/// SPLASH F5 second order, decision D-012 (S1 Q3). The relaxation is
/// symmetric with `ollama`: a keyless BYO endpoint listed as a fallback
/// becomes available too. The credential gate itself must stay intact for
/// catalog providers, which the `mistral` control pins.
///
/// RED at `ae3ca634`: the BYO fallback is reported
/// `missing credential/api key`.
#[tokio::test]
async fn keyless_byo_fallback_becomes_available_while_the_gate_stays_intact() {
    let endpoint = spawn_byo_loopback().await;
    let temp = TempDir::new().expect("test: temp config dir");
    let options = byo_isolated_options(&temp);
    let provider_name = endpoint.provider_name();

    let mut reliability = byo_reliability_without_fallbacks();
    reliability.fallback_providers = vec![provider_name.clone()];

    let summary = summarize_provider_availability("ollama", None, &reliability, &options);
    assert!(
        summary.available.iter().any(|name| name == &provider_name),
        "keyless BYO fallback must be available: {:?}",
        summary.unavailable
    );

    // Control: a catalog provider with no credential is still refused, and
    // an empty fallback list cannot mask that refusal.
    let gate = byo_reliability_without_fallbacks();
    let catalog = summarize_provider_availability("mistral", None, &gate, &options);
    assert!(catalog.available.is_empty(), "{:?}", catalog.available);
    assert!(
        catalog
            .unavailable
            .iter()
            .any(|(name, reason)| name == "mistral" && reason == "missing credential/api key"),
        "{:?}",
        catalog.unavailable
    );
    endpoint.shutdown();
}

/// R-C1 F-1. `AnthropicProvider` has no keyless mode, so an
/// `anthropic-custom:<url>` configured without a credential can never
/// serve a turn. The credential exemption therefore covers the
/// OpenAI-compatible dialect only: the Anthropic dialect is refused at the
/// startup gate, where the diagnostic is accurate and no transport exists,
/// instead of at the first turn — and it does not join a fallback chain it
/// could never serve.
///
/// RED at `c7d3fead`: the keyless Anthropic-dialect endpoint is reported
/// available, as primary and as fallback.
#[tokio::test]
async fn keyless_anthropic_dialect_endpoint_is_refused_at_the_credential_gate() {
    const ANTHROPIC_DIALECT_ENDPOINT: &str = "anthropic-custom:http://127.0.0.1:18086/v1";
    let temp = TempDir::new().expect("test: temp config dir");
    let options = byo_isolated_options(&temp);
    let reliability = byo_reliability_without_fallbacks();

    assert!(
        provider_requires_explicit_credential(ANTHROPIC_DIALECT_ENDPOINT),
        "the Anthropic dialect has no keyless mode and must keep the requirement"
    );
    assert!(
        !provider_requires_explicit_credential(BYO_ENDPOINT_NAME),
        "the OpenAI-compatible dialect keeps its exemption"
    );

    let summary = summarize_provider_availability(ANTHROPIC_DIALECT_ENDPOINT, None, &reliability, &options);
    assert!(summary.available.is_empty(), "{:?}", summary.available);
    assert!(
        summary
            .unavailable
            .iter()
            .any(|(name, reason)| name == ANTHROPIC_DIALECT_ENDPOINT && reason == "missing credential/api key"),
        "{:?}",
        summary.unavailable
    );

    // With a credential of its own it is available, exactly as before.
    let keyed = summarize_provider_availability(
        ANTHROPIC_DIALECT_ENDPOINT,
        Some(BYO_SENTINEL_KEY),
        &reliability,
        &options,
    );
    assert!(
        keyed.available.iter().any(|name| name == ANTHROPIC_DIALECT_ENDPOINT),
        "{:?}",
        keyed.unavailable
    );

    // And a keyless one is not marked available as a fallback either.
    let mut with_fallback = byo_reliability_without_fallbacks();
    with_fallback.fallback_providers = vec![ANTHROPIC_DIALECT_ENDPOINT.to_string()];
    let chained = summarize_provider_availability("ollama", None, &with_fallback, &options);
    assert!(
        !chained.available.iter().any(|name| name == ANTHROPIC_DIALECT_ENDPOINT),
        "{:?}",
        chained.available
    );
}

/// R-C1 F-4. This module folds a provider name in two places: the
/// classifier, which decides identity for credential release, and the
/// auth-profile canonicalizer, which decides where the credential is
/// stored. A name that folds one way in one and another way in the other
/// withholds a key its own store says is shared. Guard test: it pins the
/// agreement across both tables rather than a behavior of its own.
///
/// RED at `c7d3fead`: the regional aliases the catalog does not list as
/// rows (`bigmodel`, `glm-cn`, `kimi-intl`, `zai-cn`, …) classify
/// `Unknown` while the credential store folds them onto their vendor.
#[test]
fn provider_identity_agrees_with_auth_profile_canonicalization() {
    /// Every alias the regional tables recognise but `list_providers()`
    /// does not carry as a name or alias.
    const REGIONAL_ALIASES: &[&str] = &[
        "minimax-oauth-global",
        "minimax-portal-global",
        "glm-cn",
        "zhipu-cn",
        "bigmodel",
        "glm-global",
        "zhipu-global",
        "moonshot-intl",
        "moonshot-global",
        "kimi-intl",
        "kimi-global",
        "moonshot-cn",
        "kimi-cn",
        "qwen-cn",
        "dashscope-cn",
        "qwen-international",
        "dashscope-international",
        "dashscope-coding",
        "qwen-coding",
        "dashscope-coding-intl",
        "qwen-coding-intl",
        "zai-global",
        "z.ai-global",
        "zai-cn",
        "z.ai-cn",
    ];

    let mut names: Vec<String> = Vec::new();
    for info in list_providers() {
        names.push(info.name.to_string());
        names.extend(info.aliases.iter().map(|alias| (*alias).to_string()));
    }
    names.extend(REGIONAL_ALIASES.iter().map(|alias| (*alias).to_string()));

    for name in names {
        match classify_provider(&name) {
            ProviderIdentity::Catalog(canonical) => assert_eq!(
                canonical_auth_profile_provider(&name),
                canonical,
                "`{name}` folds to two different providers"
            ),
            other => panic!("test: `{name}` must classify as a catalog provider, got {other:?}"),
        }
    }
}

/// R-C1 F-3. `qwen`, `qwen-intl` and `qwen-us` share one catalog row but
/// address three different servers, and so do `minimax` / `minimax-cn`,
/// `glm` / `bigmodel`, `moonshot` / `kimi-intl` and `zai` / `zai-cn`. A
/// credential issued for one region is not a credential for another, so
/// the identity the resolvers compare carries the endpoint the name
/// selects. Spellings of one region stay one identity.
///
/// RED at `c7d3fead`: the regional spellings collapse onto the catalog row
/// and a key bound to one region is released to the other.
#[test]
fn regional_aliases_of_one_catalog_row_keep_their_own_endpoint_identity() {
    assert_ne!(canonical_provider_key("qwen"), canonical_provider_key("qwen-us"));
    assert_ne!(canonical_provider_key("qwen"), canonical_provider_key("qwen-intl"));
    assert_ne!(canonical_provider_key("qwen"), canonical_provider_key("qwen-coding"));
    assert_ne!(canonical_provider_key("minimax"), canonical_provider_key("minimax-cn"));
    assert_ne!(canonical_provider_key("glm"), canonical_provider_key("bigmodel"));
    assert_ne!(canonical_provider_key("moonshot"), canonical_provider_key("kimi-intl"));
    assert_ne!(canonical_provider_key("zai"), canonical_provider_key("zai-cn"));

    assert_eq!(canonical_provider_key("qwen"), canonical_provider_key("dashscope"));
    assert_eq!(
        canonical_provider_key("qwen-us"),
        canonical_provider_key("dashscope-us")
    );
    assert_eq!(canonical_provider_key("minimax-cn"), canonical_provider_key("minimaxi"));
    assert_eq!(canonical_provider_key("glm"), canonical_provider_key("zhipu"));
    assert_eq!(canonical_provider_key("zai"), canonical_provider_key("z.ai"));

    // The root connection follows that identity: the same region keeps it,
    // another region gets nothing.
    assert_eq!(
        configured_connection_for("dashscope", "qwen", Some(ROOT_SENTINEL_KEY), None).api_key,
        Some(ROOT_SENTINEL_KEY)
    );
    assert_eq!(
        configured_connection_for("qwen-us", "qwen", Some(ROOT_SENTINEL_KEY), None).api_key,
        None,
        "a key bound to one region must not be released to another"
    );
}

/// S4 case E. An unparseable BYO string has no endpoint identity: it is
/// refused with the message `parse_custom_provider_url` already produces,
/// before any transport exists, and it is not treated as credential-free.
#[tokio::test]
async fn unparseable_byo_endpoint_is_refused_before_any_transport() {
    let endpoint = spawn_byo_loopback().await;
    let temp = TempDir::new().expect("test: temp config dir");
    let options = byo_isolated_options(&temp);
    let reliability = byo_reliability_without_fallbacks();

    let config = factory_config("custom:not-a-url", BYO_BARE_MODEL, None, None, reliability);
    let error = create_provider_from_test_config(&config, &options)
        .err()
        .map(|error| format!("{error:#}"))
        .expect("test: an unparseable BYO URL must be refused");

    assert!(
        error.contains("is not one PRX can construct"),
        "unexpected error: {error}"
    );
    assert!(
        provider_requires_explicit_credential("custom:not-a-url"),
        "an unparseable BYO string must not inherit the credential-free arm"
    );
    assert_eq!(endpoint.requests().len(), 0, "a refusal must be pre-transport");
    endpoint.shutdown();
}

/// SPLASH F5 second refusal layer, S4 case P6 inverted. A keyless BYO
/// endpoint must reach its endpoint with no `Authorization` header at all
/// — never with a placeholder credential — on every request surface, not
/// only the one the first turn happens to use.
///
/// RED at `ae3ca634`: every surface fails with `Custom API key not set`
/// and zero requests reach the endpoint.
#[tokio::test]
async fn keyless_byo_endpoint_sends_no_authorization_header_on_any_surface() {
    use futures::StreamExt;

    let endpoint = spawn_byo_loopback().await;
    let provider = create_provider(&endpoint.provider_name(), None).expect("test: keyless BYO construction is valid");
    let history = [ChatMessage::user("ping")];
    let stream_options = traits::StreamOptions::new(true);

    let metered = provider
        .chat(
            ChatRequest {
                messages: &history,
                tools: None,
            },
            BYO_BARE_MODEL,
            0.0,
        )
        .await;
    let with_system = provider.chat_with_system(None, "ping", BYO_BARE_MODEL, 0.0).await;
    let with_history = provider.chat_with_history(&history, BYO_BARE_MODEL, 0.0).await;
    let with_tools = provider.chat_with_tools(&history, &[], BYO_BARE_MODEL, 0.0).await;
    let streamed_system: Vec<_> = provider
        .stream_chat_with_system(None, "ping", BYO_BARE_MODEL, 0.0, stream_options.clone())
        .collect()
        .await;
    let streamed_history: Vec<_> = provider
        .stream_chat_with_history(&history, BYO_BARE_MODEL, 0.0, stream_options)
        .collect()
        .await;

    assert_eq!(
        metered.map(|response| response.text).ok().flatten().as_deref(),
        Some(BYO_LOOPBACK_REPLY)
    );
    assert_eq!(with_system.as_deref().ok(), Some(BYO_LOOPBACK_REPLY));
    assert_eq!(with_history.as_deref().ok(), Some(BYO_LOOPBACK_REPLY));
    assert_eq!(
        with_tools.map(|response| response.text).ok().flatten().as_deref(),
        Some(BYO_LOOPBACK_REPLY)
    );
    for chunks in [&streamed_system, &streamed_history] {
        assert!(
            chunks.iter().all(std::result::Result::is_ok),
            "a keyless stream must not be refused: {:?}",
            chunks
                .iter()
                .filter_map(|chunk| chunk.as_ref().err())
                .collect::<Vec<_>>()
        );
    }

    let requests = endpoint.requests();
    assert_eq!(requests.len(), 6, "every surface must reach the endpoint");
    for headers in &requests {
        assert!(
            !headers.iter().any(|(name, _)| name == "authorization"),
            "a keyless endpoint must receive no authorization header: {:?}",
            headers.iter().map(|(name, _)| name).collect::<Vec<_>>()
        );
    }
    endpoint.shutdown();
}

/// The keyless relaxation is scoped to the absence of a credential: a BYO
/// endpoint that does have one still presents it.
#[tokio::test]
async fn keyed_byo_endpoint_still_presents_its_own_credential() {
    let endpoint = spawn_byo_loopback().await;
    let provider = create_provider(&endpoint.provider_name(), Some(BYO_SENTINEL_KEY))
        .expect("test: keyed BYO construction is valid");

    let reply = provider.simple_chat("ping", BYO_BARE_MODEL, 0.0).await;

    let requests = endpoint.requests();
    assert_eq!(reply.as_deref().ok(), Some(BYO_LOOPBACK_REPLY));
    assert_eq!(requests.len(), 1);
    let authorization = requests
        .first()
        .and_then(|headers| {
            headers
                .iter()
                .find(|(name, _)| name == "authorization")
                .map(|(_, value)| value.clone())
        })
        .expect("test: a keyed endpoint receives an authorization header");
    assert_eq!(authorization, format!("Bearer {BYO_SENTINEL_KEY}"));
    endpoint.shutdown();
}

async fn breaker_factory_probe(enabled: bool) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&requests);
    let app = axum::Router::new().fallback(move || {
        count.fetch_add(1, Ordering::SeqCst);
        async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "upstream unavailable") }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let temp = TempDir::new().unwrap();
    let mut reliability = byo_reliability_without_fallbacks();
    reliability.circuit_breaker.enabled = enabled;
    reliability.circuit_breaker.failure_threshold = 2;
    let config = factory_config(
        &format!("custom:http://{addr}/v1"),
        BYO_BARE_MODEL,
        None,
        None,
        reliability,
    );
    let provider = create_provider_from_test_config(&config, &byo_isolated_options(&temp)).unwrap();
    for expected in 1..=2 {
        assert!(
            provider
                .chat_with_system(None, "ping", BYO_BARE_MODEL, 0.0)
                .await
                .is_err()
        );
        assert_eq!(requests.load(Ordering::SeqCst), expected);
    }
    let third = provider
        .chat_with_system(None, "ping", BYO_BARE_MODEL, 0.0)
        .await
        .unwrap_err();
    assert_eq!(
        requests.load(Ordering::SeqCst),
        if enabled { 2 } else { 3 },
        "factory must honor breaker enabled"
    );
    assert_eq!(third.to_string().contains("circuit open"), enabled);
    server.abort();
}

#[tokio::test]
async fn r4b_factory_attaches_shared_breaker_to_real_transport() {
    breaker_factory_probe(true).await;
}

#[tokio::test]
async fn r4c_factory_disabled_breaker_keeps_sending() {
    breaker_factory_probe(false).await;
}

#[test]
fn builtin_endpoint_keeps_the_default_when_api_url_is_unset_or_blank() {
    const DEFAULT: &str = "https://api.kimi.com/coding/v1";
    assert_eq!(
        builtin_endpoint(None, DEFAULT),
        Ok(DEFAULT),
        "an unset api_url keeps the built-in endpoint"
    );
    assert_eq!(
        builtin_endpoint(Some("  "), DEFAULT),
        Ok(DEFAULT),
        "a blank api_url keeps the built-in endpoint"
    );
}

#[test]
fn builtin_endpoint_accepts_https_and_local_http_overrides_only() {
    const DEFAULT: &str = "https://api.kimi.com/coding/v1";
    for accepted in [
        "https://proxy.example/coding/v1",
        "http://host.containers.internal:4123/coding/v1",
        "http://127.0.0.1:4123/coding/v1",
        "http://localhost:4123/coding/v1",
        "http://[::1]:4123/coding/v1",
    ] {
        assert_eq!(builtin_endpoint(Some(accepted), DEFAULT), Ok(accepted), "{accepted}");
    }
    for (refused, error) in [
        ("http://proxy.example/coding/v1", EndpointOverrideError::Scheme),
        ("http://10.0.0.1:4123/coding/v1", EndpointOverrideError::Scheme),
        ("ftp://127.0.0.1/coding/v1", EndpointOverrideError::Scheme),
        ("https://user:pw@proxy.example/v1", EndpointOverrideError::Decorated),
        ("https://user@proxy.example/v1", EndpointOverrideError::Decorated),
        ("https://proxy.example/v1?sig=1", EndpointOverrideError::Decorated),
        ("https://proxy.example/v1#frag", EndpointOverrideError::Decorated),
        ("not a url", EndpointOverrideError::Invalid),
        ("unix:/run/socket", EndpointOverrideError::Invalid),
    ] {
        assert_eq!(builtin_endpoint(Some(refused), DEFAULT), Err(error), "{refused}");
    }
}

#[test]
fn kimi_code_refuses_an_unsafe_api_url_with_a_typed_error() {
    let refused = create_provider_with_url("kimi-code", Some("fixture-key"), Some("http://proxy.example/coding/v1"));
    assert_eq!(
        refused
            .err()
            .as_ref()
            .and_then(|error| error.downcast_ref::<EndpointOverrideError>()),
        Some(&EndpointOverrideError::Scheme),
        "plain http to a remote host must be refused with the typed scheme error"
    );
    let local = "http://host.containers.internal:4123/coding/v1";
    assert!(
        create_provider_with_url("kimi-code", Some("fixture-key"), Some(local)).is_ok(),
        "http to host.containers.internal must build the provider"
    );
    assert!(
        create_provider_with_url("kimi-code", Some("fixture-key"), None).is_ok(),
        "an unset api_url must build the provider on its built-in endpoint"
    );
}

#[test]
fn kimi_code_model_listing_resolves_the_same_base_url_as_chat() {
    let gateway = "http://host.containers.internal:4123/coding/v1";
    for name in ["kimi-code", "kimi_coding", "kimi_for_coding"] {
        assert_eq!(
            model_discovery::resolve_live_models_endpoint(name, Some(gateway)).as_deref(),
            Some("http://host.containers.internal:4123/coding/v1/models"),
            "{name}: a configured api_url must carry the model listing"
        );
        assert_eq!(
            model_discovery::resolve_live_models_endpoint(name, None).as_deref(),
            Some("https://api.kimi.com/coding/v1/models"),
            "{name}: an unset api_url keeps the vendor listing URL"
        );
        assert_eq!(
            model_discovery::resolve_live_models_endpoint(name, Some("http://gateway.example/coding/v1")),
            None,
            "{name}: a refused api_url must not fall back to the vendor host"
        );
        assert_eq!(
            honoured_base_url(name, Some(gateway)),
            Some(gateway),
            "{name}: construction honours a valid api_url"
        );
        assert_eq!(
            honoured_base_url(name, Some("http://gateway.example/coding/v1")),
            None,
            "{name}: a refused api_url is not an honoured endpoint"
        );
    }
    assert_eq!(
        kimi_code_base_url(None),
        Ok(KIMI_CODE_BASE_URL),
        "the shared resolver defaults to the vendor endpoint"
    );
}
