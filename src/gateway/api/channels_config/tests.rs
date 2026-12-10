#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

use super::super::test_support::{at, json, serve_config};
use crate::channels::email_channel::EmailConfig;
use crate::config::schema::{
    DingTalkConfig, DiscordConfig, IMessageConfig, IrcConfig, LarkConfig, LarkReceiveMode, MattermostConfig,
    NextcloudTalkConfig, QQConfig, SignalConfig, SlackConfig, StreamMode, TelegramConfig, WebhookConfig,
    WhatsAppConfig,
};
use reqwest::Method;
use serde_json::json;

const ALL_SECRET_FIELDS: &[&str] = &[
    "bot_token",
    "app_token",
    "app_secret",
    "client_secret",
    "encrypt_key",
    "verification_token",
    "secret",
    "webhook_secret",
    "access_token",
    "verify_token",
    "password",
    "server_password",
    "nickserv_password",
    "sasl_password",
];

#[tokio::test]
async fn get_channels_config_lists_all_14_and_never_leaks_secrets() {
    let sentinels = [
        "tg-secret-sentinel-01",
        "lark-app-secret-sentinel-02",
        "lark-encrypt-key-sentinel-03",
        "lark-verify-token-sentinel-04",
        "dingtalk-client-secret-sentinel-05",
        "qq-app-secret-sentinel-06",
        "discord-bot-token-sentinel-07",
        "slack-bot-token-sentinel-08",
        "slack-app-token-sentinel-09",
        "wa-access-token-sentinel-10",
        "wa-verify-token-sentinel-11",
        "wa-app-secret-sentinel-12",
        "webhook-secret-sentinel-13",
        "mm-bot-token-sentinel-14",
        "nc-app-token-sentinel-15",
        "nc-webhook-secret-sentinel-16",
        "email-password-sentinel-17",
        "irc-server-pass-sentinel-18",
        "irc-nickserv-pass-sentinel-19",
        "irc-sasl-pass-sentinel-20",
    ];

    let served = serve_config(|cfg| {
        cfg.channels_config.telegram = Some(TelegramConfig {
            bot_token: sentinels[0].into(),
            allowed_users: vec!["10001".into()],
            stream_mode: StreamMode::Partial,
            draft_update_interval_ms: 500,
            interrupt_on_new_message: true,
            mention_only: true,
            group_reply_mode: None,
        });
        cfg.channels_config.lark = Some(LarkConfig {
            app_id: "cli_test_app".into(),
            app_secret: sentinels[1].into(),
            encrypt_key: Some(sentinels[2].into()),
            verification_token: Some(sentinels[3].into()),
            allowed_users: vec!["*".into()],
            use_feishu: true,
            receive_mode: LarkReceiveMode::Webhook,
            port: Some(9876),
            mention_only: false,
        });
        cfg.channels_config.dingtalk = Some(DingTalkConfig {
            client_id: "ding_client".into(),
            client_secret: sentinels[4].into(),
            allowed_users: vec!["staff1".into()],
            mention_only: false,
        });
        cfg.channels_config.qq = Some(QQConfig {
            app_id: "qq_app".into(),
            app_secret: sentinels[5].into(),
            allowed_users: vec!["u1".into()],
            mention_only: false,
        });
        cfg.channels_config.discord = Some(DiscordConfig {
            bot_token: sentinels[6].into(),
            guild_id: Some("guild1".into()),
            allowed_users: vec!["d1".into()],
            listen_to_bots: false,
            mention_only: true,
            group_reply_mode: None,
        });
        cfg.channels_config.slack = Some(SlackConfig {
            bot_token: sentinels[7].into(),
            app_token: Some(sentinels[8].into()),
            channel_id: Some("C123".into()),
            allowed_users: vec!["U123".into()],
            mention_only: false,
        });
        cfg.channels_config.whatsapp = Some(WhatsAppConfig {
            access_token: Some(sentinels[9].into()),
            phone_number_id: Some("123456".into()),
            verify_token: Some(sentinels[10].into()),
            app_secret: Some(sentinels[11].into()),
            allowed_numbers: vec!["+15551234567".into()],
            ..WhatsAppConfig::default()
        });
        cfg.channels_config.webhook = Some(WebhookConfig {
            port: 8899,
            secret: Some(sentinels[12].into()),
        });
        cfg.channels_config.mattermost = Some(MattermostConfig {
            url: "https://mm.example.com".into(),
            bot_token: sentinels[13].into(),
            channel_id: Some("chan1".into()),
            allowed_users: vec!["m1".into()],
            thread_replies: Some(true),
            mention_only: Some(false),
        });
        cfg.channels_config.nextcloud_talk = Some(NextcloudTalkConfig {
            base_url: "https://nc.example.com".into(),
            app_token: sentinels[14].into(),
            webhook_secret: Some(sentinels[15].into()),
            allowed_users: vec!["alice".into()],
            mention_only: false,
        });
        cfg.channels_config.email = Some(EmailConfig {
            imap_host: "imap.example.com".into(),
            smtp_host: "smtp.example.com".into(),
            username: "bot@example.com".into(),
            password: sentinels[16].into(),
            from_address: "bot@example.com".into(),
            ..EmailConfig::default()
        });
        cfg.channels_config.irc = Some(IrcConfig {
            server: "irc.libera.chat".into(),
            port: 6697,
            nickname: "prxbot".into(),
            username: Some("prx".into()),
            channels: vec!["#prx".into()],
            allowed_users: vec!["alice".into()],
            mention_only: true,
            server_password: Some(sentinels[17].into()),
            nickserv_password: Some(sentinels[18].into()),
            sasl_password: Some(sentinels[19].into()),
            verify_tls: Some(true),
        });
        cfg.channels_config.signal = Some(SignalConfig {
            account: "+15550001111".into(),
            ..SignalConfig::default()
        });
        cfg.channels_config.imessage = Some(IMessageConfig {
            allowed_contacts: vec!["+15552223333".into()],
            mention_only: false,
        });
    })
    .await;

    let (status, raw_body) = served.call(Method::GET, "/api/channels/config", None).await;
    assert_eq!(status, 200, "body: {raw_body}");

    for sentinel in sentinels {
        assert!(
            !raw_body.contains(sentinel),
            "GET /api/channels/config leaked secret sentinel {sentinel}"
        );
    }

    let body = json(&raw_body);
    assert!(body["revision"].as_str().is_some_and(|r| !r.is_empty()));
    let channels = body["channels"].as_array().expect("channels array");
    assert_eq!(channels.len(), 14);

    for entry in channels {
        let name = entry["name"].as_str().expect("channel name");
        assert_eq!(entry["configured"], json!(true), "{name} configured");
        assert_eq!(entry["enabled"], json!(true), "{name} enabled");
        assert_eq!(entry["restart_required"], json!(false), "{name} restart_required");
        let cfg_obj = entry["config"].as_object().expect("config object");
        for secret_field in ALL_SECRET_FIELDS {
            assert!(
                !cfg_obj.contains_key(*secret_field),
                "{name}.config must never contain secret field {secret_field}"
            );
        }
        let secrets_obj = entry["secrets"].as_object().expect("secrets object");
        for (key, value) in secrets_obj {
            assert_eq!(value, &json!(true), "{name}.secrets.{key} should be true");
        }
    }
}

