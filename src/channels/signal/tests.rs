use super::wire::SignalMention;
use super::*;

/// Signal used to derive the stored extension from `mime_to_extension`, a
/// private table that answered `bin` for everything it did not list. The
/// import now goes through the shared identifier, so a missing or generic
/// content type still yields a correctly typed artifact.
#[tokio::test]
async fn native_attachment_import_types_from_content_not_the_declared_mime() {
    let data_dir = tempfile::tempdir().expect("test: signal data dir");
    let workspace = tempfile::tempdir().expect("test: workspace");
    let attachments = data_dir.path().join("attachments");
    std::fs::create_dir_all(&attachments).expect("test: attachments dir");
    // A JFIF JPEG stored under an id with no extension, announced only as a
    // generic octet-stream — every hint except the bytes is useless.
    let jfif: [u8; 12] = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01];
    std::fs::write(attachments.join("att-1"), jfif).expect("test: write attachment");

    let owner = crate::media::MediaArtifactOwner::for_workspace(workspace.path());
    let channel = SignalChannel::new_with_mode(
        "http://127.0.0.1:16866".to_string(),
        "+1234567890".to_string(),
        None,
        vec!["*".to_string()],
        false,
        false,
        crate::config::MediaConfig::default(),
        true,
        Some(data_dir.path().display().to_string()),
        crate::config::schema::SignalStormProtectionConfig::default(),
    )
    .with_artifact_owner(owner.clone());

    let attachment = serde_json::json!({
        "id": "att-1",
        "contentType": "application/octet-stream",
        "filename": "attachment",
    });
    let marker = channel
        .download_attachment_as_marker(&attachment)
        .await
        .expect("test: attachment must produce a marker");

    let (_, image_refs) = crate::multimodal::parse_image_markers(&marker);
    let stored = image_refs.first().expect("test: one image marker");
    assert!(
        stored.ends_with(".jpg"),
        "content sniffing must store the JPEG as .jpg, got {stored}"
    );
    assert_eq!(
        std::fs::read(stored).expect("test: read stored artifact"),
        jfif.to_vec()
    );
}

/// The outgoing marker kind is advisory only; the shared classifier decides
/// the real class, and the two are compared so a mismatch is visible.
#[test]
fn outgoing_marker_categories_match_the_shared_classes() {
    use crate::media::MediaCategory;
    assert_eq!(outgoing_marker_category("IMAGE"), Some(MediaCategory::Image));
    assert_eq!(outgoing_marker_category("VIDEO"), Some(MediaCategory::Video));
    assert_eq!(outgoing_marker_category("VOICE"), Some(MediaCategory::Audio));
    assert_eq!(outgoing_marker_category("AUDIO"), Some(MediaCategory::Audio));
    assert_eq!(outgoing_marker_category("DOCUMENT"), None);

    // The data-URL MIME Signal sends now comes from the file's own bytes.
    let hint = crate::media::TypeHint::new().with_file_name("note.bin");
    let resolved = crate::media::type_id::resolve(&hint, b"OggS\x00\x02......................OpusHead");
    assert_eq!(resolved.mime, Some("audio/opus"));
    assert_eq!(resolved.category, MediaCategory::Audio);
}

fn make_channel() -> SignalChannel {
    SignalChannel::new(
        "http://127.0.0.1:16866".to_string(),
        "+1234567890".to_string(),
        None,
        vec!["+1111111111".to_string()],
        false,
        false,
        crate::config::MediaConfig::default(),
    )
}

fn make_channel_with_group(group_id: &str) -> SignalChannel {
    SignalChannel::new(
        "http://127.0.0.1:16866".to_string(),
        "+1234567890".to_string(),
        Some(group_id.to_string()),
        vec!["*".to_string()],
        true,
        true,
        crate::config::MediaConfig::default(),
    )
}

fn make_channel_with_storm(
    allowed_from: Vec<String>,
    storm: crate::config::schema::SignalStormProtectionConfig,
) -> SignalChannel {
    SignalChannel::new_with_storm_protection(
        "http://127.0.0.1:16866".to_string(),
        "+1234567890".to_string(),
        None,
        allowed_from,
        false,
        false,
        crate::config::MediaConfig::default(),
        storm,
    )
}

fn make_envelope(source_number: Option<&str>, message: Option<&str>) -> Envelope {
    Envelope {
        source: source_number.map(String::from),
        source_number: source_number.map(String::from),
        data_message: message.map(|m| DataMessage {
            message: Some(m.to_string()),
            timestamp: Some(1_700_000_000_000),
            group_info: None,
            attachments: None,
            ..Default::default()
        }),
        story_message: None,
        timestamp: Some(1_700_000_000_000),
        ..Default::default()
    }
}

