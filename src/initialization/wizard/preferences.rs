use super::{
    ComposioConfig, Confirm, Input, MemoryConfig, Password, ProjectContext, Result, SecretsConfig, Select,
    backend_key_from_choice, memory_backend_profile, memory_config_defaults_for_backend, print_bullet,
    selectable_memory_backends, style,
};

// ── Step 5: Tool Mode & Security ────────────────────────────────

pub(super) fn setup_tool_mode() -> Result<(ComposioConfig, SecretsConfig)> {
    print_bullet(&crate::i18n::tr("init.preferences.tools.intro_choose"));
    print_bullet(&crate::i18n::tr("init.preferences.change_later"));
    println!();

    let option_keys = [
        "init.preferences.tools.opt.sovereign",
        "init.preferences.tools.opt.composio",
    ];

    let choice = Select::new()
        .with_prompt_key("init.preferences.tools.select_prompt")
        .item_keys(&option_keys)
        .default(0)
        .interact()?;

    let composio_config = if choice == 1 {
        println!();
        println!(
            "  {} {}",
            style(crate::i18n::tr("init.preferences.tools.composio_title"))
                .white()
                .bold(),
            style(crate::i18n::tr("init.preferences.tools.composio_subtitle")).dim()
        );
        print_bullet(&crate::i18n::tr("init.preferences.tools.composio_url"));
        print_bullet(&crate::i18n::tr("init.preferences.tools.composio_local_note"));
        println!();

        let api_key: String = Input::new()
            .with_prompt_key("init.preferences.tools.composio_key_prompt")
            .allow_empty(true)
            .interact_text()?;

        if api_key.trim().is_empty() {
            println!(
                "  {} {}",
                style("→").dim(),
                crate::i18n::tr("init.preferences.tools.composio_skipped")
            );
            ComposioConfig::default()
        } else {
            let status_text = style(crate::i18n::tr("init.common.enabled")).green().to_string();
            println!(
                "  {} {}",
                style("✓").green().bold(),
                crate::i18n::tr_args("init.preferences.tools.composio_enabled", &[("status", &status_text)])
            );
            ComposioConfig {
                api_key: Some(api_key),
                ..ComposioConfig::default()
            }
        }
    } else {
        let mode_text = style(crate::i18n::tr("init.preferences.tools.sovereign_label"))
            .green()
            .to_string();
        println!(
            "  {} {}",
            style("✓").green().bold(),
            crate::i18n::tr_args("init.preferences.tools.sovereign_selected", &[("mode", &mode_text)])
        );
        ComposioConfig::default()
    };

    // ── Encrypted secrets ──
    println!();
    print_bullet(&crate::i18n::tr("init.preferences.secrets.intro_encrypt"));
    print_bullet(&crate::i18n::tr("init.preferences.secrets.intro_keyfile"));

    let encrypt = Confirm::new()
        .with_prompt_key("init.preferences.secrets.encrypt_prompt")
        .default(true)
        .interact()?;

    let secrets_config = SecretsConfig { encrypt };

    if encrypt {
        let status_text = style(crate::i18n::tr("init.preferences.secrets.status_encrypted"))
            .green()
            .to_string();
        println!(
            "  {} {}",
            style("✓").green().bold(),
            crate::i18n::tr_args("init.preferences.secrets.encrypted_ok", &[("status", &status_text)])
        );
    } else {
        let status_text = style(crate::i18n::tr("init.preferences.secrets.status_plaintext"))
            .yellow()
            .to_string();
        println!(
            "  {} {}",
            style("✓").green().bold(),
            crate::i18n::tr_args("init.preferences.secrets.plaintext_ok", &[("status", &status_text)])
        );
    }

    Ok((composio_config, secrets_config))
}

// ── Step 7: Project Context ─────────────────────────────────────

