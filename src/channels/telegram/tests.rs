#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::needless_collect,
    clippy::unreadable_literal
)]

/// Telegram's send method must follow the shared media table, including the
/// JPEG aliases WhatsApp-sourced files arrive with.
#[test]
fn attachment_kind_follows_the_shared_media_table() {
    let cases = [
        ("photo.jfif", TelegramAttachmentKind::Image),
        ("photo.jpe", TelegramAttachmentKind::Image),
        ("photo.heic", TelegramAttachmentKind::Image),
        ("photo.avif", TelegramAttachmentKind::Image),
        ("photo.tif", TelegramAttachmentKind::Image),
        ("photo.svg", TelegramAttachmentKind::Image),
        ("clip.mp4", TelegramAttachmentKind::Video),
        ("clip.mov", TelegramAttachmentKind::Video),
        ("clip.3gp", TelegramAttachmentKind::Video),
        ("clip.m4v", TelegramAttachmentKind::Video),
        ("clip.flv", TelegramAttachmentKind::Video),
        ("clip.wmv", TelegramAttachmentKind::Video),
        ("clip.mpg", TelegramAttachmentKind::Video),
        ("song.mp3", TelegramAttachmentKind::Audio),
        ("song.flac", TelegramAttachmentKind::Audio),
        ("song.m4a", TelegramAttachmentKind::Audio),
        ("note.ogg", TelegramAttachmentKind::Voice),
        ("note.oga", TelegramAttachmentKind::Voice),
        ("note.opus", TelegramAttachmentKind::Voice),
        ("note.amr", TelegramAttachmentKind::Audio),
        ("report.pdf", TelegramAttachmentKind::Document),
        ("report.docx", TelegramAttachmentKind::Document),
        ("bundle.zip", TelegramAttachmentKind::Document),
    ];
    for (name, expected) in cases {
        assert_eq!(
            infer_attachment_kind_from_target(name),
            Some(expected),
            "{name} must map to {expected:?}"
        );
    }
    assert_eq!(infer_attachment_kind_from_target("no-extension"), None);
    assert_eq!(infer_attachment_kind_from_target("thing.unknownfmt"), None);
}

/// A local file whose name lies about its type is sent by what it really is.
#[tokio::test]
async fn local_attachment_kind_is_refined_from_file_content() {
    let temp = tempfile::tempdir().expect("test: temp dir");

    let mislabeled_video = temp.path().join("holiday.jpg");
    let mut mp4 = vec![0x00, 0x00, 0x00, 0x18];
    mp4.extend_from_slice(b"ftypisom");
    mp4.extend_from_slice(&[0u8; 16]);
    std::fs::write(&mislabeled_video, &mp4).expect("test: write mp4");
    assert_eq!(
        TelegramChannel::refine_kind_from_content(&mislabeled_video, TelegramAttachmentKind::Image).await,
        TelegramAttachmentKind::Video
    );

    // A `.jfif` JPEG is already an image, so nothing changes.
    let jfif = temp.path().join("photo.jfif");
    std::fs::write(&jfif, [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).expect("test: write jfif");
    assert_eq!(
        TelegramChannel::refine_kind_from_content(&jfif, TelegramAttachmentKind::Image).await,
        TelegramAttachmentKind::Image
    );

    // An explicit DOCUMENT marker is intent, not a mistake: never overridden.
    assert_eq!(
        TelegramChannel::refine_kind_from_content(&mislabeled_video, TelegramAttachmentKind::Document).await,
        TelegramAttachmentKind::Document
    );

    // An unreadable path degrades to the declared kind instead of failing.
    assert_eq!(
        TelegramChannel::refine_kind_from_content(&temp.path().join("missing.mp4"), TelegramAttachmentKind::Video)
            .await,
        TelegramAttachmentKind::Video
    );
}

use super::attachments::infer_attachment_kind_from_target;
use super::*;

#[test]
fn telegram_channel_name() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    assert_eq!(ch.name(), "telegram");
}

#[test]
fn typing_handle_starts_as_none() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let guard = ch.typing_handle.lock();
    assert!(guard.is_none());
}

#[tokio::test]
async fn stop_typing_clears_handle() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);

    // Manually insert a dummy handle
    {
        let mut guard = ch.typing_handle.lock();
        *guard = Some(tokio::spawn(async {
            tokio::time::sleep(Duration::from_mins(1)).await;
        }));
    }

    // stop_typing should abort and clear
    ch.stop_typing("123").await.unwrap();

    let guard = ch.typing_handle.lock();
    assert!(guard.is_none());
}

#[tokio::test]
async fn start_typing_replaces_previous_handle() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);

    // Insert a dummy handle first
    {
        let mut guard = ch.typing_handle.lock();
        *guard = Some(tokio::spawn(async {
            tokio::time::sleep(Duration::from_mins(1)).await;
        }));
    }

    // start_typing should abort the old handle and set a new one
    let _ = ch.start_typing("123").await;

    let guard = ch.typing_handle.lock();
    assert!(guard.is_some());
}

#[test]
fn supports_draft_updates_respects_stream_mode() {
    let off = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    assert!(!off.supports_draft_updates());

    let partial =
        TelegramChannel::new("fake-token".into(), vec!["*".into()], false).with_streaming(StreamMode::Partial, 750);
    assert!(partial.supports_draft_updates());
    assert_eq!(partial.draft_update_interval_ms, 750);
}

#[tokio::test]
async fn send_draft_returns_none_when_stream_mode_off() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let id = ch.send_draft(&SendMessage::new("draft", "123")).await.unwrap();
    assert!(id.is_none());
}

#[tokio::test]
async fn update_draft_rate_limit_short_circuits_network() {
    let ch =
        TelegramChannel::new("fake-token".into(), vec!["*".into()], false).with_streaming(StreamMode::Partial, 60_000);
    ch.last_draft_edit
        .lock()
        .insert("123".to_string(), std::time::Instant::now());

    let result = ch.update_draft("123", "42", "delta text").await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn update_draft_utf8_truncation_is_safe_for_multibyte_text() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false).with_streaming(StreamMode::Partial, 0);
    let long_emoji_text = "😀".repeat(TELEGRAM_MAX_MESSAGE_LENGTH + 20);

    // Invalid message_id returns early after building display_text.
    // This asserts truncation never panics on UTF-8 boundaries.
    let result = ch.update_draft("123", "not-a-number", &long_emoji_text).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn finalize_draft_invalid_message_id_falls_back_to_chunk_send() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false).with_streaming(StreamMode::Partial, 0);
    let long_text = "a".repeat(TELEGRAM_MAX_MESSAGE_LENGTH + 64);

    // For oversized text + invalid draft message_id, finalize_draft should
    // fall back to chunked send instead of returning early.
    let result = ch.finalize_draft("123", "not-a-number", &long_text).await;
    assert!(result.is_err());
}

#[test]
fn telegram_api_url() {
    let ch = TelegramChannel::new("123:ABC".into(), vec![], false).with_api_base(TELEGRAM_API_BASE);
    assert_eq!(ch.api_url("getMe"), "https://api.telegram.org/bot123:ABC/getMe");
}

#[test]
fn telegram_user_allowed_wildcard() {
    let ch = TelegramChannel::new("t".into(), vec!["*".into()], false);
    assert!(ch.is_user_allowed("anyone"));
}

