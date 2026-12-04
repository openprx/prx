use super::{
    ChannelsConfig, Confirm, DingTalkConfig, DiscordConfig, Duration, IMessageConfig, Input, IrcConfig, LarkConfig,
    LarkReceiveMode, LinqConfig, QQConfig, Result, Select, SlackConfig, StreamMode, TelegramConfig, Value,
    WebhookConfig, WhatsAppConfig, print_bullet, style,
};

// ── Step 3: Channels ────────────────────────────────────────────

#[allow(clippy::too_many_lines)]
// Every channel connection probe below runs its blocking HTTP on a dedicated thread and joins it,
// which keeps `reqwest::blocking` off the Tokio worker that awaits `run_wizard`. The join itself
// still parks that worker for the round trip, and the probe clients carry no timeout.
// Known limit: moving the probes onto `runtime::blocking::spawn_blocking` and giving them explicit
// timeouts would require making `setup_channels` async, which is a separate concern from keeping
// the blocking client off the worker.
pub(super) fn setup_channels() -> Result<ChannelsConfig> {
    print_bullet(&crate::i18n::tr("init.channels.intro_talk"));
    print_bullet(&crate::i18n::tr("init.channels.intro_cli"));
    println!();

    let mut config = ChannelsConfig::default();
    #[derive(Clone, Copy)]
    enum ChannelMenuChoice {
        Telegram,
        Discord,
        Slack,
        IMessage,
        WhatsApp,
        Linq,
        Irc,
        Webhook,
        DingTalk,
        QqOfficial,
        LarkFeishu,
        Done,
    }
    let menu_choices = [
        ChannelMenuChoice::Telegram,
        ChannelMenuChoice::Discord,
        ChannelMenuChoice::Slack,
        ChannelMenuChoice::IMessage,
        ChannelMenuChoice::WhatsApp,
        ChannelMenuChoice::Linq,
        ChannelMenuChoice::Irc,
        ChannelMenuChoice::Webhook,
        ChannelMenuChoice::DingTalk,
        ChannelMenuChoice::QqOfficial,
        ChannelMenuChoice::LarkFeishu,
        ChannelMenuChoice::Done,
    ];

    loop {
        let connected = crate::i18n::tr("init.channels.status.connected");
        let configured = crate::i18n::tr("init.channels.status.configured");
        let connect_bot = crate::i18n::tr("init.channels.desc.connect_bot");
        let options: Vec<String> = menu_choices
            .iter()
            .map(|choice| match choice {
                ChannelMenuChoice::Telegram => format!(
                    "Telegram   {}",
                    if config.telegram.is_some() {
                        connected.as_str()
                    } else {
                        connect_bot.as_str()
                    }
                ),
                ChannelMenuChoice::Discord => format!(
                    "Discord    {}",
                    if config.discord.is_some() {
                        connected.as_str()
                    } else {
                        connect_bot.as_str()
                    }
                ),
                ChannelMenuChoice::Slack => format!(
                    "Slack      {}",
                    if config.slack.is_some() {
                        connected.as_str()
                    } else {
                        connect_bot.as_str()
                    }
                ),
                ChannelMenuChoice::IMessage => format!(
                    "iMessage   {}",
                    if config.imessage.is_some() {
                        configured.clone()
                    } else {
                        crate::i18n::tr("init.channels.desc.macos_only")
                    }
                ),
                ChannelMenuChoice::WhatsApp => format!(
                    "WhatsApp   {}",
                    if config.whatsapp.is_some() {
                        connected.clone()
                    } else {
                        crate::i18n::tr("init.channels.desc.whatsapp")
                    }
                ),
                ChannelMenuChoice::Linq => format!(
                    "Linq       {}",
                    if config.linq.is_some() {
                        connected.clone()
                    } else {
                        crate::i18n::tr("init.channels.desc.linq")
                    }
                ),
                ChannelMenuChoice::Irc => format!(
                    "IRC        {}",
                    if config.irc.is_some() {
                        configured.clone()
                    } else {
                        crate::i18n::tr("init.channels.desc.irc")
                    }
                ),
                ChannelMenuChoice::Webhook => format!(
                    "Webhook    {}",
                    if config.webhook.is_some() {
                        configured.clone()
                    } else {
                        crate::i18n::tr("init.channels.desc.webhook")
                    }
                ),
                ChannelMenuChoice::DingTalk => format!(
                    "DingTalk   {}",
                    if config.dingtalk.is_some() {
                        connected.clone()
                    } else {
                        crate::i18n::tr("init.channels.desc.dingtalk")
                    }
                ),
                ChannelMenuChoice::QqOfficial => format!(
                    "QQ Official {}",
                    if config.qq.is_some() {
                        connected.clone()
                    } else {
                        crate::i18n::tr("init.channels.desc.qq")
                    }
                ),
                ChannelMenuChoice::LarkFeishu => format!(
                    "Lark/Feishu {}",
                    if config.lark.is_some() {
                        connected.clone()
                    } else {
                        crate::i18n::tr("init.channels.desc.lark")
                    }
                ),
                ChannelMenuChoice::Done => crate::i18n::tr("init.channels.menu.done"),
            })
            .collect();

        let selection = Select::new()
            .with_prompt_key("init.channels.menu.prompt")
            .items(&options)
            .default(options.len() - 1)
            .interact()?;

        let choice = menu_choices.get(selection).copied().unwrap_or(ChannelMenuChoice::Done);

        match choice {
            ChannelMenuChoice::Telegram => {
                // ── Telegram ──
                println!();
                println!(
                    "  {} {}",
                    style(crate::i18n::tr("init.channels.telegram.title")).white().bold(),
                    style(crate::i18n::tr("init.channels.telegram.subtitle")).dim()
                );
                print_bullet(&crate::i18n::tr("init.channels.telegram.step1"));
                print_bullet(&crate::i18n::tr("init.channels.telegram.step2"));
                print_bullet(&crate::i18n::tr("init.channels.telegram.step3"));
                println!();

                let token: String = Input::new()
                    .with_prompt_key("init.channels.telegram.token_prompt")
                    .interact_text()?;

                if token.trim().is_empty() {
                    println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                    continue;
                }

                // Test connection (run entirely in separate thread — reqwest::blocking Response
                // must be used and dropped there to avoid "Cannot drop a runtime" panic)
                print!(
                    "  {} {} ",
                    style("⏳").dim(),
                    crate::i18n::tr("init.channels.testing_connection")
                );
                let token_clone = token.clone();
                let thread_result = std::thread::spawn(move || {
                    let client = reqwest::blocking::Client::new();
                    let url = format!("https://api.telegram.org/bot{token_clone}/getMe");
                    let resp = client.get(&url).send().map_err(reqwest::Error::without_url)?;
                    let ok = resp.status().is_success();
                    let data: serde_json::Value = resp.json().unwrap_or_default();
                    let bot_name = data
                        .get("result")
                        .and_then(|r| r.get("username"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("unknown")
                        .to_string();
                    Ok::<_, reqwest::Error>((ok, bot_name))
                })
                .join();
                match thread_result {
                    Ok(Ok((true, bot_name))) => {
                        println!(
                            "\r  {} {}        ",
                            style("[ok]").green().bold(),
                            crate::i18n::tr_args("init.channels.telegram.connected", &[("bot", &bot_name)])
                        );
                    }
                    _ => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr("init.channels.connection_failed_token_retry")
                        );
                        continue;
                    }
                }

                print_bullet(&crate::i18n::tr("init.channels.telegram.allowlist_note1"));
                print_bullet(&crate::i18n::tr("init.channels.telegram.allowlist_note2"));
                print_bullet(&crate::i18n::tr("init.channels.use_star_testing"));

                let users_str: String = Input::new()
                    .with_prompt_key("init.channels.telegram.allowlist_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let allowed_users = if users_str.trim() == "*" {
                    vec!["*".into()]
                } else {
                    users_str
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                };

                if allowed_users.is_empty() {
                    println!(
                        "  {} {}",
                        style("[warn]").yellow().bold(),
                        crate::i18n::tr("init.channels.telegram.allowlist_empty_warn")
                    );
                }

                config.telegram = Some(TelegramConfig {
                    bot_token: token,
                    allowed_users,
                    stream_mode: StreamMode::default(),
                    draft_update_interval_ms: 1000,
                    interrupt_on_new_message: false,
                    mention_only: false,
                    group_reply_mode: None,
                });
            }
            ChannelMenuChoice::Discord => {
                // ── Discord ──
                println!();
                println!(
                    "  {} {}",
                    style(crate::i18n::tr("init.channels.discord.title")).white().bold(),
                    style(crate::i18n::tr("init.channels.discord.subtitle")).dim()
                );
                print_bullet(&crate::i18n::tr("init.channels.discord.step1"));
                print_bullet(&crate::i18n::tr("init.channels.discord.step2"));
                print_bullet(&crate::i18n::tr("init.channels.discord.step3"));
                print_bullet(&crate::i18n::tr("init.channels.discord.step4"));
                println!();

                let token: String = Input::new()
                    .with_prompt_key("init.channels.discord.token_prompt")
                    .interact_text()?;

                if token.trim().is_empty() {
                    println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                    continue;
                }

                // Test connection (run entirely in separate thread — Response must be used/dropped there)
                print!(
                    "  {} {} ",
                    style("⏳").dim(),
                    crate::i18n::tr("init.channels.testing_connection")
                );
                let token_clone = token.clone();
                let thread_result = std::thread::spawn(move || {
                    let client = reqwest::blocking::Client::new();
                    let resp = client
                        .get("https://discord.com/api/v10/users/@me")
                        .header("Authorization", format!("Bot {token_clone}"))
                        .send()
                        .map_err(reqwest::Error::without_url)?;
                    let ok = resp.status().is_success();
                    let data: serde_json::Value = resp.json().unwrap_or_default();
                    let bot_name = data
                        .get("username")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("unknown")
                        .to_string();
                    Ok::<_, reqwest::Error>((ok, bot_name))
                })
                .join();
                match thread_result {
                    Ok(Ok((true, bot_name))) => {
                        println!(
                            "\r  {} {}        ",
                            style("[ok]").green().bold(),
                            crate::i18n::tr_args("init.channels.discord.connected", &[("bot", &bot_name)])
                        );
                    }
                    _ => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr("init.channels.connection_failed_token_retry")
                        );
                        continue;
                    }
                }

                let guild: String = Input::new()
                    .with_prompt_key("init.channels.discord.guild_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                print_bullet(&crate::i18n::tr("init.channels.discord.allowlist_note1"));
                print_bullet(&crate::i18n::tr("init.channels.discord.allowlist_note2"));
                print_bullet(&crate::i18n::tr("init.channels.use_star_testing"));

                let allowed_users_str: String = Input::new()
                    .with_prompt_key("init.channels.discord.allowlist_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let allowed_users = if allowed_users_str.trim().is_empty() {
                    vec![]
                } else {
                    allowed_users_str
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                };

                if allowed_users.is_empty() {
                    println!(
                        "  {} {}",
                        style("[warn]").yellow().bold(),
                        crate::i18n::tr("init.channels.discord.allowlist_empty_warn")
                    );
                }

                config.discord = Some(DiscordConfig {
                    bot_token: token,
                    guild_id: if guild.is_empty() { None } else { Some(guild) },
                    allowed_users,
                    listen_to_bots: false,
                    mention_only: false,
                    group_reply_mode: None,
                });
            }
            ChannelMenuChoice::Slack => {
                // ── Slack ──
                println!();
                println!(
                    "  {} {}",
                    style(crate::i18n::tr("init.channels.slack.title")).white().bold(),
                    style(crate::i18n::tr("init.channels.slack.subtitle")).dim()
                );
                print_bullet(&crate::i18n::tr("init.channels.slack.step1"));
                print_bullet(&crate::i18n::tr("init.channels.slack.step2"));
                print_bullet(&crate::i18n::tr("init.channels.slack.step3"));
                println!();

                let token: String = Input::new()
                    .with_prompt_key("init.channels.slack.token_prompt")
                    .interact_text()?;

                if token.trim().is_empty() {
                    println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                    continue;
                }

                // Test connection (run entirely in separate thread — Response must be used/dropped there)
                print!(
                    "  {} {} ",
                    style("⏳").dim(),
                    crate::i18n::tr("init.channels.testing_connection")
                );
                let token_clone = token.clone();
                let thread_result = std::thread::spawn(move || {
                    let client = reqwest::blocking::Client::new();
                    let resp = client
                        .get("https://slack.com/api/auth.test")
                        .bearer_auth(&token_clone)
                        .send()
                        .map_err(reqwest::Error::without_url)?;
                    let ok = resp.status().is_success();
                    let data: serde_json::Value = resp.json().unwrap_or_default();
                    let api_ok = data.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false);
                    let team = data
                        .get("team")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("unknown")
                        .to_string();
                    let err = data
                        .get("error")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("unknown error")
                        .to_string();
                    Ok::<_, reqwest::Error>((ok, api_ok, team, err))
                })
                .join();
                match thread_result {
                    Ok(Ok((true, true, team, _))) => {
                        println!(
                            "\r  {} {}        ",
                            style("[ok]").green().bold(),
                            crate::i18n::tr_args("init.channels.slack.connected", &[("team", &team)])
                        );
                    }
                    Ok(Ok((true, false, _, err))) => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr_args("init.channels.slack.api_error", &[("error", &err)])
                        );
                        continue;
                    }
                    _ => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr("init.channels.connection_failed_token")
                        );
                        continue;
                    }
                }

                let app_token: String = Input::new()
                    .with_prompt_key("init.channels.slack.app_token_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let channel: String = Input::new()
                    .with_prompt_key("init.channels.slack.channel_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                print_bullet(&crate::i18n::tr("init.channels.slack.allowlist_note1"));
                print_bullet(&crate::i18n::tr("init.channels.slack.allowlist_note2"));
                print_bullet(&crate::i18n::tr("init.channels.use_star_testing"));

                let allowed_users_str: String = Input::new()
                    .with_prompt_key("init.channels.slack.allowlist_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let allowed_users = if allowed_users_str.trim().is_empty() {
                    vec![]
                } else {
                    allowed_users_str
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                };

                if allowed_users.is_empty() {
                    println!(
                        "  {} {}",
                        style("[warn]").yellow().bold(),
                        crate::i18n::tr("init.channels.slack.allowlist_empty_warn")
                    );
                }

                config.slack = Some(SlackConfig {
                    bot_token: token,
                    app_token: if app_token.is_empty() { None } else { Some(app_token) },
                    channel_id: if channel.is_empty() { None } else { Some(channel) },
                    allowed_users,
                    mention_only: false,
                });
            }
            ChannelMenuChoice::IMessage => {
                // ── iMessage ──
                println!();
                println!(
                    "  {} {}",
                    style(crate::i18n::tr("init.channels.imessage.title")).white().bold(),
                    style(crate::i18n::tr("init.channels.imessage.subtitle")).dim()
                );

                if !cfg!(target_os = "macos") {
                    println!(
                        "  {} {}",
                        style("[warn]").yellow().bold(),
                        crate::i18n::tr("init.channels.imessage.macos_only_warn")
                    );
                    continue;
                }

                print_bullet(&crate::i18n::tr("init.channels.imessage.note1"));
                print_bullet(&crate::i18n::tr("init.channels.imessage.note2"));
                println!();

                let contacts_str: String = Input::new()
                    .with_prompt_key("init.channels.imessage.contacts_prompt")
                    .default("*".into())
                    .interact_text()?;

                let allowed_contacts = if contacts_str.trim() == "*" {
                    vec!["*".into()]
                } else {
                    contacts_str.split(',').map(|s| s.trim().to_string()).collect()
                };

                config.imessage = Some(IMessageConfig {
                    allowed_contacts,
                    mention_only: false,
                });
                let styled_contacts = style(&contacts_str).color256(79).to_string();
                println!(
                    "  {} {}",
                    style("[ok]").green().bold(),
                    crate::i18n::tr_args("init.channels.imessage.configured", &[("contacts", &styled_contacts)])
                );
            }
            ChannelMenuChoice::WhatsApp => {
                // ── WhatsApp ──
                println!();
                println!(
                    "  {}",
                    style(crate::i18n::tr("init.channels.whatsapp.title")).white().bold()
                );

                let mode_keys = ["init.channels.whatsapp.mode_web", "init.channels.whatsapp.mode_cloud"];
                let mode_idx = Select::new()
                    .with_prompt_key("init.channels.whatsapp.mode_prompt")
                    .item_keys(&mode_keys)
                    .default(0)
                    .interact()?;

                if mode_idx == 0 {
                    println!(
                        "  {}",
                        style(crate::i18n::tr("init.channels.whatsapp.mode_label_web")).dim()
                    );
                    print_bullet(&crate::i18n::tr("init.channels.whatsapp.web_step1"));
                    print_bullet(&crate::i18n::tr("init.channels.whatsapp.web_step2"));
                    print_bullet(&crate::i18n::tr("init.channels.whatsapp.web_step3"));
                    println!();

                    let session_path: String = Input::new()
                        .with_prompt_key("init.channels.whatsapp.session_path_prompt")
                        .default("~/.openprx/state/whatsapp-web/session.db".into())
                        .interact_text()?;

                    if session_path.trim().is_empty() {
                        println!(
                            "  {} {}",
                            style("→").dim(),
                            crate::i18n::tr("init.channels.whatsapp.skipped_session_path")
                        );
                        continue;
                    }

                    let pair_phone: String = Input::new()
                        .with_prompt_key("init.channels.whatsapp.pair_phone_prompt")
                        .allow_empty(true)
                        .interact_text()?;

                    let pair_code: String = if pair_phone.trim().is_empty() {
                        String::new()
                    } else {
                        Input::new()
                            .with_prompt_key("init.channels.whatsapp.pair_code_prompt")
                            .allow_empty(true)
                            .interact_text()?
                    };

                    let users_str: String = Input::new()
                        .with_prompt_key("init.channels.whatsapp.phones_prompt")
                        .default("*".into())
                        .interact_text()?;

                    let allowed_numbers = if users_str.trim() == "*" {
                        vec!["*".into()]
                    } else {
                        users_str.split(',').map(|s| s.trim().to_string()).collect()
                    };

                    config.whatsapp = Some(WhatsAppConfig {
                        access_token: None,
                        phone_number_id: None,
                        verify_token: None,
                        app_secret: None,
                        session_path: Some(session_path.trim().to_string()),
                        pair_phone: (!pair_phone.trim().is_empty()).then(|| pair_phone.trim().to_string()),
                        pair_code: (!pair_code.trim().is_empty()).then(|| pair_code.trim().to_string()),
                        allowed_numbers,
                        dm_policy: crate::config::schema::DmPolicy::default(),
                        group_policy: crate::config::schema::GroupPolicy::default(),
                        group_allow_from: Vec::new(),
                        mention_only: false,
                        // Group smart-reply: default (None) derives MentionOnly/Off
                        // from `mention_only`. Set `group_reply_mode = "smart"` in
                        // config.toml to enable model-decided group replies.
                        group_reply_mode: None,
                        ws_url: None,
                        read_pool_size: None,
                    });

                    println!(
                        "  {} {}",
                        style("[ok]").green().bold(),
                        crate::i18n::tr("init.channels.whatsapp.web_saved")
                    );
                    continue;
                }

                println!(
                    "  {}",
                    style(crate::i18n::tr("init.channels.whatsapp.mode_label_cloud")).dim()
                );
                print_bullet(&crate::i18n::tr("init.channels.whatsapp.cloud_step1"));
                print_bullet(&crate::i18n::tr("init.channels.whatsapp.cloud_step2"));
                print_bullet(&crate::i18n::tr("init.channels.whatsapp.cloud_step3"));
                print_bullet(&crate::i18n::tr("init.channels.whatsapp.cloud_step4"));
                println!();

                let access_token: String = Input::new()
                    .with_prompt_key("init.channels.whatsapp.access_token_prompt")
                    .interact_text()?;

                if access_token.trim().is_empty() {
                    println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                    continue;
                }

                let phone_number_id: String = Input::new()
                    .with_prompt_key("init.channels.whatsapp.phone_id_prompt")
                    .interact_text()?;

                if phone_number_id.trim().is_empty() {
                    println!(
                        "  {} {}",
                        style("→").dim(),
                        crate::i18n::tr("init.channels.whatsapp.skipped_phone_id")
                    );
                    continue;
                }

                let verify_token: String = Input::new()
                    .with_prompt_key("init.channels.whatsapp.verify_token_prompt")
                    .default("openprx-whatsapp-verify".into())
                    .interact_text()?;

                // Test connection (run entirely in separate thread — Response must be used/dropped there)
                print!(
                    "  {} {} ",
                    style("⏳").dim(),
                    crate::i18n::tr("init.channels.testing_connection")
                );
                let phone_number_id_clone = phone_number_id.clone();
                let access_token_clone = access_token.clone();
                let thread_result = std::thread::spawn(move || {
                    let client = reqwest::blocking::Client::new();
                    let url = format!("https://graph.facebook.com/v18.0/{}", phone_number_id_clone.trim());
                    let resp = client
                        .get(&url)
                        .header("Authorization", format!("Bearer {}", access_token_clone.trim()))
                        .send()
                        .map_err(reqwest::Error::without_url)?;
                    Ok::<_, reqwest::Error>(resp.status().is_success())
                })
                .join();
                match thread_result {
                    Ok(Ok(true)) => {
                        println!(
                            "\r  {} {}        ",
                            style("[ok]").green().bold(),
                            crate::i18n::tr("init.channels.whatsapp.connected")
                        );
                    }
                    _ => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr("init.channels.whatsapp.connection_failed")
                        );
                        continue;
                    }
                }

                let users_str: String = Input::new()
                    .with_prompt_key("init.channels.whatsapp.phones_prompt")
                    .default("*".into())
                    .interact_text()?;

                let allowed_numbers = if users_str.trim() == "*" {
                    vec!["*".into()]
                } else {
                    users_str.split(',').map(|s| s.trim().to_string()).collect()
                };

                config.whatsapp = Some(WhatsAppConfig {
                    access_token: Some(access_token.trim().to_string()),
                    phone_number_id: Some(phone_number_id.trim().to_string()),
                    verify_token: Some(verify_token.trim().to_string()),
                    app_secret: None,
                    session_path: None,
                    pair_phone: None,
                    pair_code: None,
                    allowed_numbers,
                    dm_policy: crate::config::schema::DmPolicy::default(),
                    group_policy: crate::config::schema::GroupPolicy::default(),
                    group_allow_from: Vec::new(),
                    mention_only: false,
                    // Group smart-reply: default (None) derives MentionOnly/Off
                    // from `mention_only`. Set `group_reply_mode = "smart"` in
                    // config.toml to enable model-decided group replies.
                    group_reply_mode: None,
                    ws_url: None,
                    read_pool_size: None,
                });
            }
            ChannelMenuChoice::Linq => {
                // ── Linq ──
                println!();
                println!(
                    "  {} {}",
                    style(crate::i18n::tr("init.channels.linq.title")).white().bold(),
                    style(crate::i18n::tr("init.channels.desc.linq")).dim()
                );
                print_bullet(&crate::i18n::tr("init.channels.linq.step1"));
                print_bullet(&crate::i18n::tr("init.channels.linq.step2"));
                print_bullet(&crate::i18n::tr("init.channels.linq.step3"));
                println!();

                let api_token: String = Input::new()
                    .with_prompt_key("init.channels.linq.token_prompt")
                    .interact_text()?;

                if api_token.trim().is_empty() {
                    println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                    continue;
                }

                let from_phone: String = Input::new()
                    .with_prompt_key("init.channels.linq.from_phone_prompt")
                    .interact_text()?;

                if from_phone.trim().is_empty() {
                    println!(
                        "  {} {}",
                        style("→").dim(),
                        crate::i18n::tr("init.channels.linq.skipped_phone")
                    );
                    continue;
                }

                // Test connection
                print!(
                    "  {} {} ",
                    style("⏳").dim(),
                    crate::i18n::tr("init.channels.testing_connection")
                );
                let api_token_clone = api_token.clone();
                let thread_result = std::thread::spawn(move || {
                    let client = reqwest::blocking::Client::new();
                    let url = "https://api.linqapp.com/api/partner/v3/phonenumbers";
                    let resp = client
                        .get(url)
                        .header("Authorization", format!("Bearer {}", api_token_clone.trim()))
                        .send()
                        .map_err(reqwest::Error::without_url)?;
                    Ok::<_, reqwest::Error>(resp.status().is_success())
                })
                .join();
                match thread_result {
                    Ok(Ok(true)) => {
                        println!(
                            "\r  {} {}              ",
                            style("[ok]").green().bold(),
                            crate::i18n::tr("init.channels.linq.connected")
                        );
                    }
                    _ => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr("init.channels.linq.connection_failed")
                        );
                        continue;
                    }
                }

                let users_str: String = Input::new()
                    .with_prompt_key("init.channels.linq.senders_prompt")
                    .default("*".into())
                    .interact_text()?;

                let allowed_senders = if users_str.trim() == "*" {
                    vec!["*".into()]
                } else {
                    users_str.split(',').map(|s| s.trim().to_string()).collect()
                };

                let signing_secret: String = Input::new()
                    .with_prompt_key("init.channels.linq.signing_secret_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                config.linq = Some(LinqConfig {
                    api_token: api_token.trim().to_string(),
                    from_phone: from_phone.trim().to_string(),
                    signing_secret: if signing_secret.trim().is_empty() {
                        None
                    } else {
                        Some(signing_secret.trim().to_string())
                    },
                    allowed_senders,
                    mention_only: false,
                });
            }
            ChannelMenuChoice::Irc => {
                // ── IRC ──
                println!();
                println!(
                    "  {} {}",
                    style(crate::i18n::tr("init.channels.irc.title")).white().bold(),
                    style(crate::i18n::tr("init.channels.desc.irc")).dim()
                );
                print_bullet(&crate::i18n::tr("init.channels.irc.note1"));
                print_bullet(&crate::i18n::tr("init.channels.irc.note2"));
                println!();

                let server: String = Input::new()
                    .with_prompt_key("init.channels.irc.server_prompt")
                    .interact_text()?;

                if server.trim().is_empty() {
                    println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                    continue;
                }

                let port_str: String = Input::new()
                    .with_prompt_key("init.channels.port_prompt")
                    .default("6697".into())
                    .interact_text()?;

                let port: u16 = port_str.trim().parse().unwrap_or_else(|_| {
                    println!(
                        "  {} {}",
                        style("→").dim(),
                        crate::i18n::tr("init.channels.irc.invalid_port")
                    );
                    6697
                });

                let nickname: String = Input::new()
                    .with_prompt_key("init.channels.irc.nick_prompt")
                    .interact_text()?;

                if nickname.trim().is_empty() {
                    println!(
                        "  {} {}",
                        style("→").dim(),
                        crate::i18n::tr("init.channels.irc.skipped_nick")
                    );
                    continue;
                }

                let channels_str: String = Input::new()
                    .with_prompt_key("init.channels.irc.channels_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let channels = if channels_str.trim().is_empty() {
                    vec![]
                } else {
                    channels_str
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                };

                print_bullet(&crate::i18n::tr("init.channels.irc.allowlist_note1"));
                print_bullet(&crate::i18n::tr("init.channels.irc.allowlist_note2"));

                let users_str: String = Input::new()
                    .with_prompt_key("init.channels.irc.allowlist_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let allowed_users = if users_str.trim() == "*" {
                    vec!["*".into()]
                } else {
                    users_str
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                };

                if allowed_users.is_empty() {
                    print_bullet(&crate::i18n::tr("init.channels.irc.allowlist_empty_warn"));
                }

                println!();
                print_bullet(&crate::i18n::tr("init.channels.irc.optional_auth"));

                let server_password: String = Input::new()
                    .with_prompt_key("init.channels.irc.server_pass_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let nickserv_password: String = Input::new()
                    .with_prompt_key("init.channels.irc.nickserv_pass_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let sasl_password: String = Input::new()
                    .with_prompt_key("init.channels.irc.sasl_pass_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let verify_tls: bool = Confirm::new()
                    .with_prompt_key("init.channels.irc.verify_tls_prompt")
                    .default(true)
                    .interact()?;

                let styled_nick = style(&nickname).color256(79).to_string();
                let styled_server = style(&server).color256(79).to_string();
                let styled_port = style(port).color256(79).to_string();
                println!(
                    "  {} {}",
                    style("[ok]").green().bold(),
                    crate::i18n::tr_args(
                        "init.channels.irc.configured",
                        &[
                            ("nick", &styled_nick),
                            ("server", &styled_server),
                            ("port", &styled_port)
                        ],
                    )
                );

                config.irc = Some(IrcConfig {
                    server: server.trim().to_string(),
                    port,
                    nickname: nickname.trim().to_string(),
                    username: None,
                    channels,
                    allowed_users,
                    server_password: if server_password.trim().is_empty() {
                        None
                    } else {
                        Some(server_password.trim().to_string())
                    },
                    nickserv_password: if nickserv_password.trim().is_empty() {
                        None
                    } else {
                        Some(nickserv_password.trim().to_string())
                    },
                    sasl_password: if sasl_password.trim().is_empty() {
                        None
                    } else {
                        Some(sasl_password.trim().to_string())
                    },
                    verify_tls: Some(verify_tls),
                    mention_only: false,
                });
            }
            ChannelMenuChoice::Webhook => {
                // ── Webhook ──
                println!();
                println!(
                    "  {} {}",
                    style(crate::i18n::tr("init.channels.webhook.title")).white().bold(),
                    style(crate::i18n::tr("init.channels.webhook.subtitle")).dim()
                );

                let port: String = Input::new()
                    .with_prompt_key("init.channels.port_prompt")
                    .default("8080".into())
                    .interact_text()?;

                let secret: String = Input::new()
                    .with_prompt_key("init.channels.webhook.secret_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                config.webhook = Some(WebhookConfig {
                    port: port.parse().unwrap_or(8080),
                    secret: if secret.is_empty() { None } else { Some(secret) },
                });
                let styled_port = style(&port).color256(79).to_string();
                println!(
                    "  {} {}",
                    style("[ok]").green().bold(),
                    crate::i18n::tr_args("init.channels.webhook.configured", &[("port", &styled_port)])
                );
            }
            ChannelMenuChoice::DingTalk => {
                // ── DingTalk ──
                println!();
                println!(
                    "  {} {}",
                    style(crate::i18n::tr("init.channels.dingtalk.title")).white().bold(),
                    style(crate::i18n::tr("init.channels.desc.dingtalk")).dim()
                );
                print_bullet(&crate::i18n::tr("init.channels.dingtalk.step1"));
                print_bullet(&crate::i18n::tr("init.channels.dingtalk.step2"));
                print_bullet(&crate::i18n::tr("init.channels.dingtalk.step3"));
                println!();

                let client_id: String = Input::new()
                    .with_prompt_key("init.channels.dingtalk.client_id_prompt")
                    .interact_text()?;

                if client_id.trim().is_empty() {
                    println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                    continue;
                }

                let client_secret: String = Input::new()
                    .with_prompt_key("init.channels.dingtalk.client_secret_prompt")
                    .interact_text()?;

                // Test connection (run entirely in a separate thread — reqwest::blocking enters and
                // drops its own runtime, which must not happen on a Tokio worker)
                print!(
                    "  {} {} ",
                    style("⏳").dim(),
                    crate::i18n::tr("init.channels.testing_connection")
                );
                let probe_client_id = client_id.clone();
                let probe_client_secret = client_secret.clone();
                let thread_result = std::thread::spawn(move || {
                    let client = reqwest::blocking::Client::new();
                    let body = serde_json::json!({
                        "clientId": probe_client_id,
                        "clientSecret": probe_client_secret,
                    });
                    let resp = client
                        .post("https://api.dingtalk.com/v1.0/gateway/connections/open")
                        .json(&body)
                        .send()
                        .map_err(reqwest::Error::without_url)?;
                    Ok::<_, reqwest::Error>(resp.status().is_success())
                })
                .join();
                match thread_result {
                    Ok(Ok(true)) => {
                        println!(
                            "\r  {} {}        ",
                            style("[ok]").green().bold(),
                            crate::i18n::tr("init.channels.dingtalk.verified")
                        );
                    }
                    _ => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr("init.channels.connection_failed_credentials")
                        );
                        continue;
                    }
                }

                let users_str: String = Input::new()
                    .with_prompt_key("init.channels.dingtalk.staff_ids_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let allowed_users: Vec<String> = users_str
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();

                config.dingtalk = Some(DingTalkConfig {
                    client_id,
                    client_secret,
                    allowed_users,
                    mention_only: false,
                });
            }
            ChannelMenuChoice::QqOfficial => {
                // ── QQ Official ──
                println!();
                println!(
                    "  {} {}",
                    style(crate::i18n::tr("init.channels.qq.title")).white().bold(),
                    style(crate::i18n::tr("init.channels.qq.subtitle")).dim()
                );
                print_bullet(&crate::i18n::tr("init.channels.qq.step1"));
                print_bullet(&crate::i18n::tr("init.channels.qq.step2"));
                print_bullet(&crate::i18n::tr("init.channels.qq.step3"));
                println!();

                let app_id: String = Input::new()
                    .with_prompt_key("init.channels.app_id_prompt")
                    .interact_text()?;

                if app_id.trim().is_empty() {
                    println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                    continue;
                }

                let app_secret: String = Input::new()
                    .with_prompt_key("init.channels.app_secret_prompt")
                    .interact_text()?;

                // Test connection (run entirely in a separate thread — reqwest::blocking enters and
                // drops its own runtime, which must not happen on a Tokio worker)
                print!(
                    "  {} {} ",
                    style("⏳").dim(),
                    crate::i18n::tr("init.channels.testing_connection")
                );
                let probe_app_id = app_id.clone();
                let probe_app_secret = app_secret.clone();
                let thread_result = std::thread::spawn(move || {
                    let client = reqwest::blocking::Client::new();
                    let body = serde_json::json!({
                        "appId": probe_app_id,
                        "clientSecret": probe_app_secret,
                    });
                    let resp = client
                        .post("https://bots.qq.com/app/getAppAccessToken")
                        .json(&body)
                        .send()
                        .map_err(reqwest::Error::without_url)?;
                    if !resp.status().is_success() {
                        return Ok::<_, reqwest::Error>((false, false));
                    }
                    let data: serde_json::Value = resp.json().unwrap_or_default();
                    Ok((true, data.get("access_token").is_some()))
                })
                .join();
                match thread_result {
                    Ok(Ok((true, true))) => {
                        println!(
                            "\r  {} {}        ",
                            style("[ok]").green().bold(),
                            crate::i18n::tr("init.channels.qq.verified")
                        );
                    }
                    Ok(Ok((true, false))) => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr("init.channels.qq.auth_error")
                        );
                        continue;
                    }
                    _ => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr("init.channels.connection_failed_credentials")
                        );
                        continue;
                    }
                }

                let users_str: String = Input::new()
                    .with_prompt_key("init.channels.qq.users_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let allowed_users: Vec<String> = users_str
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();

                config.qq = Some(QQConfig {
                    app_id,
                    app_secret,
                    allowed_users,
                    mention_only: false,
                });
            }
            ChannelMenuChoice::LarkFeishu => {
                // ── Lark/Feishu ──
                println!();
                println!(
                    "  {} {}",
                    style(crate::i18n::tr("init.channels.lark.title")).white().bold(),
                    style(crate::i18n::tr("init.channels.lark.subtitle")).dim()
                );
                print_bullet(&crate::i18n::tr("init.channels.lark.step1"));
                print_bullet(&crate::i18n::tr("init.channels.lark.step2"));
                print_bullet(&crate::i18n::tr("init.channels.lark.step3"));
                println!();

                let app_id: String = Input::new()
                    .with_prompt_key("init.channels.app_id_prompt")
                    .interact_text()?;
                let app_id = app_id.trim().to_string();

                if app_id.trim().is_empty() {
                    println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                    continue;
                }

                let app_secret: String = Input::new()
                    .with_prompt_key("init.channels.app_secret_prompt")
                    .interact_text()?;
                let app_secret = app_secret.trim().to_string();

                if app_secret.is_empty() {
                    println!(
                        "  {} {}",
                        style("[error]").red().bold(),
                        crate::i18n::tr("init.channels.lark.app_secret_required")
                    );
                    continue;
                }

                let region_keys = ["init.channels.lark.region_feishu", "init.channels.lark.region_lark"];
                let use_feishu = Select::new()
                    .with_prompt_key("init.channels.lark.region_prompt")
                    .item_keys(&region_keys)
                    .default(0)
                    .interact()?
                    == 0;

                // Test connection (run entirely in separate thread — Response must be used/dropped there)
                print!(
                    "  {} {} ",
                    style("⏳").dim(),
                    crate::i18n::tr("init.channels.testing_connection")
                );
                let base_url = if use_feishu {
                    "https://open.feishu.cn/open-apis"
                } else {
                    "https://open.larksuite.com/open-apis"
                };
                let app_id_clone = app_id.clone();
                let app_secret_clone = app_secret.clone();
                let endpoint = format!("{base_url}/auth/v3/tenant_access_token/internal");

                let thread_result = std::thread::spawn(move || {
                    let client = reqwest::blocking::Client::builder()
                        .timeout(Duration::from_secs(8))
                        .connect_timeout(Duration::from_secs(4))
                        .build()
                        .map_err(|err| format!("failed to build HTTP client: {err}"))?;
                    let body = serde_json::json!({
                        "app_id": app_id_clone,
                        "app_secret": app_secret_clone,
                    });

                    let response = client
                        .post(endpoint)
                        .json(&body)
                        .send()
                        .map_err(reqwest::Error::without_url)
                        .map_err(|err| format!("request error: {err}"))?;

                    let status = response.status();
                    let payload: Value = response.json().unwrap_or_default();
                    let has_token = payload
                        .get("tenant_access_token")
                        .and_then(Value::as_str)
                        .is_some_and(|token| !token.trim().is_empty());

                    if status.is_success() && has_token {
                        return Ok::<(), String>(());
                    }

                    let detail = payload
                        .get("msg")
                        .or_else(|| payload.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error");

                    Err(format!("auth rejected ({status}): {detail}"))
                })
                .join();

                match thread_result {
                    Ok(Ok(())) => {
                        println!(
                            "\r  {} {}        ",
                            style("[ok]").green().bold(),
                            crate::i18n::tr("init.channels.lark.verified")
                        );
                    }
                    Ok(Err(reason)) => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr("init.channels.connection_failed_credentials")
                        );
                        println!("    {}", style(reason).dim());
                        continue;
                    }
                    Err(_) => {
                        println!(
                            "\r  {} {}",
                            style("[error]").red().bold(),
                            crate::i18n::tr("init.channels.connection_failed_credentials")
                        );
                        continue;
                    }
                }

                let receive_mode_keys = ["init.channels.lark.mode_ws", "init.channels.lark.mode_webhook"];
                let receive_mode_choice = Select::new()
                    .with_prompt_key("init.channels.lark.receive_mode_prompt")
                    .item_keys(&receive_mode_keys)
                    .default(0)
                    .interact()?;

                let receive_mode = if receive_mode_choice == 0 {
                    LarkReceiveMode::Websocket
                } else {
                    LarkReceiveMode::Webhook
                };

                let verification_token = if receive_mode == LarkReceiveMode::Webhook {
                    let token: String = Input::new()
                        .with_prompt_key("init.channels.lark.verify_token_prompt")
                        .allow_empty(true)
                        .interact_text()?;
                    if token.is_empty() { None } else { Some(token) }
                } else {
                    None
                };

                if receive_mode == LarkReceiveMode::Webhook && verification_token.is_none() {
                    println!(
                        "  {} {}",
                        style("[warn]").yellow().bold(),
                        crate::i18n::tr("init.channels.lark.verify_token_empty_warn")
                    );
                }

                let port = if receive_mode == LarkReceiveMode::Webhook {
                    let p: String = Input::new()
                        .with_prompt_key("init.channels.lark.webhook_port_prompt")
                        .default("8080".into())
                        .interact_text()?;
                    Some(p.parse().unwrap_or(8080))
                } else {
                    None
                };

                let users_str: String = Input::new()
                    .with_prompt_key("init.channels.lark.users_prompt")
                    .allow_empty(true)
                    .interact_text()?;

                let allowed_users: Vec<String> = users_str
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();

                if allowed_users.is_empty() {
                    println!(
                        "  {} {}",
                        style("[warn]").yellow().bold(),
                        crate::i18n::tr("init.channels.lark.allowlist_empty_warn")
                    );
                }

                config.lark = Some(LarkConfig {
                    app_id,
                    app_secret,
                    verification_token,
                    encrypt_key: None,
                    allowed_users,
                    use_feishu,
                    receive_mode,
                    port,
                    mention_only: false,
                });
            }
            ChannelMenuChoice::Done => break,
        }
        println!();
    }

    // Summary line
    let mut active: Vec<&str> = vec!["CLI"];
    if config.telegram.is_some() {
        active.push("Telegram");
    }
    if config.discord.is_some() {
        active.push("Discord");
    }
    if config.slack.is_some() {
        active.push("Slack");
    }
    if config.imessage.is_some() {
        active.push("iMessage");
    }
    if config.whatsapp.is_some() {
        active.push("WhatsApp");
    }
    if config.linq.is_some() {
        active.push("Linq");
    }
    if config.email.is_some() {
        active.push("Email");
    }
    if config.irc.is_some() {
        active.push("IRC");
    }
    if config.webhook.is_some() {
        active.push("Webhook");
    }
    if config.dingtalk.is_some() {
        active.push("DingTalk");
    }
    if config.qq.is_some() {
        active.push("QQ");
    }
    if config.lark.is_some() {
        active.push("Lark");
    }

    let channels_list = style(active.join(&crate::i18n::tr("format.list"))).green().to_string();
    println!(
        "  {} {}",
        style("✓").green().bold(),
        crate::i18n::tr_args("init.channels.summary", &[("channels", &channels_list)])
    );

    Ok(config)
}
