//! Integration tests for provider catalog selection, alias mapping, custom endpoints, and factory wiring.

use anyhow::ensure;
use openprx::config::Config;
use openprx::providers::compatible::{AuthStyle, OpenAiCompatibleProvider};
use openprx::providers::{self, create_provider_for};

const PROBE_MODEL_ID: &str = "prx-resolution-probe-v1";
const CLOUD_CATALOG_NAMES: &str = "openai anthropic deepseek mistral groq xai together fireworks perplexity";

fn instantiate_catalog_provider(
    provider_id: &str,
    credential: Option<&str>,
    endpoint_override: Option<&str>,
) -> anyhow::Result<()> {
    let sandbox = tempfile::TempDir::new()?;
    let cfg = Config {
        workspace_dir: sandbox.path().to_path_buf(),
        config_path: sandbox.path().join("config.toml"),
        default_provider: Some(provider_id.to_owned()),
        default_model: Some(PROBE_MODEL_ID.to_owned()),
        api_key: credential.map(str::to_owned),
        api_url: endpoint_override.map(str::to_owned),
        ..Config::default()
    };

    let catalog = providers::selection::catalog_for(&cfg);
    let selection = providers::selection::check_with(
        &cfg,
        &catalog,
        provider_id,
        PROBE_MODEL_ID,
        providers::selection::credential_for(&cfg, provider_id),
        &providers::catalog::Requirement::chat(),
        providers::catalog::UnknownPolicy::Invocation,
    )?;

    let runtime_opts = providers::provider_runtime_options_from_config(&cfg);
    let _instance = create_provider_for(&selection, &catalog, &cfg.reliability, &cfg.cost, &runtime_opts)?;
    Ok(())
}

#[core::prelude::v1::test]
fn builtin_cloud_providers_instantiate_with_credential() -> anyhow::Result<()> {
    for backend in CLOUD_CATALOG_NAMES.split_ascii_whitespace() {
        instantiate_catalog_provider(backend, Some("prx-synthetic-token"), None)
            .map_err(|err| anyhow::anyhow!("expected built-in provider '{backend}' to instantiate cleanly: {err}"))?;
    }
    Ok(())
}

#[core::prelude::v1::test]
fn local_ollama_provider_instantiates_without_api_key_and_accepts_lan_override() -> anyhow::Result<()> {
    instantiate_catalog_provider("ollama", None, None)
        .map_err(|err| anyhow::anyhow!("ollama default endpoint must not require an API key: {err}"))?;
    instantiate_catalog_provider("ollama", None, Some("http://10.0.0.42:11434"))
        .map_err(|err| anyhow::anyhow!("ollama LAN api_url override must resolve cleanly: {err}"))?;
    Ok(())
}

#[core::prelude::v1::test]
fn provider_aliases_route_to_canonical_factories() -> anyhow::Result<()> {
    for alias in ["grok", "kimi", "zhipu"] {
        instantiate_catalog_provider(alias, Some("prx-synthetic-token"), None)
            .map_err(|err| anyhow::anyhow!("provider alias '{alias}' should resolve through factory: {err}"))?;
    }
    Ok(())
}

#[core::prelude::v1::test]
fn explicit_api_url_override_is_accepted_for_cloud_provider() -> anyhow::Result<()> {
    instantiate_catalog_provider(
        "openai",
        Some("prx-synthetic-token"),
        Some("https://gateway.example.com/v1"),
    )
    .map_err(|err| anyhow::anyhow!("openai with custom gateway api_url must resolve: {err}"))
}

#[core::prelude::v1::test]
fn custom_prefix_endpoints_enforce_http_or_https_scheme() -> anyhow::Result<()> {
    for valid_spec in [
        "custom:http://127.0.0.1:8088",
        "custom:https://inference.example.com/v1",
    ] {
        instantiate_catalog_provider(valid_spec, Some("prx-synthetic-token"), None)
            .map_err(|err| anyhow::anyhow!("valid custom endpoint '{valid_spec}' must resolve: {err}"))?;
    }

    let bad_scheme = instantiate_catalog_provider("custom:ftp://files.example.com", None, None);
    let Err(scheme_err) = bad_scheme else {
        anyhow::bail!("custom provider with ftp:// scheme must fail validation");
    };
    let rendered = scheme_err.to_string();
    ensure!(
        rendered.contains("http://") || rendered.contains("https://"),
        "scheme rejection error should cite http(s) requirement, got: {rendered}"
    );

    ensure!(
        instantiate_catalog_provider("custom:", None, None).is_err(),
        "empty custom: specifier must be rejected"
    );
    ensure!(
        instantiate_catalog_provider("unregistered_backend_999", None, None).is_err(),
        "unregistered provider identifier must be rejected"
    );
    Ok(())
}

#[core::prelude::v1::test]
fn openai_compatible_adapter_supports_all_auth_modes_and_url_normalization() {
    let bearer_mode = AuthStyle::Bearer;
    let xapi_mode = AuthStyle::XApiKey;
    let hdr_mode = AuthStyle::Custom(String::from("X-PRX-Auth"));

    let _p1 = OpenAiCompatibleProvider::new(
        "CompatA",
        "https://api.example.com/v1/",
        Some("c1"),
        bearer_mode.clone(),
    );
    let _p2 = OpenAiCompatibleProvider::new("CompatB", "https://api.example.com", Some("c2"), xapi_mode);
    let _p3 = OpenAiCompatibleProvider::new("CompatC", "https://api.example.com/v1", Some("c3"), hdr_mode);
    let _p4 = OpenAiCompatibleProvider::new("CompatD", "http://127.0.0.1:8000", None, bearer_mode);
}
