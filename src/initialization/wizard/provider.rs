use super::{
    CUSTOM_MODEL_SENTINEL, Config, Confirm, Input, LIVE_MODEL_MAX_OPTIONS, MODEL_CACHE_TTL_SECS, Path, Result, Select,
    WizardModelFetchStatus, allows_unauthenticated_model_fetch, apply_wizard_model_fetch, build_model_options,
    canonical_provider_name, catalog_models_for_provider, default_model_for_provider,
    fetch_live_models_for_provider_off_runtime, humanize_age, is_glm_alias, is_glm_cn_alias, is_minimax_alias,
    is_moonshot_alias, is_qianfan_alias, is_qwen_alias, is_zai_alias, is_zai_cn_alias, load_cached_models_for_provider,
    print_bullet, prioritize_default_model, provider_credential_env_var, style, supports_live_model_fetch,
};

// ── Step 2: Provider & API Key ───────────────────────────────────

#[allow(clippy::too_many_lines)]
pub(super) async fn setup_provider(
    workspace_dir: &Path,
    state_dir: &Path,
) -> Result<(String, String, String, Option<String>)> {
    // ── Tier selection ──
    let tier_keys = [
        "init.provider.tier.primary",
        "init.provider.tier.fast",
        "init.provider.tier.gateway",
        "init.provider.tier.specialized",
        "init.provider.tier.local",
        "init.provider.tier.custom",
    ];

    let tier_idx = Select::new()
        .with_prompt_key("init.provider.category_prompt")
        .item_keys(&tier_keys)
        .default(0)
        .interact()?;

    let providers: Vec<(&str, &'static str)> = match tier_idx {
        0 => vec![
            ("openrouter", "init.provider.opt.openrouter"),
            ("venice", "init.provider.opt.venice"),
            ("anthropic", "init.provider.opt.anthropic"),
            ("openai", "init.provider.opt.openai"),
            ("openai-codex", "init.provider.opt.openai_codex"),
            ("deepseek", "init.provider.opt.deepseek"),
            ("mistral", "init.provider.opt.mistral"),
            ("xai", "init.provider.opt.xai"),
            ("perplexity", "init.provider.opt.perplexity"),
            ("gemini", "init.provider.opt.gemini"),
        ],
        1 => vec![
            ("groq", "init.provider.opt.groq"),
            ("fireworks", "init.provider.opt.fireworks"),
            ("together-ai", "init.provider.opt.together_ai"),
            ("nvidia", "init.provider.opt.nvidia"),
        ],
        2 => vec![
            ("vercel", "init.provider.opt.vercel"),
            ("cloudflare", "init.provider.opt.cloudflare"),
            ("astrai", "init.provider.opt.astrai"),
            ("bedrock", "init.provider.opt.bedrock"),
        ],
        3 => vec![
            ("kimi-code", "init.provider.opt.kimi_code"),
            ("qwen-coding", "init.provider.opt.qwen_coding"),
            ("moonshot", "init.provider.opt.moonshot"),
            ("moonshot-intl", "init.provider.opt.moonshot_intl"),
            ("glm", "init.provider.opt.glm"),
            ("glm-cn", "init.provider.opt.glm_cn"),
            ("minimax", "init.provider.opt.minimax"),
            ("minimax-cn", "init.provider.opt.minimax_cn"),
            ("qwen", "init.provider.opt.qwen"),
            ("qwen-intl", "init.provider.opt.qwen_intl"),
            ("qwen-us", "init.provider.opt.qwen_us"),
            ("qianfan", "init.provider.opt.qianfan"),
            ("zai", "init.provider.opt.zai"),
            ("zai-cn", "init.provider.opt.zai_cn"),
            ("synthetic", "init.provider.opt.synthetic"),
            ("opencode", "init.provider.opt.opencode"),
            ("cohere", "init.provider.opt.cohere"),
        ],
        4 => local_runtime_options_for_os(std::env::consts::OS),
        _ => vec![], // Custom — handled below
    };

    if tier_idx == 4 {
        print_bullet(&crate::i18n::tr("init.provider.local.subtitle"));
        let detected = detect_running_local_ports(std::env::consts::OS).await;
        if !detected.is_empty() {
            let ports = detected
                .iter()
                .map(|(port, label)| format!("{label} (:{port})"))
                .collect::<Vec<_>>()
                .join(", ");
            let styled_ports = style(&ports).green().to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.local.detected_ports",
                &[("ports", &styled_ports)],
            ));
        }
    }

    // ── Custom / BYOP flow ──
    if providers.is_empty() {
        println!();
        println!(
            "  {} {}",
            style(crate::i18n::tr("init.provider.custom.title")).white().bold(),
            style(crate::i18n::tr("init.provider.custom.subtitle")).dim()
        );
        print_bullet(&crate::i18n::tr("init.provider.custom.intro_format"));
        print_bullet(&crate::i18n::tr("init.provider.custom.intro_examples"));
        println!();

        let base_url: String = Input::new()
            .with_prompt_key("init.provider.custom.url_prompt")
            .interact_text()?;

        let base_url = base_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            anyhow::bail!("{}", crate::i18n::tr("init.provider.custom.url_required"));
        }

        let api_key: String = Input::new()
            .with_prompt_key("init.provider.custom.key_prompt")
            .allow_empty(true)
            .interact_text()?;

        let model: String = Input::new()
            .with_prompt_key("init.provider.custom.model_prompt")
            .default("default".into())
            .interact_text()?;

        let provider_name = format!("custom:{base_url}");

        println!("{}", selected_provider_line(&provider_name, &model));

        return Ok((provider_name, api_key, model, None));
    }

    let provider_label_keys: Vec<&'static str> = providers.iter().map(|(_, key)| *key).collect();

    let provider_idx = Select::new()
        .with_prompt_key("init.provider.select_prompt")
        .item_keys(&provider_label_keys)
        .default(0)
        .interact()?;

    let provider_name = providers
        .get(provider_idx)
        .ok_or_else(|| {
            let idx = provider_idx.to_string();
            anyhow::anyhow!(
                "{}",
                crate::i18n::tr_args("init.provider.error.selection_out_of_range", &[("index", &idx)])
            )
        })?
        .0;

    if is_zai_alias(provider_name) {
        print_bullet(&crate::i18n::tr("init.provider.warning.glm_coding_plan"));
    }
    if matches!(
        provider_name,
        "qwen-coding" | "qwen-coding-intl" | "dashscope-coding" | "dashscope-coding-intl"
    ) {
        print_bullet(&crate::i18n::tr("init.provider.warning.bailian_coding_plan"));
    }
    if provider_name == "openrouter" {
        print_bullet(&crate::i18n::tr("init.provider.openrouter.oauth_hint"));
    }
    if provider_name == "minimax" || provider_name == "minimax-cn" {
        print_bullet(&crate::i18n::tr("init.provider.minimax.note"));
        print_bullet(&crate::i18n::tr("init.provider.warning.minimax_oauth"));
    }

    // ── API key / endpoint ──
    let mut provider_api_url: Option<String> = None;
    // OAuth sign-in stores the refreshable token in the auth profile. The
    // access token is kept only long enough to list models, and is not written
    // into config.toml.
    let mut discovery_key: Option<String> = None;
    let api_key = if provider_name == "ollama" {
        let use_remote_ollama = Confirm::new()
            .with_prompt_key("init.provider.ollama.remote_prompt")
            .default(false)
            .interact()?;

        if use_remote_ollama {
            let raw_url: String = Input::new()
                .with_prompt_key("init.provider.ollama.url_prompt")
                .default("https://ollama.com".into())
                .interact_text()?;

            let normalized_url = raw_url.trim().trim_end_matches('/').to_string();
            if normalized_url.is_empty() {
                anyhow::bail!("{}", crate::i18n::tr("init.provider.ollama.url_empty"));
            }

            provider_api_url = Some(normalized_url.clone());

            let styled_url = style(&normalized_url).color256(79).to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.ollama.remote_configured",
                &[("url", &styled_url)],
            ));
            let styled_suffix = style(":cloud").yellow().to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.ollama.cloud_suffix_hint",
                &[("suffix", &styled_suffix)],
            ));

            let key: String = Input::new()
                .with_prompt_key("init.provider.ollama.key_prompt")
                .allow_empty(true)
                .interact_text()?;

            if key.trim().is_empty() {
                let styled_hint = style(credential_setup_hint(provider_name)).yellow().to_string();
                print_bullet(&crate::i18n::tr_args(
                    "init.provider.ollama.no_key_hint",
                    &[("hint", &styled_hint)],
                ));
            }

            key
        } else {
            print_bullet(&crate::i18n::tr("init.provider.ollama.local_note"));
            String::new()
        }
    } else if matches!(provider_name, "llamacpp" | "llama.cpp") {
        let raw_url: String = Input::new()
            .with_prompt_key("init.provider.llamacpp.url_prompt")
            .default("http://localhost:8080/v1".into())
            .interact_text()?;

        let normalized_url = raw_url.trim().trim_end_matches('/').to_string();
        if normalized_url.is_empty() {
            anyhow::bail!("{}", crate::i18n::tr("init.provider.llamacpp.url_empty"));
        }
        provider_api_url = Some(normalized_url.clone());

        let styled_url = style(&normalized_url).color256(79).to_string();
        print_bullet(&crate::i18n::tr_args(
            "init.provider.llamacpp.configured",
            &[("url", &styled_url)],
        ));
        print_bullet(&crate::i18n::tr("init.provider.llamacpp.no_key_note"));

        let key: String = Input::new()
            .with_prompt_key("init.provider.llamacpp.key_prompt")
            .allow_empty(true)
            .interact_text()?;

        if key.trim().is_empty() {
            let styled_hint = style(credential_setup_hint(provider_name)).yellow().to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.llamacpp.no_key_hint",
                &[("hint", &styled_hint)],
            ));
        }

        key
    } else if let Some((runtime_label, default_url)) = local_runtime_setup_meta(provider_name) {
        let raw_url: String = Input::new()
            .with_prompt_key("init.provider.local.url_prompt")
            .default(default_url.into())
            .interact_text()?;

        let normalized_url = raw_url.trim().trim_end_matches('/').to_string();
        if normalized_url.is_empty() {
            anyhow::bail!(
                "{}",
                crate::i18n::tr_args("init.provider.local.url_empty", &[("runtime", runtime_label)])
            );
        }
        provider_api_url = Some(normalized_url.clone());

        let styled_url = style(&normalized_url).color256(79).to_string();
        print_bullet(&crate::i18n::tr_args(
            "init.provider.local.configured",
            &[("runtime", runtime_label), ("url", &styled_url)],
        ));
        print_bullet(&crate::i18n::tr_args(
            "init.provider.local.no_key_note",
            &[("runtime", runtime_label)],
        ));

        let key: String = Input::new()
            .with_prompt_key("init.provider.local.key_prompt")
            .allow_empty(true)
            .interact_text()?;

        if key.trim().is_empty() {
            let styled_hint = style(credential_setup_hint(provider_name)).yellow().to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.local.no_key_hint",
                &[("hint", &styled_hint)],
            ));
        }

        key
    } else if canonical_provider_name(provider_name) == "gemini" {
        if std::env::var("GEMINI_API_KEY").is_ok() {
            print_bullet(&format!(
                "{} {}",
                style("✓").green().bold(),
                crate::i18n::tr("init.provider.gemini.env_detected")
            ));
            String::new()
        } else {
            print_bullet(&crate::i18n::tr_args(
                "init.provider.get_api_key_at",
                &[("url", "https://aistudio.google.com/app/apikey")],
            ));
            print_bullet(&crate::i18n::tr("init.provider.warning.gemini_cli_oauth_removed"));
            println!();

            Input::new()
                .with_prompt_key("init.provider.gemini.key_prompt")
                .allow_empty(true)
                .interact_text()?
        }
    } else if canonical_provider_name(provider_name) == "openai-codex" {
        let (stored, discovered) = prompt_openai_codex_credential(state_dir).await?;
        discovery_key = discovered;
        stored
    } else if canonical_provider_name(provider_name) == "xai" {
        let (stored, discovered) = prompt_xai_credential(state_dir).await?;
        discovery_key = discovered;
        stored
    } else if canonical_provider_name(provider_name) == "anthropic" {
        // PRX reads no Anthropic credential from the environment, so a
        // variable set in this shell is not "detected" as configured: the
        // key has to be pasted here or stored later (ONBOARD-HINT, D-062).
        for variable in ["ANTHROPIC_OAUTH_TOKEN", "ANTHROPIC_API_KEY"] {
            if std::env::var_os(variable).is_some() {
                let styled_var = style(variable).yellow().to_string();
                print_bullet(&crate::i18n::tr_args(
                    "init.provider.anthropic.env_ignored",
                    &[("var", &styled_var)],
                ));
            }
        }
        let styled_url = style("https://console.anthropic.com/settings/keys")
            .color256(79)
            .underlined()
            .to_string();
        print_bullet(&crate::i18n::tr_args(
            "init.provider.get_api_key_at",
            &[("url", &styled_url)],
        ));
        print_bullet(&crate::i18n::tr("init.provider.anthropic.credits_note"));
        println!();

        let key: String = Input::new()
            .with_prompt_key("init.provider.anthropic.key_prompt")
            .allow_empty(true)
            .interact_text()?;

        if key.is_empty() {
            let styled_hint = style(credential_setup_hint(provider_name)).yellow().to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.skipped_later",
                &[("hint", &styled_hint)],
            ));
        }

        key
    } else {
        let key_url = if is_moonshot_alias(provider_name) || canonical_provider_name(provider_name) == "kimi-code" {
            "https://platform.moonshot.cn/console/api-keys"
        } else if canonical_provider_name(provider_name) == "qwen-code" {
            "https://qwen.readthedocs.io/en/latest/getting_started/installation.html"
        } else if is_glm_cn_alias(provider_name) || is_zai_cn_alias(provider_name) {
            "https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys"
        } else if is_glm_alias(provider_name) || is_zai_alias(provider_name) {
            "https://platform.z.ai/"
        } else if is_minimax_alias(provider_name) {
            "https://www.minimaxi.com/user-center/basic-information"
        } else if is_qwen_alias(provider_name) || matches!(provider_name, "qwen-coding" | "qwen-coding-intl") {
            "https://help.aliyun.com/zh/model-studio/developer-reference/get-api-key"
        } else if is_qianfan_alias(provider_name) {
            "https://cloud.baidu.com/doc/WENXINWORKSHOP/s/7lm0vxo78"
        } else {
            match provider_name {
                "openrouter" => "https://openrouter.ai/keys",
                "openai" => "https://platform.openai.com/api-keys",
                "venice" => "https://venice.ai/settings/api",
                "groq" => "https://console.groq.com/keys",
                "mistral" => "https://console.mistral.ai/api-keys",
                "deepseek" => "https://platform.deepseek.com/api_keys",
                "together-ai" => "https://api.together.xyz/settings/api-keys",
                "fireworks" => "https://fireworks.ai/account/api-keys",
                "perplexity" => "https://www.perplexity.ai/settings/api",
                "xai" => "https://console.x.ai",
                "cohere" => "https://dashboard.cohere.com/api-keys",
                "vercel" => "https://vercel.com/account/tokens",
                "cloudflare" => "https://dash.cloudflare.com/profile/api-tokens",
                "nvidia" | "nvidia-nim" | "build.nvidia.com" => "https://build.nvidia.com/",
                "bedrock" => "https://console.aws.amazon.com/iam",
                "gemini" => "https://aistudio.google.com/app/apikey",
                "astrai" => "https://as-trai.com",
                _ => "",
            }
        };

        println!();
        if matches!(provider_name, "bedrock" | "aws-bedrock") {
            // Bedrock uses AWS AKSK, not a single API key.
            print_bullet(&crate::i18n::tr("init.provider.bedrock.intro"));
            let styled_id = style("AWS_ACCESS_KEY_ID").yellow().to_string();
            let styled_secret = style("AWS_SECRET_ACCESS_KEY").yellow().to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.bedrock.env_vars",
                &[("key_id", &styled_id), ("secret", &styled_secret)],
            ));
            let styled_region = style("AWS_REGION").yellow().to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.bedrock.region",
                &[("region", &styled_region)],
            ));
            if !key_url.is_empty() {
                let styled_url = style(key_url).color256(79).underlined().to_string();
                print_bullet(&crate::i18n::tr_args(
                    "init.provider.bedrock.iam_url",
                    &[("url", &styled_url)],
                ));
            }
            println!();
            String::new()
        } else {
            if !key_url.is_empty() {
                let styled_url = style(key_url).color256(79).underlined().to_string();
                print_bullet(&crate::i18n::tr_args(
                    "init.provider.get_api_key_at",
                    &[("url", &styled_url)],
                ));
            }
            let hint = credential_setup_hint(provider_name);
            print_bullet(&crate::i18n::tr_args("init.provider.add_later", &[("hint", &hint)]));
            println!();

            let key: String = Input::new()
                .with_prompt_key("init.provider.key_prompt")
                .allow_empty(true)
                .interact_text()?;

            if key.is_empty() {
                let styled_hint = style(credential_setup_hint(provider_name)).yellow().to_string();
                print_bullet(&crate::i18n::tr_args(
                    "init.provider.skipped_later",
                    &[("hint", &styled_hint)],
                ));
            }

            key
        }
    };

    // ── Model selection ──
    let discovery_key = discovery_key.unwrap_or_else(|| api_key.clone());
    let canonical_provider = canonical_provider_name(provider_name);
    let mut model_options: Vec<(String, String)> = catalog_models_for_provider(canonical_provider);

    let mut live_options: Option<Vec<(String, String)>> = None;

    if supports_live_model_fetch(provider_name) {
        let can_fetch_without_key = allows_unauthenticated_model_fetch(provider_name);
        let has_api_key = !discovery_key.trim().is_empty()
            || provider_credential_env_var(provider_name)
                .and_then(|variable| std::env::var(variable).ok())
                .is_some_and(|value| !value.trim().is_empty())
            || (provider_name == "minimax"
                && std::env::var("MINIMAX_OAUTH_TOKEN").is_ok_and(|value| !value.trim().is_empty()));

        if can_fetch_without_key || has_api_key {
            if let Some(cached) = load_cached_models_for_provider(workspace_dir, provider_name, MODEL_CACHE_TTL_SECS)? {
                let shown_count = cached.models.len().min(LIVE_MODEL_MAX_OPTIONS);
                let count_text = shown_count.to_string();
                let age_text = humanize_age(cached.age_secs);
                print_bullet(&crate::i18n::tr_args(
                    "init.provider.models.cached_found",
                    &[("count", &count_text), ("age", &age_text)],
                ));

                live_options = Some(build_model_options(
                    provider_name,
                    cached.models.into_iter().take(LIVE_MODEL_MAX_OPTIONS).collect(),
                    "cached",
                ));
            }

            let should_fetch_now = Confirm::new()
                .with_prompt_key(if live_options.is_some() {
                    "init.provider.models.refresh_prompt"
                } else {
                    "init.provider.models.fetch_prompt"
                })
                .default(live_options.is_none())
                .interact()?;

            if should_fetch_now {
                let fetch = fetch_live_models_for_provider_off_runtime(
                    provider_name.to_string(),
                    discovery_key.clone(),
                    provider_api_url.clone(),
                )
                .await;
                match apply_wizard_model_fetch(workspace_dir, provider_name, &mut live_options, fetch)? {
                    WizardModelFetchStatus::Fetched {
                        fetched_count,
                        shown_count,
                    } => {
                        if shown_count < fetched_count {
                            let fetched_text = fetched_count.to_string();
                            let shown_text = shown_count.to_string();
                            print_bullet(&crate::i18n::tr_args(
                                "init.provider.models.fetched_truncated",
                                &[("fetched", &fetched_text), ("shown", &shown_text)],
                            ));
                        } else {
                            let count_text = shown_count.to_string();
                            print_bullet(&crate::i18n::tr_args(
                                "init.provider.models.fetched_all",
                                &[("count", &count_text)],
                            ));
                        }
                    }
                    WizardModelFetchStatus::Empty => {
                        print_bullet(&crate::i18n::tr("init.provider.models.empty_fallback"));
                    }
                    WizardModelFetchStatus::Failed { error, stale_age_secs } => {
                        let styled_err = style(error).yellow().to_string();
                        print_bullet(&crate::i18n::tr_args(
                            "init.provider.models.fetch_failed",
                            &[("error", &styled_err)],
                        ));
                        if let Some(age_secs) = stale_age_secs {
                            let age_text = humanize_age(age_secs);
                            print_bullet(&crate::i18n::tr_args(
                                "init.provider.models.stale_cache",
                                &[("age", &age_text)],
                            ));
                        }
                    }
                }
            }
        } else {
            print_bullet(&crate::i18n::tr("init.provider.models.no_key_catalog"));
            print_bullet(&crate::i18n::tr("init.provider.models.no_key_tip"));
        }
    }

    if let Some(live_model_options) = live_options {
        let live_count = live_model_options.len().to_string();
        let curated_count = model_options.len().to_string();
        let source_options = vec![
            crate::i18n::tr_args("init.provider.models.source_live", &[("count", &live_count)]),
            crate::i18n::tr_args("init.provider.models.source_curated", &[("count", &curated_count)]),
        ];

        let source_idx = Select::new()
            .with_prompt_key("init.provider.models.source_prompt")
            .items(&source_options)
            .default(0)
            .interact()?;

        if source_idx == 0 {
            model_options = live_model_options;
        }
    }

    if model_options.is_empty() {
        model_options.push((
            default_model_for_provider(provider_name),
            crate::i18n::tr("init.provider.models.default_label"),
        ));
    }
    prioritize_default_model(provider_name, &mut model_options);

    model_options.push((
        CUSTOM_MODEL_SENTINEL.to_string(),
        crate::i18n::tr("init.provider.models.custom_label"),
    ));

    let model_labels: Vec<String> = model_options
        .iter()
        .map(|(model_id, label)| format!("{label} — {}", style(model_id).dim()))
        .collect();

    let model_idx = Select::new()
        .with_prompt_key("init.provider.models.select_prompt")
        .items(&model_labels)
        .default(0)
        .interact()?;

    let selected_model = model_options
        .get(model_idx)
        .ok_or_else(|| {
            let idx = model_idx.to_string();
            anyhow::anyhow!(
                "{}",
                crate::i18n::tr_args("init.provider.models.selection_out_of_range", &[("index", &idx)])
            )
        })?
        .0
        .clone();
    let model = if selected_model == CUSTOM_MODEL_SENTINEL {
        Input::new()
            .with_prompt_key("init.provider.models.custom_prompt")
            .default(default_model_for_provider(provider_name))
            .interact_text()?
    } else {
        selected_model
    };

    println!("{}", selected_provider_line(provider_name, &model));

    Ok((provider_name.to_string(), api_key, model, provider_api_url))
}

