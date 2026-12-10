//! Unit tests for the `Lark` / `Feishu` channel adapter (`WebSocket` frames + `HTTP` webhook).

use std::time::{Duration, Instant};

use prost::Message as ProstMessage;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsFrame;

use super::super::LarkWebhookError;
use super::super::frame::{
    BinaryWsPacket, FragmentCollector, FrameMetaHeader, decode_lark_message_body, extract_service_id_from_query,
    is_live_ws_frame, remove_feishu_mention_tokens, ws_target_label,
};
use super::super::webhook::verify_webhook_token;
use super::{
    DEFAULT_TENANT_TOKEN_TTL, ERR_INVALID_TENANT_TOKEN, FEISHU_GATEWAY_ROOT, FEISHU_OPENAPI_ROOT, LARK_GATEWAY_ROOT,
    LARK_OPENAPI_ROOT, LarkChannel, compute_token_refresh_instant, parse_token_ttl_secs, requires_tenant_token_refresh,
    verify_send_reply,
};
use crate::channels::traits::{Channel, ChannelMessage};
use crate::config::schema::{LarkConfig, LarkReceiveMode};

fn sample_channel() -> LarkChannel {
    LarkChannel::new(
        "cli_prx_app".into(),
        "prx_app_secret_val".into(),
        "prx_verify_token_123".into(),
        None,
        vec!["ou_allowed_user".into()],
    )
}

#[test]
fn lark_metadata_regions_and_debug_redaction() {
    let feishu_ch = sample_channel();
    assert_eq!(feishu_ch.name(), "lark");
    assert_eq!(feishu_ch.openapi_root(), FEISHU_OPENAPI_ROOT);
    assert_eq!(feishu_ch.gateway_root(), FEISHU_GATEWAY_ROOT);

    let debug_text = format!("{feishu_ch:?}");
    assert!(
        !debug_text.contains("prx_app_secret_val") && !debug_text.contains("prx_verify_token_123"),
        "Debug formatting must redact app_secret and verification_token: {debug_text}"
    );

    let intl_cfg = LarkConfig {
        app_id: "cli_intl".into(),
        app_secret: "sec".into(),
        encrypt_key: None,
        verification_token: Some("vtok".into()),
        allowed_users: vec!["*".into()],
        use_feishu: false,
        receive_mode: LarkReceiveMode::Webhook,
        port: Some(8999),
        mention_only: false,
    };
    let intl_ch = LarkChannel::from_config(&intl_cfg);
    assert_eq!(intl_ch.openapi_root(), LARK_OPENAPI_ROOT);
    assert_eq!(intl_ch.gateway_root(), LARK_GATEWAY_ROOT);
    assert_eq!(intl_ch.receive_mode, LarkReceiveMode::Webhook);
    assert_eq!(intl_ch.port, Some(8999));
}