#[test]
fn creates_with_correct_fields() {
    let ch = make_channel();
    assert_eq!(ch.http_url, "http://127.0.0.1:16866");
    assert_eq!(ch.account, "+1234567890");
    assert!(ch.group_id.is_none());
    assert_eq!(ch.allowed_from.len(), 1);
    assert!(!ch.ignore_attachments);
    assert!(!ch.ignore_stories);
}

#[test]
fn strips_trailing_slash() {
    let ch = SignalChannel::new(
        "http://127.0.0.1:16866/".to_string(),
        "+1234567890".to_string(),
        None,
        vec![],
        false,
        false,
        crate::config::MediaConfig::default(),
    );
    assert_eq!(ch.http_url, "http://127.0.0.1:16866");
}

#[test]
fn wildcard_allows_anyone() {
    let ch = make_channel_with_group("dm");
    assert!(ch.is_sender_allowed("+9999999999"));
}

#[test]
fn specific_sender_allowed() {
    let ch = make_channel();
    assert!(ch.is_sender_allowed("+1111111111"));
}

#[test]
fn unknown_sender_denied() {
    let ch = make_channel();
    assert!(!ch.is_sender_allowed("+9999999999"));
}

#[test]
fn empty_allowlist_denies_all() {
    let ch = SignalChannel::new(
        "http://127.0.0.1:16866".to_string(),
        "+1234567890".to_string(),
        None,
        vec![],
        false,
        false,
        crate::config::MediaConfig::default(),
    );
    assert!(!ch.is_sender_allowed("+1111111111"));
}

#[test]
fn name_returns_signal() {
    let ch = make_channel();
    assert_eq!(ch.name(), "signal");
}

#[test]
fn matches_group_no_group_id_accepts_all() {
    let ch = make_channel();
    let dm = DataMessage {
        message: Some("hi".to_string()),
        timestamp: Some(1000),
        group_info: None,
        attachments: None,
        ..Default::default()
    };
    assert!(ch.matches_group(&dm));

    let group = DataMessage {
        message: Some("hi".to_string()),
        timestamp: Some(1000),
        group_info: Some(GroupInfo {
            group_id: Some("group123".to_string()),
            group_name: None,
            ..Default::default()
        }),
        attachments: None,
        ..Default::default()
    };
    assert!(ch.matches_group(&group));
}

#[test]
fn matches_group_filters_group() {
    let ch = make_channel_with_group("group123");
    let matching = DataMessage {
        message: Some("hi".to_string()),
        timestamp: Some(1000),
        group_info: Some(GroupInfo {
            group_id: Some("group123".to_string()),
            group_name: None,
            ..Default::default()
        }),
        attachments: None,
        ..Default::default()
    };
    assert!(ch.matches_group(&matching));

    let non_matching = DataMessage {
        message: Some("hi".to_string()),
        timestamp: Some(1000),
        group_info: Some(GroupInfo {
            group_id: Some("other_group".to_string()),
            group_name: None,
            ..Default::default()
        }),
        attachments: None,
        ..Default::default()
    };
    assert!(!ch.matches_group(&non_matching));
}

#[test]
fn matches_group_dm_keyword() {
    let ch = make_channel_with_group("dm");
    let dm = DataMessage {
        message: Some("hi".to_string()),
        timestamp: Some(1000),
        group_info: None,
        attachments: None,
        ..Default::default()
    };
    assert!(ch.matches_group(&dm));

    let group = DataMessage {
        message: Some("hi".to_string()),
        timestamp: Some(1000),
        group_info: Some(GroupInfo {
            group_id: Some("group123".to_string()),
            group_name: None,
            ..Default::default()
        }),
        attachments: None,
        ..Default::default()
    };
    assert!(!ch.matches_group(&group));
}

#[test]
fn reply_target_dm() {
    let ch = make_channel();
    let dm = DataMessage {
        message: Some("hi".to_string()),
        timestamp: Some(1000),
        group_info: None,
        attachments: None,
        ..Default::default()
    };
    assert_eq!(ch.reply_target(&dm, "+1111111111"), "+1111111111");
}

#[test]
fn reply_target_group() {
    let ch = make_channel();
    let group = DataMessage {
        message: Some("hi".to_string()),
        timestamp: Some(1000),
        group_info: Some(GroupInfo {
            group_id: Some("group123".to_string()),
            group_name: None,
            ..Default::default()
        }),
        attachments: None,
        ..Default::default()
    };
    assert_eq!(ch.reply_target(&group, "+1111111111"), "group:group123");
}

#[test]
fn parse_recipient_target_e164_is_direct() {
    assert_eq!(
        SignalChannel::parse_recipient_target("+1234567890"),
        RecipientTarget::Direct("+1234567890".to_string())
    );
}

#[test]
fn parse_recipient_target_prefixed_group_is_group() {
    assert_eq!(
        SignalChannel::parse_recipient_target("group:abc123"),
        RecipientTarget::Group("abc123".to_string())
    );
}

