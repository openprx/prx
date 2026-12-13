use super::*;

/// Gemini strips keywords while NoRootCombinators preserves constraints and
/// may refuse a structural rewrite. A mixed chain resolves Raw, preserving
/// both wire and enforcement documents without inventing a local refusal.
#[test]
fn a_mixed_chain_of_gemini_and_no_root_combinators_resolves_raw_without_refusing() {
    let declared = "custom:https://endpoint.invalid/v1";
    let options = ProviderRuntimeOptions {
        tool_schema_dialects: vec![ToolSchemaDialectDeclaration {
            provider: declared.to_string(),
            model: None,
            dialect: crate::tools::ToolSchemaDialect::NoRootCombinators,
        }],
        ..ProviderRuntimeOptions::default()
    };
    let lowering = create_provider_with_options(declared, Some("test-key"), &options)
        .expect("test: a declared custom endpoint constructs");
    assert_eq!(
        lowering.tool_schema_dialect(),
        crate::tools::ToolSchemaDialect::NoRootCombinators,
        "the declaration did not reach the constructed provider"
    );

    let chain = reliable::ReliableProvider::new(
        vec![
            (
                "gemini".to_string(),
                create_provider("gemini", Some("test-key")).expect("test: gemini constructs"),
            ),
            (declared.to_string(), lowering),
        ],
        1,
        50,
    );
    let resolved = chain.tool_schema_dialect();
    assert_eq!(
        resolved,
        crate::tools::ToolSchemaDialect::Raw,
        "a chain mixing a keyword-stripping and a structural rewrite must fall back to the published document"
    );

    // A contract the structural rewrite refuses must still be offered under
    // the resolved dialect: resolution may not turn an available tool into
    // a refused one.
    let conditional = serde_json::json!({
        "type": "object",
        "properties": {"path": {"type": "string"}, "key": {"type": "string"}},
        "anyOf": [{"required": ["path"]}, {"required": ["key"]}]
    });
    let wire = resolved
        .wire_schema("fixture_alternatives", &conditional)
        .expect("test: resolving a mixed chain must not manufacture a refusal");
    assert_eq!(
        &*wire, &conditional,
        "the resolved dialect changed the published document"
    );
    assert_eq!(&*resolved.enforceable_schema(&conditional), &conditional);
}

#[test]
fn native_anthropic_and_declared_no_root_chain_retains_the_shared_restriction() {
    let declared = "custom:https://endpoint.invalid/v1";
    let options = ProviderRuntimeOptions {
        tool_schema_dialects: vec![ToolSchemaDialectDeclaration {
            provider: declared.to_string(),
            model: None,
            dialect: crate::tools::ToolSchemaDialect::NoRootCombinators,
        }],
        ..ProviderRuntimeOptions::default()
    };
    let chain = reliable::ReliableProvider::new(
        vec![
            (
                "anthropic".to_owned(),
                create_provider("anthropic", Some("test-key")).unwrap(),
            ),
            (
                declared.to_owned(),
                create_provider_with_options(declared, Some("test-key"), &options).unwrap(),
            ),
        ],
        1,
        50,
    );
    assert_eq!(
        chain.tool_schema_dialect(),
        crate::tools::ToolSchemaDialect::NoRootCombinators
    );
    let conditional = serde_json::json!({
        "type":"object", "properties":{"path":{"type":"string"},"key":{"type":"string"}},
        "anyOf":[{"required":["path"]},{"required":["key"]}]
    });
    assert!(
        chain
            .tool_schema_dialect()
            .wire_schema("fixture_alternatives", &conditional)
            .is_err()
    );
}

/// The two labels that do rewrite their schemas must not decay to `Raw`,
/// which would put the validator back on the published document.
#[test]
fn cleaning_providers_declare_a_non_raw_dialect() {
    let dialect = |label: &str| {
        create_provider(label, Some("test-key"))
            .unwrap_or_else(|error| panic!("test: provider {label} constructs: {error}"))
            .tool_schema_dialect()
    };
    assert_eq!(dialect("gemini"), crate::tools::ToolSchemaDialect::Gemini);
    assert_eq!(dialect("anthropic"), crate::tools::ToolSchemaDialect::NoRootCombinators);
    assert_eq!(dialect("openai"), crate::tools::ToolSchemaDialect::Raw);
}

#[test]
fn factory_venice() {
    assert!(create_provider("venice", Some("vn-key")).is_ok());
}

#[test]
fn factory_vercel() {
    assert!(create_provider("vercel", Some("key")).is_ok());
    assert!(create_provider("vercel-ai", Some("key")).is_ok());
}

#[test]
fn factory_cloudflare() {
    assert!(create_provider("cloudflare", Some("key")).is_ok());
    assert!(create_provider("cloudflare-ai", Some("key")).is_ok());
}