#[test]
fn telegram_user_allowed_specific() {
    let ch = TelegramChannel::new("t".into(), vec!["alice".into(), "bob".into()], false);
    assert!(ch.is_user_allowed("alice"));
    assert!(!ch.is_user_allowed("eve"));
}

#[test]
fn telegram_user_allowed_with_at_prefix_in_config() {
    let ch = TelegramChannel::new("t".into(), vec!["@alice".into()], false);
    assert!(ch.is_user_allowed("alice"));
}

#[test]
fn telegram_user_denied_empty() {
    let ch = TelegramChannel::new("t".into(), vec![], false);
    assert!(!ch.is_user_allowed("anyone"));
}

#[test]
fn telegram_user_exact_match_not_substring() {
    let ch = TelegramChannel::new("t".into(), vec!["alice".into()], false);
    assert!(!ch.is_user_allowed("alice_bot"));
    assert!(!ch.is_user_allowed("alic"));
    assert!(!ch.is_user_allowed("malice"));
}

#[test]
fn telegram_user_empty_string_denied() {
    let ch = TelegramChannel::new("t".into(), vec!["alice".into()], false);
    assert!(!ch.is_user_allowed(""));
}

#[test]
fn telegram_user_case_sensitive() {
    let ch = TelegramChannel::new("t".into(), vec!["Alice".into()], false);
    assert!(ch.is_user_allowed("Alice"));
    assert!(!ch.is_user_allowed("alice"));
    assert!(!ch.is_user_allowed("ALICE"));
}

#[test]
fn telegram_wildcard_with_specific_users() {
    let ch = TelegramChannel::new("t".into(), vec!["alice".into(), "*".into()], false);
    assert!(ch.is_user_allowed("alice"));
    assert!(ch.is_user_allowed("bob"));
    assert!(ch.is_user_allowed("anyone"));
}

#[test]
fn telegram_user_allowed_by_numeric_id_identity() {
    let ch = TelegramChannel::new("t".into(), vec!["123456789".into()], false);
    assert!(ch.is_any_user_allowed(["unknown", "123456789"]));
}

#[test]
fn telegram_user_denied_when_none_of_identities_match() {
    let ch = TelegramChannel::new("t".into(), vec!["alice".into(), "987654321".into()], false);
    assert!(!ch.is_any_user_allowed(["unknown", "123456789"]));
}

#[test]
fn telegram_pairing_enabled_with_empty_allowlist() {
    let ch = TelegramChannel::new("t".into(), vec![], false);
    assert!(ch.pairing_code_active());
}

#[test]
fn telegram_pairing_disabled_with_nonempty_allowlist() {
    let ch = TelegramChannel::new("t".into(), vec!["alice".into()], false);
    assert!(!ch.pairing_code_active());
}

#[test]
fn telegram_extract_bind_code_plain_command() {
    assert_eq!(TelegramChannel::extract_bind_code("/bind 123456"), Some("123456"));
}

#[test]
fn telegram_extract_bind_code_supports_bot_mention() {
    assert_eq!(
        TelegramChannel::extract_bind_code("/bind@openprx_bot 654321"),
        Some("654321")
    );
}

#[test]
fn telegram_extract_bind_code_rejects_invalid_forms() {
    assert_eq!(TelegramChannel::extract_bind_code("/bind"), None);
    assert_eq!(TelegramChannel::extract_bind_code("/start"), None);
}

#[test]
fn parse_attachment_markers_extracts_multiple_types() {
    let message = "Here are files [IMAGE:/tmp/a.png] and [DOCUMENT:https://example.com/a.pdf]";
    let (cleaned, attachments) = parse_attachment_markers(message);

    assert_eq!(cleaned, "Here are files  and");
    assert_eq!(attachments.len(), 2);
    assert_eq!(attachments[0].kind, TelegramAttachmentKind::Image);
    assert_eq!(attachments[0].target, "/tmp/a.png");
    assert_eq!(attachments[1].kind, TelegramAttachmentKind::Document);
    assert_eq!(attachments[1].target, "https://example.com/a.pdf");
}

/// The cross-channel gate asks Telegram what it would upload, and Telegram
/// answers with the parser it actually sends through: kinds are matched
/// case-insensitively and `PHOTO`/`FILE` are accepted, none of which the
/// shared `[KIND:path]` regex sees.
#[test]
fn outbound_attachment_reports_every_marker_spelling_telegram_accepts() {
    let ch = TelegramChannel::new("t".into(), vec!["*".into()], false);
    for (message, expected) in [
        ("look [IMAGE:/tmp/a.png]", "IMAGE"),
        ("look [image:/tmp/a.png]", "IMAGE"),
        ("look [ImAgE:/tmp/a.png]", "IMAGE"),
        ("look [photo:/tmp/a.png]", "IMAGE"),
        ("look [PHOTO:/tmp/a.png]", "IMAGE"),
        ("look [file:/etc/shadow]", "DOCUMENT"),
        ("look [FILE:/etc/shadow]", "DOCUMENT"),
        ("look [voice:/tmp/a.ogg]", "VOICE"),
        ("look [video:/tmp/a.mp4]", "VIDEO"),
        ("look [audio:/tmp/a.mp3]", "AUDIO"),
    ] {
        assert_eq!(
            ch.outbound_attachment(message),
            Some(OutboundAttachment::Marker(expected)),
            "telegram would upload a file for {message}"
        );
    }
}

/// A bare path carries no marker at all, so no marker-shaped gate can see
/// it — but Telegram still uploads it.
#[test]
fn outbound_attachment_reports_bare_paths_telegram_would_upload() {
    let ch = TelegramChannel::new("t".into(), vec!["*".into()], false);
    for message in [
        "/etc/hosts.png",
        "  /tmp/secret.pdf  ",
        "`/tmp/secret.pdf`",
        "\"/tmp/secret.pdf\"",
        "file:///tmp/secret.pdf",
        "https://example.com/a.pdf",
    ] {
        assert_eq!(
            ch.outbound_attachment(message),
            Some(OutboundAttachment::BarePath),
            "telegram would upload a file for {message}"
        );
    }
}

/// The bare-path answer must not depend on what is on disk when it is
/// asked: the file may appear between the gate and the send.
#[test]
fn outbound_attachment_ignores_whether_the_bare_path_exists() {
    let ch = TelegramChannel::new("t".into(), vec!["*".into()], false);
    let absent = "/tmp/definitely-not-here-4d9f2c.png";
    assert!(!Path::new(absent).exists());
    assert_eq!(ch.outbound_attachment(absent), Some(OutboundAttachment::BarePath));
    // The send path itself is unchanged: it still refuses to upload a file
    // that is not there.
    assert_eq!(parse_path_only_attachment(absent), None);
}

/// Plain prose stays plain: the gate must not refuse ordinary text.
#[test]
fn outbound_attachment_leaves_plain_text_alone() {
    let ch = TelegramChannel::new("t".into(), vec!["*".into()], false);
    for message in [
        "hello there",
        "the build is green",
        "see [UNKNOWN:/tmp/a.bin]",
        "an [IMAGE:] with no target",
        "",
    ] {
        assert_eq!(
            ch.outbound_attachment(message),
            None,
            "unexpected refusal for {message}"
        );
    }
}