/// The onboarding line naming the provider a quick setup configured.
///
/// Each provider line below prints the label through the one redaction helper:
/// a `custom:` URL may carry `user:password@`.
#[cfg(test)]
pub(super) fn setup_provider_line(provider_name: &str) -> String {
    format!(
        "  {} Provider:   {}",
        style("✓").green().bold(),
        style(crate::providers::redact_endpoint_userinfo(provider_name)).green()
    )
}

/// The onboarding line confirming the provider and model just selected.
pub(super) fn selected_provider_line(provider_name: &str, model: &str) -> String {
    let styled_provider = style(crate::providers::redact_endpoint_userinfo(provider_name))
        .green()
        .to_string();
    let styled_model = style(model).green().to_string();
    format!(
        "  {} {}",
        style("[ok]").green().bold(),
        crate::i18n::tr_args(
            "init.provider.selected_line",
            &[("provider", &styled_provider), ("model", &styled_model)],
        )
    )
}

/// The provider line of the closing quick summary.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn quick_summary_provider_line(config: &Config) -> String {
    format!(
        "    Provider:      {}",
        crate::providers::redact_endpoint_userinfo(crate::providers::selection::default_provider(config))
    )
}

async fn prompt_openai_codex_credential(state_dir: &Path) -> Result<(String, Option<String>)> {
    let choice_keys = ["init.provider.codex.now", "init.provider.codex.later"];
    println!();
    print_bullet(&crate::i18n::tr("init.provider.codex.note"));
    let index = Select::new()
        .with_prompt_key("init.provider.codex.prompt")
        .item_keys(&choice_keys)
        .default(0)
        .interact()?;
    if index == 0 {
        Ok(finish_openai_codex_sign_in(state_dir).await)
    } else {
        let styled_hint = style(credential_setup_hint("openai-codex")).yellow().to_string();
        print_bullet(&crate::i18n::tr_args(
            "init.provider.skipped_for_now_later",
            &[("hint", &styled_hint)],
        ));
        Ok((String::new(), None))
    }
}

