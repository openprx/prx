//! Model inference backend registry, credential-scoped factory entrypoints, and failover assembly.
//! Concrete model adapters implement [`Provider`] (defined in [`traits`]) and are instantiated
//! through [`create_provider_for`] / [`create_routed_provider_for`] (or [`create_provider_with_options`]
//! for unrouted construction), wrapped by [`reliable::ReliableProvider`] and [`router::RouterProvider`].

pub mod anthropic;
pub mod app_identity;
pub(crate) mod attempt_accounting;
pub mod bedrock;
pub(crate) mod cache_breakpoints;
pub mod catalog;
pub mod circuit_breaker;
pub mod compatible;
pub mod configured_providers;
pub mod connection_test;
pub mod context_window;
pub mod copilot;
pub(crate) mod credential_readiness;
pub mod credentials;
pub mod gemini;
pub(crate) mod generation;
mod identity;
pub(crate) mod liveness;
pub mod loopback;
pub mod model_discovery;
pub mod model_pin;
pub(crate) mod model_settings;
pub mod ollama;
pub mod openai;
pub mod openai_codex;
pub mod openrouter;
pub(crate) mod parameter_capture;
pub(crate) mod parameter_wire;
pub mod rate_limit;
pub mod reliable;
pub(crate) mod retry_notice;
pub mod router;
pub mod selection;
pub mod tensvode;
pub mod traits;
pub mod utf8_stream;
pub mod xai;

mod aliases;
mod credential_resolution;
mod errors;
mod info;
mod oauth;
mod redaction;
mod runtime_options;

#[cfg(test)]
pub(crate) mod credential_probe;
#[cfg(test)]
pub(crate) mod entrypoint_consistency_tests;
#[cfg(test)]
pub(crate) mod label_redaction_tests;
#[cfg(test)]
mod tensvode_phase1_tests;
#[cfg(test)]
pub(crate) mod test_fixture;
#[cfg(test)]
mod tool_dialect_config_tests;
#[cfg(test)]
pub(crate) mod tool_schema_refusal_tests;

pub use self::traits::{
    ChatMessage, ChatRequest, ChatResponse, ConversationMessage, Provider, ProviderCapabilities,
    ProviderCapabilityError, ToolCall, ToolResultMessage, current_prompt_cache_key, with_prompt_cache_key,
};
pub use attempt_accounting::AccountingTargets;

pub(crate) use identity::canonical_auth_profile_provider;
use identity::split_byo_provider;
pub(crate) use identity::{
    ByoDialect, ProviderConnection, ProviderIdentity, byo_dialect_of, canonical_provider_key, classify_provider,
    configured_connection_for, credential_for_provider_identity,
};
pub use identity::{ProviderId, ProviderNamespace, default_provider_for_unset};

pub(crate) use aliases::*;
pub(crate) use credential_resolution::*;
pub use errors::*;
pub use info::*;
pub(crate) use oauth::*;
pub use redaction::*;
pub use runtime_options::*;

use crate::auth::discovery::is_claude_code_oauth_setup_token;
use crate::auth::{profiles::AuthProfilesStore, select_profile_id};
use compatible::{AuthStyle, OpenAiCompatibleProvider};
use reliable::ReliableProvider;
use serde::Deserialize;
use std::path::PathBuf;

type BoxedProvider = Box<dyn Provider>;
type ProviderOut = anyhow::Result<BoxedProvider>;
type OptStr<'a> = Option<&'a str>;
type OptsRef<'a> = &'a ProviderRuntimeOptions;

const MAX_API_ERROR_CHARS: core::primitive::usize = 200;

/// How many characters of a refused, model-supplied provider string the
/// refusal warning prints.
const REFUSED_PROVIDER_LOG_CHARS: usize = 200;

/// The provider identities the operator configured.
///
/// A model may name a provider per call (`delegate`, `sessions_spawn`), and it
/// may name only one of these: the default provider, the fallback providers,
/// the `model_routes` providers and the named agents' providers. A
/// model-supplied `custom:<url>` that is none of them is refused before any
/// provider is built, so a prompt cannot direct a request, or a credential, to
/// a host the operator never chose. Membership is by provider identity
/// (`canonical_provider_key`), so every spelling of a configured provider is
/// that provider.
#[derive(Debug, Clone, Default)]
pub struct ConfiguredProviders {
    names: Vec<String>,
}

impl ConfiguredProviders {
    /// Every provider the operator configured in `config`.
    #[must_use]
    pub fn from_config(config: &crate::config::Config) -> Self {
        let default_provider = config
            .default_provider
            .as_deref()
            .unwrap_or_else(default_provider_for_unset);
        Self::default()
            .with_providers(std::iter::once(default_provider))
            .with_providers(config.reliability.fallback_providers.iter().map(String::as_str))
            .with_providers(config.model_routes.iter().map(|route| route.provider.as_str()))
            .with_providers(config.agents.values().map(|agent| agent.provider.as_str()))
    }

    /// Add more configured providers; blank names are ignored.
    #[must_use]
    pub fn with_providers<'a>(mut self, names: impl IntoIterator<Item = &'a str>) -> Self {
        for name in names {
            let trimmed = name.trim();
            if !trimmed.is_empty() && !self.permits(trimmed) {
                self.names.push(trimmed.to_string());
            }
        }
        self
    }

    /// The union of two configured sets.
    #[must_use]
    pub fn union(self, other: &Self) -> Self {
        self.with_providers(other.names.iter().map(String::as_str))
    }

    /// Whether `name` is one of the configured provider identities.
    #[must_use]
    pub fn permits(&self, name: &str) -> bool {
        let key = canonical_provider_key(name);
        self.names
            .iter()
            .any(|configured| canonical_provider_key(configured) == key)
    }

    /// Refuse a per-call provider the operator did not configure.
    ///
    /// The message is returned to the model, so it names provider identities
    /// only: catalog names, and a count of the operator's own endpoints. No
    /// URL, host or port of a configured endpoint, or of the refused one,
    /// reaches the model. The full configured list (userinfo redacted) is
    /// logged for the operator.
    pub fn ensure_permits(&self, requested: &str) -> anyhow::Result<()> {
        use std::fmt::Write as _;
        if self.permits(requested) {
            return Ok(());
        }
        let mut catalog: Vec<&str> = Vec::new();
        let mut endpoints = 0usize;
        for name in &self.names {
            match classify_provider(name) {
                ProviderIdentity::Catalog(canonical) => {
                    if !catalog.contains(&canonical) {
                        catalog.push(canonical);
                    }
                }
                _ => endpoints += 1,
            }
        }
        catalog.sort_unstable();
        let redacted: Vec<String> = self
            .names
            .iter()
            .map(|name| redact_endpoint_userinfo(name).into_owned())
            .collect();
        // The requested string is model-controlled: `Debug` escapes a newline
        // that would otherwise start a forged log line, and the length is
        // bounded (SP-INT2 a35). Redacted first, so a cut never exposes
        // userinfo.
        tracing::warn!(
            requested = ?crate::util::truncate_with_ellipsis(
                &redact_endpoint_userinfo(requested.trim()),
                REFUSED_PROVIDER_LOG_CHARS
            ),
            configured = ?redacted,
            "refused a per-call provider the operator did not configure"
        );
        let mut allowed = catalog.join(", ");
        if endpoints > 0 {
            if !allowed.is_empty() {
                allowed.push_str(", ");
            }
            let _ = write!(allowed, "{endpoints} operator-configured endpoint(s)");
        }
        if allowed.is_empty() {
            allowed.push_str("(none)");
        }
        anyhow::bail!(
            "{} is not configured by the operator; a per-call provider must be one of: {allowed}. \
             Only the operator can make another provider selectable",
            refusal_label(requested)
        )
    }
}

