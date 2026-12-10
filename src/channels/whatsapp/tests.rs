//! Unit tests for the WhatsApp Business Cloud API channel adapter.

use super::*;
use serde_json::json;

const FIXTURE_ALLOWED_E164: &str = "+15550100101";
const FIXTURE_SECOND_E164: &str = "+15550100202";
const FIXTURE_BLOCKED_E164: &str = "+15550199999";

fn sample_channel(allowlist: Vec<&str>) -> WhatsAppChannel {
    WhatsAppChannel::new(
        "fixture-bearer-secret".to_owned(),
        "9900112233".to_owned(),
        "fixture-challenge-secret".to_owned(),
        allowlist.into_iter().map(str::to_owned).collect(),
    )
}

#[test]
fn channel_metadata_and_debug_redact_secrets() {
    let channel = sample_channel(vec![FIXTURE_ALLOWED_E164]);
    assert_eq!(
        channel.name(),
        "whatsapp",
        "Cloud API channel must register under whatsapp"
    );
    assert_eq!(
        channel.verify_token(),
        "fixture-challenge-secret",
        "verify_token accessor must return configured webhook secret"
    );

    let debug_text = format!("{channel:?}");
    assert!(
        !debug_text.contains("fixture-bearer-secret") && !debug_text.contains("fixture-challenge-secret"),
        "Debug formatting must never leak bearer or verify tokens: {debug_text}"
    );
}

#[test]
fn allowlist_enforces_deny_by_default_exact_match_and_wildcard() {
    let closed = sample_channel(Vec::new());
    assert!(
        !closed.is_sender_allowed(FIXTURE_ALLOWED_E164),
        "empty allowlist must reject every caller"
    );

    let explicit = sample_channel(vec![FIXTURE_ALLOWED_E164, FIXTURE_SECOND_E164]);
    assert!(
        explicit.is_sender_allowed(FIXTURE_ALLOWED_E164),
        "first configured number must pass"
    );
    assert!(
        explicit.is_sender_allowed(FIXTURE_SECOND_E164),
        "second configured number must pass"
    );
    assert!(
        !explicit.is_sender_allowed(FIXTURE_BLOCKED_E164),
        "unlisted number must be rejected"
    );

    let wildcard = sample_channel(vec!["*"]);
    assert!(
        wildcard.is_sender_allowed(FIXTURE_BLOCKED_E164),
        "wildcard rule must authorize any normalized E.164 caller"
    );
}

#[test]
fn test_transport_accepts_only_https_ipv4_loopback_roots() {
    let client = reqwest::Client::new();
    let valid = sample_channel(vec!["*"]).with_test_transport("https://127.0.0.1:18443/", client.clone());
    assert!(valid.is_ok(), "explicit HTTPS IPv4 loopback root must be accepted");

    for rejected in [
        "http://127.0.0.1:18443/",
        "https://localhost:18443/",
        "https://127.0.0.1/",
        "https://127.0.0.1:18443/v18.0",
        "https://127.0.0.1:18443/?token=1",
        "https://prx_user@127.0.0.1:18443/",
    ] {
        let outcome = sample_channel(vec!["*"]).with_test_transport(rejected, client.clone());
        assert!(
            outcome.is_err(),
            "non-loopback or non-root transport {rejected} must fail"
        );
    }
}

#[test]
fn webhook_parser_extracts_text_and_normalizes_sender_formats() {
    let channel = sample_channel(vec![FIXTURE_ALLOWED_E164, FIXTURE_SECOND_E164]);
    let payload = json!({
        "object": "whatsapp_business_account",
        "entry": [
            {
                "id": "entry-alpha",
                "changes": [
                    {
                        "field": "messages",
                        "value": {
                            "messaging_product": "whatsapp",
                            "messages": [
                                {
                                    "from": "15550100101",
                                    "id": "wamid.alpha",
                                    "timestamp": "1701000100",
                                    "type": "text",
                                    "text": { "body": "First line\nSecond line" }
                                },
                                {
                                    "from": "+15550100202",
                                    "id": "wamid.beta",
                                    "timestamp": "1701000200",
                                    "type": "text",
                                    "text": { "body": "Unicode check 🌍 & <tag>" }
                                }
                            ]
                        }
                    }
                ]
            }
        ]
    });

    let extracted = channel.parse_webhook_payload(&payload);
    assert_eq!(extracted.len(), 2, "both authorized text messages should be extracted");

    let first = extracted.first().expect("test: first message");
    assert_eq!(first.sender, FIXTURE_ALLOWED_E164, "bare digits must gain leading +");
    assert_eq!(
        first.reply_target, FIXTURE_ALLOWED_E164,
        "reply_target must match sender"
    );
    assert_eq!(first.content, "First line\nSecond line", "newlines must stay intact");
    assert_eq!(first.timestamp, 1_701_000_100, "numeric timestamp string must parse");
    assert_eq!(first.channel, "whatsapp", "channel tag must be whatsapp");

    let second = extracted.get(1).expect("test: second message");
    assert_eq!(
        second.sender, FIXTURE_SECOND_E164,
        "already-prefixed E.164 must not double +"
    );
    assert_eq!(
        second.content, "Unicode check 🌍 & <tag>",
        "unicode and punctuation must survive verbatim"
    );
}