#[test]
fn factory_moonshot() {
    assert!(create_provider("moonshot", Some("key")).is_ok());
    assert!(create_provider("kimi", Some("key")).is_ok());
    assert!(create_provider("moonshot-intl", Some("key")).is_ok());
    assert!(create_provider("moonshot-cn", Some("key")).is_ok());
    assert!(create_provider("kimi-intl", Some("key")).is_ok());
    assert!(create_provider("kimi-cn", Some("key")).is_ok());
}

#[test]
fn factory_kimi_code() {
    assert!(create_provider("kimi-code", Some("key")).is_ok());
    assert!(create_provider("kimi_coding", Some("key")).is_ok());
    assert!(create_provider("kimi_for_coding", Some("key")).is_ok());
}

#[test]
fn factory_synthetic() {
    assert!(create_provider("synthetic", Some("key")).is_ok());
}

#[test]
fn factory_opencode() {
    assert!(create_provider("opencode", Some("key")).is_ok());
    assert!(create_provider("opencode-zen", Some("key")).is_ok());
}

#[test]
fn factory_zai() {
    assert!(create_provider("zai", Some("key")).is_ok());
    assert!(create_provider("z.ai", Some("key")).is_ok());
    assert!(create_provider("zai-global", Some("key")).is_ok());
    assert!(create_provider("z.ai-global", Some("key")).is_ok());
    assert!(create_provider("zai-cn", Some("key")).is_ok());
    assert!(create_provider("z.ai-cn", Some("key")).is_ok());
}

#[test]
fn factory_glm() {
    assert!(create_provider("glm", Some("key")).is_ok());
    assert!(create_provider("zhipu", Some("key")).is_ok());
    assert!(create_provider("glm-cn", Some("key")).is_ok());
    assert!(create_provider("zhipu-cn", Some("key")).is_ok());
    assert!(create_provider("glm-global", Some("key")).is_ok());
    assert!(create_provider("bigmodel", Some("key")).is_ok());
}

#[test]
fn factory_glm_routes_to_streaming_compatible_provider() {
    let provider = create_provider("glm", Some("key")).unwrap();
    assert!(provider.supports_streaming());
}

#[test]
fn factory_minimax() {
    assert!(create_provider("minimax", Some("key")).is_ok());
    assert!(create_provider("minimax-intl", Some("key")).is_ok());
    assert!(create_provider("minimax-io", Some("key")).is_ok());
    assert!(create_provider("minimax-global", Some("key")).is_ok());
    assert!(create_provider("minimax-cn", Some("key")).is_ok());
    assert!(create_provider("minimaxi", Some("key")).is_ok());
    assert!(create_provider("minimax-oauth", Some("key")).is_ok());
    assert!(create_provider("minimax-oauth-cn", Some("key")).is_ok());
    assert!(create_provider("minimax-portal", Some("key")).is_ok());
    assert!(create_provider("minimax-portal-cn", Some("key")).is_ok());
}

#[test]
fn factory_bedrock() {
    // Bedrock uses AWS config files for credentials, not API key.
    assert!(create_provider("bedrock", None).is_ok());
    assert!(create_provider("aws-bedrock", None).is_ok());
    // Passing an api_key is harmless (ignored).
    assert!(create_provider("bedrock", Some("ignored")).is_ok());
}

#[test]
fn factory_qianfan() {
    assert!(create_provider("qianfan", Some("key")).is_ok());
    assert!(create_provider("baidu", Some("key")).is_ok());
}

#[test]
fn factory_qwen() {
    assert!(create_provider("qwen", Some("key")).is_ok());
    assert!(create_provider("dashscope", Some("key")).is_ok());
    assert!(create_provider("qwen-cn", Some("key")).is_ok());
    assert!(create_provider("dashscope-cn", Some("key")).is_ok());
    assert!(create_provider("qwen-intl", Some("key")).is_ok());
    assert!(create_provider("dashscope-intl", Some("key")).is_ok());
    assert!(create_provider("qwen-international", Some("key")).is_ok());
    assert!(create_provider("dashscope-international", Some("key")).is_ok());
    assert!(create_provider("qwen-us", Some("key")).is_ok());
    assert!(create_provider("dashscope-us", Some("key")).is_ok());
    assert!(create_provider("dashscope-coding", Some("key")).is_ok());
    assert!(create_provider("qwen-coding", Some("key")).is_ok());
    assert!(create_provider("dashscope-coding-intl", Some("key")).is_ok());
    assert!(create_provider("qwen-coding-intl", Some("key")).is_ok());
    let message = match create_provider("qwen-code", Some("key")) {
        Ok(_provider) => panic!("qwen-code oauth is removed"),
        Err(error) => error.to_string(),
    };
    assert!(
        message.contains("2026-04-15"),
        "the error names the shutdown: {message}"
    );
    assert!(create_provider("qwen-oauth", Some("key")).is_err());
}

#[test]
fn factory_lmstudio() {
    assert!(create_provider("lmstudio", Some("key")).is_ok());
    assert!(create_provider("lm-studio", Some("key")).is_ok());
    assert!(create_provider("lmstudio", None).is_ok());
}