#[test]
fn lark_ws_binary_packet_roundtrips_and_reassembles_fragments() {
    let ping = BinaryWsPacket::new_ping(7, 42);
    let encoded = ping.encode_to_vec();
    let decoded = BinaryWsPacket::decode(encoded.as_slice()).expect("test: decode ping frame");
    assert!(decoded.is_control());
    assert_eq!(decoded.sequence, 7);
    assert_eq!(decoded.service_id, 42);
    assert_eq!(decoded.header_str("type"), "ping");

    let ack_raw = BinaryWsPacket {
        sequence: 9,
        trace_id: 100,
        service_id: 42,
        frame_kind: 1,
        headers: vec![FrameMetaHeader {
            name: "type".into(),
            val: "event".into(),
        }],
        body: Some(b"{}".to_vec()),
    }
    .into_ack_bytes();
    let ack_pkt = BinaryWsPacket::decode(ack_raw.as_slice()).expect("test: decode ack frame");
    assert_eq!(ack_pkt.header_str("biz_rt"), "0");
    assert!(
        ack_pkt.body.as_deref().is_some_and(|b| b.starts_with(b"{\"code\":200")),
        "ack payload must report code 200"
    );

    let mut collector = FragmentCollector::default();
    let part0 = BinaryWsPacket {
        sequence: 1,
        trace_id: 1,
        service_id: 1,
        frame_kind: 1,
        headers: vec![
            FrameMetaHeader {
                name: "message_id".into(),
                val: "frag-msg-1".into(),
            },
            FrameMetaHeader {
                name: "sum".into(),
                val: "2".into(),
            },
            FrameMetaHeader {
                name: "seq".into(),
                val: "0".into(),
            },
        ],
        body: Some(b"{\"part\":".to_vec()),
    };
    let part1 = BinaryWsPacket {
        sequence: 2,
        trace_id: 1,
        service_id: 1,
        frame_kind: 1,
        headers: vec![
            FrameMetaHeader {
                name: "message_id".into(),
                val: "frag-msg-1".into(),
            },
            FrameMetaHeader {
                name: "sum".into(),
                val: "2".into(),
            },
            FrameMetaHeader {
                name: "seq".into(),
                val: "1".into(),
            },
        ],
        body: Some(b"\"complete\"}".to_vec()),
    };

    assert!(
        collector.ingest(&part0).is_none(),
        "first fragment must wait for remaining segments"
    );
    let joined = collector
        .ingest(&part1)
        .expect("test: second fragment completes payload");
    assert_eq!(joined, b"{\"part\":\"complete\"}");
}

#[test]
fn lark_ws_helpers_sanitize_origin_and_classify_frames() {
    assert_eq!(
        ws_target_label("wss://user:pass@msg-frontier.feishu.cn:8443/ws/v2?device_id=1&service_id=33&ticket=SECRET"),
        "wss://msg-frontier.feishu.cn:8443",
        "origin label must strip path, userinfo, and secret query params"
    );
    assert_eq!(ws_target_label("not a valid url"), "<unparsable url>");
    assert_eq!(
        extract_service_id_from_query("wss://open.feishu.cn/ws?device_id=abc&service_id=108&ticket=xyz"),
        108
    );

    assert!(is_live_ws_frame(&WsFrame::Binary(vec![1].into())));
    assert!(is_live_ws_frame(&WsFrame::Ping(vec![].into())));
    assert!(is_live_ws_frame(&WsFrame::Pong(vec![].into())));
    assert!(!is_live_ws_frame(&WsFrame::Text("noop".into())));
    assert!(!is_live_ws_frame(&WsFrame::Close(None)));
}

#[test]
fn lark_token_helpers_handle_ttl_skew_and_refresh_codes() {
    assert!(requires_tenant_token_refresh(
        reqwest::StatusCode::UNAUTHORIZED,
        &serde_json::json!({"code": 0})
    ));
    assert!(requires_tenant_token_refresh(
        reqwest::StatusCode::OK,
        &serde_json::json!({"code": ERR_INVALID_TENANT_TOKEN})
    ));
    assert!(!requires_tenant_token_refresh(
        reqwest::StatusCode::OK,
        &serde_json::json!({"code": 0})
    ));

    assert_eq!(parse_token_ttl_secs(&serde_json::json!({"expire": 7200})), 7200);
    assert_eq!(parse_token_ttl_secs(&serde_json::json!({"expires_in": 3600})), 3600);
    assert_eq!(
        parse_token_ttl_secs(&serde_json::json!({})),
        DEFAULT_TENANT_TOKEN_TTL.as_secs()
    );

    let anchor = Instant::now();
    assert_eq!(
        compute_token_refresh_instant(anchor, 7200).duration_since(anchor),
        Duration::from_mins(118)
    );
    assert_eq!(
        compute_token_refresh_instant(anchor, 30).duration_since(anchor),
        Duration::from_secs(1)
    );

    assert!(verify_send_reply(reqwest::StatusCode::OK, &serde_json::json!({"code": 0}), "ok").is_ok());
    assert!(verify_send_reply(reqwest::StatusCode::OK, &serde_json::json!({"code": 99}), "err").is_err());
}