async fn finish_openai_codex_sign_in(state_dir: &Path) -> (String, Option<String>) {
    match sign_in_openai_codex(state_dir).await {
        Ok(Some(access_token)) => {
            println!(
                "  {} {}",
                style("✓").green().bold(),
                crate::i18n::tr("init.provider.codex.saved")
            );
            (String::new(), Some(access_token))
        }
        Ok(None) => {
            print_bullet(&crate::i18n::tr("init.provider.codex.skipped"));
            (String::new(), None)
        }
        Err(error) => {
            let err_text = error.to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.oauth.did_not_finish",
                &[("error", &err_text)],
            ));
            print_bullet(&crate::i18n::tr("init.provider.codex.finish_later"));
            (String::new(), None)
        }
    }
}

async fn sign_in_openai_codex(state_dir: &Path) -> Result<Option<String>> {
    std::fs::create_dir_all(state_dir)?;
    let encrypt = crate::config::Config::load_from_path(&state_dir.join("config.toml"), state_dir.join("workspace"))
        .map(|config| config.secrets.encrypt)
        .unwrap_or(true);
    let auth = crate::auth::AuthService::new(state_dir, encrypt);
    let client = crate::prx_http_client();
    let host_id = crate::auth::openai_oauth::load_or_create_host_id(state_dir)?;
    let saved_client_id = auth.get_profile("openai-codex", Some("default"))?.and_then(|profile| {
        profile
            .metadata
            .get(crate::auth::openai_oauth::OPENAI_CLIENT_ID_METADATA)
            .cloned()
    });
    let pkce = crate::auth::openai_oauth::generate_pkce_state();
    let client_id_sent = saved_client_id
        .as_deref()
        .filter(|value| value.starts_with("oaiapp_"))
        .unwrap_or(crate::auth::openai_oauth::OPENAI_OAUTH_DYNAMIC_CLIENT_ID)
        .to_string();
    let authorize_url =
        crate::auth::openai_oauth::build_authorize_url(&pkce, &host_id, saved_client_id.as_deref(), None);

    super::stage::print_oauth_handoff(
        &crate::i18n::tr("init.provider.codex.oauth_title"),
        &authorize_url,
        crate::auth::openai_oauth::OPENAI_OAUTH_REDIRECT_URI,
    );

    let waiting_label = crate::i18n::tr("init.oauth.waiting_codex");
    let callback = match super::stage::run_with_pulse(
        &waiting_label,
        crate::auth::openai_oauth::receive_loopback_code(&pkce.state, std::time::Duration::from_mins(3)),
    )
    .await
    {
        Ok(callback) => callback,
        Err(error) => {
            let err_text = error.to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.codex.callback_missing",
                &[("error", &err_text)],
            ));
            let pasted: String = Input::new()
                .with_prompt_key("init.provider.codex.paste_callback")
                .allow_empty(true)
                .interact_text()?;
            if pasted.trim().is_empty() {
                return Ok(None);
            }
            pasted
        }
    };

    let code = crate::auth::openai_oauth::parse_code_from_redirect(&callback, Some(&pkce.state))?;
    let issued = crate::auth::openai_oauth::issued_client_id_from_callback(&callback)
        .or_else(|| client_id_sent.starts_with("oaiapp_").then(|| client_id_sent.clone()));
    let Some(exchange_client_id) = issued else {
        anyhow::bail!("{}", crate::i18n::tr("init.provider.codex.missing_client_id"));
    };
    let exchanging_label = crate::i18n::tr("init.oauth.exchanging_codex");
    let token_set = super::stage::run_with_pulse(
        &exchanging_label,
        crate::auth::openai_oauth::exchange_code_for_tokens(&client, &code, &pkce, &exchange_client_id),
    )
    .await?;
    let account_id =
        crate::auth::openai_oauth::extract_account_id(&token_set.access_token, token_set.id_token.as_deref());
    let access = token_set.access_token.clone();
    auth.store_openai_siwc_tokens("default", token_set, account_id, &exchange_client_id, true)?;
    Ok(Some(access))
}