/// How a refused provider is named to the model: its catalog identity, or
/// only the kind of provider it is. A URL, host or port never appears.
fn refusal_label(requested: &str) -> String {
    match classify_provider(requested) {
        ProviderIdentity::Catalog(canonical) => format!("provider '{canonical}'"),
        ProviderIdentity::ByoEndpoint { dialect, .. } => format!("the requested {} endpoint", dialect.prefix()),
        #[cfg(feature = "wasm-plugins")]
        ProviderIdentity::WasmPlugin => "the requested WASM provider".to_string(),
        // A plain name is echoed so the model can see what it asked for; any
        // string that could carry an address (`:`, `/`, `.`, `@`) is not.
        ProviderIdentity::Unknown => {
            let trimmed = requested.trim();
            if !trimmed.is_empty()
                && trimmed.len() <= 64
                && trimmed
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
            {
                format!("provider '{trimmed}'")
            } else {
                "the requested provider".to_string()
            }
        }
    }
}

fn parse_custom_provider_url(raw_input: &str, dialect_label: &str, syntax_hint: &str) -> anyhow::Result<String> {
    let trimmed_url = raw_input.trim();
    if trimmed_url.is_empty() {
        return Err(anyhow::anyhow!("{dialect_label} requires a URL. Format: {syntax_hint}"));
    }

    let url = reqwest::Url::parse(trimmed_url)
        .map_err(|_| anyhow::anyhow!("{dialect_label} requires a valid URL. Format: {syntax_hint}"))?;

    if matches!(url.scheme(), "http" | "https") {
        Ok(trimmed_url.to_owned())
    } else {
        Err(anyhow::anyhow!(
            "{dialect_label} requires an http:// or https:// URL. Format: {syntax_hint}"
        ))
    }
}

/// Why the root `api_url` cannot replace a built-in provider's endpoint.
/// The messages never quote the URL: it may carry a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EndpointOverrideError {
    #[error("`api_url` is not a valid URL with a host")]
    Invalid,
    #[error("`api_url` must be https, or http only for loopback and host.containers.internal")]
    Scheme,
    #[error("`api_url` must not carry userinfo, a query or a fragment")]
    Decorated,
}

/// Kimi Code's own endpoint, used when the root `api_url` is unset.
pub(crate) const KIMI_CODE_BASE_URL: &str = "https://api.kimi.com/coding/v1";

/// The base URL every Kimi Code request addresses: chat, model listing and
/// the live connection test all resolve it here, so a configured `api_url`
/// applies to each of them and a refused one stops each of them.
pub(crate) fn kimi_code_base_url(api_url: Option<&str>) -> Result<&str, EndpointOverrideError> {
    builtin_endpoint(api_url, KIMI_CODE_BASE_URL)
}

/// The base URL of a built-in provider with a fixed endpoint: `default` when
/// the root `api_url` is unset or blank, otherwise the validated override.
/// The provider name, and with it the catalog entry and billing, is unchanged.
fn builtin_endpoint<'a>(api_url: Option<&'a str>, default: &'a str) -> Result<&'a str, EndpointOverrideError> {
    let Some(raw) = api_url.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(default);
    };
    let url = reqwest::Url::parse(raw).map_err(|_| EndpointOverrideError::Invalid)?;
    let host = url
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or(EndpointOverrideError::Invalid)?;
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err(EndpointOverrideError::Decorated);
    }
    let local = host == "localhost"
        || host == "host.containers.internal"
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    match url.scheme() {
        "https" => Ok(raw),
        "http" if local => Ok(raw),
        _ => Err(EndpointOverrideError::Scheme),
    }
}

/// Construct a provider adapter using default runtime options and no custom base URL.
#[cfg(all(test, not(doctest)))]
pub fn create_provider(provider_key: &str, inline_key: Option<&str>) -> anyhow::Result<BoxedProvider> {
    let defaults = ProviderRuntimeOptions::default();
    create_provider_with_options(provider_key, inline_key, &defaults)
}

/// Construct a provider adapter honoring explicit [`ProviderRuntimeOptions`].
pub fn create_provider_with_options(k: &str, s: OptStr<'_>, o: OptsRef<'_>) -> ProviderOut {
    #[cfg(feature = "wasm-plugins")]
    if k.starts_with("wasm:") {
        return crate::plugins::runtime::resolve_process_provider(k)
            .ok_or_else(|| anyhow::anyhow!("WASM provider '{k}' is not loaded in this process"));
    }
    if matches!(k, "openai-codex" | "openai_codex" | "codex") {
        return Ok(Box::new(openai_codex::OpenAiCodexProvider::new(o)));
    }
    create_provider_with_url_and_options(k, s.into(), None, o)
}