#[tokio::test]
async fn telegram_crud_encrypts_secret_preserves_on_update_and_deletes() {
    let served = serve_config(|cfg| {
        cfg.secrets.encrypt = true;
    })
    .await;

    let (status, body) = served.call(Method::GET, "/api/channels/config", None).await;
    assert_eq!(status, 200);
    let initial = json(&body);
    let rev0 = initial["revision"].as_str().expect("initial revision").to_string();
    let tg0 = initial["channels"]
        .as_array()
        .expect("channels")
        .iter()
        .find(|c| c["name"] == "telegram")
        .expect("telegram entry");
    assert_eq!(tg0["configured"], json!(false));
    assert_eq!(tg0["secrets"]["bot_token"], json!(false));

    // Create without bot_token must return 400.
    let (status, err_body) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/telegram",
            &rev0,
            Some(json!({ "allowed_users": ["alice"] })),
        )
        .await;
    assert_eq!(status, 400, "missing secret should fail: {err_body}");
    assert!(at(&json(&err_body), "/error").as_str().is_some());

    // Create with bot_token returns 201 and encrypts bot_token on disk.
    let raw_token = "123456789:AAH_telegram_test_token_secret";
    let (status, created_raw) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/telegram",
            &rev0,
            Some(json!({
                "bot_token": raw_token,
                "allowed_users": ["1001"],
                "mention_only": true
            })),
        )
        .await;
    assert_eq!(status, 201, "create telegram failed: {created_raw}");
    assert!(
        !created_raw.contains(raw_token),
        "PUT response must never echo bot_token"
    );
    let created = json(&created_raw);
    let rev1 = created["revision"].as_str().expect("rev1").to_string();
    assert_ne!(rev1, rev0);
    assert_eq!(created["restart_required"], json!(true));
    assert_eq!(created["channel"]["configured"], json!(true));
    assert_eq!(created["channel"]["secrets"]["bot_token"], json!(true));
    assert_eq!(created["channel"]["config"]["allowed_users"], json!(["1001"]));

    // Disk file must NOT contain plaintext secret, and must decrypt back properly.
    let disk = served.disk();
    assert!(
        !disk.contains(raw_token),
        "config.toml on disk must encrypt telegram.bot_token"
    );
    assert!(disk.contains("enc2:"), "expected enc2 encrypted token on disk");
    let reloaded = served.loaded();
    assert_eq!(
        reloaded.channels_config.telegram.as_ref().map(|t| t.bot_token.as_str()),
        Some(raw_token)
    );

    // Stale revision must return 409 Conflict.
    let (status, conflict_raw) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/telegram",
            &rev0,
            Some(json!({ "allowed_users": ["1001", "1002"] })),
        )
        .await;
    assert_eq!(status, 409, "stale If-Match should conflict: {conflict_raw}");

    // Update allowed_users while omitting bot_token preserves the stored secret.
    let (status, updated_raw) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/telegram",
            &rev1,
            Some(json!({
                "allowed_users": ["1001", "1002"],
                "mention_only": false
            })),
        )
        .await;
    assert_eq!(status, 200, "update telegram failed: {updated_raw}");
    assert!(!updated_raw.contains(raw_token));
    let updated = json(&updated_raw);
    let rev2 = updated["revision"].as_str().expect("rev2").to_string();
    assert_ne!(rev2, rev1);
    assert_eq!(updated["channel"]["config"]["allowed_users"], json!(["1001", "1002"]));
    assert_eq!(updated["channel"]["secrets"]["bot_token"], json!(true));

    let reloaded_after_update = served.loaded();
    let tg_after = reloaded_after_update
        .channels_config
        .telegram
        .expect("telegram after update");
    assert_eq!(tg_after.bot_token, raw_token);
    assert_eq!(tg_after.allowed_users, vec!["1001", "1002"]);

    // Reject redaction mask `***` as secret value.
    let (status, mask_raw) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/telegram",
            &rev2,
            Some(json!({ "bot_token": "***", "allowed_users": ["1001"] })),
        )
        .await;
    assert_eq!(status, 400, "redaction mask must be rejected: {mask_raw}");

    // Delete telegram config.
    let (status, deleted_raw) = served
        .call_if_match(Method::DELETE, "/api/channels/config/telegram", &rev2, None)
        .await;
    assert_eq!(status, 200, "delete telegram failed: {deleted_raw}");
    let deleted = json(&deleted_raw);
    assert_eq!(deleted["name"], json!("telegram"));
    assert_eq!(deleted["configured"], json!(false));
    assert_eq!(deleted["restart_required"], json!(true));
    assert!(served.loaded().channels_config.telegram.is_none());
}