#[test]
fn factory_llamacpp() {
    assert!(create_provider("llamacpp", Some("key")).is_ok());
    assert!(create_provider("llama.cpp", Some("key")).is_ok());
    assert!(create_provider("llamacpp", None).is_ok());
}

#[test]
fn factory_tensvode_and_alias_tv_resolve_to_local_openai_compat() {
    assert_eq!(TENSVODE_DEFAULT_BASE_URL, "http://127.0.0.1:18080/v1");
    assert!(is_local_openai_compat_alias("tensvode"));
    assert!(is_local_openai_compat_alias("tv"));
    assert!(is_self_hosted_model_server("tensvode"));
    assert!(is_self_hosted_model_server("tv"));
    assert_eq!(model_discovery::canonical_provider_name("tensvode"), "tensvode");
    assert_eq!(model_discovery::canonical_provider_name("tv"), "tensvode");
    assert_eq!(
        model_discovery::models_endpoint_for_provider("tensvode"),
        Some("http://127.0.0.1:18080/v1/models")
    );
    assert_eq!(
        model_discovery::models_endpoint_for_provider("tv"),
        Some("http://127.0.0.1:18080/v1/models")
    );
    assert!(model_discovery::allows_unauthenticated_model_fetch("tensvode"));
    assert!(model_discovery::allows_unauthenticated_model_fetch("tv"));
    assert!(model_discovery::supports_live_model_fetch("tensvode"));

    let info = list_providers()
        .into_iter()
        .find(|entry| entry.name == "tensvode")
        .expect("test: tensvode should be listed in built-in providers");
    assert_eq!(info.display_name, "Tensvode");
    assert_eq!(info.aliases, &["tv"]);
    assert!(info.local);

    let canonical = create_provider("tensvode", None).expect("test: tensvode constructs without API key");
    assert!(canonical.capabilities().native_tool_calling);
    assert!(canonical.supports_streaming());

    let alias = create_provider("tv", None).expect("test: tv alias constructs without API key");
    assert!(alias.capabilities().native_tool_calling);
    assert!(alias.supports_streaming());

    assert!(create_provider("tensvode", Some("key")).is_ok());
    assert!(create_provider_with_url("tensvode", None, Some("http://127.0.0.1:18081/v1")).is_ok());
}

#[test]
fn factory_litellm() {
    assert!(create_provider("litellm", Some("key")).is_ok());
    assert!(create_provider("lite-llm", Some("key")).is_ok());
    assert!(create_provider("litellm", None).is_ok());
    assert!(create_provider_with_url("litellm", Some("key"), Some("http://127.0.0.1:4001")).is_ok());
}

#[test]
fn factory_vllm() {
    assert!(create_provider("vllm", Some("key")).is_ok());
    assert!(create_provider("v-llm", Some("key")).is_ok());
    assert!(create_provider("vllm", None).is_ok());
    assert!(create_provider_with_url("vllm", Some("key"), Some("http://127.0.0.1:9000/v1")).is_ok());
}

#[test]
fn factory_huggingface() {
    assert!(create_provider("huggingface", Some("key")).is_ok());
    assert!(create_provider("hf", Some("key")).is_ok());
    assert!(create_provider("hf-inference", Some("key")).is_ok());
}

#[test]
fn factory_groq() {
    assert!(create_provider("groq", Some("key")).is_ok());
}

#[test]
fn factory_mistral() {
    assert!(create_provider("mistral", Some("key")).is_ok());
}

#[test]
fn factory_xai() {
    assert!(create_provider("xai", Some("key")).is_ok());
    assert!(create_provider("grok", Some("key")).is_ok());
}

#[test]
fn xai_subscription_profile_is_not_an_api_key_and_refuses_another_host() {
    let dir = tempfile::TempDir::new().expect("test: temp dir");
    let auth = crate::auth::AuthService::new(dir.path(), false);
    auth.store_xai_tokens(
        "default",
        crate::auth::profiles::TokenSet {
            access_token: "access-sentinel".into(),
            refresh_token: Some("refresh-sentinel".into()),
            id_token: None,
            expires_at: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
            token_type: Some("Bearer".into()),
            scope: None,
        },
        true,
    )
    .expect("test: store xai oauth");
    let options = ProviderRuntimeOptions {
        openprx_dir: Some(dir.path().to_path_buf()),
        secrets_encrypt: false,
        ..ProviderRuntimeOptions::default()
    };
    let resolved = resolve_provider_credentials_with("xai", None, &options, OauthRefresh::Allowed);
    assert!(resolved.xai_subscription);
    assert_eq!(resolved.credential.as_deref(), Some("access-sentinel"));
    let explicit = resolve_provider_credentials_with("grok", Some("api-key-sentinel"), &options, OauthRefresh::Allowed);
    assert!(!explicit.xai_subscription);
    assert_eq!(explicit.credential.as_deref(), Some("api-key-sentinel"));
    assert!(create_provider_with_options("xai", None, &options).is_ok());
    assert!(crate::auth::xai_oauth::subscription_base_url(Some("https://evil.example/v1")).is_err());
}

