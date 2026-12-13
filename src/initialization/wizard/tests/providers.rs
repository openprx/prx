#![cfg(test)]

use super::*;

/// `prx models refresh --provider compatible` while the root connection is
/// configured for `openai`: the loopback stands in for the root base URL.
/// Before, the refresh sent the root key there; now it reaches nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn models_refresh_for_another_provider_sends_no_root_credential() {
    use crate::providers::credential_probe::CredentialProbe;
    let probe = CredentialProbe::start().await;
    let temp = TempDir::new().unwrap();
    let mut config = discovery_config(&temp);
    config.api_url = Some(probe.base_url());

    let outcome = tokio::task::spawn_blocking(move || run_models_refresh(&config, Some("compatible"), true))
        .await
        .expect("test: refresh task joins");

    assert!(
        !probe.saw(DISCOVERY_ROOT_SENTINEL),
        "the root key reached another provider's catalog"
    );
    assert!(
        probe.requests().is_empty(),
        "the root base URL must not serve another provider"
    );
    assert!(outcome.is_err(), "no endpoint of its own means nothing to refresh");
}

/// ONBOARD-HINT (D-062): onboarding points every provider at the
/// supported mechanism (`api_key` in config.toml, or the auth store via
/// `prx auth paste-token`) and names an environment variable only when
/// the daemon reads it. It used to print `export OPENROUTER_API_KEY=…`,
/// `export ANTHROPIC_API_KEY=…` and the like, which the daemon never
/// reads, and it reported a set `ANTHROPIC_API_KEY` as "detected".
#[test]
fn onboarding_credential_hints_name_only_what_the_daemon_reads() {
    for provider in [
        "openrouter",
        "openai",
        "anthropic",
        "groq",
        "mistral",
        "deepseek",
        "xai",
        "glm",
        "minimax",
        "moonshot",
        "qwen",
        "ollama",
        "llamacpp",
        "litellm",
    ] {
        let hint = credential_setup_hint(provider);
        assert!(
            !hint.contains("export") && !hint.contains("_API_KEY"),
            "{provider}: {hint}"
        );
        assert!(hint.contains("`api_key` in config.toml"), "{provider}: {hint}");
        assert!(
            hint.contains(&format!("prx auth paste-token --provider {provider}")),
            "{provider}: {hint}"
        );
    }
    let hint = credential_setup_hint("gemini");
    assert!(hint.contains("GEMINI_API_KEY"), "{hint}");
    assert!(hint.contains("`api_key` in config.toml"), "{hint}");

    let codex_hint = credential_setup_hint("openai-codex");
    assert!(
        codex_hint.contains("prx auth login --provider openai-codex"),
        "{codex_hint}"
    );
    assert!(
        !codex_hint.contains("auth.json") && !codex_hint.contains("api_key"),
        "{codex_hint}"
    );

    // No production text of the wizard suggests exporting a variable the
    // daemon does not read (the needles are split so this test does not
    // match itself).
    let sources = [
        include_str!("../../wizard.rs"),
        include_str!("../quick.rs"),
        include_str!("../../../providers/model_discovery.rs"),
        include_str!("../workspace.rs"),
        include_str!("../provider.rs"),
        include_str!("../preferences.rs"),
        include_str!("../channels.rs"),
        include_str!("../tunnel.rs"),
        include_str!("../stage.rs"),
        include_str!("../summary.rs"),
        include_str!("../persistence.rs"),
    ];
    assert!(sources.len() > 1);
    assert!(sources.iter().all(|source| !source.trim().is_empty()));
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/initialization/wizard");
    for entry in std::fs::read_dir(directory).expect("read wizard sources") {
        let path = entry.expect("wizard source entry").path();
        if path.is_file() && path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
            let source = std::fs::read_to_string(&path).expect("read wizard source");
            assert!(
                sources.contains(&source.as_str()),
                "unscanned production wizard source: {}",
                path.display()
            );
        }
    }
    let production = sources
        .iter()
        .map(|source| source.split("#[cfg(test)]\nmod tests").next().unwrap_or(source))
        .collect::<Vec<_>>()
        .join("\n");
    for needle in [
        concat!("export ", "OPENROUTER_API_KEY"),
        concat!("export ", "ANTHROPIC_API_KEY"),
        concat!("\"export {", "env_var}"),
        concat!("via env var ", "or config file"),
        concat!("ANTHROPIC_API_KEY environment ", "variable detected"),
        concat!("ANTHROPIC_OAUTH_TOKEN environment ", "variable detected"),
        concat!("style(\"OLLAMA", "_API_KEY\")"),
        concat!("style(\"LLAMACPP", "_API_KEY\")"),
    ] {
        assert!(!production.contains(needle), "the wizard still prints `{needle}`");
    }
}

// ── provider_credential_env_var ────────────────────────────────────────