/// Construct a provider adapter with an explicit `api_url` override under default runtime options.
#[cfg(all(test, not(doctest)))]
pub fn create_provider_with_url(k: &str, s: OptStr<'_>, url: OptStr<'_>) -> ProviderOut {
    #[cfg(feature = "wasm-plugins")]
    if k.starts_with("wasm:") {
        return crate::plugins::runtime::resolve_process_provider(k)
            .ok_or_else(|| anyhow::anyhow!("WASM provider '{k}' is not loaded in this process"));
    }
    let defaults = ProviderRuntimeOptions::default();
    create_provider_with_url_and_options(k, s.into(), url, &defaults)
}

type CredInput<'a> = ProviderCredentialInput<'a>;
type FactoryOut = anyhow::Result<BoxedProvider>;

/// Internal low-level factory wiring canonical provider keys and BYO URLs to concrete adapters.
#[allow(clippy::too_many_lines, reason = "central provider factory dispatch table")]
fn create_provider_with_url_and_options(k: &str, c: CredInput<'_>, u: OptStr<'_>, o: OptsRef<'_>) -> FactoryOut {
    let name = k;
    let provider_key = k;
    let runtime_opts = o;
    let endpoint_override = u;
    #[cfg(feature = "wasm-plugins")]
    if name.starts_with("wasm:") {
        return crate::plugins::runtime::resolve_process_provider(name)
            .ok_or_else(|| anyhow::anyhow!("WASM provider '{name}' is not loaded in this process"));
    }
    let resolved = match c {
        ProviderCredentialInput::Legacy(raw_key) => resolve_provider_credentials(name, raw_key, runtime_opts),
        ProviderCredentialInput::Resolved(owned) => owned.resolve_credentials(name, endpoint_override, runtime_opts)?,
    };
    // Detach string ownership from credential resolution carrier before passing downstream.
    let detached_secret = resolved
        .credential
        .clone()
        .map(|secret| String::from_utf8(secret.into_bytes()).unwrap_or_default());
    let token_ref = detached_secret.as_deref();

    #[cfg(test)]
    if let Some(provider) = test_fixture::build(name) {
        return Ok(provider);
    }

    // Bring-your-own endpoint prefixes (`custom:<url>` and `anthropic-custom:<url>`).
    if let Some((dialect, raw_url)) = split_byo_provider(name) {
        let verified_url = parse_custom_provider_url(raw_url, dialect.label(), dialect.format_hint())?;
        return match dialect {
            ByoDialect::OpenAiCompatible => Ok(Box::new(
                OpenAiCompatibleProvider::new_optional_credential(
                    "Custom",
                    &verified_url,
                    token_ref,
                    AuthStyle::Bearer,
                )
                .with_static_headers(app_identity::app_identity_headers(runtime_opts.app_identification))
                .with_static_headers(runtime_opts.endpoint_headers.for_endpoint(name))
                .with_declared_tool_dialects(name, runtime_opts),
            )),
            ByoDialect::AnthropicCompatible => Ok(Box::new(
                anthropic::AnthropicProvider::with_base_url(token_ref, Some(&verified_url))
                    .with_parameter_provider(name),
            )),
        };
    }

    match provider_key {
        #[cfg(any(test, feature = "test-mock"))]
        "mock" => Ok(Box::new(router::MockEnvProvider::from_env())),

        // Dedicated native provider implementations.
        "openrouter" => Ok(Box::new(
            openrouter::OpenRouterProvider::new(token_ref).with_app_identification(runtime_opts.app_identification),
        )),
        "anthropic" => {
            if resolved.claude_refresh_token.is_some()
                || resolved.claude_expires_at.is_some()
                || token_ref.is_some_and(is_claude_code_oauth_setup_token)
            {
                anyhow::bail!("{}", crate::auth::terms::ANTHROPIC_SUBSCRIPTION_REMOVED);
            }
            Ok(Box::new(anthropic::AnthropicProvider::new(token_ref)))
        }
        alias if is_claude_code_alias(alias) => {
            if resolved.claude_refresh_token.is_some()
                || resolved.claude_expires_at.is_some()
                || token_ref.is_some_and(is_claude_code_oauth_setup_token)
            {
                anyhow::bail!("{}", crate::auth::terms::ANTHROPIC_SUBSCRIPTION_REMOVED);
            }
            Ok(Box::new(anthropic::AnthropicProvider::new(token_ref)))
        }
        "openai" => Ok(Box::new(
            openai::OpenAiProvider::with_base_url(endpoint_override, token_ref).with_parameter_provider(name),
        )),
        "ollama" => {
            let adapter = ollama::OllamaProvider::new_with_runtime_options(
                endpoint_override,
                token_ref,
                runtime_opts.reasoning_enabled,
                runtime_opts.ollama_num_ctx,
                runtime_opts.ollama_model_num_ctx.clone(),
            );
            Ok(Box::new(adapter))
        }
        "gemini" | "google" | "google-gemini" => Ok(Box::new(gemini::GeminiProvider::new(token_ref))),

        // Catalog OpenAI-compatible cloud gateways and model vendors.
        "venice" => Ok(Box::new(
            OpenAiCompatibleProvider::new("Venice", "https://api.venice.ai", token_ref, AuthStyle::Bearer)
                .with_parameter_provider(name),
        )),
        "vercel" | "vercel-ai" => Ok(Box::new(
            OpenAiCompatibleProvider::new(
                "Vercel AI Gateway",
                "https://api.vercel.ai",
                token_ref,
                AuthStyle::Bearer,
            )
            .with_parameter_provider(name),
        )),
        "cloudflare" | "cloudflare-ai" => {
            let cf_url = "https://gateway.ai.cloudflare.com/v1";
            Ok(Box::new(
                OpenAiCompatibleProvider::new("Cloudflare AI Gateway", cf_url, token_ref, AuthStyle::Bearer)
                    .with_parameter_provider(name),
            ))
        }
        alias if moonshot_base_url(alias).is_some() => {
            let url = moonshot_base_url(alias).ok_or_else(|| anyhow::anyhow!("moonshot URL resolved to None"))?;
            Ok(Box::new(
                OpenAiCompatibleProvider::new("Moonshot", url, token_ref, AuthStyle::Bearer)
                    .with_parameter_provider(name),
            ))
        }
        "kimi-code" | "kimi_coding" | "kimi_for_coding" => {
            let kimi_url = kimi_code_base_url(endpoint_override)?;
            let adapter = OpenAiCompatibleProvider::new_with_user_agent(
                "Kimi Code",
                kimi_url,
                token_ref,
                AuthStyle::Bearer,
                crate::PRX_USER_AGENT,
            )
            .with_declared_tool_dialects(name, runtime_opts);
            Ok(Box::new(adapter))
        }
        "synthetic" => Ok(Box::new(
            OpenAiCompatibleProvider::new("Synthetic", "https://api.synthetic.com", token_ref, AuthStyle::Bearer)
                .with_parameter_provider(name),
        )),
        "opencode" | "opencode-zen" => Ok(Box::new(
            OpenAiCompatibleProvider::new(
                "OpenCode Zen",
                "https://opencode.ai/zen/v1",
                token_ref,
                AuthStyle::Bearer,
            )
            .with_parameter_provider(name),
        )),
        alias if zai_base_url(alias).is_some() => {
            let url = zai_base_url(alias).ok_or_else(|| anyhow::anyhow!("Z.AI URL resolved to None"))?;
            tracing::warn!("{}", crate::auth::terms::GLM_CODING_PLAN_WARNING);
            Ok(Box::new(
                OpenAiCompatibleProvider::new("Z.AI", url, token_ref, AuthStyle::Bearer).with_parameter_provider(name),
            ))
        }
        alias if glm_base_url(alias).is_some() => {
            let url = glm_base_url(alias).ok_or_else(|| anyhow::anyhow!("GLM URL resolved to None"))?;
            Ok(Box::new(
                OpenAiCompatibleProvider::new_no_responses_fallback("GLM", url, token_ref, AuthStyle::Bearer)
                    .with_parameter_provider(name),
            ))
        }
        alias if minimax_base_url(alias).is_some() => {
            let url = minimax_base_url(alias).ok_or_else(|| anyhow::anyhow!("MiniMax URL resolved to None"))?;
            Ok(Box::new(
                OpenAiCompatibleProvider::new_merge_system_into_user("MiniMax", url, token_ref, AuthStyle::Bearer)
                    .with_parameter_provider(name),
            ))
        }
        "bedrock" | "aws-bedrock" => {
            let aws_adapter = bedrock::BedrockProvider::new();
            Ok(Box::new(aws_adapter))
        }
        alias if is_qwen_oauth_alias(alias) => {
            let _ = resolved.qwen_base_url.as_deref();
            anyhow::bail!("{}", crate::auth::terms::QWEN_OAUTH_REMOVED);
        }
        alias if is_qianfan_alias(alias) => Ok(Box::new(
            OpenAiCompatibleProvider::new("Qianfan", "https://aip.baidubce.com", token_ref, AuthStyle::Bearer)
                .with_parameter_provider(name),
        )),
        alias if qwen_coding_base_url(alias).is_some() => {
            let url = qwen_coding_base_url(alias).ok_or_else(|| anyhow::anyhow!("Qwen Coding URL resolved to None"))?;
            tracing::warn!("{}", crate::auth::terms::BAILIAN_CODING_PLAN_WARNING);
            Ok(Box::new(
                OpenAiCompatibleProvider::new("Qwen Coding Plan Pro", url, token_ref, AuthStyle::Bearer)
                    .with_parameter_provider(name),
            ))
        }
        alias if qwen_base_url(alias).is_some() => {
            let url = qwen_base_url(alias).ok_or_else(|| anyhow::anyhow!("Qwen URL resolved to None"))?;
            Ok(Box::new(
                OpenAiCompatibleProvider::new("Qwen", url, token_ref, AuthStyle::Bearer).with_parameter_provider(name),
            ))
        }

        // Additional cloud and local inference runtimes.
        "groq" => Ok(Box::new(
            OpenAiCompatibleProvider::new("Groq", "https://api.groq.com/openai", token_ref, AuthStyle::Bearer)
                .with_parameter_provider(name),
        )),
        "mistral" => Ok(Box::new(
            OpenAiCompatibleProvider::new("Mistral", "https://api.mistral.ai/v1", token_ref, AuthStyle::Bearer)
                .with_parameter_provider(name),
        )),
        "xai" | "grok" => {
            if resolved.xai_subscription {
                crate::auth::xai_oauth::subscription_base_url(endpoint_override)?;
                return Ok(Box::new(xai::XaiSubscriptionProvider::from_provider_options(
                    runtime_opts,
                    name,
                )));
            }
            Ok(Box::new(
                OpenAiCompatibleProvider::new("xAI", "https://api.x.ai/v1", token_ref, AuthStyle::Bearer)
                    .with_parameter_provider(name),
            ))
        }
        "deepseek" => Ok(Box::new(
            OpenAiCompatibleProvider::new("DeepSeek", "https://api.deepseek.com", token_ref, AuthStyle::Bearer)
                .with_parameter_provider(name),
        )),
        "together" | "together-ai" => Ok(Box::new(
            OpenAiCompatibleProvider::new("Together AI", "https://api.together.xyz", token_ref, AuthStyle::Bearer)
                .with_parameter_provider(name),
        )),
        "fireworks" | "fireworks-ai" => Ok(Box::new(
            OpenAiCompatibleProvider::new(
                "Fireworks AI",
                "https://api.fireworks.ai/inference/v1",
                token_ref,
                AuthStyle::Bearer,
            )
            .with_parameter_provider(name),
        )),
        "perplexity" => Ok(Box::new(
            OpenAiCompatibleProvider::new("Perplexity", "https://api.perplexity.ai", token_ref, AuthStyle::Bearer)
                .with_parameter_provider(name),
        )),
        "cohere" => Ok(Box::new(
            OpenAiCompatibleProvider::new(
                "Cohere",
                "https://api.cohere.com/compatibility",
                token_ref,
                AuthStyle::Bearer,
            )
            .with_parameter_provider(name),
        )),
        "copilot" | "github-copilot" => {
            let gh_adapter = copilot::CopilotProvider::new(token_ref);
            Ok(Box::new(gh_adapter))
        }
        alias if is_lmstudio_alias(alias) => Ok(build_local_openai_compat_provider(
            "LM Studio",
            LMSTUDIO_DEFAULT_BASE_URL,
            "lm-studio",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_llamacpp_alias(alias) => Ok(build_local_openai_compat_provider(
            "llama.cpp",
            LLAMACPP_DEFAULT_BASE_URL,
            "llama.cpp",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_litellm_alias(alias) => {
            let base = non_blank_or(endpoint_override, "http://localhost:4000");
            Ok(Box::new(
                OpenAiCompatibleProvider::new("LiteLLM", base, token_ref, AuthStyle::Bearer)
                    .with_declared_tool_dialects(name, runtime_opts),
            ))
        }
        alias if is_vllm_alias(alias) => Ok(build_local_openai_compat_provider(
            "vLLM",
            VLLM_DEFAULT_BASE_URL,
            "vllm",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_sglang_alias(alias) => Ok(build_local_openai_compat_provider(
            "SGLang",
            SGLANG_DEFAULT_BASE_URL,
            "sglang",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_docker_model_runner_alias(alias) => Ok(build_local_openai_compat_provider(
            "Docker Model Runner",
            DOCKER_MODEL_RUNNER_DEFAULT_BASE_URL,
            "docker-model-runner",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_foundry_local_alias(alias) => Ok(build_local_openai_compat_provider(
            "Microsoft Foundry Local",
            FOUNDRY_LOCAL_DEFAULT_BASE_URL,
            "foundry-local",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_lemonade_alias(alias) => Ok(build_local_openai_compat_provider(
            "Lemonade",
            LEMONADE_DEFAULT_BASE_URL,
            "lemonade",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_exo_alias(alias) => Ok(build_local_openai_compat_provider(
            "exo",
            EXO_DEFAULT_BASE_URL,
            "exo",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_omlx_alias(alias) => Ok(build_local_openai_compat_provider(
            "oMLX",
            OMLX_DEFAULT_BASE_URL,
            "omlx",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_vllm_mlx_alias(alias) => Ok(build_local_openai_compat_provider(
            "vLLM-MLX",
            VLLM_MLX_DEFAULT_BASE_URL,
            "vllm-mlx",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_mlx_lm_alias(alias) => Ok(build_local_openai_compat_provider(
            "mlx-lm",
            MLX_LM_DEFAULT_BASE_URL,
            "mlx-lm",
            endpoint_override,
            token_ref,
            name,
            runtime_opts,
        )),
        alias if is_tensvode_alias(alias) => {
            let resolved_base_url = resolve_tensvode_base_url(endpoint_override);
            Ok(build_local_openai_compat_provider(
                "Tensvode",
                TENSVODE_DEFAULT_BASE_URL,
                "tensvode",
                Some(resolved_base_url.as_str()),
                token_ref,
                name,
                runtime_opts,
            ))
        }
        alias if is_huggingface_alias(alias) => Ok(Box::new(
            OpenAiCompatibleProvider::new(
                "Hugging Face",
                "https://router.huggingface.co/v1",
                token_ref,
                AuthStyle::Bearer,
            )
            .with_parameter_provider(name),
        )),
        "nvidia" | "nvidia-nim" | "build.nvidia.com" => {
            let nim_url = "https://integrate.api.nvidia.com/v1";
            Ok(Box::new(
                OpenAiCompatibleProvider::new("NVIDIA NIM", nim_url, token_ref, AuthStyle::Bearer)
                    .with_parameter_provider(name),
            ))
        }
        "astrai" => Ok(Box::new(
            OpenAiCompatibleProvider::new("Astrai", "https://as-trai.com/v1", token_ref, AuthStyle::Bearer)
                .with_parameter_provider(name),
        )),
        "ovhcloud" | "ovh" => Ok(Box::new(
            openai::OpenAiProvider::with_base_url(Some("https://oai.endpoints.kepler.ai.cloud.ovh.net/v1"), token_ref)
                .with_parameter_provider(name),
        )),

        _ => {
            let oai_tip = "Tip: Use \"custom:https://your-api.com\" for OpenAI-compatible endpoints.";
            let anth_tip = "Tip: Use \"anthropic-custom:https://your-api.com\" for Anthropic-compatible endpoints.";
            anyhow::bail!(
                "Unknown provider: {}. Check README for supported providers or run `prx init --interactive` to reconfigure.\n{oai_tip}\n{anth_tip}",
                redact_endpoint_userinfo(name)
            )
        }
    }
}

fn non_blank_or<'a>(candidate: Option<&'a str>, fallback: &'a str) -> &'a str {
    match candidate.map(str::trim) {
        Some(non_empty) if !non_empty.is_empty() => non_empty,
        _ => fallback,
    }
}

/// Construct a local OpenAI-compatible runtime adapter honoring `api_url` and placeholder bearer tokens.
fn build_local_openai_compat_provider(
    display_name: &str,
    default_url: &str,
    default_key: &str,
    endpoint_override: Option<&str>,
    token_ref: Option<&str>,
    provider_label: &str,
    runtime_opts: &ProviderRuntimeOptions,
) -> BoxedProvider {
    let target_url = non_blank_or(endpoint_override, default_url);
    let bearer = non_blank_or(token_ref, default_key);
    Box::new(
        OpenAiCompatibleProvider::new(display_name, target_url, Some(bearer), AuthStyle::Bearer)
            .with_declared_tool_dialects(provider_label, runtime_opts),
    )
}

/// FIX-P2-14: collect extra rotation API keys for the primary provider.
///
/// Returns trimmed, non-empty keys from `reliability.api_keys`, skipping any
/// that duplicate the primary credential or each other (the primary key is
/// always tried first via the primary provider instance). Used to build
/// additional provider instances for round-robin rotation on rate-limit.
fn extra_api_keys<'a>(reliability: &'a crate::config::ReliabilityConfig, primary_key: Option<&str>) -> Vec<&'a str> {
    let primary = primary_key.map(str::trim).filter(|k| !k.is_empty());
    let mut seen: Vec<&str> = Vec::new();
    for key in &reliability.api_keys {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            continue;
        }
        if Some(trimmed) == primary {
            continue;
        }
        if seen.contains(&trimmed) {
            continue;
        }
        seen.push(trimmed);
    }
    seen
}

/// Build the provider chain for a model the resolver released.
///
/// Everything the chain may use comes from `resolved`: the provider spelling,
/// the owner-bound credential (key, base URL and rotation keys as one unit —
/// a withheld credential leaves `reliability.api_keys` empty), and the
/// dialects resolved for this model. The declarations `options` holds for
/// this provider are replaced by model-scoped ones for exactly the models the
/// chain serves, so the constructed provider reports their dialect instead of
/// the endpoint's widest (C2af-01); declarations for other providers, such as
/// `fallback_providers`, stay.
///
/// The chain serves [`catalog::ResolvedModel::model`] and its
/// `reliability.model_fallbacks` on the same provider, each described from
/// `catalog` on its own and held to the primary's requirement and policy. A
/// fallback model is also refused when it speaks a different dialect than the
/// primary: one provider object enforces one tool-schema contract, so a
/// sibling can never be served — or enforced — in a dialect declared for
/// another model. Every `fallback_providers` member is described for the
/// primary and each model fallback the same way. Fallback entries for other
/// primaries are dropped.
///
/// # Errors
///
/// When a model fallback is refused, or the factory cannot construct the
/// provider.
pub fn create_provider_for(
    resolved: &catalog::ResolvedModel,
    catalog: &catalog::CatalogView,
    rel_cfg: &crate::config::ReliabilityConfig,
    cost: &crate::config::schema::CostConfig,
    runtime_opts: &ProviderRuntimeOptions,
) -> anyhow::Result<BoxedProvider> {
    let label = resolved.provider_label();
    let shown = redact_endpoint_userinfo(label);
    let primary = resolved.model();
    let dialects = resolved.dialects();
    let siblings: Vec<String> = rel_cfg
        .model_fallbacks
        .get(primary)
        .map(|models| {
            models
                .iter()
                .map(|model| model.trim())
                .filter(|model| !model.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    for sibling in &siblings {
        let described = catalog.describe(resolved.provider(), sibling);
        catalog::resolver::check_descriptor(&described, &shown, sibling, resolved.requirement(), resolved.policy())
            .map_err(|refusal| anyhow::anyhow!("model fallback '{sibling}' of '{primary}' is refused: {refusal}"))?;
        if described.dialects != dialects {
            anyhow::bail!(
                "model fallback '{sibling}' of '{primary}' on provider '{shown}' speaks tool-schema dialect '{}' \
                 and tool-call dialect '{:?}', but '{primary}' speaks '{}' and '{:?}'; one provider chain \
                 enforces one tool contract, so declare the same dialects for both or remove the fallback",
                described.dialects.tool_schema.as_str(),
                described.dialects.tool_call,
                dialects.tool_schema.as_str(),
                dialects.tool_call
            );
        }
    }
    for member in &rel_cfg.fallback_providers {
        let member_id = ProviderId::of(member);
        let member_shown = redact_endpoint_userinfo(member);
        if !member_id.is_resolvable() {
            anyhow::bail!(
                "fallback provider '{member_shown}' is not one PRX can construct; use a name from `prx providers` or \
                 `custom:<url>`"
            );
        }
        for model in std::iter::once(primary).chain(siblings.iter().map(String::as_str)) {
            let described = catalog.describe(&member_id, model);
            catalog::resolver::check_descriptor(
                &described,
                &member_shown,
                model,
                resolved.requirement(),
                resolved.policy(),
            )
            .map_err(|refusal| anyhow::anyhow!("fallback provider '{member_shown}' is refused: {refusal}"))?;
        }
    }
    let mut model_fallbacks = std::collections::HashMap::new();
    if !siblings.is_empty() {
        model_fallbacks.insert(primary.to_string(), siblings.clone());
    }
    let scoped_reliability = crate::config::ReliabilityConfig {
        api_keys: if is_openai_codex_alias(label) {
            Vec::new()
        } else {
            resolved.credential().rotation_keys().to_vec()
        },
        model_fallbacks,
        ..rel_cfg.clone()
    };
    let fallback_admission = fallback_admission_for(
        resolved,
        catalog,
        &scoped_reliability,
        cost,
        runtime_opts.cost_ceiling_configured,
    );
    let mut scoped = runtime_opts.clone();
    if accepts_tool_dialect_declarations(label) {
        scoped
            .tool_schema_dialects
            .retain(|declaration| ProviderId::of(&declaration.provider) != *resolved.provider());
        scoped
            .tool_call_dialects
            .retain(|declaration| ProviderId::of(&declaration.provider) != *resolved.provider());
        if dialects.tool_schema != crate::tools::ToolSchemaDialect::Raw {
            for model in std::iter::once(primary).chain(siblings.iter().map(String::as_str)) {
                scoped.tool_schema_dialects.push(ToolSchemaDialectDeclaration {
                    provider: label.to_string(),
                    model: Some(model.to_string()),
                    dialect: dialects.tool_schema,
                });
            }
        }
        if dialects.tool_call != ToolCallDialect::Native {
            scoped.tool_call_dialects.push(ToolCallDialectDeclaration {
                provider: label.to_string(),
                model: None,
                dialect: dialects.tool_call,
            });
        }
    }
    let route_settings = if let Some(settings) = resolved.route_settings() {
        catalog
            .release_catalog()?
            .model(resolved.provider(), resolved.model())
            .map(|row| (row.id.clone(), settings.clone()))
    } else {
        None
    };
    let credential = resolved.credential();
    create_resilient_provider_from_resolved(
        label,
        credential.api_key(),
        credential.api_url(),
        &scoped_reliability,
        &scoped,
        ResolvedPrimary::new(resolved),
        fallback_admission,
    )
    .map(|provider| {
        model_settings::wrap(
            provider,
            runtime_opts.model_settings.clone(),
            route_settings,
            runtime_opts.default_temperature,
        )
    })
}

/// Build the routed chat provider for one resolver-released default selection.
///
/// The default and every `[[model_routes]]` destination are constructed only
/// from their [`catalog::ResolvedModel`] and owner-bound credential. A route
/// therefore cannot inherit another route's key, dialect or fallback facts,
/// including when two hints name the same provider label.
///
/// A refused or unbuildable route is retained as a refusal attached to its
/// hint. Other routes and the default remain available; selecting that hint
/// returns the original refusal.
///
/// # Errors
///
/// When the default provider chain cannot be constructed.
pub fn create_routed_provider_for(
    resolved: &catalog::ResolvedModel,
    catalog: &catalog::CatalogView,
    config: &crate::config::Config,
    runtime_opts: &ProviderRuntimeOptions,
) -> anyhow::Result<BoxedProvider> {
    let default = create_provider_for(resolved, catalog, &config.reliability, &config.cost, runtime_opts)?;
    if config.model_routes.is_empty() {
        return Ok(default);
    }
    let mut routes = Vec::with_capacity(config.model_routes.len());
    let mut refused_routes = Vec::new();
    for configured in &config.model_routes {
        let built = selection::resolve_route(config, catalog, configured, catalog::UnknownPolicy::Invocation).and_then(
            |route| {
                create_provider_for(&route, catalog, &config.reliability, &config.cost, runtime_opts)
                    .map(|provider| (route, provider))
                    .map_err(|error| {
                        anyhow::anyhow!("model route `hint:{}` could not be built: {error}", configured.hint)
                    })
            },
        );
        match built {
            Ok((route, provider)) => routes.push((
                configured.hint.clone(),
                route.provider_label().to_string(),
                route.model().to_string(),
                provider,
            )),
            Err(error) => {
                let refusal = crate::security::redaction::redact_provider_text(&error.to_string());
                tracing::warn!(hint = %configured.hint, "Skipping refused model route: {refusal}");
                refused_routes.push((configured.hint.clone(), refusal));
            }
        }
    }
    Ok(Box::new(router::RouterProvider::from_resolved(
        (resolved.provider_label().to_string(), default),
        routes,
        refused_routes,
        resolved.model().to_string(),
    )))
}

/// Resolve and construct the configured default exactly as production
/// entrypoints do. Test fixtures use this instead of bypassing PMM with raw
/// factory arguments.
#[cfg(all(test, not(doctest)))]
pub(crate) fn create_provider_from_test_config(
    config: &crate::config::Config,
    runtime_opts: &ProviderRuntimeOptions,
) -> anyhow::Result<BoxedProvider> {
    let catalog = selection::catalog_for(config);
    let resolved = selection::check_default(config, catalog::UnknownPolicy::Invocation)?;
    create_routed_provider_for(&resolved, &catalog, config, runtime_opts)
}

pub(crate) fn fallback_admission_for(
    resolved: &catalog::ResolvedModel,
    catalog: &catalog::CatalogView,
    rel_cfg: &crate::config::ReliabilityConfig,
    cost: &crate::config::schema::CostConfig,
    ceiling_configured: bool,
) -> reliable::FallbackAdmission {
    let primary = resolved.model();
    let siblings = rel_cfg.model_fallbacks.get(primary).map_or(&[][..], Vec::as_slice);
    let mut admission = reliable::FallbackAdmission::new(resolved.provider().clone(), primary);
    for provider in
        std::iter::once(resolved.provider_label()).chain(rel_cfg.fallback_providers.iter().map(String::as_str))
    {
        let provider_id = ProviderId::of(provider);
        for model in std::iter::once(primary).chain(siblings.iter().map(String::as_str)) {
            if provider_id == *resolved.provider() && model == primary {
                continue;
            }
            let descriptor = catalog.describe(&provider_id, model);
            let native_tools = descriptor.operation(catalog::ModelOperation::Chat) == catalog::Support::Supported
                && *descriptor.features.get(catalog::Feature::NativeTools) == catalog::Support::Supported;
            let cost_admitted =
                match crate::llm::route_decision::usage_cost_resolution(provider, model, 1, 1, 0, 0, cost) {
                    crate::llm::route_decision::UsagePrice::Priced(_)
                    | crate::llm::route_decision::UsagePrice::Subscription => true,
                    // With no spend ceiling an unpriced fallback has nothing to
                    // be budgeted against and is admitted.
                    crate::llm::route_decision::UsagePrice::Missing => {
                        !ceiling_configured
                            || crate::cost::estimate::provider_is_zero_price_exempt(
                                &provider_id,
                                // Sibling models and a deduplicated fallback entry of the primary
                                // provider run on the primary connection; other providers use
                                // their own default endpoint.
                                (provider_id == *resolved.provider())
                                    .then(|| resolved.credential().api_url())
                                    .flatten(),
                            )
                    }
                    crate::llm::route_decision::UsagePrice::Invalid => false,
                };
            admission.insert(
                provider_id.clone(),
                model,
                reliable::FallbackEligibility {
                    cost_admitted,
                    native_tools,
                },
            );
        }
    }
    admission
}

enum ProviderCredentialInput<'a> {
    Legacy(Option<&'a str>),
    Resolved(ResolvedPrimary<'a>),
}

/// The selected provider requires an explicit credential and none resolved.
/// Typed so callers (for example `prx doctor`) classify it without matching
/// message text.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("missing credential/api key")]
pub(crate) struct MissingProviderCredential;

impl<'a> From<Option<&'a str>> for ProviderCredentialInput<'a> {
    fn from(key: Option<&'a str>) -> Self {
        Self::Legacy(key)
    }
}

/// A resolver-owned primary connection. Construction may consult a provider's
/// store when the resolver selected [`credentials::CredentialRef::ProviderStore`]
/// or when the Root owns only URL/rotation material and its key is absent.
/// Every other reference uses exactly the released material.
#[derive(Clone, Copy)]
pub(crate) struct ResolvedPrimary<'a> {
    resolved: &'a catalog::ResolvedModel,
}

impl<'a> ResolvedPrimary<'a> {
    const fn new(resolved: &'a catalog::ResolvedModel) -> Self {
        Self { resolved }
    }

    fn matches_connection(self, name: &str, key: Option<&str>, url: Option<&str>, rotation: &[String]) -> bool {
        let same_provider = name == self.resolved.provider_label() && ProviderId::of(name) == *self.resolved.provider();
        same_provider
            && (is_openai_codex_alias(name)
                || (key == self.resolved.credential().api_key()
                    && url == self.resolved.credential().api_url()
                    && rotation == self.resolved.credential().rotation_keys()))
    }

    fn resolve_credentials(
        self,
        name: &str,
        url: Option<&str>,
        runtime_opts: &ProviderRuntimeOptions,
    ) -> anyhow::Result<ResolvedProviderCredentials> {
        let credential = self.resolved.credential();
        if !self.matches_connection(name, credential.api_key(), url, credential.rotation_keys()) {
            anyhow::bail!("resolved provider connection changed before construction");
        }
        let resolved = match credential.reference() {
            credentials::CredentialRef::ProviderStore => resolve_provider_credentials(name, None, runtime_opts),
            credentials::CredentialRef::None => ResolvedProviderCredentials::default(),
            credentials::CredentialRef::LegacyInline(credentials::LegacySlot::Root)
                if credential.api_key().is_none() =>
            {
                resolve_provider_credentials(name, None, runtime_opts)
            }
            credentials::CredentialRef::Profile { .. } | credentials::CredentialRef::LegacyInline(_) => credential
                .api_key()
                .map_or_else(ResolvedProviderCredentials::default, |key| {
                    resolve_provider_credentials(name, Some(key), runtime_opts)
                }),
        };
        if provider_requires_explicit_credential(name) && !resolved.is_usable_for(name) {
            return Err(anyhow::Error::new(MissingProviderCredential));
        }
        Ok(resolved)
    }

    fn construct(self, runtime_opts: &ProviderRuntimeOptions) -> anyhow::Result<BoxedProvider> {
        if is_openai_codex_alias(self.resolved.provider_label()) {
            return create_provider_with_options(self.resolved.provider_label(), None, runtime_opts);
        }
        create_provider_with_url_and_options(
            self.resolved.provider_label(),
            ProviderCredentialInput::Resolved(self),
            self.resolved.credential().api_url(),
            runtime_opts,
        )
    }
}

fn create_resilient_provider_from_resolved(
    primary_name: &str,
    primary_key: Option<&str>,
    endpoint_override: Option<&str>,
    rel_cfg: &crate::config::ReliabilityConfig,
    runtime_opts: &ProviderRuntimeOptions,
    resolved_primary: ResolvedPrimary<'_>,
    fallback_admission: reliable::FallbackAdmission,
) -> anyhow::Result<BoxedProvider> {
    #[cfg(feature = "wasm-plugins")]
    if primary_name.starts_with("wasm:") {
        return crate::plugins::runtime::resolve_process_provider(primary_name)
            .ok_or_else(|| anyhow::anyhow!("WASM provider '{primary_name}' is not loaded in this process"));
    }
    if !resolved_primary.matches_connection(primary_name, primary_key, endpoint_override, &rel_cfg.api_keys) {
        anyhow::bail!("resolved provider connection changed before construction");
    }
    let mut prepared = Some(resolved_primary.construct(runtime_opts)?);
    let availability =
        summarize_provider_availability_inner(primary_name, primary_key, rel_cfg, runtime_opts, Some(resolved_primary));
    let mut chain_members = Vec::<(String, BoxedProvider)>::new();
    let mut unavailable = availability.unavailable.clone();

    for provider_name in &availability.available {
        let creation_result = if provider_name == primary_name {
            prepared
                .take()
                .ok_or_else(|| anyhow::anyhow!("resolved primary provider was constructed more than once"))
        } else {
            create_provider_with_options(provider_name, None, runtime_opts)
        };

        match creation_result {
            Ok(provider) => {
                chain_members.push((provider_name.clone(), provider));
                if provider_name == primary_name {
                    for extra_key in extra_api_keys(rel_cfg, primary_key) {
                        let rotated = create_provider_with_url_and_options(
                            primary_name,
                            Some(extra_key).into(),
                            endpoint_override,
                            runtime_opts,
                        );
                        match rotated {
                            Ok(rotated_provider) => chain_members.push((primary_name.to_string(), rotated_provider)),
                            Err(error) => {
                                tracing::warn!(
                                    provider = %crate::security::redaction::redact_provider_text(primary_name),
                                    "Ignoring extra api_keys[] rotation credential that failed to initialize: {}",
                                    crate::security::redaction::redact_provider_text(&error.to_string())
                                );
                            }
                        }
                    }
                }
            }
            Err(error) => {
                let reason = format!("failed to initialize: {error}");
                if provider_name == primary_name {
                    anyhow::bail!(
                        "Primary provider \"{}\" unavailable: {}",
                        redact_endpoint_userinfo(provider_name),
                        redact_endpoint_userinfo(&reason)
                    );
                }
                tracing::warn!(
                    provider = %crate::security::redaction::redact_provider_text(provider_name),
                    "Ignoring unavailable fallback provider"
                );
                unavailable.push((provider_name.clone(), reason));
            }
        }
    }

    if chain_members.is_empty() {
        let reasons = unavailable
            .iter()
            .map(|(name, reason)| {
                format!(
                    "{}: {}",
                    redact_endpoint_userinfo(name),
                    redact_endpoint_userinfo(reason)
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        if reasons.is_empty() {
            anyhow::bail!("No available providers after credential/initialization checks");
        }
        anyhow::bail!("No available providers after credential/initialization checks: {reasons}");
    }

    let reliable = ReliableProvider::new(chain_members, rel_cfg.provider_retries, rel_cfg.provider_backoff_ms)
        .with_model_fallbacks(rel_cfg.model_fallbacks.clone())
        .with_unavailable_providers(unavailable)
        .with_rate_limit_gate(rate_limit::shared_gate())
        .with_fallback_admission(fallback_admission)
        .with_wait_limit((rel_cfg.provider_wait_max_secs > 0).then_some(rel_cfg.provider_wait_max_secs));

    let reliable = if rel_cfg.circuit_breaker.enabled {
        reliable.with_circuit_breaker(
            circuit_breaker::shared_registry(),
            circuit_breaker::BreakerParams {
                failure_threshold: rel_cfg.circuit_breaker.failure_threshold,
                open_for: std::time::Duration::from_secs(rel_cfg.circuit_breaker.open_secs),
                max_open_for: std::time::Duration::from_secs(rel_cfg.circuit_breaker.max_open_secs),
            },
        )
    } else {
        reliable
    };

    Ok(Box::new(reliable))
}

#[cfg(test)]
mod credential_containment_tests;
#[cfg(test)]
mod factory_tests;
#[cfg(test)]
mod fallback_zero_price_tests;

#[cfg(test)]
pub(crate) mod credential_resolution_observation {
    use std::cell::Cell;
    thread_local! { static ACTIVE: Cell<Option<[usize; 3]>> = const { Cell::new(None) }; }
    pub(super) fn record(stage: usize) {
        ACTIVE.with(|active| {
            if let Some(mut counts) = active.get() {
                if let Some(count) = counts.get_mut(stage) {
                    *count += 1;
                }
                active.set(Some(counts));
            }
        });
    }
    struct Scope(Option<[usize; 3]>);
    impl Drop for Scope {
        fn drop(&mut self) {
            ACTIVE.with(|active| active.set(self.0));
        }
    }
    /// Synchronous construction only: no task can migrate during this scope.
    pub(crate) fn observe<T>(work: impl FnOnce() -> T) -> (T, [usize; 3]) {
        let scope = Scope(ACTIVE.with(|active| active.replace(Some([0; 3]))));
        let result = work();
        let counts = ACTIVE.with(|active| active.get().expect("active construction observation"));
        drop(scope);
        (result, counts)
    }
}

#[cfg(test)]
mod parameter_regression_tests;