#[test]
fn factory_deepseek() {
    assert!(create_provider("deepseek", Some("key")).is_ok());
}

#[test]
fn factory_together() {
    assert!(create_provider("together", Some("key")).is_ok());
    assert!(create_provider("together-ai", Some("key")).is_ok());
}

#[test]
fn factory_fireworks() {
    assert!(create_provider("fireworks", Some("key")).is_ok());
    assert!(create_provider("fireworks-ai", Some("key")).is_ok());
}

#[test]
fn factory_perplexity() {
    assert!(create_provider("perplexity", Some("key")).is_ok());
}

#[test]
fn factory_cohere() {
    assert!(create_provider("cohere", Some("key")).is_ok());
}

#[test]
fn factory_copilot() {
    assert!(create_provider("copilot", Some("key")).is_ok());
    assert!(create_provider("github-copilot", Some("key")).is_ok());
}

#[test]
fn factory_copilot_supports_streaming() {
    let provider = create_provider("copilot", Some("key")).unwrap();
    assert!(provider.supports_streaming());
}

#[test]
fn factory_nvidia() {
    assert!(create_provider("nvidia", Some("nvapi-test")).is_ok());
    assert!(create_provider("nvidia-nim", Some("nvapi-test")).is_ok());
    assert!(create_provider("build.nvidia.com", Some("nvapi-test")).is_ok());
}

#[test]
fn factory_astrai() {
    assert!(create_provider("astrai", Some("sk-astrai-test")).is_ok());
}

#[test]
fn factory_custom_url() {
    let p = create_provider("custom:https://my-llm.example.com", Some("key"));
    assert!(p.is_ok());
}

#[test]
fn factory_custom_localhost() {
    let p = create_provider("custom:http://localhost:1234", Some("key"));
    assert!(p.is_ok());
}

#[test]
fn factory_custom_no_key() {
    let p = create_provider("custom:https://my-llm.example.com", None);
    assert!(p.is_ok());
}

#[test]
fn factory_custom_empty_url_errors() {
    match create_provider("custom:", None) {
        Err(e) => assert!(
            e.to_string().contains("requires a URL"),
            "Expected 'requires a URL', got: {e}"
        ),
        Ok(_) => panic!("Expected error for empty custom URL"),
    }
}

#[test]
fn factory_custom_invalid_url_errors() {
    match create_provider("custom:not-a-url", None) {
        Err(e) => assert!(
            e.to_string().contains("requires a valid URL"),
            "Expected 'requires a valid URL', got: {e}"
        ),
        Ok(_) => panic!("Expected error for invalid custom URL"),
    }
}

#[test]
fn factory_custom_unsupported_scheme_errors() {
    match create_provider("custom:ftp://example.com", None) {
        Err(e) => assert!(
            e.to_string().contains("http:// or https://"),
            "Expected scheme validation error, got: {e}"
        ),
        Ok(_) => panic!("Expected error for unsupported custom URL scheme"),
    }
}

#[test]
fn factory_custom_trims_whitespace() {
    let p = create_provider("custom:  https://my-llm.example.com  ", Some("key"));
    assert!(p.is_ok());
}

#[test]
fn factory_anthropic_custom_url() {
    let p = create_provider("anthropic-custom:https://api.example.com", Some("key"));
    assert!(p.is_ok());
}

#[test]
fn factory_anthropic_custom_trailing_slash() {
    let p = create_provider("anthropic-custom:https://api.example.com/", Some("key"));
    assert!(p.is_ok());
}

#[test]
fn factory_anthropic_custom_no_key() {
    let p = create_provider("anthropic-custom:https://api.example.com", None);
    assert!(p.is_ok());
}

#[test]
fn factory_anthropic_custom_empty_url_errors() {
    match create_provider("anthropic-custom:", None) {
        Err(e) => assert!(
            e.to_string().contains("requires a URL"),
            "Expected 'requires a URL', got: {e}"
        ),
        Ok(_) => panic!("Expected error for empty anthropic-custom URL"),
    }
}

#[test]
fn factory_anthropic_custom_invalid_url_errors() {
    match create_provider("anthropic-custom:not-a-url", None) {
        Err(e) => assert!(
            e.to_string().contains("requires a valid URL"),
            "Expected 'requires a valid URL', got: {e}"
        ),
        Ok(_) => panic!("Expected error for invalid anthropic-custom URL"),
    }
}

#[test]
fn factory_anthropic_custom_unsupported_scheme_errors() {
    match create_provider("anthropic-custom:ftp://example.com", None) {
        Err(e) => assert!(
            e.to_string().contains("http:// or https://"),
            "Expected scheme validation error, got: {e}"
        ),
        Ok(_) => panic!("Expected error for unsupported anthropic-custom URL scheme"),
    }
}

#[test]
fn factory_unknown_provider_errors() {
    let p = create_provider("nonexistent", None);
    assert!(p.is_err());
    let msg = p.err().unwrap().to_string();
    assert!(msg.contains("Unknown provider"));
    assert!(msg.contains("nonexistent"));
}