pub(super) fn setup_project_context() -> Result<ProjectContext> {
    print_bullet(&crate::i18n::tr("init.preferences.context.intro_personalize"));
    print_bullet(&crate::i18n::tr("init.preferences.context.intro_defaults"));
    println!();

    let user_name: String = Input::new()
        .with_prompt_key("init.preferences.context.user_name_prompt")
        .default("User".into())
        .interact_text()?;

    let tz_other = crate::i18n::tr("init.preferences.context.tz_other");
    let tz_options = vec![
        "US/Eastern (EST/EDT)".to_string(),
        "US/Central (CST/CDT)".to_string(),
        "US/Mountain (MST/MDT)".to_string(),
        "US/Pacific (PST/PDT)".to_string(),
        "Europe/London (GMT/BST)".to_string(),
        "Europe/Berlin (CET/CEST)".to_string(),
        "Asia/Tokyo (JST)".to_string(),
        "UTC".to_string(),
        tz_other,
    ];

    let tz_idx = Select::new()
        .with_prompt_key("init.preferences.context.tz_prompt")
        .items(&tz_options)
        .default(0)
        .interact()?;

    let timezone = if tz_idx == tz_options.len() - 1 {
        Input::new()
            .with_prompt_key("init.preferences.context.tz_custom_prompt")
            .default("UTC".into())
            .interact_text()?
    } else {
        // Extract the short label before the parenthetical
        tz_options
            .get(tz_idx)
            .and_then(|option| option.split('(').next())
            .unwrap_or("UTC")
            .trim()
            .to_string()
    };

    let agent_name: String = Input::new()
        .with_prompt_key("init.preferences.context.agent_name_prompt")
        .default("OpenPRX".into())
        .interact_text()?;

    let style_keys = [
        "init.preferences.context.style.commander",
        "init.preferences.context.style.direct",
        "init.preferences.context.style.friendly",
        "init.preferences.context.style.professional",
        "init.preferences.context.style.expressive",
        "init.preferences.context.style.technical",
        "init.preferences.context.style.balanced",
        "init.preferences.context.style.custom",
    ];

    let style_idx = Select::new()
        .with_prompt_key("init.preferences.context.style_prompt")
        .item_keys(&style_keys)
        .default(0)
        .interact()?;

    let communication_style = match style_idx {
        0 => "Be candid, sincere, concise, and lightly humorous. Distill results clearly and use 0-2 natural emojis only when they help tone.".to_string(),
        1 => "Be direct and concise. Skip pleasantries. Get to the point.".to_string(),
        2 => "Be friendly, human, and conversational. Show warmth and empathy while staying efficient. Use natural contractions.".to_string(),
        3 => "Be professional and polished. Stay calm, structured, and respectful. Use occasional tone-setting emojis only when appropriate.".to_string(),
        4 => "Be expressive and playful when appropriate. Use relevant emojis naturally (0-2 max), and keep serious topics emoji-light.".to_string(),
        5 => "Be technical and detailed. Thorough explanations, code-first.".to_string(),
        6 => "Adapt to the situation. Default to warm and clear communication; be concise when needed, thorough when it matters.".to_string(),
        _ => Input::new()
            .with_prompt_key("init.preferences.context.style_custom_prompt")
            .default(
                "Be candid, sincere, concise, and lightly humorous. Distill results clearly and use 0-2 natural emojis only when they help tone.".into(),
            )
            .interact_text()?,
    };

    let styled_user = style(&user_name).green().to_string();
    let styled_tz = style(&timezone).green().to_string();
    let styled_agent = style(&agent_name).green().to_string();
    let styled_style = style(&communication_style).green().dim().to_string();
    println!(
        "  {} {}",
        style("✓").green().bold(),
        crate::i18n::tr_args(
            "init.preferences.context.summary",
            &[
                ("user", &styled_user),
                ("tz", &styled_tz),
                ("agent", &styled_agent),
                ("style", &styled_style),
            ],
        )
    );

    Ok(ProjectContext {
        user_name,
        timezone,
        agent_name,
        communication_style,
    })
}

// ── Step 6: Memory Configuration ───────────────────────────────

pub(super) fn setup_memory() -> Result<MemoryConfig> {
    print_bullet(&crate::i18n::tr("init.preferences.memory.intro_choose"));
    print_bullet(&crate::i18n::tr("init.preferences.change_later"));
    println!();

    let backend_keys: Vec<Option<&'static str>> = selectable_memory_backends()
        .iter()
        .map(|backend| match backend.key {
            "sqlite" => Some("init.preferences.memory.backend.sqlite"),
            "lucid" => Some("init.preferences.memory.backend.lucid"),
            "markdown" => Some("init.preferences.memory.backend.markdown"),
            "none" => Some("init.preferences.memory.backend.none"),
            _ => None,
        })
        .collect();

    let choice = if backend_keys.iter().all(Option::is_some) {
        let keys: Vec<&'static str> = backend_keys.into_iter().flatten().collect();
        Select::new()
            .with_prompt_key("init.preferences.memory.select_prompt")
            .item_keys(&keys)
            .default(0)
            .interact()?
    } else {
        let options: Vec<String> = selectable_memory_backends()
            .iter()
            .zip(backend_keys)
            .map(|(backend, key)| key.map_or_else(|| backend.label.to_string(), crate::i18n::tr))
            .collect();
        Select::new()
            .with_prompt_key("init.preferences.memory.select_prompt")
            .items(&options)
            .default(0)
            .interact()?
    };

    let backend = backend_key_from_choice(choice);
    let profile = memory_backend_profile(backend);

    let auto_save = profile.auto_save_default
        && Confirm::new()
            .with_prompt_key("init.preferences.memory.auto_save_prompt")
            .default(true)
            .interact()?;

    let styled_backend = style(backend).green().to_string();
    let auto_save_text = if auto_save {
        crate::i18n::tr("init.common.on")
    } else {
        crate::i18n::tr("init.common.off")
    };
    println!(
        "  {} {}",
        style("✓").green().bold(),
        crate::i18n::tr_args(
            "init.preferences.memory.summary",
            &[("backend", &styled_backend), ("auto_save", &auto_save_text)],
        )
    );

    let mut config = memory_config_defaults_for_backend(backend);
    config.auto_save = auto_save;
    Ok(config)
}