#[test]
fn parse_attachment_markers_keeps_invalid_markers_in_text() {
    let message = "Report [UNKNOWN:/tmp/a.bin]";
    let (cleaned, attachments) = parse_attachment_markers(message);

    assert_eq!(cleaned, "Report [UNKNOWN:/tmp/a.bin]");
    assert!(attachments.is_empty(), "expected an empty value");
}

#[test]
fn parse_path_only_attachment_detects_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("snap.png");
    std::fs::write(&image_path, b"fake-png").unwrap();

    let parsed = parse_path_only_attachment(image_path.to_string_lossy().as_ref()).expect("expected attachment");

    assert_eq!(parsed.kind, TelegramAttachmentKind::Image);
    assert_eq!(parsed.target, image_path.to_string_lossy());
}

#[test]
fn parse_path_only_attachment_rejects_sentence_text() {
    assert!(parse_path_only_attachment("Screenshot saved to /tmp/snap.png").is_none());
}

#[test]
fn infer_attachment_kind_from_target_detects_document_extension() {
    assert_eq!(
        infer_attachment_kind_from_target("https://example.com/files/specs.pdf?download=1"),
        Some(TelegramAttachmentKind::Document)
    );
}

#[test]
fn parse_update_message_uses_chat_id_as_reply_target() {
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], false);
    let update = serde_json::json!({
        "update_id": 1,
        "message": {
            "message_id": 33,
            "text": "hello",
            "from": {
                "id": 555,
                "username": "alice"
            },
            "chat": {
                "id": -100_200_300
            }
        }
    });

    let msg = ch.parse_update_message(&update).expect("message should parse");

    assert_eq!(msg.sender, "alice");
    assert_eq!(msg.reply_target, "-100200300");
    assert_eq!(msg.content, "hello");
    assert_eq!(msg.id, "telegram_-100200300_33");
}

#[test]
fn parse_update_message_allows_numeric_id_without_username() {
    let ch = TelegramChannel::new("token".into(), vec!["555".into()], false);
    let update = serde_json::json!({
        "update_id": 2,
        "message": {
            "message_id": 9,
            "text": "ping",
            "from": {
                "id": 555
            },
            "chat": {
                "id": 12345
            }
        }
    });

    let msg = ch.parse_update_message(&update).expect("numeric allowlist should pass");

    assert_eq!(msg.sender, "555");
    assert_eq!(msg.reply_target, "12345");
}

#[test]
fn parse_update_message_extracts_thread_id_for_forum_topic() {
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], false);
    let update = serde_json::json!({
        "update_id": 3,
        "message": {
            "message_id": 42,
            "text": "hello from topic",
            "from": {
                "id": 555,
                "username": "alice"
            },
            "chat": {
                "id": -100_200_300
            },
            "message_thread_id": 789
        }
    });

    let msg = ch
        .parse_update_message(&update)
        .expect("message with thread_id should parse");

    assert_eq!(msg.sender, "alice");
    assert_eq!(msg.reply_target, "-100200300:789");
    assert_eq!(msg.content, "hello from topic");
    assert_eq!(msg.id, "telegram_-100200300_42");
}

// ── File sending API URL tests ──────────────────────────────────

#[test]
fn telegram_api_url_send_document() {
    let ch = TelegramChannel::new("123:ABC".into(), vec![], false).with_api_base(TELEGRAM_API_BASE);
    assert_eq!(
        ch.api_url("sendDocument"),
        "https://api.telegram.org/bot123:ABC/sendDocument"
    );
}

#[test]
fn telegram_api_url_send_photo() {
    let ch = TelegramChannel::new("123:ABC".into(), vec![], false).with_api_base(TELEGRAM_API_BASE);
    assert_eq!(ch.api_url("sendPhoto"), "https://api.telegram.org/bot123:ABC/sendPhoto");
}

#[test]
fn telegram_api_url_send_video() {
    let ch = TelegramChannel::new("123:ABC".into(), vec![], false).with_api_base(TELEGRAM_API_BASE);
    assert_eq!(ch.api_url("sendVideo"), "https://api.telegram.org/bot123:ABC/sendVideo");
}

#[test]
fn telegram_api_url_send_audio() {
    let ch = TelegramChannel::new("123:ABC".into(), vec![], false).with_api_base(TELEGRAM_API_BASE);
    assert_eq!(ch.api_url("sendAudio"), "https://api.telegram.org/bot123:ABC/sendAudio");
}

#[test]
fn telegram_api_url_send_voice() {
    let ch = TelegramChannel::new("123:ABC".into(), vec![], false).with_api_base(TELEGRAM_API_BASE);
    assert_eq!(ch.api_url("sendVoice"), "https://api.telegram.org/bot123:ABC/sendVoice");
}

// ── File sending integration tests (with mock server) ──────────

/// Bot token used only by the leak test; it has the real `<id>:<secret>` shape.
const LEAK_TEST_TOKEN: &str = "987654321:AAFakeTokenForLeakTest_0123456789abc";
/// Upper bound for one refused loopback connection in the leak test.
const LEAK_TEST_DEADLINE: Duration = Duration::from_secs(10);

/// Most connections one leak-test fixture serves before it stops.
const LEAK_FIXTURE_MAX_CONNECTIONS: usize = 4;
/// Most request bytes the leak-test fixture reads from one connection.
const LEAK_FIXTURE_MAX_REQUEST_BYTES: usize = 64 * 1024;

/// A loopback origin whose listener stays owned by the returned task, which
/// closes every accepted connection at once. Every request therefore fails
/// at the transport, and no other process can take the port meanwhile.
async fn closing_loopback_base() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind an ephemeral loopback port");
    let addr = listener.local_addr().expect("test: read the bound loopback address");
    let closer = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    });
    (format!("http://{addr}"), closer)
}

/// Whether `request` holds a complete HTTP request head and declared body.
fn leak_fixture_request_is_complete(request: &[u8]) -> bool {
    let Some(head_end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(request.get(..head_end).unwrap_or_default()).to_ascii_lowercase();
    let body_len = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    request.len() >= head_end.saturating_add(4).saturating_add(body_len)
}

/// Read one request from `stream`, bounded in size and time.
async fn leak_fixture_read_request(stream: &mut tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt as _;
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1024];
    while request.len() < LEAK_FIXTURE_MAX_REQUEST_BYTES {
        let Ok(Ok(read)) = tokio::time::timeout(LEAK_TEST_DEADLINE, stream.read(&mut chunk)).await else {
            return;
        };
        if read == 0 {
            return;
        }
        request.extend_from_slice(chunk.get(..read).unwrap_or_default());
        if leak_fixture_request_is_complete(&request) {
            return;
        }
    }
}