#[test]
fn lark_content_decoders_handle_text_rich_post_and_group_mentions() {
    let post_raw = serde_json::json!({
        "zh_cn": {
            "title": "Build Report",
            "content": [
                [
                    {"tag": "text", "text": "Status: "},
                    {"tag": "a", "text": "green", "href": "https://example.com"},
                    {"tag": "text", "text": " cc "},
                    {"tag": "at", "user_name": "PRXAgent"}
                ]
            ]
        }
    })
    .to_string();

    let flattened = decode_lark_message_body("post", &post_raw).expect("test: flatten post");
    assert_eq!(flattened, "Build Report\n\nStatus: green cc @PRXAgent");

    assert_eq!(
        remove_feishu_mention_tokens("@_user_1 summarize @_user_12 status"),
        "summarize status"
    );
    assert_eq!(
        remove_feishu_mention_tokens("keep @regular_handle intact"),
        "keep @regular_handle intact"
    );
}

#[test]
fn lark_parse_event_payload_filters_users_types_and_group_mentions() {
    let channel = sample_channel();

    let valid_dm = serde_json::json!({
        "header": { "event_type": "im.message.receive_v1" },
        "event": {
            "sender": { "sender_id": { "open_id": "ou_allowed_user" } },
            "message": {
                "message_type": "text",
                "content": "{\"text\":\"Hello OpenPRX 🌍\"}",
                "chat_id": "oc_room_1",
                "create_time": "1700000005000"
            }
        }
    });
    let parsed = channel.parse_event_payload(&valid_dm);
    assert_eq!(parsed.len(), 1);
    let first_msg = parsed.first().expect("test: one parsed dm");
    assert_eq!(first_msg.content, "Hello OpenPRX 🌍");
    assert_eq!(first_msg.sender, "oc_room_1");
    assert_eq!(first_msg.timestamp, 1_700_000_005);

    // Fallback to open_id when chat_id is omitted.
    let no_chat_id = serde_json::json!({
        "header": { "event_type": "im.message.receive_v1" },
        "event": {
            "sender": { "sender_id": { "open_id": "ou_allowed_user" } },
            "message": {
                "message_type": "text",
                "content": "{\"text\":\"direct\"}",
                "create_time": "1000"
            }
        }
    });
    let fallback_msgs = channel.parse_event_payload(&no_chat_id);
    assert_eq!(fallback_msgs.len(), 1);
    assert_eq!(
        fallback_msgs.first().expect("test: fallback msg").sender,
        "ou_allowed_user"
    );

    // Unauthorized sender is rejected.
    let unauthorized = serde_json::json!({
        "header": { "event_type": "im.message.receive_v1" },
        "event": {
            "sender": { "sender_id": { "open_id": "ou_stranger" } },
            "message": {
                "message_type": "text",
                "content": "{\"text\":\"blocked\"}",
                "chat_id": "oc_room_1"
            }
        }
    });
    assert!(channel.parse_event_payload(&unauthorized).is_empty());

    // Group message without mentions is skipped; with mentions it strips @_user_1.
    let unmentioned_group = serde_json::json!({
        "header": { "event_type": "im.message.receive_v1" },
        "event": {
            "sender": { "sender_id": { "open_id": "ou_allowed_user" } },
            "message": {
                "chat_type": "group",
                "message_type": "text",
                "content": "{\"text\":\"chatter\"}",
                "chat_id": "oc_grp",
                "mentions": []
            }
        }
    });
    assert!(channel.parse_event_payload(&unmentioned_group).is_empty());

    let mentioned_group = serde_json::json!({
        "header": { "event_type": "im.message.receive_v1" },
        "event": {
            "sender": { "sender_id": { "open_id": "ou_allowed_user" } },
            "message": {
                "chat_type": "group",
                "message_type": "text",
                "content": "{\"text\":\"@_user_1 deploy check\"}",
                "chat_id": "oc_grp",
                "mentions": [{"key": "@_user_1"}]
            }
        }
    });
    let grp_msgs = channel.parse_event_payload(&mentioned_group);
    assert_eq!(grp_msgs.len(), 1);
    assert_eq!(grp_msgs.first().expect("test: group msg").content, "deploy check");
}

