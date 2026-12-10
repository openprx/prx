use super::client::{CompletionWireMessage, CompletionWireRequest, CopilotProvider, STATIC_ACCEPT_HEADERS};
use crate::providers::traits::Provider;

#[test]
fn constructs_with_absent_or_blank_token() {
    let without = CopilotProvider::new(None);
    assert!(without.github_token.is_none(), "None credential should remain absent");

    let blank = CopilotProvider::new(Some(""));
    assert!(
        blank.github_token.is_none(),
        "empty credential string should normalize to None"
    );
}

#[test]
fn constructs_preserving_non_empty_token() {
    let with_token = CopilotProvider::new(Some("ghp_fixture_token"));
    assert_eq!(
        with_token.github_token.as_deref(),
        Some("ghp_fixture_token"),
        "explicit non-empty token should be stored"
    );
}

#[tokio::test]
async fn refresh_gate_initializes_unlocked_and_empty() {
    let adapter = CopilotProvider::new(None);
    let guard = adapter.refresh_gate.lock().await;
    assert!(guard.is_none(), "initial refresh gate state must be None");
}

#[test]
fn static_headers_do_not_impersonate_editor_identity() {
    assert!(
        STATIC_ACCEPT_HEADERS.iter().any(|(name, _)| *name == "Accept"),
        "Accept header must be present"
    );
    assert!(
        !STATIC_ACCEPT_HEADERS.iter().any(|(name, _)| *name == "Editor-Version"),
        "Editor-Version header must not be sent"
    );
    assert!(
        !STATIC_ACCEPT_HEADERS.iter().any(|(name, _)| *name == "User-Agent"),
        "User-Agent comes from PRX HTTP client, not static header table"
    );
}

#[test]
fn capability_flags_advertise_tools_and_streaming() {
    let adapter = CopilotProvider::new(None);
    assert!(adapter.supports_native_tools(), "native tools should be supported");
    assert!(adapter.supports_streaming(), "streaming should be supported");
    assert!(adapter.capabilities().vision, "vision capability should be reported");
}

#[test]
fn wire_request_encodes_streaming_boolean() {
    let req = CompletionWireRequest {
        model: "gpt-4o".to_string(),
        messages: vec![CompletionWireMessage {
            role: "user".to_string(),
            content: Some("ping".to_string()),
            tool_call_id: None,
            tool_calls: None,
        }],
        temperature: 0.2,
        stream: true,
        tools: None,
        tool_choice: None,
    };

    let serialized = serde_json::to_value(req).expect("test: serialize wire request");
    assert_eq!(
        serialized.get("stream"),
        Some(&serde_json::json!(true)),
        "stream field must serialize as boolean true"
    );
}

#[tokio::test]
async fn chat_refuses_with_disabled_login_notice() {
    let adapter = CopilotProvider::new(Some("ghp_fixture"));
    let err = adapter
        .chat_with_system(None, "hello", "gpt-4o", 0.0)
        .await
        .expect_err("test: Copilot login policy must refuse outbound chat");
    assert!(
        err.to_string().contains("GitHub Copilot login is disabled"),
        "unexpected refusal diagnostic: {err}"
    );
}