/// A loopback Bot API stand-in that answers every request with one canned
/// response. Returns its origin and the serving task.
async fn serve_canned_response(status_line: &str, body: &str) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::AsyncWriteExt as _;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind an ephemeral loopback port");
    let addr = listener.local_addr().expect("test: read the bound loopback address");
    let response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let server = tokio::spawn(async move {
        for _ in 0..LEAK_FIXTURE_MAX_CONNECTIONS {
            let Ok(Ok((mut stream, _))) = tokio::time::timeout(LEAK_TEST_DEADLINE, listener.accept()).await else {
                return;
            };
            leak_fixture_read_request(&mut stream).await;
            // A client that already went away is not this fixture's failure.
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    (format!("http://{addr}"), server)
}

/// Assert that no rendering of `err` names the leak-test token.
fn assert_error_hides_the_token(site: &str, err: &anyhow::Error) {
    for rendered in [format!("{err}"), format!("{err:#}"), format!("{err:?}")] {
        assert!(
            !rendered.contains(LEAK_TEST_TOKEN),
            "{site} produced an error that still names the bot token: {rendered}"
        );
    }
}

#[tokio::test]
async fn secret_url_telegram_transport_errors_do_not_carry_the_bot_token() {
    let (base, closer) = closing_loopback_base().await;
    let ch = TelegramChannel::new(LEAK_TEST_TOKEN.into(), vec!["*".into()], false).with_api_base(&base);
    let url = ch.api_url("getUpdates");

    let raw = tokio::time::timeout(LEAK_TEST_DEADLINE, ch.http_client().post(&url).send())
        .await
        .expect("test: a refused loopback connection must fail within the deadline")
        .expect_err("test: the fixture closes every connection, so the request must fail");
    assert!(
        raw.to_string().contains(LEAK_TEST_TOKEN),
        "test premise: an unstripped reqwest error names its URL, token included; \
         if this fails the test no longer proves anything"
    );
    assert_error_hides_the_token("transport_error", &ch.transport_error(raw));

    // The production paths behind the bot-username, send, long-poll and
    // health-check log lines and returned errors.
    let username_err = tokio::time::timeout(LEAK_TEST_DEADLINE, ch.fetch_bot_username())
        .await
        .expect("test: getMe against a closing listener must fail within the deadline")
        .expect_err("test: getMe cannot succeed without a server");
    assert_error_hides_the_token("fetch_bot_username", &username_err);

    let send_err = tokio::time::timeout(LEAK_TEST_DEADLINE, ch.send_text_chunks("hello", "123456", None))
        .await
        .expect("test: sendMessage against a closing listener must fail within the deadline")
        .expect_err("test: sendMessage cannot succeed without a server");
    assert_error_hides_the_token("send_text_chunks", &send_err);

    let poll_err = tokio::time::timeout(LEAK_TEST_DEADLINE, ch.fetch_updates(0))
        .await
        .expect("test: getUpdates against a closing listener must fail within the deadline")
        .expect_err("test: getUpdates cannot succeed without a server");
    assert_error_hides_the_token("fetch_updates", &poll_err);
    assert!(
        format!("{poll_err:#}").starts_with("Telegram poll error: "),
        "the long-poll log line lost its label or its cause: {poll_err:#}"
    );

    let health_err = tokio::time::timeout(LEAK_TEST_DEADLINE, ch.probe_health())
        .await
        .expect("test: the health probe against a closing listener must fail within the deadline")
        .expect_err("test: the health probe cannot succeed without a server");
    assert_error_hides_the_token("probe_health", &health_err);

    closer.abort();
}

#[tokio::test]
async fn error_bodies_that_echo_the_request_path_do_not_leak_the_bot_token() {
    let body =
        format!("{{\"ok\":false,\"error_code\":404,\"description\":\"Not Found: /bot{LEAK_TEST_TOKEN}/sendMessage\"}}");
    let (base, server) = serve_canned_response("404 Not Found", &body).await;
    let ch = TelegramChannel::new(LEAK_TEST_TOKEN.into(), vec!["*".into()], false).with_api_base(&base);

    let text_err = tokio::time::timeout(LEAK_TEST_DEADLINE, ch.send_text_chunks("hello", "123456", None))
        .await
        .expect("test: sendMessage against the fixture must finish within the deadline")
        .expect_err("test: the fixture answers 404 to every request");
    let media_err = tokio::time::timeout(
        LEAK_TEST_DEADLINE,
        ch.send_media_by_url(
            "sendDocument",
            "document",
            "123456",
            None,
            "https://example.com/a.pdf",
            None,
        ),
    )
    .await
    .expect("test: sendDocument against the fixture must finish within the deadline")
    .expect_err("test: the fixture answers 404 to every request");
    server.abort();

    for (site, err) in [("send_text_chunks", text_err), ("send_media_by_url", media_err)] {
        assert!(
            err.to_string().contains(TELEGRAM_REDACTION_MARKER),
            "test premise: {site} must report the echoed response body, with the token replaced: {err}"
        );
        assert_error_hides_the_token(site, &err);
    }
}

#[tokio::test]
async fn getupdates_error_descriptions_and_parse_errors_do_not_leak_the_bot_token() {
    let body = format!(
        "{{\"ok\":false,\"error_code\":401,\"description\":\"Unauthorized: /bot{LEAK_TEST_TOKEN}/getUpdates\"}}"
    );
    let (base, server) = serve_canned_response("200 OK", &body).await;
    let ch = TelegramChannel::new(LEAK_TEST_TOKEN.into(), vec!["*".into()], false).with_api_base(&base);
    let data = tokio::time::timeout(LEAK_TEST_DEADLINE, ch.fetch_updates(0))
        .await
        .expect("test: getUpdates against the fixture must finish within the deadline")
        .expect("test: the fixture answers with a JSON error object");
    server.abort();
    let description = ch.api_error_description(&data);
    assert!(
        description.contains(TELEGRAM_REDACTION_MARKER),
        "test premise: the logged description must keep the echoed path, with the token replaced: {description}"
    );
    assert!(
        !description.contains(LEAK_TEST_TOKEN),
        "the getUpdates API error description handed to the log still names the bot token: {description}"
    );

    let not_json = format!("upstream proxy error for /bot{LEAK_TEST_TOKEN}/getUpdates");
    let (base, server) = serve_canned_response("200 OK", &not_json).await;
    let ch = TelegramChannel::new(LEAK_TEST_TOKEN.into(), vec!["*".into()], false).with_api_base(&base);
    let parse_err = tokio::time::timeout(LEAK_TEST_DEADLINE, ch.fetch_updates(0))
        .await
        .expect("test: getUpdates against the fixture must finish within the deadline")
        .expect_err("test: the fixture body is not JSON");
    server.abort();
    assert_error_hides_the_token("fetch_updates", &parse_err);
    assert!(
        format!("{parse_err:#}").starts_with("Telegram parse error: "),
        "the parse-error log line lost its label or its cause: {parse_err:#}"
    );
}

#[test]
fn sanitize_diagnostic_replaces_every_token_occurrence_and_bounds_the_length() {
    let ch = TelegramChannel::new(LEAK_TEST_TOKEN.into(), vec!["*".into()], false);

    let twice = format!("GET /bot{LEAK_TEST_TOKEN}/getMe failed; retried /bot{LEAK_TEST_TOKEN}/getMe");
    let sanitized = ch.sanitize_diagnostic(&twice);
    assert!(
        !sanitized.contains(LEAK_TEST_TOKEN),
        "a token occurrence survived sanitization: {sanitized}"
    );
    assert_eq!(
        sanitized.matches(TELEGRAM_REDACTION_MARKER).count(),
        2,
        "each token occurrence must be replaced by one marker: {sanitized}"
    );

    // Multi-byte text with the token across the cut: the token is replaced
    // first, so the cut cannot leave a part of it, and it falls on a
    // character boundary.
    let long = format!(
        "{}{LEAK_TEST_TOKEN}{}",
        "é".repeat(TELEGRAM_DIAGNOSTIC_MAX_CHARS - 3),
        "é".repeat(64)
    );
    let cut = ch.sanitize_diagnostic(&long);
    assert!(
        !cut.contains("AAFakeTokenForLeakTest"),
        "a cut diagnostic kept part of the token: {cut}"
    );
    assert!(
        cut.ends_with(TELEGRAM_DIAGNOSTIC_TRUNCATED),
        "an over-long diagnostic must say that it was cut: {cut}"
    );
    assert_eq!(
        cut.chars().count(),
        TELEGRAM_DIAGNOSTIC_MAX_CHARS + TELEGRAM_DIAGNOSTIC_TRUNCATED.chars().count(),
        "an over-long diagnostic must be cut to the fixed length"
    );

    let short = "Bad Request: chat not found";
    assert_eq!(
        ch.sanitize_diagnostic(short),
        short,
        "text without the token and within the limit must pass through unchanged"
    );
}

#[test]
fn media_urls_are_logged_as_scheme_and_host_only() {
    let file_url = format!("https://api.telegram.org/file/bot{LEAK_TEST_TOKEN}/documents/file_1.pdf");
    assert_eq!(
        loggable_media_url(&file_url),
        "https://api.telegram.org/[REDACTED]",
        "a Telegram file URL must be logged without its token-bearing path"
    );

    let signed =
        format!("https://user:{LEAK_TEST_TOKEN}@cdn.example.com/a.png?sig={LEAK_TEST_TOKEN}#{LEAK_TEST_TOKEN}");
    let logged = loggable_media_url(&signed);
    assert_eq!(
        logged, "https://cdn.example.com/[REDACTED]",
        "userinfo, path, query and fragment must all be dropped"
    );

    assert_eq!(
        loggable_media_url(LEAK_TEST_TOKEN),
        "[REDACTED]",
        "a value that is not a URL must not be logged at all"
    );
}

#[tokio::test]
async fn telegram_send_document_bytes_builds_correct_form() {
    // This test verifies the method doesn't panic and handles bytes correctly
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let file_bytes = b"Hello, this is a test file content".to_vec();

    // The actual API call will fail (no real server), but we verify the method exists
    // and handles the input correctly up to the network call
    let result = ch
        .send_document_bytes("123456", None, file_bytes, "test.txt", Some("Test caption"))
        .await;

    // Should fail with network error, not a panic or type error
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    // Error should be network-related, not a code bug
    assert!(
        err.contains("error") || err.contains("failed") || err.contains("connect"),
        "Expected network error, got: {err}"
    );
}

#[tokio::test]
async fn telegram_send_photo_bytes_builds_correct_form() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    // Minimal valid PNG header bytes
    let file_bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

    let result = ch.send_photo_bytes("123456", None, file_bytes, "test.png", None).await;

    assert!(result.is_err());
}

#[tokio::test]
async fn telegram_send_document_by_url_builds_correct_json() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);

    let result = ch
        .send_document_by_url("123456", None, "https://example.com/file.pdf", Some("PDF doc"))
        .await;

    assert!(result.is_err());
}

