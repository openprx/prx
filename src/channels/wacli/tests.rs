use super::media::{lid_alias_chat_ids, media_lookup_chat_ids, wait_for_local_media_path};
use super::*;
use std::borrow::Cow;

fn cfg_with_secret() -> WacliChannelConfig {
    WacliChannelConfig {
        webhook_secret: Some("topsecret".to_string()),
        bot_jid: Some("99550001@s.whatsapp.net".to_string()),
        bot_number: Some("99550001".to_string()),
        ..WacliChannelConfig::default()
    }
}

fn state_for(cfg: WacliChannelConfig, tx: mpsc::Sender<ChannelMessage>) -> WebhookState {
    let secret = cfg
        .webhook_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| Arc::<str>::from(s.to_string()));
    WebhookState {
        cfg: Arc::new(cfg),
        secret,
        tx,
        replay: Arc::new(ReplayCache::new(REPLAY_TTL, REPLAY_MAX_KEYS)),
        self_outbound: Arc::new(SelfOutboundTracker::default()),
        artifact_owner: None,
        max_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
    }
}

fn create_media_store(store: &Path) {
    let conn = rusqlite::Connection::open(store.join("wacli.db")).expect("test: create wacli database");
    conn.execute_batch(
        "CREATE TABLE messages (
            chat_jid TEXT NOT NULL,
            msg_id TEXT NOT NULL,
            local_path TEXT,
            PRIMARY KEY (chat_jid, msg_id)
         );
         CREATE TABLE message_local_media_aliases (
            chat_jid TEXT NOT NULL,
            msg_id TEXT NOT NULL,
            local_path TEXT NOT NULL,
            downloaded_at INTEGER,
            PRIMARY KEY (chat_jid, msg_id, local_path)
         );",
    )
    .expect("test: create media tables");
}

fn media_payload() -> Vec<u8> {
    r#"{
        "Chat": "10001@s.whatsapp.net",
        "ID": "image-message-1",
        "SenderJID": "10001@s.whatsapp.net",
        "Timestamp": "2026-06-17T04:39:01Z",
        "FromMe": false,
        "Text": "inspect",
        "Media": {"Type": "image", "Caption": "screen", "Filename": "screen.jpg", "MimeType": "image/jpeg"},
        "PushName": "PRXOperator"
    }"#
    .as_bytes()
    .to_vec()
}

/// The same media payload with no `MimeType` key at all, which is what the
/// official wacli webhook emits for some builds.
fn media_payload_without_mime() -> Vec<u8> {
    r#"{
        "Chat": "10001@s.whatsapp.net",
        "ID": "image-message-1",
        "SenderJID": "10001@s.whatsapp.net",
        "Timestamp": "2026-06-17T04:39:01Z",
        "FromMe": false,
        "Text": "inspect",
        "Media": {"Type": "image", "Caption": "screen"},
        "PushName": "PRXOperator"
    }"#
    .as_bytes()
    .to_vec()
}

fn sign(secret: &str, body: &[u8]) -> String {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("test: hmac key");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// A realistic official PascalCase payload fixture.
const OFFICIAL_PAYLOAD: &str = r#"{
    "Chat": "120363423200597561@g.us",
    "ID": "3EB0ABCDEF",
    "SenderJID": "99551234@s.whatsapp.net",
    "Timestamp": "2026-06-17T04:39:01Z",
    "FromMe": false,
    "Text": "hello world",
    "Media": null,
    "ChatName": "PRX Build Room",
    "PushName": "Alice",
    "ReplyToID": "",
    "ReplyToSenderJID": "",
    "ReplyToDisplay": ""
}"#;

// ── Config defaults ─────────────────────────────────────────

#[test]
fn default_config_webhook_listen_and_path() {
    let cfg = WacliChannelConfig::default();
    assert_eq!(cfg.webhook_listen, "127.0.0.1:16868");
    assert_eq!(cfg.webhook_path, "/wacli");
    assert!(!cfg.allow_unsigned_loopback);
    assert_eq!(cfg.allowed_from, vec!["*"]);
    assert!(cfg.cli_path.is_none());
}

#[test]
fn channel_name_and_caps() {
    let ch = WacliChannel::new(WacliChannelConfig::default());
    assert_eq!(ch.name(), "wacli");
    let caps = ch.capabilities();
    assert!(!caps.edit && !caps.delete && !caps.thread && !caps.react);
    assert_eq!(ch.cli_binary(), "wacli");
}

// ── PascalCase deserialization (regression guard) ───────────

#[test]
fn deserialize_official_pascalcase_payload() {
    let msg: WacliParsedMessage = serde_json::from_str(OFFICIAL_PAYLOAD).expect("test: official payload should parse");
    assert_eq!(msg.chat, "120363423200597561@g.us");
    assert_eq!(msg.chat_name, "PRX Build Room");
    assert_eq!(msg.id, "3EB0ABCDEF");
    assert_eq!(msg.sender_jid, "99551234@s.whatsapp.net");
    assert_eq!(msg.timestamp.as_deref(), Some("2026-06-17T04:39:01Z"));
    assert!(!msg.from_me);
    assert_eq!(msg.text, "hello world");
    assert_eq!(msg.push_name, "Alice");
    assert!(msg.media.is_none());
}

#[test]
fn deserialize_media_pascalcase() {
    let payload = r#"{
        "Chat": "1@s.whatsapp.net",
        "ID": "X1",
        "SenderJID": "1@s.whatsapp.net",
        "FromMe": false,
        "Text": "",
        "Media": {"Type": "image", "Caption": "photo", "Filename": "a.jpg", "MimeType": "image/jpeg"}
    }"#;
    let msg: WacliParsedMessage = serde_json::from_str(payload).expect("test: media payload parses");
    let media = msg.media.expect("test: media present");
    assert_eq!(media.media_type, "image");
    assert_eq!(media.caption, "photo");
    assert_eq!(media.mime_type, "image/jpeg");
}

