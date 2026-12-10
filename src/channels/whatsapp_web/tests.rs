//! Unit tests for the WhatsApp Web channel adapter and session cleanup guard.

use super::*;
use std::time::Duration;
use tempfile::TempDir;

const ASYNC_TEST_BUDGET: Duration = Duration::from_secs(15);

#[cfg(feature = "whatsapp-web")]
fn build_fixture_channel(dir: &TempDir, allowlist: Vec<&str>) -> WhatsAppWebChannel {
    let db_file = dir.path().join("wa-web-fixture.sqlite");
    WhatsAppWebChannel::new(
        db_file.to_string_lossy().into_owned(),
        Some("15550100101".to_owned()),
        Some("PAIRSECRET".to_owned()),
        allowlist.into_iter().map(str::to_owned).collect(),
    )
    .with_ws_url(Some("wss://web.example.invalid/ws/chat".to_owned()))
    .with_read_pool_size(Some(2))
}

#[cfg(feature = "whatsapp-web")]
#[test]
fn metadata_builder_and_debug_redaction() {
    let dir = TempDir::new().expect("test: temp dir");
    let channel = build_fixture_channel(&dir, vec!["+15550100101"]);
    assert_eq!(channel.name(), "whatsapp", "Web channel must register as whatsapp");

    let rendered = format!("{channel:?}");
    assert!(
        !rendered.contains("PAIRSECRET"),
        "Debug representation must redact custom pair_code: {rendered}"
    );
}

#[cfg(feature = "whatsapp-web")]
#[test]
fn phone_normalization_allowlist_and_jid_resolution() {
    assert_eq!(
        canonical_e164("15550100101"),
        "+15550100101",
        "bare digits must normalize to leading +"
    );
    assert_eq!(
        canonical_e164("  +15550100101  "),
        "+15550100101",
        "leading + and whitespace must normalize cleanly"
    );
    assert_eq!(
        canonical_e164("15550100101@s.whatsapp.net"),
        "+15550100101",
        "JID domain suffix must be stripped during E.164 normalization"
    );

    let closed: Vec<String> = Vec::new();
    assert!(
        !caller_matches_allowlist("+15550100101", &closed),
        "empty allowlist must reject all callers"
    );

    let explicit = vec!["+15550100101".to_owned()];
    assert!(
        caller_matches_allowlist("+15550100101", &explicit),
        "exact E.164 match must be permitted"
    );
    assert!(
        !caller_matches_allowlist("+15550199999", &explicit),
        "unlisted E.164 number must be denied"
    );

    let open = vec!["*".to_owned()];
    assert!(
        caller_matches_allowlist("+15550199999", &open),
        "wildcard allowlist must permit any caller"
    );

    assert!(
        parse_recipient_jid("15550100101@s.whatsapp.net").is_ok(),
        "qualified user JID must parse"
    );
    assert!(
        parse_recipient_jid("120363001@g.us").is_ok(),
        "qualified group JID must parse"
    );
    assert!(
        parse_recipient_jid("+15550100101").is_ok(),
        "E.164 phone recipient must convert to PN JID"
    );
    assert!(
        parse_recipient_jid("   ").is_err(),
        "blank recipient must return an error"
    );
    assert!(
        parse_recipient_jid("no-digits").is_err(),
        "non-JID without digits must return an error"
    );
}

#[cfg(feature = "whatsapp-web")]
#[test]
fn inline_mention_extractor_collects_jids_across_supported_proto_variants() {
    use wa_rs_proto::whatsapp::{
        ContextInfo, Message,
        message::{DocumentMessage, ExtendedTextMessage, ImageMessage, VideoMessage},
    };

    let proto = Message {
        extended_text_message: Some(Box::new(ExtendedTextMessage {
            context_info: Some(Box::new(ContextInfo {
                mentioned_jid: vec!["15550100101@s.whatsapp.net".to_owned()],
                ..ContextInfo::default()
            })),
            ..ExtendedTextMessage::default()
        })),
        image_message: Some(Box::new(ImageMessage {
            context_info: Some(Box::new(ContextInfo {
                mentioned_jid: vec!["100000055@lid".to_owned()],
                ..ContextInfo::default()
            })),
            ..ImageMessage::default()
        })),
        video_message: Some(Box::new(VideoMessage {
            context_info: Some(Box::new(ContextInfo {
                mentioned_jid: vec!["15550100202@s.whatsapp.net".to_owned()],
                ..ContextInfo::default()
            })),
            ..VideoMessage::default()
        })),
        document_message: Some(Box::new(DocumentMessage {
            context_info: Some(Box::new(ContextInfo {
                mentioned_jid: vec!["15550100303@s.whatsapp.net".to_owned()],
                ..ContextInfo::default()
            })),
            ..DocumentMessage::default()
        })),
        ..Message::default()
    };

    let extracted = collect_inline_mentioned_jids(&proto);
    assert_eq!(
        extracted.len(),
        4,
        "all four text/caption variants must contribute JIDs"
    );
    assert!(
        mentioned_jids_match_own_users(&extracted, &["100000055".to_owned()]),
        "LID user match must recognize bot @-mention"
    );
    assert!(
        !mentioned_jids_match_own_users(&extracted, &["15559999999".to_owned()]),
        "unrelated bot user ID must not match"
    );
}