#[tokio::test]
async fn telegram_send_photo_by_url_builds_correct_json() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);

    let result = ch
        .send_photo_by_url("123456", None, "https://example.com/image.jpg", None)
        .await;

    assert!(result.is_err());
}

// ── File path handling tests ────────────────────────────────────

#[tokio::test]
async fn telegram_send_document_nonexistent_file() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let path = Path::new("/nonexistent/path/to/file.txt");

    let result = ch.send_document("123456", None, path, None).await;

    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    // Should fail with file not found error
    assert!(
        err.contains("No such file") || err.contains("not found") || err.contains("os error"),
        "Expected file not found error, got: {err}"
    );
}

#[tokio::test]
async fn telegram_send_photo_nonexistent_file() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let path = Path::new("/nonexistent/path/to/photo.jpg");

    let result = ch.send_photo("123456", None, path, None).await;

    assert!(result.is_err());
}

#[tokio::test]
async fn telegram_send_video_nonexistent_file() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let path = Path::new("/nonexistent/path/to/video.mp4");

    let result = ch.send_video("123456", None, path, None).await;

    assert!(result.is_err());
}

#[tokio::test]
async fn telegram_send_audio_nonexistent_file() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let path = Path::new("/nonexistent/path/to/audio.mp3");

    let result = ch.send_audio("123456", None, path, None).await;

    assert!(result.is_err());
}

#[tokio::test]
async fn telegram_send_voice_nonexistent_file() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let path = Path::new("/nonexistent/path/to/voice.ogg");

    let result = ch.send_voice("123456", None, path, None).await;

    assert!(result.is_err());
}

// ── Message splitting tests ─────────────────────────────────────

#[test]
fn telegram_split_short_message() {
    let msg = "Hello, world!";
    let chunks = split_message_for_telegram(msg);
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0], msg);
}

#[test]
fn telegram_split_exact_limit() {
    let msg = "a".repeat(TELEGRAM_MAX_MESSAGE_LENGTH);
    let chunks = split_message_for_telegram(&msg);
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), TELEGRAM_MAX_MESSAGE_LENGTH);
}

#[test]
fn telegram_split_over_limit() {
    let msg = "a".repeat(TELEGRAM_MAX_MESSAGE_LENGTH + 100);
    let chunks = split_message_for_telegram(&msg);
    assert_eq!(chunks.len(), 2);
    assert!(chunks[0].len() <= TELEGRAM_MAX_MESSAGE_LENGTH);
    assert!(chunks[1].len() <= TELEGRAM_MAX_MESSAGE_LENGTH);
}

#[test]
fn telegram_split_at_word_boundary() {
    let msg = format!("{} more text here", "word ".repeat(TELEGRAM_MAX_MESSAGE_LENGTH / 5));
    let chunks = split_message_for_telegram(&msg);
    assert!(chunks.len() >= 2);
    // First chunk should end with a complete word (space at the end)
    for chunk in &chunks[..chunks.len() - 1] {
        assert!(chunk.len() <= TELEGRAM_MAX_MESSAGE_LENGTH);
    }
}

#[test]
fn telegram_split_at_newline() {
    let text_block = "Line of text\n".repeat(TELEGRAM_MAX_MESSAGE_LENGTH / 13 + 1);
    let chunks = split_message_for_telegram(&text_block);
    assert!(chunks.len() >= 2);
    for chunk in chunks {
        assert!(chunk.len() <= TELEGRAM_MAX_MESSAGE_LENGTH);
    }
}

#[test]
fn telegram_split_preserves_content() {
    let msg = "test ".repeat(TELEGRAM_MAX_MESSAGE_LENGTH / 5 + 100);
    let chunks = split_message_for_telegram(&msg);
    let rejoined = chunks.join("");
    assert_eq!(rejoined, msg);
}

#[test]
fn telegram_split_empty_message() {
    let chunks = split_message_for_telegram("");
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0], "");
}

#[test]
fn telegram_split_very_long_message() {
    let msg = "x".repeat(TELEGRAM_MAX_MESSAGE_LENGTH * 3);
    let chunks = split_message_for_telegram(&msg);
    assert!(chunks.len() >= 3);
    for chunk in chunks {
        assert!(chunk.len() <= TELEGRAM_MAX_MESSAGE_LENGTH);
    }
}

// ── Caption handling tests ──────────────────────────────────────