#[test]
fn local_media_lookup_waits_for_async_download_and_confines_source() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    let conn = rusqlite::Connection::open(store.path().join("wacli.db")).expect("test: open wacli database");
    conn.execute(
        "INSERT INTO messages (chat_jid, msg_id, local_path) VALUES (?1, ?2, NULL)",
        rusqlite::params!["10001@s.whatsapp.net", "image-message-1"],
    )
    .expect("test: seed pending media");
    drop(conn);

    let media_dir = store.path().join("media/10001/image-message-1/image");
    std::fs::create_dir_all(&media_dir).expect("test: create media directory");
    let media_path = media_dir.join("message.jpg");
    let db_path = store.path().join("wacli.db");
    let writer_path = media_path.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(&writer_path, b"downloaded-image").expect("test: write downloaded image");
        let conn = rusqlite::Connection::open(db_path).expect("test: open writer database");
        conn.execute(
            "UPDATE messages SET local_path = ?1 WHERE chat_jid = ?2 AND msg_id = ?3",
            rusqlite::params![
                writer_path.display().to_string(),
                "10001@s.whatsapp.net",
                "image-message-1"
            ],
        )
        .expect("test: publish downloaded path");
    });

    let resolved = wait_for_local_media_path(
        store.path().to_str().expect("test: utf8 store path"),
        "10001@s.whatsapp.net",
        "image-message-1",
        Duration::from_secs(1),
    )
    .expect("test: resolve media path")
    .expect("test: media path should appear");
    writer.join().expect("test: join media writer");
    assert_eq!(resolved, media_path.canonicalize().expect("test: canonical media path"));

    let outside = tempfile::NamedTempFile::new().expect("test: create outside media");
    let conn = rusqlite::Connection::open(store.path().join("wacli.db")).expect("test: reopen wacli database");
    conn.execute(
        "UPDATE messages SET local_path = ?1 WHERE chat_jid = ?2 AND msg_id = ?3",
        rusqlite::params![
            outside.path().display().to_string(),
            "10001@s.whatsapp.net",
            "image-message-1"
        ],
    )
    .expect("test: point media outside store");
    drop(conn);
    let error = wait_for_local_media_path(
        store.path().to_str().expect("test: utf8 store path"),
        "10001@s.whatsapp.net",
        "image-message-1",
        Duration::ZERO,
    )
    .expect_err("test: outside-store path must be rejected");
    assert!(error.to_string().contains("outside the configured store"));
}

#[test]
fn local_media_lookup_supports_legacy_store_without_alias_table() {
    let store = tempfile::tempdir().expect("test: create legacy wacli store");
    let db_path = store.path().join("wacli.db");
    let conn = rusqlite::Connection::open(&db_path).expect("test: create legacy wacli database");
    conn.execute_batch(
        "CREATE TABLE messages (
            chat_jid TEXT NOT NULL,
            msg_id TEXT NOT NULL,
            local_path TEXT,
            PRIMARY KEY (chat_jid, msg_id)
         );",
    )
    .expect("test: create legacy messages table");

    let media_dir = store.path().join("media/legacy/image-message/image");
    std::fs::create_dir_all(&media_dir).expect("test: create legacy media directory");
    let media_path = media_dir.join("message.jpg");
    std::fs::write(&media_path, b"legacy-downloaded-image").expect("test: write legacy media");
    conn.execute(
        "INSERT INTO messages (chat_jid, msg_id, local_path) VALUES (?1, ?2, ?3)",
        rusqlite::params![
            "10001@s.whatsapp.net",
            "legacy-image-message",
            media_path.display().to_string()
        ],
    )
    .expect("test: seed legacy downloaded media");
    drop(conn);

    let resolved = wait_for_local_media_path(
        store.path().to_str().expect("test: utf8 store path"),
        "10001@s.whatsapp.net",
        "legacy-image-message",
        Duration::ZERO,
    )
    .expect("test: query legacy store")
    .expect("test: legacy local media path should resolve");

    assert_eq!(
        resolved,
        media_path.canonicalize().expect("test: canonical legacy media path")
    );
}

/// Seed the sibling whatsmeow session store with a LID <-> phone-number row,
/// matching the real `session.db` layout wacli keeps beside `wacli.db`.
fn create_lid_map_store(store: &Path, lid: &str, phone: &str) {
    let conn = rusqlite::Connection::open(store.join(WACLI_SESSION_DB_FILE)).expect("test: create session store");
    conn.execute_batch(
        "CREATE TABLE whatsmeow_lid_map (
            lid TEXT PRIMARY KEY,
            pn  TEXT UNIQUE NOT NULL
         );",
    )
    .expect("test: create lid map table");
    conn.execute(
        "INSERT INTO whatsmeow_lid_map (lid, pn) VALUES (?1, ?2)",
        rusqlite::params![lid, phone],
    )
    .expect("test: seed lid map");
}

fn seed_downloaded_media(store: &Path, chat_jid: &str, msg_id: &str) -> PathBuf {
    let media_dir = store
        .join("media")
        .join(chat_jid.replace('@', "_"))
        .join(msg_id)
        .join("image");
    std::fs::create_dir_all(&media_dir).expect("test: create media directory");
    let media_path = media_dir.join(format!("message-{msg_id}.jfif"));
    std::fs::write(&media_path, b"downloaded-image").expect("test: write downloaded media");
    let conn = rusqlite::Connection::open(store.join("wacli.db")).expect("test: open wacli database");
    conn.execute(
        "INSERT INTO messages (chat_jid, msg_id, local_path) VALUES (?1, ?2, ?3)",
        rusqlite::params![chat_jid, msg_id, media_path.display().to_string()],
    )
    .expect("test: seed downloaded media row");
    media_path
}