async fn prompt_xai_credential(state_dir: &Path) -> Result<(String, Option<String>)> {
    let choice_keys = [
        "init.provider.xai.opt.browser",
        "init.provider.xai.opt.device_code",
        "init.provider.xai.opt.api_key",
    ];
    println!();
    print_bullet(&crate::i18n::tr("init.provider.xai.note_sub"));
    print_bullet(&crate::i18n::tr("init.provider.xai.note_key"));
    let index = Select::new()
        .with_prompt_key("init.provider.xai.prompt")
        .item_keys(&choice_keys)
        .default(0)
        .interact()?;
    match index {
        0 => Ok(finish_xai_sign_in(state_dir, false).await),
        1 => Ok(finish_xai_sign_in(state_dir, true).await),
        _ => {
            print_bullet(&crate::i18n::tr_args(
                "init.provider.get_api_key_at",
                &[("url", "https://console.x.ai")],
            ));
            let hint = credential_setup_hint("xai");
            print_bullet(&crate::i18n::tr_args("init.provider.add_later", &[("hint", &hint)]));
            let key: String = Input::new()
                .with_prompt_key("init.provider.key_prompt")
                .allow_empty(true)
                .interact_text()?;
            if key.is_empty() {
                let styled_hint = style(credential_setup_hint("xai")).yellow().to_string();
                print_bullet(&crate::i18n::tr_args(
                    "init.provider.skipped_later",
                    &[("hint", &styled_hint)],
                ));
            }
            Ok((key, None))
        }
    }
}