async fn spawn_webhook_server(channel: &LarkChannel) -> (u16, mpsc::Receiver<ChannelMessage>) {
    let (tx, rx) = mpsc::channel(4);
    let router = channel.build_webhook_router(tx).expect("test: build webhook router");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind loopback webhook");
    let port = listener.local_addr().expect("test: local_addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (port, rx)
}

#[tokio::test]
async fn lark_webhook_enforces_verification_token_and_schema_v2_header_location() {
    assert!(!verify_webhook_token("", &serde_json::json!({"token": ""})));
    assert!(matches!(
        LarkChannel::new("app".into(), "sec".into(), "   ".into(), Some(9000), vec![])
            .build_webhook_router(mpsc::channel(1).0),
        Err(LarkWebhookError::MissingVerificationToken)
    ));

    let channel = sample_channel();
    let (port, mut rx) = spawn_webhook_server(&channel).await;
    let client = reqwest::Client::new();
    let endpoint = format!("http://127.0.0.1:{port}/lark");

    // 1. Valid URL verification challenge returns 200 with challenge echo.
    let challenge_resp = client
        .post(&endpoint)
        .json(&serde_json::json!({
            "token": "prx_verify_token_123",
            "challenge": "chal_xyz",
            "type": "url_verification"
        }))
        .send()
        .await
        .expect("test: challenge request");
    assert_eq!(challenge_resp.status(), reqwest::StatusCode::OK);
    let challenge_json: serde_json::Value = challenge_resp.json().await.expect("test: challenge json");
    assert_eq!(
        challenge_json.get("challenge").and_then(serde_json::Value::as_str),
        Some("chal_xyz")
    );

    // 2. Wrong token of identical length is rejected with 403.
    let bad_resp = client
        .post(&endpoint)
        .json(&serde_json::json!({
            "token": "prx_verify_token_12X",
            "challenge": "chal_bad"
        }))
        .send()
        .await
        .expect("test: bad token request");
    assert_eq!(bad_resp.status(), reqwest::StatusCode::FORBIDDEN);

    // 3. Schema 2.0 message authenticates strictly via header.token, not top-level token.
    let v2_valid = serde_json::json!({
        "schema": "2.0",
        "header": {
            "event_id": "ev-1",
            "event_type": "im.message.receive_v1",
            "token": "prx_verify_token_123"
        },
        "event": {
            "sender": {
                "sender_type": "user",
                "sender_id": { "open_id": "ou_allowed_user" }
            },
            "message": {
                "message_id": "om_1",
                "chat_id": "oc_v2",
                "chat_type": "p2p",
                "message_type": "text",
                "content": "{\"text\":\"hello v2\"}",
                "create_time": "1700000100000"
            }
        }
    });
    let ok_v2 = client
        .post(&endpoint)
        .json(&v2_valid)
        .send()
        .await
        .expect("test: v2 post");
    assert_eq!(ok_v2.status(), reqwest::StatusCode::OK);
    let delivered = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("test: receive before timeout")
        .expect("test: channel open");
    assert_eq!(delivered.content, "hello v2");
    assert_eq!(delivered.sender, "oc_v2");

    // Top-level token cannot rescue a mismatched schema 2.0 header.token.
    let mut v2_spoofed = v2_valid;
    if let Some(header_tok) = v2_spoofed.pointer_mut("/header/token") {
        *header_tok = serde_json::json!("prx_verify_token_12X");
    }
    if let Some(root_obj) = v2_spoofed.as_object_mut() {
        root_obj.insert("token".to_string(), serde_json::json!("prx_verify_token_123"));
    }
    let spoof_resp = client
        .post(&endpoint)
        .json(&v2_spoofed)
        .send()
        .await
        .expect("test: spoofed v2 post");
    assert_eq!(spoof_resp.status(), reqwest::StatusCode::FORBIDDEN);
}