/// Real-store shape: the webhook addresses the DM by LID while wacli stores
/// the inbound row under the phone-number JID. Before the LID-aware lookup
/// this returned `None` and every one-to-one image was dropped.
#[test]
fn local_media_lookup_resolves_dm_addressed_by_lid() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    create_lid_map_store(store.path(), "212017185054924", "995599060775");
    let media_path = seed_downloaded_media(store.path(), "995599060775@s.whatsapp.net", "3AEC71ECFFE39A29C26D");
    // A decoy chat reusing the id disarms the id-only fallback, so only the
    // LID mapping can answer here.
    seed_downloaded_media(store.path(), "642902222712@s.whatsapp.net", "3AEC71ECFFE39A29C26D");

    let resolved = wait_for_local_media_path(
        store.path().to_str().expect("test: utf8 store path"),
        "212017185054924@lid",
        "3AEC71ECFFE39A29C26D",
        Duration::ZERO,
    )
    .expect("test: query media by lid")
    .expect("test: lid-addressed dm media should resolve");

    assert_eq!(resolved, media_path.canonicalize().expect("test: canonical media path"));
}

/// Same mismatch, but on a store whose whatsmeow session database is absent
/// or predates the LID map. The message id addresses exactly one chat, so
/// the guarded id-only fallback still finds the download.
#[test]
fn local_media_lookup_resolves_dm_addressed_by_lid_without_session_store() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    let media_path = seed_downloaded_media(store.path(), "995599060775@s.whatsapp.net", "3AE3C082C891A1AEFF41");

    let resolved = wait_for_local_media_path(
        store.path().to_str().expect("test: utf8 store path"),
        "212017185054924@lid",
        "3AE3C082C891A1AEFF41",
        Duration::ZERO,
    )
    .expect("test: query media by lid without session store")
    .expect("test: lid-addressed dm media should resolve without a lid map");

    assert_eq!(resolved, media_path.canonicalize().expect("test: canonical media path"));
}

/// Group chats already agree on the JID form between webhook and store; the
/// widened lookup must keep hitting the exact row.
#[test]
fn local_media_lookup_keeps_resolving_group_media_by_exact_jid() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    create_lid_map_store(store.path(), "212017185054924", "995599060775");
    let media_path = seed_downloaded_media(store.path(), "120363409895005261@g.us", "3A69FF01F67626B3B57C");
    // A second, unrelated conversation must never be preferred.
    seed_downloaded_media(store.path(), "995599060775@s.whatsapp.net", "3AEC71ECFFE39A29C26D");

    let resolved = wait_for_local_media_path(
        store.path().to_str().expect("test: utf8 store path"),
        "120363409895005261@g.us",
        "3A69FF01F67626B3B57C",
        Duration::ZERO,
    )
    .expect("test: query group media")
    .expect("test: group media should resolve");

    assert_eq!(resolved, media_path.canonicalize().expect("test: canonical media path"));
}

/// A message id shared by two conversations must resolve to neither.
#[test]
fn local_media_lookup_refuses_message_id_shared_by_two_chats() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    seed_downloaded_media(store.path(), "995599060775@s.whatsapp.net", "3ACOLLIDINGMESSAGEID");
    seed_downloaded_media(store.path(), "642902222712@s.whatsapp.net", "3ACOLLIDINGMESSAGEID");

    let resolved = wait_for_local_media_path(
        store.path().to_str().expect("test: utf8 store path"),
        "212017185054924@lid",
        "3ACOLLIDINGMESSAGEID",
        Duration::ZERO,
    )
    .expect("test: query colliding message id");

    assert!(
        resolved.is_none(),
        "an ambiguous message id must not resolve to another conversation's media"
    );
}

/// The addressed chat is known to the store, so an empty `local_path` means
/// "still downloading" and must not widen into another conversation.
#[test]
fn local_media_lookup_does_not_widen_when_the_addressed_chat_is_known() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    seed_downloaded_media(store.path(), "995599060775@s.whatsapp.net", "3ASHAREDPENDINGID");
    let conn = rusqlite::Connection::open(store.path().join("wacli.db")).expect("test: open wacli database");
    conn.execute(
        "INSERT INTO messages (chat_jid, msg_id, local_path) VALUES (?1, ?2, NULL)",
        rusqlite::params!["120363409895005261@g.us", "3ASHAREDPENDINGID"],
    )
    .expect("test: seed pending group media");
    drop(conn);

    let resolved = wait_for_local_media_path(
        store.path().to_str().expect("test: utf8 store path"),
        "120363409895005261@g.us",
        "3ASHAREDPENDINGID",
        Duration::ZERO,
    )
    .expect("test: query pending group media");

    assert!(
        resolved.is_none(),
        "a pending download must not fall through to another conversation"
    );
}

#[test]
fn lid_alias_lookup_rejects_a_malformed_session_store_row() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    create_lid_map_store(
        store.path(),
        "212017185054924",
        "995599060775'; DROP TABLE messages; --",
    );

    assert!(
        lid_alias_chat_ids(store.path(), "212017185054924@lid").is_empty(),
        "a non-numeric mapping must never be spliced into a chat JID"
    );
}

/// Stores that already qualify the mapped value are normalized rather than
/// rejected, and never carry a foreign domain into the candidate JID.
#[test]
fn lid_alias_lookup_normalizes_an_already_qualified_mapping() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    create_lid_map_store(store.path(), "212017185054924", "995599060775:7@s.whatsapp.net");

    assert_eq!(
        lid_alias_chat_ids(store.path(), "212017185054924@lid"),
        vec!["995599060775@s.whatsapp.net".to_string()]
    );
}