async fn finish_xai_sign_in(state_dir: &Path, device_code: bool) -> (String, Option<String>) {
    match sign_in_xai(state_dir, device_code).await {
        Ok(access_token) => {
            println!(
                "  {} {}",
                style("✓").green().bold(),
                crate::i18n::tr("init.provider.xai.saved")
            );
            (String::new(), Some(access_token))
        }
        Err(error) => {
            let err_text = error.to_string();
            print_bullet(&crate::i18n::tr_args(
                "init.provider.oauth.did_not_finish",
                &[("error", &err_text)],
            ));
            print_bullet(&crate::i18n::tr("init.provider.xai.finish_later"));
            (String::new(), None)
        }
    }
}

async fn sign_in_xai(state_dir: &Path, device_code: bool) -> Result<String> {
    let encrypt = crate::config::Config::load_from_path(&state_dir.join("config.toml"), state_dir.join("workspace"))
        .map(|config| config.secrets.encrypt)
        .unwrap_or(true);
    let auth = crate::auth::AuthService::new(state_dir, encrypt);
    let client = reqwest::Client::new();
    if device_code {
        let device = crate::auth::xai_oauth::start_device_code_flow(&client).await?;
        println!(
            "  {}",
            crate::i18n::tr_args("init.provider.oauth.visit", &[("url", &device.verification_uri)])
        );
        println!(
            "  {}",
            crate::i18n::tr_args("init.provider.oauth.code", &[("code", &device.user_code)])
        );
        if let Some(link) = &device.verification_uri_complete {
            println!(
                "  {}",
                crate::i18n::tr_args("init.provider.oauth.fast_link", &[("url", link)])
            );
        }
        let tokens = crate::auth::xai_oauth::poll_device_code_tokens(&client, &device).await?;
        let access = tokens.access_token.clone();
        auth.store_xai_tokens("default", tokens, true)?;
        return Ok(access);
    }

    let pkce = crate::auth::xai_oauth::generate_pkce();
    let pending = crate::auth::xai_oauth::PendingXaiLogin {
        profile: "default".into(),
        code_verifier: pkce.code_verifier.clone(),
        state: pkce.state.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    crate::auth::xai_oauth::save_pending_login(state_dir, encrypt, &pending)?;
    println!("  {}", crate::i18n::tr("init.provider.oauth.open_approve"));
    println!("  {}", crate::auth::xai_oauth::build_authorize_url(&pkce));
    let code = crate::auth::xai_oauth::receive_loopback_code(&pkce.state, std::time::Duration::from_secs(180)).await?;
    let tokens = crate::auth::xai_oauth::exchange_code_for_tokens(&client, &code, &pkce.code_verifier).await?;
    let access = tokens.access_token.clone();
    auth.store_xai_tokens("default", tokens, true)?;
    crate::auth::xai_oauth::clear_pending_login(state_dir);
    Ok(access)
}

/// The environment variable the daemon itself reads for `name`'s credential,
/// if there is one (ONBOARD-HINT, D-062).
///
/// Provider construction reads `GEMINI_API_KEY` (or `GOOGLE_API_KEY`) for
/// Gemini. Bedrock reads the AWS variables, which its own step explains.
/// Exporting `OPENROUTER_API_KEY` or the like changes nothing for the daemon,
/// the gateway or a channel, so onboarding never suggests one; it points at
/// the configuration or the auth store instead. Model discovery during
/// onboarding reads more ([`provider_credential_env_var`]).
pub(super) fn daemon_credential_env_var(name: &str) -> Option<&'static str> {
    match canonical_provider_name(name) {
        "gemini" => Some("GEMINI_API_KEY"),
        _ => None,
    }
}