#[test]
fn provider_credential_env_var_known_providers() {
    assert_eq!(provider_credential_env_var("openrouter"), Some("OPENROUTER_API_KEY"));
    assert_eq!(provider_credential_env_var("anthropic"), Some("ANTHROPIC_API_KEY"));
    assert_eq!(provider_credential_env_var("openai"), Some("OPENAI_API_KEY"));
    assert_eq!(provider_credential_env_var("ollama"), Some("OLLAMA_API_KEY"));
    assert_eq!(provider_credential_env_var("llamacpp"), Some("LLAMACPP_API_KEY"));
    assert_eq!(provider_credential_env_var("llama.cpp"), Some("LLAMACPP_API_KEY"));
    assert_eq!(provider_credential_env_var("xai"), Some("XAI_API_KEY"));
    assert_eq!(provider_credential_env_var("grok"), Some("XAI_API_KEY")); // alias
    assert_eq!(provider_credential_env_var("together"), Some("TOGETHER_API_KEY")); // alias
    assert_eq!(provider_credential_env_var("together-ai"), Some("TOGETHER_API_KEY"));
    assert_eq!(provider_credential_env_var("google"), Some("GEMINI_API_KEY")); // alias
    assert_eq!(provider_credential_env_var("google-gemini"), Some("GEMINI_API_KEY")); // alias
    assert_eq!(provider_credential_env_var("gemini"), Some("GEMINI_API_KEY"));
    assert_eq!(provider_credential_env_var("qwen"), Some("DASHSCOPE_API_KEY"));
    assert_eq!(provider_credential_env_var("qwen-intl"), Some("DASHSCOPE_API_KEY"));
    assert_eq!(provider_credential_env_var("dashscope-us"), Some("DASHSCOPE_API_KEY"));
    assert_eq!(provider_credential_env_var("qwen-code"), None);
    assert_eq!(provider_credential_env_var("qwen-oauth"), None);
    assert_eq!(provider_credential_env_var("glm-cn"), Some("GLM_API_KEY"));
    assert_eq!(provider_credential_env_var("minimax-cn"), Some("MINIMAX_API_KEY"));
    assert_eq!(provider_credential_env_var("kimi-code"), Some("KIMI_CODE_API_KEY"));
    assert_eq!(provider_credential_env_var("kimi_coding"), Some("KIMI_CODE_API_KEY"));
    assert_eq!(
        provider_credential_env_var("kimi_for_coding"),
        Some("KIMI_CODE_API_KEY")
    );
    assert_eq!(provider_credential_env_var("minimax-oauth"), Some("MINIMAX_API_KEY"));
    assert_eq!(provider_credential_env_var("minimax-oauth-cn"), Some("MINIMAX_API_KEY"));
    assert_eq!(provider_credential_env_var("moonshot-intl"), Some("MOONSHOT_API_KEY"));
    assert_eq!(provider_credential_env_var("zai-cn"), Some("ZAI_API_KEY"));
    assert_eq!(provider_credential_env_var("nvidia"), Some("NVIDIA_API_KEY"));
    assert_eq!(provider_credential_env_var("nvidia-nim"), Some("NVIDIA_API_KEY")); // alias
    assert_eq!(provider_credential_env_var("build.nvidia.com"), Some("NVIDIA_API_KEY")); // alias
    assert_eq!(provider_credential_env_var("astrai"), Some("ASTRAI_API_KEY"));
}

#[test]
fn provider_supports_keyless_local_usage_for_local_providers() {
    for local in [
        "ollama",
        "llamacpp",
        "llama.cpp",
        "lmstudio",
        "lm-studio",
        "vllm",
        "v-llm",
        "sglang",
        "docker-model-runner",
        "dmr",
        "docker",
        "foundry-local",
        "foundry",
        "lemonade",
        "lemonade-server",
        "exo",
        "omlx",
        "vllm-mlx",
        "vllm-metal",
        "mlx-lm",
        "mlx",
        "tensvode",
        "tv",
    ] {
        assert!(
            provider_supports_keyless_local_usage(local),
            "expected '{local}' to support keyless local usage"
        );
    }
    assert!(!provider_supports_keyless_local_usage("openai"));
}