#[tokio::test]
async fn lark_validates_webhook_verification_token_and_works_in_websocket_mode() {
    let served = serve_config(|_| {}).await;
    let (_, initial_raw) = served.call(Method::GET, "/api/channels/config", None).await;
    let rev0 = json(&initial_raw)["revision"].as_str().expect("rev0").to_string();

    // Webhook mode without verification_token must fail with 400.
    let (status, err_raw) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/lark",
            &rev0,
            Some(json!({
                "app_id": "cli_lark_1",
                "app_secret": "lark_secret_val",
                "receive_mode": "webhook",
                "port": 9000
            })),
        )
        .await;
    assert_eq!(status, 400, "webhook without verification_token must fail: {err_raw}");
    assert!(!err_raw.contains("lark_secret_val"));

    // Websocket mode works without verification_token.
    let (status, ws_raw) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/lark",
            &rev0,
            Some(json!({
                "app_id": "cli_lark_1",
                "app_secret": "lark_secret_val",
                "receive_mode": "websocket",
                "use_feishu": true,
                "allowed_users": ["*"]
            })),
        )
        .await;
    assert_eq!(status, 201, "lark websocket create failed: {ws_raw}");
    assert!(!ws_raw.contains("lark_secret_val"));
    let ws = json(&ws_raw);
    assert_eq!(ws["channel"]["config"]["app_id"], json!("cli_lark_1"));
    assert_eq!(ws["channel"]["config"]["use_feishu"], json!(true));
    assert_eq!(ws["channel"]["secrets"]["app_secret"], json!(true));
    assert_eq!(ws["channel"]["secrets"]["verification_token"], json!(false));

    // Switch to webhook mode with verification_token while preserving app_secret.
    let rev1 = ws["revision"].as_str().expect("rev1").to_string();
    let (status, wh_raw) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/lark",
            &rev1,
            Some(json!({
                "app_id": "cli_lark_1",
                "receive_mode": "webhook",
                "verification_token": "lark_verify_123",
                "port": 9000
            })),
        )
        .await;
    assert_eq!(status, 200, "lark webhook update failed: {wh_raw}");
    assert!(!wh_raw.contains("lark_verify_123"));
    let wh = json(&wh_raw);
    assert_eq!(wh["channel"]["secrets"]["app_secret"], json!(true));
    assert_eq!(wh["channel"]["secrets"]["verification_token"], json!(true));
    let reloaded = served.loaded().channels_config.lark.expect("reloaded lark");
    assert_eq!(reloaded.app_secret, "lark_secret_val");
    assert_eq!(reloaded.verification_token.as_deref(), Some("lark_verify_123"));
}