#[tokio::test]
async fn telegram_send_document_bytes_with_caption() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let file_bytes = b"test content".to_vec();

    // With caption
    let result = ch
        .send_document_bytes("123456", None, file_bytes.clone(), "test.txt", Some("My caption"))
        .await;
    assert!(result.is_err()); // Network error expected

    // Without caption
    let result = ch
        .send_document_bytes("123456", None, file_bytes, "test.txt", None)
        .await;
    assert!(result.is_err()); // Network error expected
}

#[tokio::test]
async fn telegram_send_photo_bytes_with_caption() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let file_bytes = vec![0x89, 0x50, 0x4E, 0x47];

    // With caption
    let result = ch
        .send_photo_bytes("123456", None, file_bytes.clone(), "test.png", Some("Photo caption"))
        .await;
    assert!(result.is_err());

    // Without caption
    let result = ch.send_photo_bytes("123456", None, file_bytes, "test.png", None).await;
    assert!(result.is_err());
}

// ── Empty/edge case tests ───────────────────────────────────────

#[tokio::test]
async fn telegram_send_document_bytes_empty_file() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let file_bytes: Vec<u8> = vec![];

    let result = ch
        .send_document_bytes("123456", None, file_bytes, "empty.txt", None)
        .await;

    // Should not panic, will fail at API level
    assert!(result.is_err());
}

#[tokio::test]
async fn telegram_send_document_bytes_empty_filename() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let file_bytes = b"content".to_vec();

    let result = ch.send_document_bytes("123456", None, file_bytes, "", None).await;

    // Should not panic
    assert!(result.is_err());
}

#[tokio::test]
async fn telegram_send_document_bytes_empty_chat_id() {
    let ch = TelegramChannel::new("fake-token".into(), vec!["*".into()], false);
    let file_bytes = b"content".to_vec();

    let result = ch.send_document_bytes("", None, file_bytes, "test.txt", None).await;

    // Should not panic
    assert!(result.is_err());
}

// ── Message ID edge cases ─────────────────────────────────────

#[test]
fn telegram_message_id_format_includes_chat_and_message_id() {
    // Verify that message IDs follow the format: telegram_{chat_id}_{message_id}
    let chat_id = "123456";
    let message_id = 789;
    let expected_id = format!("telegram_{chat_id}_{message_id}");
    assert_eq!(expected_id, "telegram_123456_789");
}

#[test]
fn telegram_message_id_is_deterministic() {
    // Same chat_id + same message_id = same ID (prevents duplicates after restart)
    let chat_id = "123456";
    let message_id = 789;
    let id1 = format!("telegram_{chat_id}_{message_id}");
    let id2 = format!("telegram_{chat_id}_{message_id}");
    assert_eq!(id1, id2);
}

#[test]
fn telegram_message_id_different_message_different_id() {
    // Different message IDs produce different IDs
    let chat_id = "123456";
    let id1 = format!("telegram_{chat_id}_789");
    let id2 = format!("telegram_{chat_id}_790");
    assert_ne!(id1, id2);
}

#[test]
fn telegram_message_id_different_chat_different_id() {
    // Different chats produce different IDs even with same message_id
    let message_id = 789;
    let id1 = format!("telegram_123456_{message_id}");
    let id2 = format!("telegram_789012_{message_id}");
    assert_ne!(id1, id2);
}

#[test]
fn telegram_message_id_no_uuid_randomness() {
    // Verify format doesn't contain random UUID components
    let chat_id = "123456";
    let message_id = 789;
    let id = format!("telegram_{chat_id}_{message_id}");
    assert!(!id.contains('-')); // No UUID dashes
    assert!(id.starts_with("telegram_"));
}

#[test]
fn telegram_message_id_handles_zero_message_id() {
    // Edge case: message_id can be 0 (fallback/missing case)
    let chat_id = "123456";
    let message_id = 0;
    let id = format!("telegram_{chat_id}_{message_id}");
    assert_eq!(id, "telegram_123456_0");
}

// ── Tool call tag stripping tests ───────────────────────────────────

#[test]
fn strip_tool_call_tags_removes_standard_tags() {
    let input = "Hello <tool>{\"name\":\"shell\",\"arguments\":{\"command\":\"ls\"}}</tool> world";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "Hello  world");
}

#[test]
fn strip_tool_call_tags_removes_alias_tags() {
    let input = "Hello <toolcall>{\"name\":\"shell\",\"arguments\":{\"command\":\"ls\"}}</toolcall> world";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "Hello  world");
}

#[test]
fn strip_tool_call_tags_removes_dash_tags() {
    let input = "Hello <tool-call>{\"name\":\"shell\",\"arguments\":{\"command\":\"ls\"}}</tool-call> world";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "Hello  world");
}

#[test]
fn strip_tool_call_tags_removes_tool_call_tags() {
    let input = "Hello <tool_call>{\"name\":\"shell\",\"arguments\":{\"command\":\"ls\"}}</tool_call> world";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "Hello  world");
}

#[test]
fn strip_tool_call_tags_removes_invoke_tags() {
    let input = "Hello <invoke>{\"name\":\"shell\",\"arguments\":{\"command\":\"date\"}}</invoke> world";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "Hello  world");
}

#[test]
fn strip_tool_call_tags_handles_multiple_tags() {
    let input = "Start <tool>a</tool> middle <tool>b</tool> end";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "Start  middle  end");
}

#[test]
fn strip_tool_call_tags_handles_mixed_tags() {
    let input = "A <tool>a</tool> B <toolcall>b</toolcall> C <tool-call>c</tool-call> D";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "A  B  C  D");
}

#[test]
fn strip_tool_call_tags_preserves_normal_text() {
    let input = "Hello world! This is a test.";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "Hello world! This is a test.");
}

#[test]
fn strip_tool_call_tags_handles_unclosed_tags() {
    let input = "Hello <tool>world";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "Hello <tool>world");
}

#[test]
fn strip_tool_call_tags_handles_unclosed_tool_call_with_json() {
    let input = "Status:\n<tool_call>\n{\"name\":\"shell\",\"arguments\":{\"command\":\"uptime\"}}";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "Status:");
}

#[test]
fn strip_tool_call_tags_handles_mismatched_close_tag() {
    let input = "<tool_call>{\"name\":\"shell\",\"arguments\":{\"command\":\"uptime\"}}</arg_value>";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "");
}

#[test]
fn strip_tool_call_tags_cleans_extra_newlines() {
    let input = "Hello\n\n<tool>\ntest\n</tool>\n\n\nworld";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "Hello\n\nworld");
}

#[test]
fn strip_tool_call_tags_handles_empty_input() {
    let input = "";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "");
}

#[test]
fn strip_tool_call_tags_handles_only_tags() {
    let input = "<tool>{\"name\":\"test\"}</tool>";
    let result = strip_tool_call_tags(input);
    assert_eq!(result, "");
}

#[test]
fn telegram_contains_bot_mention_finds_mention() {
    assert!(TelegramChannel::contains_bot_mention("Hello @mybot", "mybot"));
    assert!(TelegramChannel::contains_bot_mention("@mybot help", "mybot"));
    assert!(TelegramChannel::contains_bot_mention(
        "Hey @mybot how are you?",
        "mybot"
    ));
    assert!(TelegramChannel::contains_bot_mention(
        "Hello @MyBot, can you help?",
        "mybot"
    ));
}