/// How onboarding tells the operator to supply `name`'s credential later:
/// only a variable the daemon reads, and always the supported mechanism
/// (`api_key` in config.toml or `prx auth paste-token`).
pub(super) fn credential_setup_hint(name: &str) -> String {
    if canonical_provider_name(name) == "openai-codex" {
        return crate::i18n::tr("init.provider.hint.codex");
    }
    if canonical_provider_name(name) == "xai" {
        let provider = canonical_provider_name(name);
        return crate::i18n::tr_args("init.provider.hint.xai", &[("provider", provider)]);
    }
    daemon_credential_env_var(name).map_or_else(
        || keyless_provider_hint(name),
        |variable| {
            let hint = keyless_provider_hint(name);
            crate::i18n::tr_args("init.provider.hint.env_or", &[("var", variable), ("hint", &hint)])
        },
    )
}

/// How onboarding tells the operator to supply a key later for a provider
/// with no variable of its own (INT-2B a36). Nothing reads a generic
/// `API_KEY`, so the key goes into the configuration or the auth store.
///
/// The command must work when pasted (B2f F-8): the label is shell-quoted
/// when it needs it, and a label that carries URL userinfo is never printed
/// (neither the password nor a redacted spelling, which would register the
/// key under a different identity), so the operator is pointed at the label
/// in config.toml instead.
pub(super) fn keyless_provider_hint(name: &str) -> String {
    let provider = match crate::providers::redact_endpoint_userinfo(name) {
        std::borrow::Cow::Borrowed(_) => shell_quoted(name),
        std::borrow::Cow::Owned(_) => crate::i18n::tr("init.provider.hint.quoted_provider_placeholder"),
    };
    crate::i18n::tr_args("init.provider.hint.keyless", &[("provider", &provider)])
}