#[cfg(feature = "whatsapp-web")]
#[tokio::test]
async fn disconnected_channel_reports_unhealthy_and_rejects_outbound_ops() {
    tokio::time::timeout(ASYNC_TEST_BUDGET, async {
        let dir = TempDir::new().expect("test: temp dir");
        let channel = build_fixture_channel(&dir, vec!["*"]);

        assert!(
            !channel.health_check().await,
            "unstarted WhatsAppWebChannel must report unhealthy"
        );
        assert!(
            channel.send(&SendMessage::new("probe", "+15550100101")).await.is_err(),
            "send while disconnected must fail explicitly"
        );
        assert!(
            channel.start_typing("+15550100101").await.is_err(),
            "start_typing while disconnected must fail explicitly"
        );
        assert!(
            channel.stop_typing("+15550100101").await.is_err(),
            "stop_typing while disconnected must fail explicitly"
        );
    })
    .await
    .expect("test: disconnected_channel assertions timed out");
}

#[cfg(feature = "whatsapp-web")]
struct OwnedTcpSession {
    socket: Mutex<Option<tokio::net::TcpStream>>,
}

#[cfg(feature = "whatsapp-web")]
#[async_trait]
impl ActiveSessionHandle for OwnedTcpSession {
    async fn disconnect_session(self: Arc<Self>) {
        self.socket.lock().take();
    }
}

#[cfg(feature = "whatsapp-web")]
#[tokio::test]
async fn listener_cleanup_guard_closes_live_socket_and_aborts_bot_runner_on_drop() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt as _;

    tokio::time::timeout(ASYNC_TEST_BUDGET, async {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: bind loopback listener");
        let server_addr = server.local_addr().expect("test: local_addr");
        let active_peers = Arc::new(AtomicUsize::new(0));

        let peer_counter = Arc::clone(&active_peers);
        let accept_task = tokio::spawn(async move {
            if let Ok((mut peer_stream, _)) = server.accept().await {
                peer_counter.fetch_add(1, Ordering::SeqCst);
                let mut scratch = [0_u8; 32];
                while matches!(peer_stream.read(&mut scratch).await, Ok(n) if n > 0) {}
                peer_counter.fetch_sub(1, Ordering::SeqCst);
            }
        });

        let client_stream = tokio::net::TcpStream::connect(server_addr)
            .await
            .expect("test: connect loopback stream");
        let fake_session = Arc::new(OwnedTcpSession {
            socket: Mutex::new(Some(client_stream)),
        });

        while active_peers.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }

        let client_slot = Arc::new(Mutex::new(Some(Arc::clone(&fake_session))));
        let (hold_tx, runner_dropped_rx) = tokio::sync::oneshot::channel::<()>();
        let runner_slot = Arc::new(Mutex::new(Some(tokio::spawn(async move {
            let _token = hold_tx;
            std::future::pending::<()>().await;
        }))));

        drop(ListenerCleanupGuard {
            runner_slot: Arc::clone(&runner_slot),
            client_slot: Arc::clone(&client_slot),
        });

        assert!(
            runner_slot.lock().is_none() && client_slot.lock().is_none(),
            "cleanup guard must clear both runner and client slots synchronously"
        );
        assert!(
            runner_dropped_rx.await.is_err(),
            "aborted bot runner task must release its captured state"
        );
        accept_task.await.expect("test: loopback server observed EOF");
        assert_eq!(
            active_peers.load(Ordering::SeqCst),
            0,
            "disconnect_session must close the underlying TCP connection"
        );
    })
    .await
    .expect("test: listener_cleanup_guard test timed out");
}

#[cfg(not(feature = "whatsapp-web"))]
#[tokio::test]
async fn disabled_feature_stub_reports_clear_error_on_runtime_calls() {
    tokio::time::timeout(ASYNC_TEST_BUDGET, async {
        let dir = TempDir::new().expect("test: temp dir");
        let db_file = dir.path().join("stub.sqlite").to_string_lossy().into_owned();
        let channel = WhatsAppWebChannel::new(db_file, None, None, vec!["*".to_owned()])
            .with_ws_url(None)
            .with_read_pool_size(Some(2));

        assert_eq!(channel.name(), "whatsapp");
        assert!(!channel.health_check().await);
        assert!(channel.send(&SendMessage::new("hi", "+15550100101")).await.is_err());
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        assert!(channel.listen(tx).await.is_err());
    })
    .await
    .expect("test: disabled_feature_stub timed out");
}