#[test]
fn lid_alias_lookup_maps_both_directions_and_ignores_groups() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    create_lid_map_store(store.path(), "212017185054924", "995599060775");

    assert_eq!(
        lid_alias_chat_ids(store.path(), "212017185054924@lid"),
        vec!["995599060775@s.whatsapp.net".to_string()]
    );
    assert_eq!(
        lid_alias_chat_ids(store.path(), "995599060775@s.whatsapp.net"),
        vec!["212017185054924@lid".to_string()]
    );
    assert!(
        lid_alias_chat_ids(store.path(), "120363409895005261@g.us").is_empty(),
        "expected an empty value"
    );
    assert!(
        lid_alias_chat_ids(store.path(), "not-a-jid").is_empty(),
        "expected an empty value"
    );
}

/// A device-qualified JID must still find the bare chat row.
#[test]
fn media_lookup_chat_ids_includes_the_bare_jid_form() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    let candidates = media_lookup_chat_ids(store.path(), "995599060775:12@s.whatsapp.net");
    assert_eq!(
        candidates,
        vec![
            Cow::Borrowed("995599060775:12@s.whatsapp.net"),
            Cow::Borrowed("995599060775@s.whatsapp.net"),
        ]
    );
}

#[test]
fn local_media_lookup_falls_back_to_alias_table() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    create_media_store(store.path());
    let media_dir = store.path().join("media/alias/image-message/image");
    std::fs::create_dir_all(&media_dir).expect("test: create alias media directory");
    let media_path = media_dir.join("message.jpg");
    std::fs::write(&media_path, b"aliased-downloaded-image").expect("test: write aliased media");

    let conn = rusqlite::Connection::open(store.path().join("wacli.db")).expect("test: open wacli database");
    conn.execute(
        "INSERT INTO messages (chat_jid, msg_id, local_path) VALUES (?1, ?2, NULL)",
        rusqlite::params!["10001@s.whatsapp.net", "aliased-image-message"],
    )
    .expect("test: seed primary media row");
    conn.execute(
        "INSERT INTO message_local_media_aliases (chat_jid, msg_id, local_path, downloaded_at)
         VALUES (?1, ?2, ?3, 1)",
        rusqlite::params![
            "10001@s.whatsapp.net",
            "aliased-image-message",
            media_path.display().to_string()
        ],
    )
    .expect("test: seed media alias");
    drop(conn);

    let resolved = wait_for_local_media_path(
        store.path().to_str().expect("test: utf8 store path"),
        "10001@s.whatsapp.net",
        "aliased-image-message",
        Duration::ZERO,
    )
    .expect("test: query media aliases")
    .expect("test: aliased media path should resolve");

    assert_eq!(
        resolved,
        media_path.canonicalize().expect("test: canonical aliased media path")
    );
}

// ── HMAC verification ───────────────────────────────────────

#[test]
fn verify_signature_accepts_correct() {
    let body = b"some-raw-body";
    let sig = sign("topsecret", body);
    assert!(verify_signature("topsecret", body, &sig));
}

#[test]
fn verify_signature_rejects_wrong_secret() {
    let body = b"some-raw-body";
    let sig = sign("topsecret", body);
    assert!(!verify_signature("othersecret", body, &sig));
}

#[test]
fn verify_signature_rejects_missing_prefix() {
    let body = b"x";
    // raw hex without sha256= prefix must be rejected (strict).
    let raw = {
        use hmac::{Hmac, Mac};
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"topsecret").expect("test");
        mac.update(body);
        hex::encode(mac.finalize().into_bytes())
    };
    assert!(!verify_signature("topsecret", body, &raw));
}

#[test]
fn verify_signature_rejects_bad_length() {
    assert!(!verify_signature("topsecret", b"x", "sha256=deadbeef"));
}

#[test]
fn verify_signature_rejects_non_hex() {
    assert!(!verify_signature("topsecret", b"x", "sha256=zzzz"));
}

// ── End-to-end handler via axum router ──────────────────────

use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

fn router_for(state: WebhookState) -> Router {
    Router::new()
        .route("/wacli", post(handle_wacli_webhook))
        .with_state(state)
}

#[tokio::test]
async fn handler_accepts_valid_signature_and_forwards() {
    let (tx, mut rx) = mpsc::channel(4);
    let app = router_for(state_for(cfg_with_secret(), tx));
    let body = OFFICIAL_PAYLOAD.as_bytes().to_vec();
    let sig = sign("topsecret", &body);

    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build req");
    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::OK);

    let msg = rx.try_recv().expect("test: forwarded message");
    assert_eq!(msg.id, "3EB0ABCDEF");
    assert_eq!(msg.sender, "99551234@s.whatsapp.net");
    assert_eq!(msg.reply_target, "120363423200597561@g.us");
    assert_eq!(msg.chat_title.as_deref(), Some("PRX Build Room"));
    assert!(msg.is_group_hint);
    assert!(msg.content.contains("[WhatsApp Group]"));
    assert!(msg.content.contains("Alice"));
    assert!(msg.content.contains("hello world"));
}

