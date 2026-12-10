//! Unit tests for the `DingTalk` Stream Mode channel adapter.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use tokio::net::TcpListener;

use super::super::stream::{
    build_stream_ack_json, decode_callback_data, extract_reply_destination, select_conversation_target,
};
use super::{
    DingTalkChannel, FallbackRecipient, ReplyDestination, SESSION_WEBHOOK_SKEW_MS, current_epoch_millis,
    extract_nonzero_errcode, webhook_failure_text,
};
use crate::channels::traits::{Channel, SendMessage};

#[derive(Clone, Default)]
struct MockDingTalkServer {
    webhook_calls: Arc<AtomicUsize>,
    oauth_calls: Arc<AtomicUsize>,
    proactive_calls: Arc<AtomicUsize>,
    webhook_errcode: i64,
    fail_proactive: bool,
    proactive_detail: Option<&'static str>,
}

async fn start_mock_dingtalk(state: MockDingTalkServer) -> String {
    async fn handle_webhook(State(st): State<MockDingTalkServer>) -> Json<serde_json::Value> {
        st.webhook_calls.fetch_add(1, Ordering::SeqCst);
        Json(serde_json::json!({ "errcode": st.webhook_errcode }))
    }

    async fn handle_oauth(State(st): State<MockDingTalkServer>) -> Json<serde_json::Value> {
        st.oauth_calls.fetch_add(1, Ordering::SeqCst);
        Json(serde_json::json!({ "accessToken": "prx-mock-token", "expireIn": 7200 }))
    }

    async fn handle_proactive(
        State(st): State<MockDingTalkServer>,
    ) -> (axum::http::StatusCode, Json<serde_json::Value>) {
        st.proactive_calls.fetch_add(1, Ordering::SeqCst);
        if st.fail_proactive {
            return (
                axum::http::StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "code": "Forbidden.AccessDenied",
                    "message": st.proactive_detail,
                })),
            );
        }
        (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({ "processQueryKey": "ok-key" })),
        )
    }

    let router = Router::new()
        .route("/robot/session", post(handle_webhook))
        .route("/v1.0/oauth2/accessToken", post(handle_oauth))
        .route("/v1.0/robot/oToMessages/batchSend", post(handle_proactive))
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind mock dingtalk listener");
    let addr = listener.local_addr().expect("test: read mock listener addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

async fn make_routed_channel(origin: &str, expires_unix_ms: Option<u64>) -> DingTalkChannel {
    let mut channel = DingTalkChannel::new("prx-app-id".into(), "prx-app-secret".into(), vec!["*".into()]);
    channel.api_origin = origin.to_string();
    channel.reply_routes.write().await.insert(
        "conv-alpha".into(),
        ReplyDestination {
            webhook_url: format!("{origin}/robot/session"),
            expires_unix_ms,
            robot_code: "prx-robot".into(),
            fallback: FallbackRecipient::DirectStaff {
                staff_id: "staff-alpha".into(),
            },
        },
    );
    channel
}

#[test]
fn dingtalk_metadata_and_debug_redacts_secret() {
    let channel = DingTalkChannel::new("app_1".into(), "super_secret_val".into(), vec!["staff_1".into()]);
    assert_eq!(channel.name(), "dingtalk", "channel name must be dingtalk");
    let formatted = format!("{channel:?}");
    assert!(
        !formatted.contains("super_secret_val"),
        "Debug output must never expose client_secret: {formatted}"
    );
    assert!(
        formatted.contains("[REDACTED]"),
        "Debug output must include redaction marker: {formatted}"
    );
}

#[test]
fn dingtalk_sender_allowlist_enforces_exact_wildcard_and_empty() {
    let deny_all = DingTalkChannel::new("id".into(), "sec".into(), vec![]);
    assert!(
        !deny_all.allows_sender("staff_a"),
        "empty allowlist must reject all senders"
    );

    let exact = DingTalkChannel::new("id".into(), "sec".into(), vec!["staff_a".into()]);
    assert!(exact.allows_sender("staff_a"), "configured staff_id must be allowed");
    assert!(!exact.allows_sender("staff_b"), "unlisted staff_id must be denied");

    let wildcard = DingTalkChannel::new("id".into(), "sec".into(), vec!["*".into()]);
    assert!(wildcard.allows_sender("any_staff"), "wildcard must admit any sender");
}

#[test]
fn dingtalk_callback_decoder_accepts_encoded_string_and_object() {
    let string_frame = serde_json::json!({
        "data": "{\"text\":{\"content\":\"ping\"}}"
    });
    let obj_frame = serde_json::json!({
        "data": { "text": { "content": "pong" } }
    });

    let from_str_payload = decode_callback_data(&string_frame).expect("test: decode string data");
    assert_eq!(
        from_str_payload
            .pointer("/text/content")
            .and_then(serde_json::Value::as_str),
        Some("ping"),
        "stringified callback data must parse"
    );

    let from_obj_payload = decode_callback_data(&obj_frame).expect("test: decode object data");
    assert_eq!(
        from_obj_payload
            .pointer("/text/content")
            .and_then(serde_json::Value::as_str),
        Some("pong"),
        "inline object callback data must parse"
    );

    let ack = serde_json::from_str::<serde_json::Value>(&build_stream_ack_json("m-42")).expect("test: ack json valid");
    assert_eq!(ack.get("code").and_then(serde_json::Value::as_i64), Some(200));
    assert_eq!(
        ack.pointer("/headers/messageId").and_then(serde_json::Value::as_str),
        Some("m-42")
    );
}

#[test]
fn dingtalk_route_extraction_distinguishes_group_and_direct_chats() {
    let group_payload = serde_json::json!({
        "sessionWebhook": "https://oapi.dingtalk.com/robot/sendBySession?session=s1",
        "sessionWebhookExpiredTime": 1_700_000_500_000_u64,
        "robotCode": "custom-bot",
        "conversationType": "2",
        "conversationId": "cid-team",
    });
    assert_eq!(
        select_conversation_target(&group_payload, "staff-1"),
        "cid-team",
        "group conversation must route by conversationId"
    );
    let group_route = extract_reply_destination(&group_payload, "staff-1", "default-bot").expect("test: group route");
    assert_eq!(group_route.expires_unix_ms, Some(1_700_000_500_000));
    assert_eq!(group_route.robot_code, "custom-bot");
    assert_eq!(
        group_route.fallback,
        FallbackRecipient::GroupConversation {
            open_conversation_id: "cid-team".into(),
        }
    );

    let dm_payload = serde_json::json!({
        "sessionWebhook": "https://oapi.dingtalk.com/robot/sendBySession?session=s2",
        "sessionWebhookExpiredTime": "1700000600000",
        "conversationType": 1,
        "conversationId": "cid-dm",
    });
    assert_eq!(
        select_conversation_target(&dm_payload, "staff-9"),
        "staff-9",
        "direct conversation must route by sender staff id"
    );
    let dm_route = extract_reply_destination(&dm_payload, "staff-9", "default-bot").expect("test: dm route");
    assert_eq!(dm_route.expires_unix_ms, Some(1_700_000_600_000));
    assert_eq!(dm_route.robot_code, "default-bot");
    assert_eq!(
        dm_route.fallback,
        FallbackRecipient::DirectStaff {
            staff_id: "staff-9".into(),
        }
    );
}

#[test]
fn dingtalk_webhook_liveness_applies_skew_margin_and_errcode_check() {
    let base_now = 1_700_000_000_000_u64;
    let make = |exp: Option<u64>| ReplyDestination {
        webhook_url: "https://example.com/hook".into(),
        expires_unix_ms: exp,
        robot_code: "bot".into(),
        fallback: FallbackRecipient::DirectStaff {
            staff_id: "staff".into(),
        },
    };

    assert!(
        !make(Some(base_now - 1)).has_active_webhook(base_now),
        "past deadline is expired"
    );
    assert!(
        !make(Some(base_now + SESSION_WEBHOOK_SKEW_MS)).has_active_webhook(base_now),
        "deadline inside skew margin is treated as expired"
    );
    assert!(
        make(Some(base_now + SESSION_WEBHOOK_SKEW_MS + 500)).has_active_webhook(base_now),
        "deadline beyond skew margin is live"
    );
    assert!(
        make(None).has_active_webhook(base_now),
        "absent expiry defaults to live"
    );

    assert_eq!(extract_nonzero_errcode(r#"{"errcode":300001}"#), Some(300_001));
    assert_eq!(extract_nonzero_errcode(r#"{"errcode":0}"#), None);
    assert_eq!(extract_nonzero_errcode(r#"{"processQueryKey":"ok"}"#), None);
}

#[tokio::test]
async fn dingtalk_deduplicates_repeated_callback_msg_ids() {
    let channel = DingTalkChannel::new("id".into(), "sec".into(), vec!["*".into()]);
    assert!(
        !channel.record_or_detect_duplicate("msg-101").await,
        "first observation of msgId must be admitted"
    );
    assert!(
        channel.record_or_detect_duplicate("msg-101").await,
        "second observation of msgId must be flagged as duplicate"
    );
    assert!(
        !channel.record_or_detect_duplicate("msg-102").await,
        "distinct msgId must be admitted"
    );
}

#[tokio::test]
async fn dingtalk_webhook_error_strips_secret_query_parameters() {
    use crate::secret_url_test_support::{DEADLINE, MARKER, dropping_server};
    tokio::time::timeout(DEADLINE, async {
        let (addr, handle) = dropping_server(1, None).await;
        let err = reqwest::Client::new()
            .post(format!("http://{addr}/hook?session={MARKER}"))
            .send()
            .await
            .expect_err("test: dropped connection must error");
        let sanitized = webhook_failure_text(err);
        assert!(
            !sanitized.contains(MARKER),
            "session capability marker leaked in error string: {sanitized}"
        );
        assert!(sanitized.contains("session webhook"), "label missing: {sanitized}");
        handle.await.expect("test: join dropping server");
    })
    .await
    .expect("test: completed before deadline");
}

#[tokio::test]
#[serial_test::serial]
async fn dingtalk_send_uses_live_webhook_and_falls_back_when_expired_or_refused() {
    // 1. Live webhook succeeds without touching OAuth or proactive API.
    let mock_live = MockDingTalkServer::default();
    let origin_live = start_mock_dingtalk(mock_live.clone()).await;
    let ch_live = make_routed_channel(&origin_live, Some(current_epoch_millis().saturating_add(300_000))).await;
    ch_live
        .send(&SendMessage::new("hello live", "conv-alpha"))
        .await
        .expect("test: live webhook send succeeds");
    assert_eq!(mock_live.webhook_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock_live.proactive_calls.load(Ordering::SeqCst), 0);

    // 2. Expired webhook bypasses webhook POST and delivers via proactive OpenAPI.
    let mock_expired = MockDingTalkServer::default();
    let origin_expired = start_mock_dingtalk(mock_expired.clone()).await;
    let ch_expired = make_routed_channel(&origin_expired, Some(current_epoch_millis().saturating_sub(60_000))).await;
    ch_expired
        .send(&SendMessage::new("hello proactive", "conv-alpha"))
        .await
        .expect("test: proactive fallback succeeds");
    assert_eq!(mock_expired.webhook_calls.load(Ordering::SeqCst), 0);
    assert_eq!(mock_expired.oauth_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock_expired.proactive_calls.load(Ordering::SeqCst), 1);

    // 3. HTTP 200 with non-zero errcode on webhook falls back to proactive OpenAPI.
    let mock_refused = MockDingTalkServer {
        webhook_errcode: 300_001,
        ..MockDingTalkServer::default()
    };
    let origin_refused = start_mock_dingtalk(mock_refused.clone()).await;
    let ch_refused = make_routed_channel(&origin_refused, Some(current_epoch_millis().saturating_add(300_000))).await;
    ch_refused
        .send(&SendMessage::new("hello fallback", "conv-alpha"))
        .await
        .expect("test: errcode refusal falls back cleanly");
    assert_eq!(mock_refused.webhook_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock_refused.proactive_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[serial_test::serial]
async fn dingtalk_proactive_failure_redacts_logged_credentials_and_returns_error() {
    #[derive(Clone, Default)]
    struct LogBuffer(Arc<parking_lot::Mutex<Vec<u8>>>);

    impl std::io::Write for LogBuffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    let mock_fail = MockDingTalkServer {
        fail_proactive: true,
        proactive_detail: Some("token=secret9credentialmarker"),
        ..MockDingTalkServer::default()
    };
    let origin = start_mock_dingtalk(mock_fail).await;
    let channel = make_routed_channel(&origin, Some(0)).await;

    let buffer = LogBuffer::default();
    let sub = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_ansi(false)
        .without_time()
        .finish();
    let _guard = tracing::subscriber::set_default(sub);
    tracing::callsite::rebuild_interest_cache();

    let err = channel
        .send(&SendMessage::new("answer", "conv-alpha"))
        .await
        .expect_err("test: failed proactive send must return error");
    assert!(
        format!("{err:#}").contains("could not be delivered"),
        "returned error must report delivery failure: {err:#}"
    );

    let captured = String::from_utf8_lossy(&buffer.0.lock()).into_owned();
    assert!(
        !captured.contains("secret9credentialmarker"),
        "raw credential leaked into error log: {captured}"
    );
    assert!(
        captured.contains("[REDACTED]"),
        "expected redaction token in log: {captured}"
    );
}