/// `value` as one shell word: unchanged when it holds only characters no
/// POSIX shell treats specially, otherwise single-quoted.
pub(super) fn shell_quoted(value: &str) -> String {
    let plain = !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/' | b'@' | b'+' | b'=' | b',')
        });
    if plain {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

/// Local inference runtime options for Tier 5, ordered and filtered for `os`
/// (`std::env::consts::OS`).
pub(super) fn local_runtime_options_for_os(os: &str) -> Vec<(&'static str, &'static str)> {
    match os {
        "macos" => vec![
            ("ollama", "init.provider.opt.ollama"),
            ("omlx", "init.provider.opt.omlx"),
            ("vllm-mlx", "init.provider.opt.vllm_mlx"),
            ("mlx-lm", "init.provider.opt.mlx_lm"),
            ("tensvode", "init.provider.opt.tensvode"),
            ("lmstudio", "init.provider.opt.lmstudio"),
            ("llamacpp", "init.provider.opt.llamacpp"),
            ("docker-model-runner", "init.provider.opt.docker_model_runner"),
            ("exo", "init.provider.opt.exo"),
            ("foundry-local", "init.provider.opt.foundry_local"),
            ("lemonade", "init.provider.opt.lemonade"),
            ("vllm", "init.provider.opt.vllm_macos"),
            ("sglang", "init.provider.opt.sglang_macos"),
        ],
        "linux" => vec![
            ("ollama", "init.provider.opt.ollama"),
            ("vllm", "init.provider.opt.vllm"),
            ("sglang", "init.provider.opt.sglang"),
            ("llamacpp", "init.provider.opt.llamacpp"),
            ("tensvode", "init.provider.opt.tensvode"),
            ("lmstudio", "init.provider.opt.lmstudio"),
            ("docker-model-runner", "init.provider.opt.docker_model_runner"),
            ("lemonade", "init.provider.opt.lemonade"),
            ("foundry-local", "init.provider.opt.foundry_local"),
            ("exo", "init.provider.opt.exo"),
        ],
        "windows" => vec![
            ("ollama", "init.provider.opt.ollama"),
            ("lmstudio", "init.provider.opt.lmstudio"),
            ("llamacpp", "init.provider.opt.llamacpp"),
            ("tensvode", "init.provider.opt.tensvode"),
            ("foundry-local", "init.provider.opt.foundry_local"),
            ("lemonade", "init.provider.opt.lemonade"),
            ("docker-model-runner", "init.provider.opt.docker_model_runner"),
            ("exo", "init.provider.opt.exo"),
            ("vllm", "init.provider.opt.vllm_windows"),
            ("sglang", "init.provider.opt.sglang_windows"),
        ],
        _ => vec![
            ("ollama", "init.provider.opt.ollama"),
            ("llamacpp", "init.provider.opt.llamacpp"),
            ("tensvode", "init.provider.opt.tensvode"),
            ("lmstudio", "init.provider.opt.lmstudio"),
            ("docker-model-runner", "init.provider.opt.docker_model_runner"),
            ("foundry-local", "init.provider.opt.foundry_local"),
            ("lemonade", "init.provider.opt.lemonade"),
            ("exo", "init.provider.opt.exo"),
            ("vllm", "init.provider.opt.vllm"),
            ("sglang", "init.provider.opt.sglang"),
        ],
    }
}

/// Display name and canonical default base URL for OpenAI-compatible local
/// runtimes configured via the generic Tier 5 local runtime endpoint flow.
pub(super) fn local_runtime_setup_meta(provider_name: &str) -> Option<(&'static str, &'static str)> {
    match canonical_provider_name(provider_name) {
        "lmstudio" => Some(("LM Studio", crate::providers::LMSTUDIO_DEFAULT_BASE_URL)),
        "vllm" => Some(("vLLM", crate::providers::VLLM_DEFAULT_BASE_URL)),
        "sglang" => Some(("SGLang", crate::providers::SGLANG_DEFAULT_BASE_URL)),
        "docker-model-runner" => Some((
            "Docker Model Runner",
            crate::providers::DOCKER_MODEL_RUNNER_DEFAULT_BASE_URL,
        )),
        "foundry-local" => Some((
            "Microsoft Foundry Local",
            crate::providers::FOUNDRY_LOCAL_DEFAULT_BASE_URL,
        )),
        "lemonade" => Some(("Lemonade", crate::providers::LEMONADE_DEFAULT_BASE_URL)),
        "exo" => Some(("exo", crate::providers::EXO_DEFAULT_BASE_URL)),
        "omlx" => Some(("oMLX", crate::providers::OMLX_DEFAULT_BASE_URL)),
        "vllm-mlx" => Some(("vLLM-MLX", crate::providers::VLLM_MLX_DEFAULT_BASE_URL)),
        "mlx-lm" => Some(("mlx-lm", crate::providers::MLX_LM_DEFAULT_BASE_URL)),
        "tensvode" => Some(("Tensvode", crate::providers::TENSVODE_DEFAULT_BASE_URL)),
        _ => None,
    }
}

fn local_port_labels_for_os(os: &str) -> [(u16, &'static str); 9] {
    if os == "macos" {
        [
            (11434, "Ollama"),
            (18080, "Tensvode"),
            (8000, "oMLX / vLLM-MLX / exo / vLLM"),
            (8080, "llama.cpp / mlx-lm"),
            (1234, "LM Studio"),
            (12434, "Docker Model Runner"),
            (5272, "Foundry Local"),
            (13305, "Lemonade"),
            (30000, "SGLang"),
        ]
    } else {
        [
            (11434, "Ollama"),
            (18080, "Tensvode"),
            (8000, "vLLM / exo"),
            (30000, "SGLang"),
            (8080, "llama.cpp"),
            (1234, "LM Studio"),
            (12434, "Docker Model Runner"),
            (5272, "Foundry Local"),
            (13305, "Lemonade"),
        ]
    }
}

async fn probe_loopback_port(port: u16) -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(150),
        tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)),
    )
    .await
    .is_ok_and(|connect| connect.is_ok())
}