#[test]
fn webhook_parser_traverses_multiple_entries_and_changes_filtering_unauthorized() {
    let channel = sample_channel(vec![FIXTURE_ALLOWED_E164]);
    let payload = json!({
        "entry": [
            {
                "changes": [
                    {
                        "value": {
                            "messages": [
                                { "from": "15550100101", "timestamp": "10", "text": { "body": "permitted-1" } },
                                { "from": "15550199999", "timestamp": "11", "text": { "body": "denied" } }
                            ]
                        }
                    },
                    {
                        "value": {
                            "messages": [
                                { "from": "15550100101", "timestamp": "12", "text": { "body": "permitted-2" } }
                            ]
                        }
                    }
                ]
            },
            {
                "changes": [
                    {
                        "value": {
                            "messages": [
                                { "from": "15550100101", "timestamp": "13", "text": { "body": "   " } }
                            ]
                        }
                    }
                ]
            }
        ]
    });

    let extracted = channel.parse_webhook_payload(&payload);
    let bodies: Vec<&str> = extracted.iter().map(|msg| msg.content.as_str()).collect();
    assert_eq!(
        bodies,
        vec!["permitted-1", "permitted-2", "   "],
        "authorized messages across entries/changes (including non-empty whitespace) must arrive in order"
    );
}

#[test]
fn webhook_parser_ignores_statuses_media_and_malformed_envelopes() {
    let channel = sample_channel(vec!["*"]);

    let non_text_and_statuses = json!({
        "entry": [
            { "changes": [{ "value": { "statuses": [{ "id": "wamid.s1", "status": "delivered" }] } }] },
            {
                "changes": [{
                    "value": {
                        "messages": [
                            { "from": "15550100101", "type": "image", "image": { "id": "m1" } },
                            { "from": "15550100101", "type": "audio", "audio": { "id": "m2" } },
                            { "from": "15550100101", "type": "video", "video": { "id": "m3" } },
                            { "from": "15550100101", "type": "document", "document": { "id": "m4" } },
                            { "from": "15550100101", "type": "sticker", "sticker": { "id": "m5" } },
                            { "from": "15550100101", "type": "location", "location": { "latitude": 0.0, "longitude": 0.0 } },
                            { "from": "15550100101", "type": "contacts", "contacts": [{ "name": { "formatted_name": "PRXOperator" } }] },
                            { "from": "15550100101", "type": "reaction", "reaction": { "emoji": "+" } },
                            { "from": "15550100101", "type": "text", "text": { "body": "" } },
                            { "from": "15550100101", "type": "text", "text": { "body": null } },
                            { "from": "15550100101", "type": "text", "text": {} },
                            { "type": "text", "text": { "body": "missing-sender" } }
                        ]
                    }
                }]
            }
        ]
    });
    assert!(
        channel.parse_webhook_payload(&non_text_and_statuses).is_empty(),
        "delivery statuses, unsupported media variants, empty bodies, and senderless items must be skipped"
    );

    for malformed in [
        json!({}),
        json!({ "entry": [] }),
        json!({ "entry": "invalid" }),
        json!({ "entry": [{ "changes": [] }] }),
        json!({ "entry": [{ "changes": "invalid" }] }),
        json!({ "entry": [{ "changes": [{}] }] }),
        json!({ "entry": [{ "changes": [{ "value": { "messages": "invalid" } }] }] }),
        json!({ "entry": [{ "changes": [{ "value": { "messages": [] } }] }] }),
    ] {
        assert!(
            channel.parse_webhook_payload(&malformed).is_empty(),
            "malformed or empty webhook envelope must return no messages: {malformed}"
        );
    }
}

#[test]
fn webhook_parser_falls_back_to_wall_clock_when_timestamp_missing_or_unparseable() {
    let channel = sample_channel(vec!["*"]);
    let payload = json!({
        "entry": [{
            "changes": [{
                "value": {
                    "messages": [
                        { "from": "15550100101", "timestamp": "invalid-epoch", "text": { "body": "alpha" } },
                        { "from": "15550100101", "text": { "body": "beta" } }
                    ]
                }
            }]
        }]
    });

    let messages = channel.parse_webhook_payload(&payload);
    assert_eq!(
        messages.len(),
        2,
        "fallback timestamps must not drop valid text messages"
    );
    for msg in &messages {
        assert!(msg.timestamp > 0, "fallback epoch timestamp must be populated");
    }
}