#[test]
fn factory_empty_name_errors() {
    assert!(create_provider("", None).is_err());
}

#[test]
fn resolved_provider_refuses_an_invalid_fallback() {
    let reliability = crate::config::ReliabilityConfig {
        provider_retries: 1,
        provider_backoff_ms: 100,
        fallback_providers: vec![
            "openrouter".into(),
            "nonexistent-provider".into(),
            "openai".into(),
            "openai".into(),
        ],
        acknowledge_single_provider_risk: false,
        api_keys: Vec::new(),
        model_fallbacks: std::collections::HashMap::new(),
        circuit_breaker: Default::default(),
        channel_initial_backoff_secs: 2,
        channel_max_backoff_secs: 60,
        scheduler_poll_secs: 15,
        scheduler_retries: 2,
        ..crate::config::ReliabilityConfig::default()
    };

    let config = factory_config(
        "openrouter",
        "anthropic/claude-sonnet-4",
        Some("provider-test-credential"),
        None,
        reliability,
    );
    let provider = create_provider_from_test_config(&config, &ProviderRuntimeOptions::default());
    assert!(provider.is_err());
}

#[test]
fn resilient_provider_errors_for_invalid_primary() {
    let config = factory_config(
        "totally-invalid",
        "fixture-model",
        Some("provider-test-credential"),
        None,
        crate::config::ReliabilityConfig::default(),
    );
    let provider = create_provider_from_test_config(&config, &ProviderRuntimeOptions::default());
    assert!(provider.is_err());
}

#[test]
fn summarize_provider_availability_marks_degraded_when_only_primary_has_credentials() {
    let _guard = env_lock();

    // Isolate from host credentials: override HOME to an empty temp dir so
    // resolve_claude_code_context cannot find ~/.claude/.credentials.json,
    // and clear any ambient Anthropic env vars.
    let iso_home = std::env::temp_dir().join(format!("openprx-provider-degrade-test-{}", std::process::id()));
    std::fs::create_dir_all(&iso_home).unwrap();
    let _home_guard = EnvGuard::set("HOME", Some(iso_home.to_str().unwrap()));
    let _anthropic_key_guard = EnvGuard::set("ANTHROPIC_API_KEY", None);
    let _anthropic_oauth_guard = EnvGuard::set("ANTHROPIC_OAUTH_TOKEN", None);

    let reliability = crate::config::ReliabilityConfig {
        provider_retries: 1,
        provider_backoff_ms: 100,
        fallback_providers: vec!["anthropic".into()],
        acknowledge_single_provider_risk: false,
        api_keys: Vec::new(),
        model_fallbacks: std::collections::HashMap::new(),
        circuit_breaker: Default::default(),
        channel_initial_backoff_secs: 2,
        channel_max_backoff_secs: 60,
        scheduler_poll_secs: 15,
        scheduler_retries: 2,
        ..crate::config::ReliabilityConfig::default()
    };

    let summary = summarize_provider_availability(
        "openai",
        Some("sk-test"),
        &reliability,
        &ProviderRuntimeOptions::default(),
    );
    let _ = std::fs::remove_dir_all(&iso_home);
    assert!(summary.degraded);
    assert_eq!(summary.available, vec!["openai"]);
    assert!(
        summary
            .unavailable
            .iter()
            .any(|(name, reason)| name == "anthropic" && reason.contains("missing credential"))
    );
}