#[test]
fn local_runtime_options_for_os_filters_and_orders_per_platform() {
    use super::super::provider::{local_runtime_options_for_os, local_runtime_setup_meta};

    let macos = local_runtime_options_for_os("macos");
    let macos_ids: Vec<&str> = macos.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        macos_ids,
        vec![
            "ollama",
            "omlx",
            "vllm-mlx",
            "mlx-lm",
            "tensvode",
            "lmstudio",
            "llamacpp",
            "docker-model-runner",
            "exo",
            "foundry-local",
            "lemonade",
            "vllm",
            "sglang",
        ],
        "macOS Tier 5 order should surface Apple Silicon MLX runtimes first after Ollama"
    );
    assert!(macos.contains(&("vllm", "init.provider.opt.vllm_macos")));
    assert!(macos.contains(&("sglang", "init.provider.opt.sglang_macos")));

    let linux = local_runtime_options_for_os("linux");
    let linux_ids: Vec<&str> = linux.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        linux_ids,
        vec![
            "ollama",
            "vllm",
            "sglang",
            "llamacpp",
            "tensvode",
            "lmstudio",
            "docker-model-runner",
            "lemonade",
            "foundry-local",
            "exo",
        ],
        "Linux Tier 5 should expose native server engines and hide macOS-only MLX runtimes"
    );
    for macos_only in ["omlx", "vllm-mlx", "mlx-lm"] {
        assert!(!linux_ids.contains(&macos_only), "Linux must hide {macos_only}");
    }
    assert!(linux.contains(&("vllm", "init.provider.opt.vllm")));
    assert!(linux.contains(&("sglang", "init.provider.opt.sglang")));

    let windows = local_runtime_options_for_os("windows");
    let windows_ids: Vec<&str> = windows.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        windows_ids,
        vec![
            "ollama",
            "lmstudio",
            "llamacpp",
            "tensvode",
            "foundry-local",
            "lemonade",
            "docker-model-runner",
            "exo",
            "vllm",
            "sglang",
        ],
        "Windows Tier 5 should expose Windows-native runtimes and WSL2/Docker vLLM/SGLang"
    );
    for macos_only in ["omlx", "vllm-mlx", "mlx-lm"] {
        assert!(!windows_ids.contains(&macos_only), "Windows must hide {macos_only}");
    }
    assert!(windows.contains(&("vllm", "init.provider.opt.vllm_windows")));
    assert!(windows.contains(&("sglang", "init.provider.opt.sglang_windows")));

    let fallback = local_runtime_options_for_os("freebsd");
    let fallback_ids: Vec<&str> = fallback.iter().map(|(id, _)| *id).collect();
    for macos_only in ["omlx", "vllm-mlx", "mlx-lm"] {
        assert!(
            !fallback_ids.contains(&macos_only),
            "Fallback OS must hide {macos_only}"
        );
    }
    assert!(fallback_ids.contains(&"ollama"));
    assert!(fallback_ids.contains(&"llamacpp"));
    assert!(fallback_ids.contains(&"tensvode"));

    // Every runtime listed for any OS must construct without a key, support live
    // unauthenticated model discovery, accept HF repo model IDs, and honour a
    // custom api_url override.
    for (id, label_key) in macos.iter().chain(linux.iter()).chain(windows.iter()) {
        assert!(
            !crate::i18n::tr(label_key).trim().is_empty(),
            "missing i18n label for {label_key}"
        );
        assert!(
            crate::providers::create_provider(id, None).is_ok(),
            "local runtime '{id}' must construct without an API key"
        );
        assert!(
            supports_live_model_fetch(id),
            "local runtime '{id}' must support live model discovery"
        );
        assert!(
            allows_unauthenticated_model_fetch(id),
            "local runtime '{id}' must allow unauthenticated model discovery"
        );
        assert!(
            crate::providers::honoured_base_url(id, Some("http://127.0.0.1:19999/v1")).is_some(),
            "local runtime '{id}' must honour custom api_url"
        );
        if *id != "ollama" {
            assert_eq!(
                resolve_live_models_endpoint(id, Some("http://127.0.0.1:19999/v1")).as_deref(),
                Some("http://127.0.0.1:19999/v1/models"),
                "local runtime '{id}' must resolve live /models from custom api_url"
            );
            assert!(
                crate::providers::validate_provider_model(id, "mlx-community/Qwen3-8B-4bit").is_ok(),
                "local runtime '{id}' must accept Hugging Face org/model IDs"
            );
            if *id != "llamacpp" {
                assert!(
                    local_runtime_setup_meta(id).is_some(),
                    "local runtime '{id}' must have Tier 5 endpoint setup metadata"
                );
            }
        }
    }
}

#[test]
fn provider_env_var_unknown_has_no_variable() {
    assert_eq!(provider_credential_env_var("some-new-provider"), None);
}

#[test]
fn onboarding_summaries_name_the_provider_without_url_userinfo() {
    let config = Config {
        default_provider: Some(USERINFO_LABEL.to_string()),
        ..Config::default()
    };
    for line in [
        setup_provider_line(USERINFO_LABEL),
        selected_provider_line(USERINFO_LABEL, "fixture-model"),
        quick_summary_provider_line(&config),
    ] {
        assert!(line.contains("custom:http://[redacted]@127.0.0.1:1/v1"), "{line}");
        assert!(!line.contains("SECRET-fixture-pw"), "{line}");
    }
}

/// RED before PMMDtail-j (D-084 E-3): the onboarding model-discovery
/// profile read loaded through the migrating load, rewriting
/// auth-profiles.json.
#[test]
fn the_onboarding_profile_read_never_rewrites_the_profiles_file() {
    let tmp = TempDir::new().expect("test: temp dir");
    let path = crate::auth::profiles::write_legacy_token_profile(tmp.path(), "moonshot", "sentinel-moonshot");
    let before = std::fs::read_to_string(&path).expect("test: read");
    let mut config = Config::default();
    config.config_path = tmp.path().join("config.toml");
    config.secrets.encrypt = true;

    let key = model_discovery_api_key(&config, "moonshot");

    assert_eq!(key, "sentinel-moonshot");
    assert_eq!(
        std::fs::read_to_string(&path).expect("test: read"),
        before,
        "the file was rewritten"
    );
}