#[tokio::test]
async fn unknown_channel_and_missing_if_match_are_rejected() {
    let served = serve_config(|_| {}).await;
    let (_, initial_raw) = served.call(Method::GET, "/api/channels/config", None).await;
    let rev0 = json(&initial_raw)["revision"].as_str().expect("rev0").to_string();

    let (status, put_unknown) = served
        .call_if_match(Method::PUT, "/api/channels/config/unknown_chat", &rev0, Some(json!({})))
        .await;
    assert_eq!(status, 404, "unknown PUT should be 404: {put_unknown}");

    let (status, del_unknown) = served
        .call_if_match(Method::DELETE, "/api/channels/config/unknown_chat", &rev0, None)
        .await;
    assert_eq!(status, 404, "unknown DELETE should be 404: {del_unknown}");

    // Missing If-Match header must be rejected with 400.
    let (status, no_if_match) = served
        .call(
            Method::PUT,
            "/api/channels/config/imessage",
            Some(json!({ "allowed_contacts": ["+15551234567"] })),
        )
        .await;
    assert_eq!(status, 400, "missing If-Match should be 400: {no_if_match}");

    // Unauthenticated request must be 401.
    let (status, _) = served.call_anonymous(Method::GET, "/api/channels/config", None).await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn validation_rejects_invalid_webhook_irc_email_and_nextcloud_alias_works() {
    let served = serve_config(|_| {}).await;
    let (_, initial_raw) = served.call(Method::GET, "/api/channels/config", None).await;
    let rev0 = json(&initial_raw)["revision"].as_str().expect("rev0").to_string();

    // webhook with port 0 rejected
    let (status, _) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/webhook",
            &rev0,
            Some(json!({ "port": 0 })),
        )
        .await;
    assert_eq!(status, 400);

    // irc without server/nickname rejected
    let (status, _) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/irc",
            &rev0,
            Some(json!({ "server": "", "nickname": "bot" })),
        )
        .await;
    assert_eq!(status, 400);

    // email without host/username rejected
    let (status, _) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/email",
            &rev0,
            Some(json!({ "imap_host": "imap.example.com", "smtp_host": "", "username": "u", "password": "p" })),
        )
        .await;
    assert_eq!(status, 400);

    // nextcloud_talk accepts app_secret alias as well as app_token
    let (status, nc_raw) = served
        .call_if_match(
            Method::PUT,
            "/api/channels/config/nextcloud_talk",
            &rev0,
            Some(json!({
                "base_url": "https://cloud.example.com",
                "app_secret": "nc_secret_via_alias",
                "allowed_users": ["bob"]
            })),
        )
        .await;
    assert_eq!(status, 201, "nextcloud_talk failed: {nc_raw}");
    assert!(!nc_raw.contains("nc_secret_via_alias"));
    let nc = json(&nc_raw);
    assert_eq!(nc["channel"]["secrets"]["app_token"], json!(true));
    assert_eq!(
        served
            .loaded()
            .channels_config
            .nextcloud_talk
            .expect("nc reloaded")
            .app_token,
        "nc_secret_via_alias"
    );
}