#[test]
fn summarize_provider_availability_marks_openai_codex_available_with_auth_profile() {
    let _guard = env_lock();

    let fake_home = std::env::temp_dir().join(format!(
        "openprx-provider-avail-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let state_dir = fake_home.join(".openprx");
    std::fs::create_dir_all(&state_dir).unwrap();

    let auth = crate::auth::AuthService::new(&state_dir, false);
    auth.store_openai_tokens(
        "default",
        crate::auth::profiles::TokenSet {
            access_token: "test-access-token".into(),
            refresh_token: None,
            id_token: None,
            expires_at: None,
            token_type: Some("Bearer".into()),
            scope: None,
        },
        Some("acct_test".into()),
        true,
    )
    .unwrap();

    let home_guard = EnvGuard::set("HOME", Some(&fake_home.to_string_lossy()));
    let summary = summarize_provider_availability(
        "openai",
        Some("sk-test"),
        &crate::config::ReliabilityConfig {
            provider_retries: 1,
            provider_backoff_ms: 100,
            fallback_providers: vec!["openai-codex".into()],
            acknowledge_single_provider_risk: false,
            api_keys: Vec::new(),
            model_fallbacks: std::collections::HashMap::new(),
            circuit_breaker: Default::default(),
            channel_initial_backoff_secs: 2,
            channel_max_backoff_secs: 60,
            scheduler_poll_secs: 15,
            scheduler_retries: 2,
            ..crate::config::ReliabilityConfig::default()
        },
        &ProviderRuntimeOptions::default(),
    );

    assert!(summary.available.iter().any(|p| p == "openai-codex"));
    drop(home_guard);
    let _ = std::fs::remove_dir_all(&fake_home);
}

#[test]
fn summarize_provider_availability_marks_openai_codex_unavailable_without_auth_profile() {
    let _guard = env_lock();

    let fake_home = std::env::temp_dir().join(format!(
        "openprx-provider-avail-noauth-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&fake_home).unwrap();

    let home_guard = EnvGuard::set("HOME", Some(&fake_home.to_string_lossy()));
    let summary = summarize_provider_availability(
        "openai",
        Some("sk-test"),
        &crate::config::ReliabilityConfig {
            provider_retries: 1,
            provider_backoff_ms: 100,
            fallback_providers: vec!["openai-codex".into()],
            acknowledge_single_provider_risk: false,
            api_keys: Vec::new(),
            model_fallbacks: std::collections::HashMap::new(),
            circuit_breaker: Default::default(),
            channel_initial_backoff_secs: 2,
            channel_max_backoff_secs: 60,
            scheduler_poll_secs: 15,
            scheduler_retries: 2,
            ..crate::config::ReliabilityConfig::default()
        },
        &ProviderRuntimeOptions::default(),
    );

    assert!(
        summary
            .unavailable
            .iter()
            .any(|(name, reason)| name == "openai-codex" && reason.contains("auth profile"))
    );
    drop(home_guard);
    let _ = std::fs::remove_dir_all(&fake_home);
}

#[test]
fn provider_model_prefix_matching_rejects_cross_provider_mismatch() {
    assert!(provider_matches_model_prefix("openai", "openai/gpt-4o"));
    assert!(!provider_matches_model_prefix("anthropic", "openai/gpt-4o"));
}

/// A decision service publishes its own model ids, like a BYO endpoint,
/// so no model id is refused as foreign to it (CDP-02).
#[test]
fn a_decision_service_accepts_its_own_model_ids() {
    for provider in ["typesafe", "decision:typesafe"] {
        for model in ["jev-1.13.0", "vendor/decider-2026-09"] {
            assert!(provider_matches_model_prefix(provider, model), "{provider} {model}");
            validate_provider_model(provider, model).expect("test: compatible");
        }
    }
}

// d04 §9.2 hint-injection hardening regression: a raw "hint:<name>" prefix is
// an UNRESOLVED routing hint and MUST NOT bypass the provider prefix check.
// The previous wildcard early-return (`if model.starts_with("hint:") { return
// true; }`) let a crafted unresolved hint match ANY provider, allowing a model
// to be routed to the wrong API. After hardening it must be a non-match.
#[test]
fn test_unresolved_hint_does_not_bypass_provider_match() {
    assert!(
        !provider_matches_model_prefix("openai", "hint:anything"),
        "unresolved hint must not match an unrelated provider"
    );
    assert!(
        !provider_matches_model_prefix("anthropic", "hint:fast"),
        "unresolved hint must not bypass the provider prefix check"
    );
    // A hint crafted to look like a provider name must still not match: the
    // literal "hint:" prefix means it is unresolved.
    assert!(
        !provider_matches_model_prefix("openai", "hint:openai"),
        "a 'hint:'-prefixed model is unresolved and must not match by coincidence"
    );
    // Even an aggregator (accepts_any_model) must reject an unresolved hint.
    assert!(
        !provider_matches_model_prefix("openrouter", "hint:whatever"),
        "aggregators must not accept an unresolved hint either"
    );
    // Regression: legitimate resolved provider-prefixed models still match.
    assert!(provider_matches_model_prefix("openai", "openai/gpt-4o"));
    assert!(provider_matches_model_prefix("anthropic", "anthropic/claude-3-opus"));
    // Empty model still means "provider default" and matches.
    assert!(provider_matches_model_prefix("openai", ""));
}

#[test]
fn a_self_hosted_server_serves_any_repository_it_is_configured_for() {
    for repository in [
        "ggml-org/gpt-oss-20b-GGUF",
        "bartowski/Llama-3.3-70B-Instruct-GGUF",
        "Qwen/Qwen2.5-Coder-7B-Instruct-GGUF",
        "google/gemma-3-27b-it-GGUF",
        "plain-model-name",
    ] {
        assert!(provider_serves_configured_model("llamacpp", repository), "{repository}");
        assert!(validate_provider_model("llama.cpp", repository).is_ok(), "{repository}");
    }
    assert!(is_self_hosted_model_server("llama.cpp"));
    assert!(!is_self_hosted_model_server("anthropic"));
    // An unresolved routing hint is never served.
    assert!(!provider_serves_configured_model("llamacpp", "hint:fast"));
    // Other providers are unchanged.
    assert!(!provider_serves_configured_model("anthropic", "openai/gpt-5"));
    assert!(provider_serves_configured_model("openrouter", "openai/gpt-5"));
}

#[test]
fn a_model_repository_is_named_explicitly() {
    for repository in [
        "ggml-org/gpt-oss-20b-GGUF",
        "unsloth/gemma-3-27b-it-GGUF",
        "bartowski/Llama-3.3-70B-Instruct-GGUF",
        " ggml-org /gpt-oss-20b-GGUF",
    ] {
        assert!(names_model_repository(repository), "{repository}");
    }
    for routed_elsewhere in [
        "gpt-5",
        "anthropic/claude-sonnet-5",
        "openai/gpt-4o",
        "kimi/k2",
        // D-076 N-10: any case, surrounding space ignored.
        "OpenAI/gpt-4o",
        "Anthropic/claude-sonnet-5",
        "openai /gpt-4o",
        " OPENAI/gpt-4o",
        "Qwen/Qwen2.5-Coder-7B-Instruct-GGUF",
        "google/gemma-3-27b-it-GGUF",
        "hint:fast",
        "org/",
        "/repo",
        " /repo",
    ] {
        assert!(!names_model_repository(routed_elsewhere), "{routed_elsewhere}");
    }
}

#[test]
fn validate_provider_model_rejects_unknown_kimi_code_model() {
    assert!(validate_provider_model("kimi-code", "k3").is_ok());
    assert!(validate_provider_model("kimi_coding", "kimi-for-coding").is_ok());
    assert!(validate_provider_model("kimi-code", "kimi-for-coding-highspeed").is_ok());
    assert!(validate_provider_model("kimi-code", "k3.1-pro").is_ok());
    assert!(validate_provider_model("kimi-code", "k3.1-pro-highspeed").is_ok());
    assert!(validate_provider_model("kimi-code", "k3-256k").is_ok());
    assert!(validate_provider_model("kimi-code", "kimi-k2.7-code").is_err());

    let err = validate_provider_model("kimi-code", "definitely-not-a-real-model")
        .expect_err("unknown Kimi Code model should fail local validation")
        .to_string();

    assert!(err.contains("invalid model 'definitely-not-a-real-model'"));
    assert!(err.contains("k3"));
}

/// OpenRouter is a model aggregator: it must accept any `org/model` style
/// model ID even when the prefix does not match "openrouter".
/// Regression test for: `prx go -p openrouter -m "mistralai/mistral-7b"`
/// previously returning "not compatible with provider".
#[test]
fn openrouter_accepts_any_org_prefixed_model() {
    // Standard org/model format used by most OpenRouter models
    assert!(provider_matches_model_prefix("openrouter", "mistralai/mistral-7b"));
    assert!(provider_matches_model_prefix("openrouter", "anthropic/claude-3-opus"));
    assert!(provider_matches_model_prefix(
        "openrouter",
        "meta-llama/llama-3-70b-instruct"
    ));
    assert!(provider_matches_model_prefix("openrouter", "google/gemma-2-9b-it"));
    // Mixed-case provider name must also work
    assert!(provider_matches_model_prefix("OpenRouter", "mistralai/mistral-7b"));
    // Models without a slash (plain names) already returned true for everyone
    assert!(provider_matches_model_prefix("openrouter", "gpt-4o"));
    // Other providers must NOT accept cross-vendor prefixed models
    assert!(!provider_matches_model_prefix("anthropic", "mistralai/mistral-7b"));
    assert!(!provider_matches_model_prefix("openai", "mistralai/mistral-7b"));
}

/// Fallback providers resolve their own credentials independently
/// rather than inheriting the primary provider's key.  A provider
/// that requires no key (e.g. lmstudio, ollama) must initialize
/// successfully even when the primary uses a completely different key.
#[test]
fn resilient_fallback_resolves_own_credential() {
    let reliability = crate::config::ReliabilityConfig {
        provider_retries: 1,
        provider_backoff_ms: 100,
        fallback_providers: vec!["lmstudio".into(), "ollama".into()],
        acknowledge_single_provider_risk: false,
        api_keys: Vec::new(),
        model_fallbacks: std::collections::HashMap::new(),
        circuit_breaker: Default::default(),
        channel_initial_backoff_secs: 2,
        channel_max_backoff_secs: 60,
        scheduler_poll_secs: 15,
        scheduler_retries: 2,
        ..crate::config::ReliabilityConfig::default()
    };

    // Primary uses a ZAI key; fallbacks (lmstudio, ollama) should NOT
    // receive this key; they resolve their own credentials independently.
    let config = factory_config("zai", "glm-4.7", Some("zai-test-key"), None, reliability);
    let provider = create_provider_from_test_config(&config, &ProviderRuntimeOptions::default());
    assert!(provider.is_ok());
}

/// `custom:` URL entries work as fallback providers, enabling arbitrary
/// OpenAI-compatible endpoints (e.g. local LM Studio on a Docker host).
#[test]
fn resilient_fallback_supports_custom_url() {
    let reliability = crate::config::ReliabilityConfig {
        provider_retries: 1,
        provider_backoff_ms: 100,
        fallback_providers: vec!["custom:http://host.docker.internal:1234/v1".into()],
        acknowledge_single_provider_risk: false,
        api_keys: Vec::new(),
        model_fallbacks: std::collections::HashMap::new(),
        circuit_breaker: Default::default(),
        channel_initial_backoff_secs: 2,
        channel_max_backoff_secs: 60,
        scheduler_poll_secs: 15,
        scheduler_retries: 2,
        ..crate::config::ReliabilityConfig::default()
    };

    let config = factory_config("openai", "gpt-4o", Some("openai-test-key"), None, reliability);
    let provider = create_provider_from_test_config(&config, &ProviderRuntimeOptions::default());
    assert!(provider.is_ok());
}

/// Mixed fallback chain: named providers, custom URLs, and invalid entries
/// all coexist.  Invalid entries are silently ignored; valid ones initialize.
#[test]
fn resolved_provider_refuses_a_mixed_chain_with_an_invalid_member() {
    let reliability = crate::config::ReliabilityConfig {
        provider_retries: 1,
        provider_backoff_ms: 100,
        fallback_providers: vec![
            "deepseek".into(),
            "custom:http://localhost:8080/v1".into(),
            "nonexistent-provider".into(),
            "lmstudio".into(),
        ],
        acknowledge_single_provider_risk: false,
        api_keys: Vec::new(),
        model_fallbacks: std::collections::HashMap::new(),
        circuit_breaker: Default::default(),
        channel_initial_backoff_secs: 2,
        channel_max_backoff_secs: 60,
        scheduler_poll_secs: 15,
        scheduler_retries: 2,
        ..crate::config::ReliabilityConfig::default()
    };

    let config = factory_config("zai", "glm-4.7", Some("zai-test-key"), None, reliability);
    let provider = create_provider_from_test_config(&config, &ProviderRuntimeOptions::default());
    assert!(provider.is_err());
}

#[test]
fn ollama_with_custom_url() {
    let provider = create_provider_with_url("ollama", None, Some("http://10.100.2.32:11434"));
    assert!(provider.is_ok());
}

#[test]
fn ollama_cloud_with_custom_url() {
    let provider = create_provider_with_url("ollama", Some("ollama-key"), Some("https://ollama.com"));
    assert!(provider.is_ok());
}

#[test]
fn factory_all_providers_create_successfully() {
    let providers = [
        "openrouter",
        "anthropic",
        "openai",
        "ollama",
        "gemini",
        "venice",
        "vercel",
        "cloudflare",
        "moonshot",
        "moonshot-intl",
        "kimi-code",
        "moonshot-cn",
        "kimi-code",
        "synthetic",
        "opencode",
        "zai",
        "zai-cn",
        "glm",
        "glm-cn",
        "minimax",
        "minimax-cn",
        "bedrock",
        "qianfan",
        "qwen",
        "qwen-intl",
        "qwen-cn",
        "qwen-us",
        "lmstudio",
        "llamacpp",
        "litellm",
        "vllm",
        "huggingface",
        "groq",
        "mistral",
        "xai",
        "deepseek",
        "together",
        "fireworks",
        "perplexity",
        "cohere",
        "copilot",
        "nvidia",
        "astrai",
        "ovhcloud",
    ];
    for name in providers {
        assert!(
            create_provider(name, Some("test-key")).is_ok(),
            "Provider '{name}' should create successfully"
        );
    }
}

#[test]
fn listed_providers_have_unique_ids_and_aliases() {
    let providers = list_providers();
    let mut canonical_ids = std::collections::HashSet::new();
    let mut aliases = std::collections::HashSet::new();

    for provider in providers {
        assert!(
            canonical_ids.insert(provider.name),
            "Duplicate canonical provider id: {}",
            provider.name
        );

        for alias in provider.aliases {
            assert_ne!(
                *alias, provider.name,
                "Alias must differ from canonical id: {}",
                provider.name
            );
            assert!(
                !canonical_ids.contains(alias),
                "Alias conflicts with canonical provider id: {}",
                alias
            );
            assert!(aliases.insert(alias), "Duplicate provider alias: {}", alias);
        }
    }
}

#[test]
fn listed_providers_and_aliases_are_constructible() {
    for provider in list_providers() {
        assert!(
            create_provider(provider.name, Some("provider-test-credential")).is_ok(),
            "Canonical provider id should be constructible: {}",
            provider.name
        );

        for alias in provider.aliases {
            assert!(
                create_provider(alias, Some("provider-test-credential")).is_ok(),
                "Provider alias should be constructible: {} (for {})",
                alias,
                provider.name
            );
        }
    }
}

#[test]
fn sanitize_scrubs_sk_prefix() {
    let input = "request failed: sk-1234567890abcdef";
    let out = sanitize_api_error(input);
    assert!(!out.contains("sk-1234567890abcdef"));
    assert!(out.contains("[REDACTED]"));
}

#[test]
fn sanitize_scrubs_multiple_prefixes() {
    let input = "keys sk-abcdef xoxb-12345 xoxp-67890";
    let out = sanitize_api_error(input);
    assert!(!out.contains("sk-abcdef"));
    assert!(!out.contains("xoxb-12345"));
    assert!(!out.contains("xoxp-67890"));
}