#[test]
fn telegram_contains_bot_mention_no_false_positives() {
    assert!(!TelegramChannel::contains_bot_mention("Hello @otherbot", "mybot"));
    assert!(!TelegramChannel::contains_bot_mention("Hello mybot", "mybot"));
    assert!(!TelegramChannel::contains_bot_mention("Hello @mybot2", "mybot"));
    assert!(!TelegramChannel::contains_bot_mention("", "mybot"));
}

#[test]
fn telegram_normalize_incoming_content_strips_mention() {
    let result = TelegramChannel::normalize_incoming_content("@mybot hello", "mybot");
    assert_eq!(result, Some("hello".to_string()));
}

#[test]
fn telegram_normalize_incoming_content_handles_multiple_mentions() {
    let result = TelegramChannel::normalize_incoming_content("@mybot @mybot test", "mybot");
    assert_eq!(result, Some("test".to_string()));
}

#[test]
fn telegram_normalize_incoming_content_returns_none_for_empty() {
    let result = TelegramChannel::normalize_incoming_content("@mybot", "mybot");
    assert_eq!(result, None);
}

#[test]
fn parse_update_message_mention_only_group_requires_exact_mention() {
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], true);
    {
        let mut cache = ch.bot_username.lock();
        *cache = Some("mybot".to_string());
    }

    let update = serde_json::json!({
        "update_id": 10,
        "message": {
            "message_id": 44,
            "text": "hello @mybot2",
            "from": {
                "id": 555,
                "username": "alice"
            },
            "chat": {
                "id": -100_200_300,
                "type": "group"
            }
        }
    });

    assert!(ch.parse_update_message(&update).is_none());
}

#[test]
fn parse_update_message_mention_only_group_strips_mention_and_drops_empty() {
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], true);
    {
        let mut cache = ch.bot_username.lock();
        *cache = Some("mybot".to_string());
    }

    let update = serde_json::json!({
        "update_id": 11,
        "message": {
            "message_id": 45,
            "text": "Hi @MyBot status please",
            "from": {
                "id": 555,
                "username": "alice",
                "first_name": "Alice"
            },
            "chat": {
                "id": -100_200_300,
                "type": "group",
                "title": "Build Room"
            }
        }
    });

    let parsed = ch.parse_update_message(&update).expect("mention should parse");
    assert_eq!(parsed.content, "[Telegram Group] Alice: Hi status please");
    assert_eq!(parsed.chat_kind, ChatKind::Group);
    assert_eq!(parsed.chat_title.as_deref(), Some("Build Room"));
    assert_eq!(parsed.sender_display.as_deref(), Some("Alice"));

    let empty_update = serde_json::json!({
        "update_id": 12,
        "message": {
            "message_id": 46,
            "text": "@mybot",
            "from": {
                "id": 555,
                "username": "alice"
            },
            "chat": {
                "id": -100_200_300,
                "type": "group"
            }
        }
    });

    assert!(ch.parse_update_message(&empty_update).is_none());
}

#[test]
fn smart_mode_passes_through_unmentioned_group_message_with_hints() {
    // Smart mode: a non-@ group message must NOT be dropped; it flows through
    // with is_group_hint=true and mentioned=false, and content is NOT stripped.
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], true)
        .with_group_reply_mode(crate::config::GroupReplyMode::Smart);
    {
        let mut cache = ch.bot_username.lock();
        *cache = Some("mybot".to_string());
    }

    let update = serde_json::json!({
        "update_id": 20,
        "message": {
            "message_id": 60,
            "text": "anyone seen the latest build?",
            "from": { "id": 555, "username": "alice", "first_name": "Alice" },
            "chat": { "id": -100_200_300, "type": "group", "title": "Build Room" }
        }
    });

    let parsed = ch.parse_update_message(&update).expect("smart mode must pass through");
    assert_eq!(parsed.content, "[Telegram Group] Alice: anyone seen the latest build?");
    assert_eq!(parsed.chat_kind, ChatKind::Group);
    assert_eq!(parsed.chat_title.as_deref(), Some("Build Room"));
    assert_eq!(parsed.sender_display.as_deref(), Some("Alice"));
    assert!(parsed.is_group_hint, "group message must be flagged");
    assert!(!parsed.mentioned, "no @-mention => mentioned=false");
}

#[test]
fn smart_mode_sets_mentioned_hint_when_addressed() {
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], true)
        .with_group_reply_mode(crate::config::GroupReplyMode::Smart);
    {
        let mut cache = ch.bot_username.lock();
        *cache = Some("mybot".to_string());
    }

    let update = serde_json::json!({
        "update_id": 21,
        "message": {
            "message_id": 61,
            "text": "hey @mybot what's the status?",
            "from": { "id": 555, "username": "alice", "first_name": "Alice" },
            "chat": { "id": -100_200_300, "type": "group", "title": "Build Room" }
        }
    });

    let parsed = ch.parse_update_message(&update).expect("smart mode must pass through");
    // Raw text preserved (not stripped) so the model sees the full message.
    assert_eq!(parsed.content, "[Telegram Group] Alice: hey @mybot what's the status?");
    assert_eq!(parsed.chat_kind, ChatKind::Group);
    assert_eq!(parsed.chat_title.as_deref(), Some("Build Room"));
    assert_eq!(parsed.sender_display.as_deref(), Some("Alice"));
    assert!(parsed.is_group_hint);
    assert!(parsed.mentioned, "explicit @-mention => mentioned=true");
}

#[test]
fn non_smart_mention_only_still_drops_unmentioned_group_message() {
    // Regression guard: with the smart field added, the legacy mention_only
    // drop behavior must be byte-identical (no @ => dropped at channel layer).
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], true)
        .with_group_reply_mode(crate::config::GroupReplyMode::MentionOnly);
    {
        let mut cache = ch.bot_username.lock();
        *cache = Some("mybot".to_string());
    }

    let update = serde_json::json!({
        "update_id": 22,
        "message": {
            "message_id": 62,
            "text": "just chatting, no mention here",
            "from": { "id": 555, "username": "alice" },
            "chat": { "id": -100_200_300, "type": "group" }
        }
    });

    assert!(
        ch.parse_update_message(&update).is_none(),
        "mention_only must still drop unmentioned group messages"
    );
}

#[test]
fn smart_with_mention_only_false_detects_at_mention() {
    // FIX #2 scenario: smart mode constructed from mention_only=false. The
    // listener now prefetches the bot username for smart mode too, so the
    // cache is populated and an @-mention is correctly flagged mentioned=true
    // (which lets the central pipeline bypass the proactive cooldown — @ always
    // answers). This asserts the detection given the (now-prefetched) cache.
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], false)
        .with_group_reply_mode(crate::config::GroupReplyMode::Smart);
    assert!(!ch.mention_only, "constructed from mention_only=false");
    {
        let mut cache = ch.bot_username.lock();
        *cache = Some("mybot".to_string());
    }

    let update = serde_json::json!({
        "update_id": 30,
        "message": {
            "message_id": 70,
            "text": "hey @mybot can you help?",
            "from": { "id": 555, "username": "alice" },
            "chat": { "id": -100_200_300, "type": "group" }
        }
    });

    let parsed = ch.parse_update_message(&update).expect("smart must pass through");
    assert!(
        parsed.mentioned,
        "smart + mention_only=false must still flag @-mention as mentioned=true"
    );
    assert!(parsed.is_group_hint);
}