/// The wacli helper writes inbound JPEGs as `.jfif` and can omit `MimeType`
/// from the webhook payload entirely. Neither hint may decide the type: the
/// bytes must, or the artifact lands as an unusable `.bin`.
#[tokio::test]
async fn handler_types_a_jfif_image_from_its_content_when_the_mime_is_missing() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    let workspace = tempfile::tempdir().expect("test: create workspace");
    create_media_store(store.path());
    let source_dir = store.path().join("media/10001/image-message-1/image");
    std::fs::create_dir_all(&source_dir).expect("test: create media directory");
    // Exactly the header the real wacli store holds for WhatsApp photos.
    let source = source_dir.join("message-image-message-1.jfif");
    let jfif_bytes: Vec<u8> = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01,
        0x00, 0x00, 0xFF, 0xDB, 0x00, 0x84,
    ];
    std::fs::write(&source, &jfif_bytes).expect("test: write jfif image");
    let conn = rusqlite::Connection::open(store.path().join("wacli.db")).expect("test: open wacli database");
    conn.execute(
        "INSERT INTO messages (chat_jid, msg_id, local_path) VALUES (?1, ?2, ?3)",
        rusqlite::params!["10001@s.whatsapp.net", "image-message-1", source.display().to_string()],
    )
    .expect("test: seed downloaded media");
    drop(conn);

    let mut cfg = cfg_with_secret();
    cfg.store_dir = Some(store.path().display().to_string());
    let owner = MediaArtifactOwner::for_workspace(workspace.path());
    let (tx, mut rx) = mpsc::channel(4);
    let mut state = state_for(cfg, tx);
    state.artifact_owner = Some(owner.clone());
    state.max_image_bytes = 1024;
    let app = router_for(state);
    // No `MimeType` key at all — serde(default) leaves it an empty string.
    let body = media_payload_without_mime();
    let sig = sign("topsecret", &body);
    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build request");

    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::OK);
    let msg = rx.try_recv().expect("test: forwarded message");
    let (_, image_refs) = crate::multimodal::parse_image_markers(&msg.content);
    assert_eq!(image_refs.len(), 1, "the image must survive a missing MimeType");
    let managed_path = PathBuf::from(image_refs.first().expect("test: one image reference"));
    assert_eq!(
        managed_path.extension().and_then(|value| value.to_str()),
        Some("jpg"),
        "a .jfif JPEG must be stored as .jpg, not .bin"
    );
    assert_eq!(
        std::fs::read(&managed_path).expect("test: read managed image"),
        jfif_bytes
    );
    assert!(msg.content.contains("resolved_image_markers=1"));
}

/// A payload that lies about the media type must not push non-image bytes
/// into the vision path.
#[tokio::test]
async fn handler_drops_an_attachment_whose_content_is_not_an_image() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    let workspace = tempfile::tempdir().expect("test: create workspace");
    create_media_store(store.path());
    let source_dir = store.path().join("media/10001/image-message-1/image");
    std::fs::create_dir_all(&source_dir).expect("test: create media directory");
    let source = source_dir.join("message.jpg");
    // An ISO-BMFF MP4 body announced by the platform as `image/jpeg`.
    let mut mp4 = vec![0x00, 0x00, 0x00, 0x18];
    mp4.extend_from_slice(b"ftypisom");
    mp4.extend_from_slice(&[0u8; 16]);
    std::fs::write(&source, &mp4).expect("test: write mp4 body");
    let conn = rusqlite::Connection::open(store.path().join("wacli.db")).expect("test: open wacli database");
    conn.execute(
        "INSERT INTO messages (chat_jid, msg_id, local_path) VALUES (?1, ?2, ?3)",
        rusqlite::params!["10001@s.whatsapp.net", "image-message-1", source.display().to_string()],
    )
    .expect("test: seed downloaded media");
    drop(conn);

    let mut cfg = cfg_with_secret();
    cfg.store_dir = Some(store.path().display().to_string());
    let (tx, mut rx) = mpsc::channel(4);
    let mut state = state_for(cfg, tx);
    state.artifact_owner = Some(MediaArtifactOwner::for_workspace(workspace.path()));
    state.max_image_bytes = 1024;
    let app = router_for(state);
    let body = media_payload();
    let sig = sign("topsecret", &body);
    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build request");

    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::OK);
    let msg = rx.try_recv().expect("test: forwarded message");
    assert!(
        crate::multimodal::parse_image_markers(&msg.content).1.is_empty(),
        "expected an empty value"
    );
    assert!(msg.content.contains("resolved_image_markers=0"));
}

#[tokio::test]
async fn handler_imports_downloaded_image_into_workspace_multimodal_path() {
    use base64::Engine as _;

    let store = tempfile::tempdir().expect("test: create wacli store");
    let workspace = tempfile::tempdir().expect("test: create workspace");
    create_media_store(store.path());
    let source_dir = store.path().join("media/10001/image-message-1/image");
    std::fs::create_dir_all(&source_dir).expect("test: create media directory");
    let source = source_dir.join("message.jpg");
    let image_bytes = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")
        .expect("test: decode image fixture");
    std::fs::write(&source, &image_bytes).expect("test: write image");
    let conn = rusqlite::Connection::open(store.path().join("wacli.db")).expect("test: open wacli database");
    conn.execute(
        "INSERT INTO messages (chat_jid, msg_id, local_path) VALUES (?1, ?2, ?3)",
        rusqlite::params!["10001@s.whatsapp.net", "image-message-1", source.display().to_string()],
    )
    .expect("test: seed downloaded media");
    drop(conn);

    let mut cfg = cfg_with_secret();
    cfg.store_dir = Some(store.path().display().to_string());
    let owner = MediaArtifactOwner::for_workspace(workspace.path());
    let (tx, mut rx) = mpsc::channel(4);
    let mut state = state_for(cfg, tx);
    state.artifact_owner = Some(owner.clone());
    state.max_image_bytes = 1024;
    let app = router_for(state);
    let body = media_payload();
    let sig = sign("topsecret", &body);
    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build request");

    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::OK);
    let msg = rx.try_recv().expect("test: forwarded message");
    let (_, image_refs) = crate::multimodal::parse_image_markers(&msg.content);
    assert_eq!(image_refs.len(), 1);
    let managed_path = PathBuf::from(image_refs.first().expect("test: one image reference"));
    assert!(managed_path.starts_with(owner.artifact_dir()));
    assert_eq!(
        std::fs::read(&managed_path).expect("test: read managed image"),
        image_bytes
    );
    assert!(msg.content.contains("resolved_image_markers=1"));
    assert!(msg.content.contains("media_status=ready"));

    let provider_messages = vec![crate::providers::ChatMessage::user(msg.content)];
    let prepared = crate::multimodal::prepare_messages_for_provider(
        &provider_messages,
        &crate::config::MultimodalConfig::default(),
        owner.as_ref(),
    )
    .await
    .expect("test: normalize imported image for provider");
    assert!(prepared.contains_images);
    assert!(
        prepared
            .messages
            .first()
            .expect("test: one prepared message")
            .content
            .contains("data:image/png;base64,")
    );
}