#[test]
fn parse_recipient_target_uuid_is_direct() {
    let uuid = "a1b2c3d4-e5f6-7890-abcd-ef1234567890";
    assert_eq!(
        SignalChannel::parse_recipient_target(uuid),
        RecipientTarget::Direct(uuid.to_string())
    );
}

#[test]
fn parse_recipient_target_non_e164_plus_is_group() {
    assert_eq!(
        SignalChannel::parse_recipient_target("+abc123"),
        RecipientTarget::Group("+abc123".to_string())
    );
}

#[test]
fn is_uuid_valid() {
    assert!(SignalChannel::is_uuid("a1b2c3d4-e5f6-7890-abcd-ef1234567890"));
    assert!(SignalChannel::is_uuid("00000000-0000-0000-0000-000000000000"));
}

#[test]
fn is_uuid_invalid() {
    assert!(!SignalChannel::is_uuid("+1234567890"));
    assert!(!SignalChannel::is_uuid("not-a-uuid"));
    assert!(!SignalChannel::is_uuid("group:abc123"));
    assert!(!SignalChannel::is_uuid(""));
}

#[test]
fn sender_prefers_source_number() {
    let env = Envelope {
        source: Some("uuid-123".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: None,
        story_message: None,
        timestamp: Some(1000),
        ..Default::default()
    };
    assert_eq!(SignalChannel::sender(&env), Some("+1111111111".to_string()));
}

#[test]
fn sender_falls_back_to_source() {
    let env = Envelope {
        source: Some("uuid-123".to_string()),
        source_number: None,
        data_message: None,
        story_message: None,
        timestamp: Some(1000),
        ..Default::default()
    };
    assert_eq!(SignalChannel::sender(&env), Some("uuid-123".to_string()));
}

#[test]
fn process_envelope_uuid_sender_dm() {
    let uuid = "a1b2c3d4-e5f6-7890-abcd-ef1234567890";
    let ch = SignalChannel::new(
        "http://127.0.0.1:16866".to_string(),
        "+1234567890".to_string(),
        None,
        vec!["*".to_string()],
        false,
        false,
        crate::config::MediaConfig::default(),
    );
    let env = Envelope {
        source: Some(uuid.to_string()),
        source_number: None,
        data_message: Some(DataMessage {
            message: Some("Hello from privacy user".to_string()),
            timestamp: Some(1_700_000_000_000),
            group_info: None,
            attachments: None,
            ..Default::default()
        }),
        story_message: None,
        timestamp: Some(1_700_000_000_000),
        ..Default::default()
    };
    let msg = ch.process_envelope(&env).unwrap();
    assert_eq!(msg.sender, uuid);
    assert_eq!(msg.reply_target, uuid);
    assert!(
        msg.content.starts_with("Hello from privacy user"),
        "content: {}",
        msg.content
    );
    assert!(
        msg.content.contains(&format!("[signal-meta sender={uuid}")),
        "content: {}",
        msg.content
    );
    assert!(msg.content.contains("chat_type=direct"), "content: {}", msg.content);

    // Verify reply routing: UUID sender in DM should route as Direct
    let target = SignalChannel::parse_recipient_target(&msg.reply_target);
    assert_eq!(target, RecipientTarget::Direct(uuid.to_string()));
}

#[test]
fn process_envelope_uuid_sender_in_group() {
    let uuid = "a1b2c3d4-e5f6-7890-abcd-ef1234567890";
    let ch = SignalChannel::new(
        "http://127.0.0.1:16866".to_string(),
        "+1234567890".to_string(),
        Some("testgroup".to_string()),
        vec!["*".to_string()],
        false,
        false,
        crate::config::MediaConfig::default(),
    );
    let env = Envelope {
        source: Some(uuid.to_string()),
        source_number: None,
        data_message: Some(DataMessage {
            message: Some("Group msg from privacy user".to_string()),
            timestamp: Some(1_700_000_000_000),
            group_info: Some(GroupInfo {
                group_id: Some("testgroup".to_string()),
                group_name: Some("Test Group".to_string()),
                ..Default::default()
            }),
            attachments: None,
            ..Default::default()
        }),
        story_message: None,
        timestamp: Some(1_700_000_000_000),
        ..Default::default()
    };
    let msg = ch.process_envelope(&env).unwrap();
    assert_eq!(msg.sender, uuid);
    assert_eq!(msg.reply_target, "group:testgroup");
    assert!(
        msg.content.starts_with(&format!(
            "[Signal Group: Test Group] {uuid}: Group msg from privacy user"
        )),
        "content: {}",
        msg.content
    );
    assert!(
        msg.content.contains("group=Test Group chat_type=group"),
        "content: {}",
        msg.content
    );

    // Verify reply routing: group message should still route as Group
    let target = SignalChannel::parse_recipient_target(&msg.reply_target);
    assert_eq!(target, RecipientTarget::Group("testgroup".to_string()));
}

#[test]
fn sender_none_when_both_missing() {
    let env = Envelope {
        source: None,
        source_number: None,
        data_message: None,
        story_message: None,
        timestamp: None,
        ..Default::default()
    };
    assert_eq!(SignalChannel::sender(&env), None);
}

#[test]
fn process_envelope_valid_dm() {
    let ch = make_channel();
    let env = make_envelope(Some("+1111111111"), Some("Hello!"));
    let msg = ch.process_envelope(&env).unwrap();
    assert!(msg.content.starts_with("Hello!"), "content: {}", msg.content);
    assert!(
        msg.content.contains("[signal-meta sender=+1111111111"),
        "content: {}",
        msg.content
    );
    assert!(msg.content.contains("chat_type=direct"), "content: {}", msg.content);
    assert_eq!(msg.sender, "+1111111111");
    assert_eq!(msg.channel, "signal");
}

#[test]
fn process_envelope_deduplicates_sender_event_content_fingerprint() {
    let ch = make_channel_with_storm(
        vec!["+1111111111".to_string()],
        crate::config::schema::SignalStormProtectionConfig {
            dedupe_ttl_secs: 60,
            min_reply_interval_secs: 0,
            abnormal_threshold: 10,
            abnormal_window_secs: 60,
            breaker_duration_secs: 300,
        },
    );
    let first = make_envelope(Some("+1111111111"), Some("Hello dedupe"));
    let duplicate = make_envelope(Some("+1111111111"), Some("Hello dedupe"));
    let different = make_envelope(Some("+1111111111"), Some("Hello changed"));

    assert!(ch.process_envelope(&first).is_some());
    assert!(ch.process_envelope(&duplicate).is_none());
    assert!(ch.process_envelope(&different).is_some());
}

#[test]
fn process_envelope_enforces_min_reply_interval_per_reply_target() {
    let ch = make_channel_with_storm(
        vec!["*".to_string()],
        crate::config::schema::SignalStormProtectionConfig {
            dedupe_ttl_secs: 0,
            min_reply_interval_secs: 2,
            abnormal_threshold: 10,
            abnormal_window_secs: 60,
            breaker_duration_secs: 300,
        },
    );

    let first = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: Some(DataMessage {
            message: Some("first".to_string()),
            timestamp: Some(1_700_000_000_000),
            group_info: Some(GroupInfo {
                group_id: Some("group-1".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        timestamp: Some(1_700_000_000_000),
        ..Default::default()
    };
    let second_same_target = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: Some(DataMessage {
            message: Some("second".to_string()),
            timestamp: Some(1_700_000_000_001),
            group_info: Some(GroupInfo {
                group_id: Some("group-1".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        timestamp: Some(1_700_000_000_001),
        ..Default::default()
    };
    let third_other_target = Envelope {
        source: Some("+2222222222".to_string()),
        source_number: Some("+2222222222".to_string()),
        data_message: Some(DataMessage {
            message: Some("third".to_string()),
            timestamp: Some(1_700_000_000_002),
            group_info: Some(GroupInfo {
                group_id: Some("group-2".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        timestamp: Some(1_700_000_000_002),
        ..Default::default()
    };

    assert!(ch.process_envelope(&first).is_some());
    assert!(ch.process_envelope(&second_same_target).is_none());
    assert!(ch.process_envelope(&third_other_target).is_some());
}

#[test]
fn process_envelope_dm_does_not_enforce_min_reply_interval() {
    let ch = make_channel_with_storm(
        vec!["*".to_string()],
        crate::config::schema::SignalStormProtectionConfig {
            dedupe_ttl_secs: 0,
            min_reply_interval_secs: 10,
            abnormal_threshold: 10,
            abnormal_window_secs: 60,
            breaker_duration_secs: 300,
        },
    );

    let first = make_envelope(Some("+1111111111"), Some("first"));
    let second = make_envelope(Some("+1111111111"), Some("second"));

    assert!(ch.process_envelope(&first).is_some());
    assert!(ch.process_envelope(&second).is_some());
}

#[test]
fn guard_allow_user_event_caps_dm_dedupe_window_to_five_seconds() {
    let ch = make_channel_with_storm(
        vec!["*".to_string()],
        crate::config::schema::SignalStormProtectionConfig {
            dedupe_ttl_secs: 60,
            min_reply_interval_secs: 0,
            abnormal_threshold: 10,
            abnormal_window_secs: 60,
            breaker_duration_secs: 300,
        },
    );
    let key = "signal:+1111111111";
    let fingerprint = "fingerprint";
    let now = Instant::now();

    assert_eq!(
        ch.guard_allow_user_event(key, fingerprint, now, false),
        UserEventGuardDecision::Allowed
    );
    assert_eq!(
        ch.guard_allow_user_event(key, fingerprint, now + Duration::from_secs(4), false),
        UserEventGuardDecision::Duplicate
    );
    assert_eq!(
        ch.guard_allow_user_event(key, fingerprint, now + Duration::from_secs(6), false),
        UserEventGuardDecision::Allowed
    );
    assert_eq!(
        ch.guard_allow_user_event(key, fingerprint, now + Duration::from_secs(6), true),
        UserEventGuardDecision::Duplicate
    );
}

#[test]
fn process_envelope_trips_breaker_after_repeated_non_user_events() {
    let ch = make_channel_with_storm(
        vec!["*".to_string()],
        crate::config::schema::SignalStormProtectionConfig {
            dedupe_ttl_secs: 0,
            min_reply_interval_secs: 0,
            abnormal_threshold: 3,
            abnormal_window_secs: 60,
            breaker_duration_secs: 300,
        },
    );

    let typing = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        typing_message: Some(serde_json::json!({
            "action": "STARTED"
        })),
        timestamp: Some(1_700_000_001_000),
        ..Default::default()
    };
    for _ in 0..3 {
        assert!(ch.process_envelope(&typing).is_none());
    }

    let blocked_user_event = make_envelope(Some("+1111111111"), Some("should be blocked"));
    assert!(ch.process_envelope(&blocked_user_event).is_none());

    let unaffected_other_sender = make_envelope(Some("+2222222222"), Some("allowed"));
    assert!(ch.process_envelope(&unaffected_other_sender).is_some());
}

#[test]
fn process_envelope_denied_sender() {
    let ch = make_channel();
    let env = make_envelope(Some("+9999999999"), Some("Hello!"));
    assert!(ch.process_envelope(&env).is_none());
}

#[test]
fn process_envelope_empty_message() {
    let ch = make_channel();
    let env = make_envelope(Some("+1111111111"), Some(""));
    assert!(ch.process_envelope(&env).is_none());
}

#[test]
fn process_envelope_no_data_message() {
    let ch = make_channel();
    let env = make_envelope(Some("+1111111111"), None);
    assert!(ch.process_envelope(&env).is_none());
}

#[test]
fn process_envelope_reaction_only_not_dropped() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: Some(DataMessage {
            message: None,
            timestamp: Some(1_700_000_000_100),
            reaction: Some(serde_json::json!({
                "emoji": ":thumbsup:",
                "targetAuthor": "+2222222222",
                "targetTimestamp": 1_700_000_000_050u64
            })),
            ..Default::default()
        }),
        timestamp: Some(1_700_000_000_100),
        ..Default::default()
    };
    let msg = ch.process_envelope(&env).expect("reaction-only should pass");
    assert!(msg.content.contains(r#""type":"reaction""#), "content: {}", msg.content);
}

#[test]
fn process_envelope_typing_only_not_replyable() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        typing_message: Some(serde_json::json!({
            "action": "STARTED"
        })),
        timestamp: Some(1_700_000_000_101),
        ..Default::default()
    };
    assert!(ch.process_envelope(&env).is_none());
}

#[test]
fn process_envelope_receipt_only_not_replyable() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        receipt_message: Some(serde_json::json!({
            "when": 1_700_000_000_102u64
        })),
        timestamp: Some(1_700_000_000_102),
        ..Default::default()
    };
    assert!(ch.process_envelope(&env).is_none());
}

#[test]
fn process_envelope_remote_delete_only_not_dropped() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: Some(DataMessage {
            message: None,
            timestamp: Some(1_700_000_000_200),
            remote_delete: Some(serde_json::json!({
                "targetTimestamp": 1_700_000_000_150u64
            })),
            ..Default::default()
        }),
        timestamp: Some(1_700_000_000_200),
        ..Default::default()
    };
    let msg = ch.process_envelope(&env).expect("remoteDelete-only should pass");
    assert!(
        msg.content.contains(r#""type":"remoteDelete""#),
        "content: {}",
        msg.content
    );
}

#[test]
fn process_envelope_top_level_edit_message_not_dropped() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: None,
        edit_message: Some(serde_json::json!({
            "targetAuthor": "+2222222222",
            "targetSentTimestamp": 1_700_000_000_250u64,
            "dataMessage": {
                "message": "edited text",
                "timestamp": 1_700_000_000_300u64
            }
        })),
        timestamp: Some(1_700_000_000_300),
        ..Default::default()
    };
    let msg = ch.process_envelope(&env).expect("top-level editMessage should pass");
    assert!(
        msg.content.contains(r#""type":"editMessage""#),
        "content: {}",
        msg.content
    );
}

#[test]
fn process_envelope_truly_empty_still_dropped() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: Some(DataMessage::default()),
        ..Default::default()
    };
    assert!(ch.process_envelope(&env).is_none());
}

#[test]
fn process_envelope_skips_stories() {
    let ch = make_channel_with_group("dm");
    let mut env = make_envelope(Some("+1111111111"), Some("story text"));
    env.story_message = Some(serde_json::json!({}));
    assert!(ch.process_envelope(&env).is_none());
}

#[test]
fn process_envelope_skips_attachment_only() {
    let ch = make_channel_with_group("dm");
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: Some(DataMessage {
            message: None,
            timestamp: Some(1_700_000_000_000),
            group_info: None,
            attachments: Some(vec![serde_json::json!({"contentType": "image/png"})]),
            ..Default::default()
        }),
        story_message: None,
        timestamp: Some(1_700_000_000_000),
        ..Default::default()
    };
    assert!(ch.process_envelope(&env).is_none());
}

#[test]
fn process_envelope_contacts_only_not_dropped() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: Some(DataMessage {
            message: None,
            timestamp: Some(1_700_000_000_500),
            contacts: Some(serde_json::json!([{
                "name": "OpenPRXOperator",
                "number": [{"value": "+8613712345678"}]
            }])),
            contact_message: Some(serde_json::json!({
                "name": "OpenPRXAgent",
                "number": [{"value": "+12025550123"}]
            })),
            ..Default::default()
        }),
        timestamp: Some(1_700_000_000_500),
        ..Default::default()
    };

    let msg = ch.process_envelope(&env).expect("contacts-only should pass");
    assert!(msg.content.contains(r#""type":"contacts""#), "content: {}", msg.content);
    assert!(msg.content.contains(r#""count":2"#), "content: {}", msg.content);
    assert!(
        msg.content.contains(r#""number_fragments":["#),
        "content: {}",
        msg.content
    );
    assert!(msg.content.contains(r#""5678""#), "content: {}", msg.content);
    assert!(msg.content.contains(r#""0123""#), "content: {}", msg.content);
}

#[test]
fn process_envelope_story_reply_only_not_dropped() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: Some(DataMessage {
            message: None,
            timestamp: Some(1_700_000_000_550),
            story_context: Some(serde_json::json!({
                "author": "+2222222222",
                "targetTimestamp": 1_700_000_000_540u64
            })),
            ..Default::default()
        }),
        timestamp: Some(1_700_000_000_550),
        ..Default::default()
    };

    let msg = ch.process_envelope(&env).expect("storyReply-only should pass");
    assert!(
        msg.content.contains(r#""type":"storyReply""#),
        "content: {}",
        msg.content
    );
}

#[test]
fn process_envelope_group_update_only_not_dropped() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        sync_message: Some(serde_json::json!({
            "group": {
                "groupId": "group-v2-1",
                "updateType": "memberUpdate",
                "membersAdded": [{"uuid": "u1"}, {"uuid": "u2"}]
            }
        })),
        timestamp: Some(1_700_000_000_600),
        ..Default::default()
    };

    let msg = ch.process_envelope(&env).expect("group update-only should pass");
    assert_eq!(msg.reply_target, "group:group-v2-1");
    assert!(
        msg.content.contains(r#""type":"groupUpdate""#),
        "content: {}",
        msg.content
    );
    assert!(
        msg.content.contains(r#""group_id":"group-v2-1""#),
        "content: {}",
        msg.content
    );
    assert!(
        msg.content.contains(r#""update_type":"memberUpdate""#),
        "content: {}",
        msg.content
    );
    assert!(msg.content.contains(r#""members_added":2"#), "content: {}", msg.content);
}

#[test]
fn process_envelope_mentions_include_name_start_length_meta() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        data_message: Some(DataMessage {
            message: Some("@openprx_user ping".to_string()),
            timestamp: Some(1_700_000_000_650),
            mentions: Some(vec![SignalMention {
                uuid: Some("uuid-mention-1".to_string()),
                number: Some("+12223334444".to_string()),
                name: Some("openprx_user".to_string()),
                start: Some(0),
                length: Some(14),
            }]),
            ..Default::default()
        }),
        timestamp: Some(1_700_000_000_650),
        ..Default::default()
    };

    let msg = ch.process_envelope(&env).expect("mentions message should pass");
    assert_eq!(
        msg.mentioned_uuids,
        vec!["uuid-mention-1".to_string(), "+12223334444".to_string()]
    );
    assert!(msg.content.contains(r#""type":"mentions""#), "content: {}", msg.content);
    assert!(
        msg.content.contains(r#""name":"openprx_user""#),
        "content: {}",
        msg.content
    );
    assert!(msg.content.contains(r#""start":0"#), "content: {}", msg.content);
    assert!(msg.content.contains(r#""length":14"#), "content: {}", msg.content);
}

#[test]
fn process_envelope_story_message_emits_event_prefix_when_not_ignored() {
    let ch = make_channel();
    let env = Envelope {
        source: Some("+1111111111".to_string()),
        source_number: Some("+1111111111".to_string()),
        story_message: Some(serde_json::json!({
            "author": "+2222222222",
            "timestamp": 1_700_000_000_700u64
        })),
        timestamp: Some(1_700_000_000_700),
        ..Default::default()
    };

    let msg = ch
        .process_envelope(&env)
        .expect("storyMessage should pass when ignore_stories=false");
    assert!(
        msg.content.contains(r#""type":"storyMessage""#),
        "content: {}",
        msg.content
    );
}

#[test]
fn sse_envelope_deserializes() {
    let json = r#"{
        "envelope": {
            "source": "+1111111111",
            "sourceNumber": "+1111111111",
            "timestamp": 1700000000000,
            "dataMessage": {
                "message": "Hello Signal!",
                "timestamp": 1700000000000
            }
        }
    }"#;
    let sse: SseEnvelope = serde_json::from_str(json).unwrap();
    let env = sse.envelope.unwrap();
    assert_eq!(env.source_number.as_deref(), Some("+1111111111"));
    let dm = env.data_message.unwrap();
    assert_eq!(dm.message.as_deref(), Some("Hello Signal!"));
}

#[test]
fn sse_envelope_deserializes_group() {
    let json = r#"{
        "envelope": {
            "sourceNumber": "+2222222222",
            "dataMessage": {
                "message": "Group msg",
                "groupInfo": {
                    "groupId": "abc123",
                    "name": "Signal Crew"
                }
            }
        }
    }"#;
    let sse: SseEnvelope = serde_json::from_str(json).unwrap();
    let env = sse.envelope.unwrap();
    let dm = env.data_message.unwrap();
    assert_eq!(dm.group_info.as_ref().unwrap().group_id.as_deref(), Some("abc123"));
    assert_eq!(
        dm.group_info.as_ref().unwrap().group_name.as_deref(),
        Some("Signal Crew")
    );
}

#[test]
fn envelope_defaults() {
    let json = r#"{}"#;
    let env: Envelope = serde_json::from_str(json).unwrap();
    assert!(env.source.is_none());
    assert!(env.source_number.is_none());
    assert!(env.data_message.is_none());
    assert!(env.edit_message.is_none());
    assert!(env.typing_message.is_none());
    assert!(env.receipt_message.is_none());
    assert!(env.sync_message.is_none());
    assert!(env.story_message.is_none());
    assert!(env.timestamp.is_none());
}

// ── SSE byte-stream decoding ─────────────────────────────────────────

/// `tracing` writer that captures formatted output for assertions.
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Serve `body` once over HTTP/1.1 chunked transfer encoding, cut into two
/// separate HTTP chunks at `split`.
///
/// The halves are written with a pause between them so they land in
/// different reads on the client: the boundary the decoder sees is a real
/// network boundary, not a hoped-for one. Returns the URL to listen on.
async fn serve_split_sse(body: Vec<u8>, split: usize, terminate: bool) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind sse listener");
    let addr = listener.local_addr().expect("test: sse listener addr");

    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let mut request = [0u8; 2048];
        let _ = sock.read(&mut request).await;
        let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
        if sock.write_all(head).await.is_err() {
            return;
        }
        let split = split.min(body.len());
        let head_part = body.get(..split).unwrap_or_default();
        let tail_part = body.get(split..).unwrap_or_default();
        let parts = [head_part, tail_part];
        for (index, part) in parts.into_iter().enumerate() {
            if part.is_empty() {
                continue;
            }
            if index > 0 {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            let frame = format!("{:x}\r\n", part.len());
            if sock.write_all(frame.as_bytes()).await.is_err() {
                return;
            }
            if sock.write_all(part).await.is_err() {
                return;
            }
            if sock.write_all(b"\r\n").await.is_err() {
                return;
            }
            let _ = sock.flush().await;
        }
        if terminate {
            let _ = sock.write_all(b"0\r\n\r\n").await;
            let _ = sock.flush().await;
        }
        // Hold the socket open so the client stays in its read loop rather
        // than racing into a reconnect while the test is still asserting.
        tokio::time::sleep(Duration::from_secs(30)).await;
    });

    format!("http://{addr}/api/v1/events")
}

/// One complete SSE record carrying `message` as a Signal data message.
fn sse_record(message: &str) -> Vec<u8> {
    let envelope = serde_json::json!({
        "envelope": {
            "source": "+1111111111",
            "sourceNumber": "+1111111111",
            "timestamp": 1_700_000_000_000_u64,
            "dataMessage": { "message": message, "timestamp": 1_700_000_000_000_u64 },
        }
    });
    format!("data: {envelope}\n\n").into_bytes()
}

/// Run `listen_sse` on the current task until it yields a message.
///
/// Driving it inline rather than in a spawned task keeps it on the thread
/// that installed the test subscriber, so its warnings are captured.
async fn first_sse_message(channel: &SignalChannel, url: &str) -> Option<ChannelMessage> {
    let (tx, mut rx) = mpsc::channel::<ChannelMessage>(4);
    tokio::select! {
        _ = channel.listen_sse(url, tx) => None,
        msg = rx.recv() => msg,
        () = tokio::time::sleep(Duration::from_secs(10)) => None,
    }
}

/// The bug this guards: signal-cli's SSE body arrives in HTTP chunks whose
/// boundaries fall wherever the network puts them. Decoding each chunk on
/// its own rejects both halves of a split multi-byte character, and the rejected
/// chunk used to be dropped with only a `debug!` line — the message lost
/// text, or never arrived at all, with nothing to alert anyone.
#[tokio::test]
async fn sse_chunk_boundary_inside_a_multibyte_character_keeps_the_message_intact() {
    let message = "\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}, check that this streamed \u{20ac}\u{20ac}\u{20ac} payload arrives whole";
    let body = sse_record(message);
    let text = String::from_utf8(body.clone()).expect("test: body is utf-8");

    // Cut one byte into a 3-byte character, and prove the cut really is
    // mid-character instead of trusting the arithmetic.
    let split = text.find("\u{20ac}\u{20ac}\u{20ac}").expect("test: marker present") + 1;
    assert!(
        !text.is_char_boundary(split),
        "test setup: byte {split} must fall inside a character"
    );

    let url = serve_split_sse(body, split, false).await;
    let channel = make_channel();

    let received = first_sse_message(&channel, &url)
        .await
        .expect("a message split across chunks must still be delivered");
    // The channel appends its own `[signal-meta ...]` trailer; the message
    // itself is the first line and must match byte for byte.
    assert_eq!(
        received.content.lines().next(),
        Some(message),
        "content must survive a chunk boundary inside a character, got {:?}",
        received.content
    );
    assert!(
        !received.content.contains(char::REPLACEMENT_CHARACTER),
        "a split character is not corruption and must not be marked as one"
    );
}

/// Genuinely malformed bytes must stay visible: they are replaced with
/// U+FFFD and counted in a `warn!`. What must never happen again is the old
/// behaviour of discarding the whole chunk, which took the SSE framing and
/// every well-formed event behind the bad byte along with it.
#[tokio::test]
async fn sse_malformed_bytes_are_reported_and_never_swallow_the_record() {
    let head = "data: {\"envelope\":{\"source\":\"+1111111111\",\"sourceNumber\":\"+1111111111\",\"timestamp\":1700000000000,\"dataMessage\":{\"message\":\"head-\u{20ac}";
    let mut body = head.as_bytes().to_vec();
    // A stray continuation byte: no amount of waiting can make this valid.
    body.push(0x80);
    body.extend_from_slice("-tail-\u{20ac}\",\"timestamp\":1700000000000}}}".as_bytes());
    body.extend_from_slice(b"\n\n");

    let logs = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer({
            let logs = Arc::clone(&logs);
            move || CapturedLogs(Arc::clone(&logs))
        })
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let url = serve_split_sse(body, usize::MAX, false).await;
    let channel = make_channel();

    let received = first_sse_message(&channel, &url)
        .await
        .expect("one bad byte must not cost the whole record");
    assert_eq!(
        received.content.lines().next(),
        Some(format!("head-\u{20ac}{}-tail-\u{20ac}", char::REPLACEMENT_CHARACTER).as_str()),
        "damage must be marked in place, with every good byte around it kept, got {:?}",
        received.content
    );

    let captured = String::from_utf8(logs.lock().clone()).expect("test: log bytes are utf-8");
    assert!(
        captured.contains("WARN"),
        "corruption must be logged above debug level: {captured}"
    );
    assert!(
        captured.contains("malformed byte sequence"),
        "the warning must name the problem: {captured}"
    );
}

/// A stream that stops in the middle of a character loses those bytes for
/// good. Reconnecting without a word would hide it, so it is reported.
#[tokio::test]
async fn sse_stream_ending_mid_character_is_reported() {
    let mut body = sse_record("a complete single message");
    // Trailing half of a 3-byte character, then a clean end of body.
    let half = "\u{20ac}"
        .as_bytes()
        .get(..2)
        .expect("test: the euro sign is three bytes wide");
    body.extend_from_slice(half);

    let logs = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer({
            let logs = Arc::clone(&logs);
            move || CapturedLogs(Arc::clone(&logs))
        })
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let url = serve_split_sse(body, usize::MAX, true).await;
    let channel = make_channel();
    let (tx, rx) = mpsc::channel::<ChannelMessage>(4);
    // Let the listener run past the end of the body and into its reconnect
    // backoff, which is where the end-of-stream check lives.
    let _ = tokio::time::timeout(Duration::from_millis(1_500), channel.listen_sse(&url, tx)).await;
    drop(rx);

    let captured = String::from_utf8(logs.lock().clone()).expect("test: log bytes are utf-8");
    assert!(
        captured.contains("WARN") && captured.contains("ended mid-character"),
        "a truncated tail must be reported, not silently dropped: {captured}"
    );
}