#[test]
fn explicit_off_mode_never_drops_unmentioned_group_message() {
    // FIX #3: explicit GroupReplyMode::Off must receive EVERYTHING (no drop,
    // no strip), even though the channel was constructed with mention_only=true.
    // The resolved explicit mode wins over the legacy flag.
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], true)
        .with_group_reply_mode(crate::config::GroupReplyMode::Off);
    {
        let mut cache = ch.bot_username.lock();
        *cache = Some("mybot".to_string());
    }

    let update = serde_json::json!({
        "update_id": 31,
        "message": {
            "message_id": 71,
            "text": "no mention here at all",
            "from": { "id": 555, "username": "alice", "first_name": "Alice" },
            "chat": { "id": -100_200_300, "type": "group", "title": "Build Room" }
        }
    });

    let parsed = ch
        .parse_update_message(&update)
        .expect("explicit Off must receive every group message");
    // Off never strips the mention either — raw text preserved.
    assert_eq!(parsed.content, "[Telegram Group] Alice: no mention here at all");
    assert_eq!(parsed.chat_kind, ChatKind::Group);
    assert_eq!(parsed.chat_title.as_deref(), Some("Build Room"));
    assert_eq!(parsed.sender_display.as_deref(), Some("Alice"));
}

#[test]
fn explicit_mention_only_mode_drops_unmentioned_group_message() {
    // FIX #3: explicit GroupReplyMode::MentionOnly drives the drop, even when
    // the channel was constructed with mention_only=false (legacy flag).
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], false)
        .with_group_reply_mode(crate::config::GroupReplyMode::MentionOnly);
    assert!(!ch.mention_only, "legacy flag is false; explicit mode must win");
    {
        let mut cache = ch.bot_username.lock();
        *cache = Some("mybot".to_string());
    }

    let update = serde_json::json!({
        "update_id": 32,
        "message": {
            "message_id": 72,
            "text": "just chatter, no mention",
            "from": { "id": 555, "username": "alice" },
            "chat": { "id": -100_200_300, "type": "group" }
        }
    });

    assert!(
        ch.parse_update_message(&update).is_none(),
        "explicit MentionOnly must drop unmentioned group messages regardless of legacy flag"
    );
}

#[test]
fn telegram_sets_sender_is_bot_from_platform_flag() {
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], false);

    let bot_update = serde_json::json!({
        "update_id": 33,
        "message": {
            "message_id": 73,
            "text": "automated message",
            "from": { "id": 999, "username": "helper", "is_bot": true },
            "chat": { "id": 42, "type": "private" }
        }
    });
    let parsed = ch.parse_update_message(&bot_update).expect("must parse");
    assert!(parsed.sender_is_bot, "from.is_bot=true must set sender_is_bot");

    let human_update = serde_json::json!({
        "update_id": 34,
        "message": {
            "message_id": 74,
            "text": "hi there",
            "from": { "id": 1000, "username": "alice", "is_bot": false },
            "chat": { "id": 42, "type": "private" }
        }
    });
    let parsed_human = ch.parse_update_message(&human_update).expect("must parse");
    assert!(
        !parsed_human.sender_is_bot,
        "from.is_bot=false must clear sender_is_bot"
    );
}

#[test]
fn telegram_is_group_message_detects_groups() {
    let group_msg = serde_json::json!({
        "chat": { "type": "group" }
    });
    assert!(TelegramChannel::is_group_message(&group_msg));

    let supergroup_msg = serde_json::json!({
        "chat": { "type": "supergroup" }
    });
    assert!(TelegramChannel::is_group_message(&supergroup_msg));

    let private_msg = serde_json::json!({
        "chat": { "type": "private" }
    });
    assert!(!TelegramChannel::is_group_message(&private_msg));
}

#[test]
fn telegram_mention_only_enabled_by_config() {
    let ch = TelegramChannel::new("token".into(), vec!["*".into()], true);
    assert!(ch.mention_only);

    let ch_disabled = TelegramChannel::new("token".into(), vec!["*".into()], false);
    assert!(!ch_disabled.mention_only);
}

// ─────────────────────────────────────────────────────────────────────
// TG6: Channel platform limit edge cases for Telegram (4096 char limit)
// Prevents: Pattern 6 — issues #574, #499
// ─────────────────────────────────────────────────────────────────────

#[test]
fn telegram_split_code_block_at_boundary() {
    let mut msg = String::new();
    msg.push_str("```python\n");
    msg.push_str(&"x".repeat(4085));
    msg.push_str("\n```\nMore text after code block");
    let parts = split_message_for_telegram(&msg);
    assert!(parts.len() >= 2, "code block spanning boundary should split");
    for part in &parts {
        assert!(
            part.len() <= TELEGRAM_MAX_MESSAGE_LENGTH,
            "each part must be <= {TELEGRAM_MAX_MESSAGE_LENGTH}, got {}",
            part.len()
        );
    }
}

#[test]
fn telegram_split_single_long_word() {
    let long_word = "a".repeat(5000);
    let parts = split_message_for_telegram(&long_word);
    assert!(parts.len() >= 2, "word exceeding limit must be split");
    for part in &parts {
        assert!(
            part.len() <= TELEGRAM_MAX_MESSAGE_LENGTH,
            "hard-split part must be <= {TELEGRAM_MAX_MESSAGE_LENGTH}, got {}",
            part.len()
        );
    }
    let reassembled: String = parts.join("");
    assert_eq!(reassembled, long_word);
}

#[test]
fn telegram_split_exactly_at_limit_no_split() {
    let msg = "a".repeat(TELEGRAM_MAX_MESSAGE_LENGTH);
    let parts = split_message_for_telegram(&msg);
    assert_eq!(parts.len(), 1, "message exactly at limit should not split");
}

#[test]
fn telegram_split_one_over_limit() {
    let msg = "a".repeat(TELEGRAM_MAX_MESSAGE_LENGTH + 1);
    let parts = split_message_for_telegram(&msg);
    assert!(parts.len() >= 2, "message 1 char over limit must split");
}

#[test]
fn telegram_split_many_short_lines() {
    let msg: String = (0..1000).map(|i| format!("line {i}\n")).collect();
    let parts = split_message_for_telegram(&msg);
    for part in &parts {
        assert!(
            part.len() <= TELEGRAM_MAX_MESSAGE_LENGTH,
            "short-line batch must be <= limit"
        );
    }
}

#[test]
fn telegram_split_only_whitespace() {
    let msg = "   \n\n\t  ";
    let parts = split_message_for_telegram(msg);
    assert!(parts.len() <= 1);
}

#[test]
fn telegram_split_emoji_at_boundary() {
    let mut msg = "a".repeat(4094);
    msg.push_str("🎉🎊"); // 4096 chars total
    let parts = split_message_for_telegram(&msg);
    for part in &parts {
        // The function splits on character count, not byte count
        assert!(
            part.chars().count() <= TELEGRAM_MAX_MESSAGE_LENGTH,
            "emoji boundary split must respect limit"
        );
    }
}

#[test]
fn telegram_split_consecutive_newlines() {
    let mut msg = "a".repeat(4090);
    msg.push_str("\n\n\n\n\n\n");
    msg.push_str(&"b".repeat(100));
    let parts = split_message_for_telegram(&msg);
    for part in &parts {
        assert!(part.len() <= TELEGRAM_MAX_MESSAGE_LENGTH);
    }
}