async fn detect_running_local_ports(os: &str) -> Vec<(u16, &'static str)> {
    let entries = local_port_labels_for_os(os);
    let [
        (p0, l0),
        (p1, l1),
        (p2, l2),
        (p3, l3),
        (p4, l4),
        (p5, l5),
        (p6, l6),
        (p7, l7),
        (p8, l8),
    ] = entries;
    let (r0, r1, r2, r3, r4, r5, r6, r7, r8) = tokio::join!(
        probe_loopback_port(p0),
        probe_loopback_port(p1),
        probe_loopback_port(p2),
        probe_loopback_port(p3),
        probe_loopback_port(p4),
        probe_loopback_port(p5),
        probe_loopback_port(p6),
        probe_loopback_port(p7),
        probe_loopback_port(p8),
    );
    [
        (p0, l0, r0),
        (p1, l1, r1),
        (p2, l2, r2),
        (p3, l3, r3),
        (p4, l4, r4),
        (p5, l5, r5),
        (p6, l6, r6),
        (p7, l7, r7),
        (p8, l8, r8),
    ]
    .into_iter()
    .filter_map(|(port, label, open)| open.then_some((port, label)))
    .collect()
}

pub(super) fn provider_supports_keyless_local_usage(provider_name: &str) -> bool {
    matches!(
        canonical_provider_name(provider_name),
        "ollama"
            | "llamacpp"
            | "lmstudio"
            | "vllm"
            | "sglang"
            | "docker-model-runner"
            | "foundry-local"
            | "lemonade"
            | "exo"
            | "omlx"
            | "vllm-mlx"
            | "mlx-lm"
            | "tensvode"
    )
}

pub(super) fn choose_model_level(
    provider: &str,
    model: &str,
) -> Result<std::collections::BTreeMap<String, crate::config::model_settings::ModelSettings>> {
    let release = crate::providers::catalog::ReleaseCatalog::embedded_ref()?;
    let Some(row) = release.model(&crate::providers::ProviderId::of(provider), model) else {
        return Ok(Default::default());
    };
    if row.levels.is_empty() {
        return Ok(Default::default());
    }
    let levels = ["low", "medium", "high"];
    let level_keys = [
        "init.provider.level.low",
        "init.provider.level.medium",
        "init.provider.level.high",
    ];
    let default = levels
        .iter()
        .position(|level| row.default_level.as_deref() == Some(*level))
        .unwrap_or(1);
    let choice = Select::new()
        .with_prompt_key("init.provider.level.prompt")
        .item_keys(&level_keys)
        .default(default)
        .interact()?;
    let level = levels
        .get(choice)
        .ok_or_else(|| anyhow::anyhow!("{}", crate::i18n::tr("init.provider.level.invalid")))?;
    let settings = crate::config::model_settings::ModelSettings {
        level: Some((*level).to_owned()),
        ..Default::default()
    };
    settings.validate(&row.id)?;
    Ok([(row.id.clone(), settings)].into())
}