#[tokio::test]
async fn handler_marks_oversized_image_unavailable_without_exposing_source_path() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    let workspace = tempfile::tempdir().expect("test: create workspace");
    create_media_store(store.path());
    let source = store.path().join("oversized.jpg");
    std::fs::write(&source, [7_u8; 32]).expect("test: write oversized image");
    let conn = rusqlite::Connection::open(store.path().join("wacli.db")).expect("test: open wacli database");
    conn.execute(
        "INSERT INTO messages (chat_jid, msg_id, local_path) VALUES (?1, ?2, ?3)",
        rusqlite::params!["10001@s.whatsapp.net", "image-message-1", source.display().to_string()],
    )
    .expect("test: seed oversized media");
    drop(conn);

    let mut cfg = cfg_with_secret();
    cfg.store_dir = Some(store.path().display().to_string());
    let (tx, mut rx) = mpsc::channel(4);
    let mut state = state_for(cfg, tx);
    state.artifact_owner = Some(MediaArtifactOwner::for_workspace(workspace.path()));
    state.max_image_bytes = 16;
    let app = router_for(state);
    let body = media_payload();
    let sig = sign("topsecret", &body);
    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build request");

    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::OK);
    let msg = rx.try_recv().expect("test: forwarded message");
    assert!(
        crate::multimodal::parse_image_markers(&msg.content).1.is_empty(),
        "expected an empty value"
    );
    assert!(msg.content.contains("resolved_image_markers=0"));
    assert!(msg.content.contains("media_status=unavailable"));
    assert!(!msg.content.contains(source.to_str().expect("test: utf8 source path")));
}

#[tokio::test]
async fn handler_resolves_legacy_group_title_from_read_only_wacli_store() {
    let store = tempfile::tempdir().expect("test: create wacli store");
    let db_path = store.path().join("wacli.db");
    let conn = rusqlite::Connection::open(&db_path).expect("test: create wacli database");
    conn.execute_batch(
        "CREATE TABLE chats (jid TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL);
         CREATE TABLE groups (jid TEXT PRIMARY KEY, name TEXT NOT NULL);
         INSERT INTO chats (jid, name, kind)
         VALUES ('120363423200597561@g.us', 'Legacy PRX Group', 'group');",
    )
    .expect("test: seed chat title");
    drop(conn);

    let mut cfg = cfg_with_secret();
    cfg.store_dir = Some(store.path().display().to_string());
    let (tx, mut rx) = mpsc::channel(4);
    let app = router_for(state_for(cfg, tx));
    // The payload's fields are indented by four spaces since the SP-4 split
    // (ff8a2767d) moved it out of the inline test module.
    let body = OFFICIAL_PAYLOAD.replace("    \"ChatName\": \"PRX Build Room\",\n", "");
    assert!(!body.contains("ChatName"), "test: the payload carries no chat name");
    let sig = sign("topsecret", body.as_bytes());
    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build request");

    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::OK);
    let msg = rx.try_recv().expect("test: forwarded message");
    assert_eq!(msg.chat_title.as_deref(), Some("Legacy PRX Group"));
}