// ── Step 8: Decision plane (CDP-14) ─────────────────────────────

/// Choose the decision backend. The builtin (the default) keeps every
/// decision on this machine and changes nothing. A local System One
/// endpoint is checked by the one decision check before anything is
/// written, and tested locally once the configuration is written. A hosted
/// service needs a credential: it is read hidden, stored as a credential
/// reference and referenced in the same setup; remote processing stays off
/// until `prx decision-engine config set backend.remote_enabled true`.
pub(super) fn setup_decision_plane() -> Result<
    Option<(
        crate::decision_engine_cli::DecisionSetup,
        Option<crate::config::manage::credentials::SecretString>,
    )>,
> {
    print_bullet(&crate::i18n::tr("init.preferences.decision.intro_what"));
    print_bullet(&crate::i18n::tr("init.preferences.decision.intro_builtin"));
    println!();
    let option_keys = [
        "init.preferences.decision.opt.builtin",
        "init.preferences.decision.opt.local",
        "init.preferences.decision.opt.hosted",
    ];
    let choice = Select::new()
        .with_prompt_key("init.preferences.decision.select_prompt")
        .item_keys(&option_keys)
        .default(0)
        .interact()?;
    match choice {
        1 => {
            let endpoint: String = Input::new()
                .with_prompt_key("init.preferences.decision.endpoint_prompt")
                .interact_text()?;
            let model: String = Input::new()
                .with_prompt_key("init.preferences.decision.model_prompt")
                .interact_text()?;
            let enable = Confirm::new()
                .with_prompt_key("init.preferences.decision.enable_prompt")
                .default(true)
                .interact()?;
            let setup = crate::decision_engine_cli::DecisionSetup {
                kind: crate::config::schema::decision_engine::BackendKind::CompatibleHttp,
                endpoint: Some(endpoint.trim().to_string()),
                model: Some(model.trim().to_string()),
                enable,
            };
            setup.check()?;
            Ok(Some((setup, None)))
        }
        2 => {
            print_bullet(&crate::i18n::tr("init.preferences.decision.hosted_note_1"));
            print_bullet(&crate::i18n::tr("init.preferences.decision.hosted_note_2"));
            let kinds = [
                crate::config::schema::decision_engine::BackendKind::TypeSafe,
                crate::config::schema::decision_engine::BackendKind::OpenRouter,
            ];
            let kind_keys = [
                "init.preferences.decision.hosted.typesafe",
                "init.preferences.decision.hosted.openrouter",
            ];
            let kind = Select::new()
                .with_prompt_key("init.preferences.decision.hosted_prompt")
                .item_keys(&kind_keys)
                .default(0)
                .interact()?;
            let kind = kinds
                .get(kind)
                .copied()
                .unwrap_or(crate::config::schema::decision_engine::BackendKind::TypeSafe);
            let model: String = Input::new()
                .with_prompt_key("init.preferences.decision.model_prompt")
                .interact_text()?;
            let enable = Confirm::new()
                .with_prompt_key("init.preferences.decision.enable_prompt")
                .default(true)
                .interact()?;
            let secret = crate::config::manage::credentials::SecretString::new(
                Password::new()
                    .with_prompt_key("init.preferences.decision.credential_prompt")
                    .interact()?,
            );
            if secret.expose().trim().is_empty() {
                println!(
                    "  {} {}",
                    style("→").dim(),
                    crate::i18n::tr("init.preferences.decision.no_credential")
                );
                return Ok(None);
            }
            let setup = crate::decision_engine_cli::DecisionSetup {
                kind,
                endpoint: None,
                model: Some(model.trim().to_string()),
                enable,
            };
            setup.check_hosted()?;
            Ok(Some((setup, Some(secret))))
        }
        _ => Ok(None),
    }
}