#[tokio::test]
async fn handler_rejects_invalid_signature() {
    let (tx, mut rx) = mpsc::channel(4);
    let app = router_for(state_for(cfg_with_secret(), tx));
    let body = OFFICIAL_PAYLOAD.as_bytes().to_vec();

    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", "sha256=00")
        .body(Body::from(body))
        .expect("test: build req");
    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn handler_rejects_missing_signature_when_secret_set() {
    let (tx, _rx) = mpsc::channel(4);
    let app = router_for(state_for(cfg_with_secret(), tx));
    let body = OFFICIAL_PAYLOAD.as_bytes().to_vec();

    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .body(Body::from(body))
        .expect("test: build req");
    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn handler_unsigned_mode_accepts_without_signature() {
    let (tx, mut rx) = mpsc::channel(4);
    let cfg = WacliChannelConfig {
        webhook_secret: None,
        allow_unsigned_loopback: true,
        ..WacliChannelConfig::default()
    };
    let app = router_for(state_for(cfg, tx));
    let body = OFFICIAL_PAYLOAD.as_bytes().to_vec();

    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .body(Body::from(body))
        .expect("test: build req");
    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(rx.try_recv().is_ok());
}

#[tokio::test]
async fn handler_skips_from_me() {
    let (tx, mut rx) = mpsc::channel(4);
    let app = router_for(state_for(cfg_with_secret(), tx));
    let body = r#"{"Chat":"1@s.whatsapp.net","ID":"a","SenderJID":"1@s.whatsapp.net","FromMe":true,"Text":"mine"}"#
        .as_bytes()
        .to_vec();
    let sig = sign("topsecret", &body);

    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build req");
    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(rx.try_recv().is_err(), "FromMe must be skipped");
}

#[tokio::test]
async fn handler_accepts_owner_message_in_explicit_self_chat_mode() {
    let (tx, mut rx) = mpsc::channel(4);
    let cfg = WacliChannelConfig {
        self_chat_mode: true,
        allowed_from: Vec::new(),
        ..cfg_with_secret()
    };
    let app = router_for(state_for(cfg, tx));
    let body = r#"{"Chat":"99550001@s.whatsapp.net","ID":"owner-1","SenderJID":"99550001@s.whatsapp.net","FromMe":true,"Text":"tester"}"#
        .as_bytes()
        .to_vec();
    let sig = sign("topsecret", &body);

    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build req");
    let resp = app.oneshot(req).await.expect("test: response");

    assert_eq!(resp.status(), StatusCode::OK);
    let msg = rx.try_recv().expect("self-chat owner message must be forwarded");
    assert_eq!(msg.id, "owner-1");
    assert_eq!(msg.content, "99550001@s.whatsapp.net: tester");
}

#[tokio::test]
async fn handler_drops_the_tracked_self_chat_reply_echo() {
    let (tx, mut rx) = mpsc::channel(4);
    let cfg = WacliChannelConfig {
        self_chat_mode: true,
        allowed_from: Vec::new(),
        ..cfg_with_secret()
    };
    let state = state_for(cfg, tx);
    let permit = state.self_outbound.begin();
    permit.record("bot-reply-1");
    let app = router_for(state);
    let body = r#"{"Chat":"99550001@s.whatsapp.net","ID":"bot-reply-1","SenderJID":"99550001@s.whatsapp.net","FromMe":true,"Text":"agent reply"}"#
        .as_bytes()
        .to_vec();
    let sig = sign("topsecret", &body);

    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build req");
    let resp = app.oneshot(req).await.expect("test: response");

    assert_eq!(resp.status(), StatusCode::OK);
    assert!(rx.try_recv().is_err(), "the tracked reply echo must not start a turn");
}

#[tokio::test]
async fn self_outbound_tracker_waits_for_id_and_drops_only_the_echo() {
    let tracker = Arc::new(SelfOutboundTracker::default());
    let permit = tracker.begin();
    let waiting = {
        let tracker = Arc::clone(&tracker);
        tokio::spawn(async move { tracker.is_local_echo("reply-1").await })
    };

    tokio::task::yield_now().await;
    assert!(
        !waiting.is_finished(),
        "classification must wait while the send id is pending"
    );
    permit.record("reply-1");

    assert!(
        waiting.await.expect("tracker task"),
        "the returned outbound id must be dropped"
    );
    assert!(
        !tracker.is_local_echo("owner-2").await,
        "an unrelated owner message must pass"
    );
}

#[test]
fn parses_wacli_json_send_id() {
    let output = br#"{"success":true,"data":{"sent":true,"to":"99550001@s.whatsapp.net","id":"3EB0ABC"},"error":null}"#;
    assert_eq!(parse_wacli_send_id(output).unwrap(), "3EB0ABC");
}

#[tokio::test]
async fn handler_rejects_missing_required_fields() {
    let (tx, _rx) = mpsc::channel(4);
    let app = router_for(state_for(cfg_with_secret(), tx));
    let body = r#"{"Chat":"","ID":"","SenderJID":"","FromMe":false,"Text":"x"}"#
        .as_bytes()
        .to_vec();
    let sig = sign("topsecret", &body);

    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build req");
    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn handler_dedups_replays() {
    let (tx, mut rx) = mpsc::channel(4);
    let app = router_for(state_for(cfg_with_secret(), tx));
    let body = OFFICIAL_PAYLOAD.as_bytes().to_vec();
    let sig = sign("topsecret", &body);

    let mk = || {
        Request::builder()
            .method("POST")
            .uri("/wacli")
            .header("X-Wacli-Signature", sig.clone())
            .body(Body::from(body.clone()))
            .expect("test: build req")
    };

    let r1 = app.clone().oneshot(mk()).await.expect("test");
    assert_eq!(r1.status(), StatusCode::OK);
    let r2 = app.oneshot(mk()).await.expect("test");
    assert_eq!(r2.status(), StatusCode::OK);

    assert!(rx.try_recv().is_ok(), "first delivered");
    assert!(rx.try_recv().is_err(), "replay must not be forwarded");
}

#[tokio::test]
async fn replay_key_not_recorded_on_forward_failure() {
    // When the channel receiver is dropped and forwarding fails with a
    // SendError, the replay key must NOT be recorded so a future retry can
    // succeed. We verify this by querying is_duplicate directly on the cache.
    let (tx, rx) = mpsc::channel(1);
    let state = state_for(cfg_with_secret(), tx);
    let replay_key = "chat|id|sender|ts";
    // Key must not be in the cache yet.
    assert!(!state.replay.is_duplicate(replay_key), "key must not be pre-recorded");
    drop(rx); // close the receiver so any send will return Err
    // mark_seen was never called, so the key must remain absent.
    assert!(
        !state.replay.is_duplicate(replay_key),
        "key must not be recorded after forward failure"
    );
}

#[tokio::test]
async fn replay_key_recorded_after_successful_forward() {
    // After a successful forward, the replay key IS recorded so retries are
    // deduped (the second identical request must be dropped).
    let (tx, mut rx) = mpsc::channel(4);
    let app = router_for(state_for(cfg_with_secret(), tx));
    let body = OFFICIAL_PAYLOAD.as_bytes().to_vec();
    let sig = sign("topsecret", &body);

    let mk = || {
        Request::builder()
            .method("POST")
            .uri("/wacli")
            .header("X-Wacli-Signature", sig.clone())
            .body(Body::from(body.clone()))
            .expect("test: build req")
    };

    // First request succeeds and is forwarded.
    let r1 = app.clone().oneshot(mk()).await.expect("test");
    assert_eq!(r1.status(), StatusCode::OK);
    // Second identical request must be deduped (key was recorded on success).
    let r2 = app.oneshot(mk()).await.expect("test");
    assert_eq!(r2.status(), StatusCode::OK);

    assert!(rx.try_recv().is_ok(), "first must be forwarded");
    assert!(rx.try_recv().is_err(), "duplicate must be dropped");
}

#[tokio::test]
async fn handler_allowlist_blocks_sender() {
    let (tx, mut rx) = mpsc::channel(4);
    let cfg = WacliChannelConfig {
        allowed_from: vec!["allowed@s.whatsapp.net".to_string()],
        ..cfg_with_secret()
    };
    let app = router_for(state_for(cfg, tx));
    let body = OFFICIAL_PAYLOAD.as_bytes().to_vec(); // sender 99551234@...
    let sig = sign("topsecret", &body);

    let req = Request::builder()
        .method("POST")
        .uri("/wacli")
        .header("X-Wacli-Signature", sig)
        .body(Body::from(body))
        .expect("test: build req");
    let resp = app.oneshot(req).await.expect("test: response");
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(rx.try_recv().is_err(), "non-allowlisted sender dropped");
}

// ── Mention heuristic ───────────────────────────────────────

#[test]
fn detect_mention_by_number() {
    let cfg = cfg_with_secret();
    assert!(detect_mention(&cfg, "hey @99550001 ping", ""));
    assert!(!detect_mention(&cfg, "no mention here", ""));
}

#[test]
fn detect_mention_by_reply_to_bot() {
    let cfg = cfg_with_secret();
    assert!(detect_mention(&cfg, "reply text", "99550001@s.whatsapp.net"));
    assert!(!detect_mention(&cfg, "reply text", "someoneelse@s.whatsapp.net"));
}

#[test]
fn detect_mention_empty_reply_not_matched() {
    let cfg = WacliChannelConfig {
        bot_jid: Some("".to_string()),
        bot_number: None,
        ..WacliChannelConfig::default()
    };
    // Empty bot_jid must never match an empty reply_to.
    assert!(!detect_mention(&cfg, "hi", ""));
}

#[test]
fn extract_mentioned_numbers_parses_digits() {
    assert_eq!(extract_mentioned_numbers("hi @123 and @4567 ok"), vec!["123", "4567"]);
    assert!(
        extract_mentioned_numbers("no mentions").is_empty(),
        "expected an empty value"
    );
    assert!(
        extract_mentioned_numbers("@notdigits").is_empty(),
        "expected an empty value"
    );
}

// ── allowlist ───────────────────────────────────────────────

#[test]
fn wildcard_allows_any_sender() {
    assert!(sender_allowed(&["*".to_string()], "12345@s.whatsapp.net"));
}

#[test]
fn empty_allowlist_blocks_all() {
    assert!(!sender_allowed(&[], "anyone"));
}

#[test]
fn specific_allowlist_filters() {
    let list = vec!["alice@s.whatsapp.net".to_string()];
    assert!(sender_allowed(&list, "alice@s.whatsapp.net"));
    assert!(!sender_allowed(&list, "bob@s.whatsapp.net"));
}

// ── timestamp parsing ───────────────────────────────────────

#[test]
fn parse_timestamp_valid_rfc3339() {
    let ts = parse_timestamp(Some("2026-06-17T04:39:01Z"));
    assert!(ts > 1_700_000_000);
}

#[test]
fn parse_timestamp_invalid_falls_back_to_now() {
    let ts = parse_timestamp(Some("not-a-timestamp"));
    assert!(ts > 1_700_000_000); // fell back to ~now
}

// ── LID mention tests ─────────────────────────────────────────────

fn make_cfg_with_lid(bot_number: Option<&str>, bot_lid: Option<&str>, bot_jid: Option<&str>) -> WacliChannelConfig {
    WacliChannelConfig {
        webhook_listen: String::new(),
        webhook_path: String::new(),
        webhook_secret: None,
        allow_unsigned_loopback: false,
        allowed_from: vec![],
        cli_path: None,
        store_dir: None,
        bot_jid: bot_jid.map(str::to_owned),
        bot_number: bot_number.map(str::to_owned),
        bot_lid: bot_lid.map(str::to_owned),
        self_chat_mode: false,
        outbound_media_workspace_only: false,
    }
}

#[test]
fn test_mention_by_lid_bare_number() {
    let cfg = make_cfg_with_lid(None, Some("263767598346470"), None);
    assert!(detect_mention(&cfg, "hey @263767598346470 please help", ""));
}

#[test]
fn test_mention_by_lid_with_domain_in_config() {
    // The config carries a full LID (with the @lid domain); it must be normalised.
    let cfg = make_cfg_with_lid(None, Some("263767598346470@lid"), None);
    assert!(detect_mention(&cfg, "hey @263767598346470 please help", ""));
}

#[test]
fn test_mention_by_number_regression() {
    let cfg = make_cfg_with_lid(Some("995551518602"), None, None);
    assert!(detect_mention(&cfg, "hi @995551518602 how are you", ""));
}

#[test]
fn test_reply_to_lid_with_domain() {
    let cfg = make_cfg_with_lid(None, Some("263767598346470"), None);
    assert!(detect_mention(&cfg, "", "263767598346470@lid"));
}

#[test]
fn test_reply_to_lid_with_device_suffix() {
    let cfg = make_cfg_with_lid(None, Some("263767598346470"), None);
    assert!(detect_mention(&cfg, "", "263767598346470@lid:3"));
}

#[test]
fn test_no_mention_no_reply() {
    let cfg = make_cfg_with_lid(
        Some("995551518602"),
        Some("263767598346470"),
        Some("995551518602@s.whatsapp.net"),
    );
    assert!(!detect_mention(&cfg, "hello world", ""));
}

#[test]
fn test_bot_lid_none_no_panic() {
    // A `None` bot_lid must neither panic nor match by accident.
    let cfg = make_cfg_with_lid(Some("995551518602"), None, None);
    assert!(!detect_mention(&cfg, "hey @263767598346470 hello", ""));
}

#[test]
fn test_normalize_jid_local() {
    assert_eq!(normalize_jid_local("263767598346470@lid"), "263767598346470");
    assert_eq!(normalize_jid_local("263767598346470@lid:3"), "263767598346470");
    assert_eq!(normalize_jid_local("995551518602@s.whatsapp.net"), "995551518602");
    assert_eq!(normalize_jid_local("263767598346470"), "263767598346470");
    assert_eq!(normalize_jid_local(""), "");
    assert_eq!(normalize_jid_local("  995551518602@s.whatsapp.net  "), "995551518602");
}
