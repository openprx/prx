//! Integration contract tests for provider wire-message, tool-call, and auth types.

use anyhow::ensure;
use openprx::providers::compatible::{AuthStyle, OpenAiCompatibleProvider};
use openprx::providers::traits::{ChatMessage, ChatResponse, ToolCall};

fn make_tool_invocation(call_id: &str, tool_name: &str, json_args: &str) -> ToolCall {
    let id_buf = String::from(call_id);
    let name_buf = String::from(tool_name);
    let args_buf = String::from(json_args);
    ToolCall {
        id: id_buf,
        name: name_buf,
        arguments: args_buf,
    }
}

fn make_chat_reply(prose: Option<&str>, invocations: Vec<ToolCall>, trace: Option<&str>) -> ChatResponse {
    let prose_opt = prose.map(String::from);
    let trace_opt = trace.map(String::from);
    ChatResponse {
        text: prose_opt,
        tool_calls: invocations,
        reasoning_content: trace_opt,
    }
}

#[core::prelude::v1::test]
fn role_constructors_populate_canonical_role_tags() -> anyhow::Result<()> {
    let cases = [
        (ChatMessage::system("policy preamble"), "system", "policy preamble"),
        (ChatMessage::user("inspect status"), "user", "inspect status"),
        (ChatMessage::assistant("status nominal"), "assistant", "status nominal"),
        (ChatMessage::tool("{\"ok\":true}"), "tool", "{\"ok\":true}"),
    ];

    for (turn, expected_role, expected_body) in cases {
        ensure!(turn.role == expected_role, "unexpected role tag on constructed turn");
        ensure!(
            turn.content == expected_body,
            "unexpected content body on constructed turn"
        );
    }
    Ok(())
}

#[core::prelude::v1::test]
fn chat_message_json_wire_shape_and_round_trip() -> anyhow::Result<()> {
    let turn = ChatMessage::assistant("acknowledged");
    let encoded = serde_json::to_value(&turn)?;
    ensure!(
        encoded.get("role").and_then(serde_json::Value::as_str) == Some("assistant"),
        "wire JSON must expose string role key"
    );
    ensure!(
        encoded.get("content").and_then(serde_json::Value::as_str) == Some("acknowledged"),
        "wire JSON must expose string content key"
    );

    let wire_text = serde_json::to_string(&turn)?;
    let decoded: ChatMessage = serde_json::from_str(&wire_text)?;
    ensure!(decoded.role == turn.role, "role must survive JSON round-trip");
    ensure!(decoded.content == turn.content, "content must survive JSON round-trip");
    Ok(())
}

#[core::prelude::v1::test]
fn tool_call_wire_contract_retains_correlation_id_and_json_args() -> anyhow::Result<()> {
    let invocation = make_tool_invocation("inv_prx_0091", "file_read", r#"{"path":"Cargo.toml","limit":25}"#);

    let wire_obj = serde_json::to_value(&invocation)?;
    ensure!(
        wire_obj.get("id").and_then(serde_json::Value::as_str) == Some("inv_prx_0091"),
        "serialized ToolCall must carry correlation id"
    );
    ensure!(
        wire_obj.get("name").and_then(serde_json::Value::as_str) == Some("file_read"),
        "serialized ToolCall must carry tool identifier"
    );

    let raw = serde_json::to_string(&invocation)?;
    let restored: ToolCall = serde_json::from_str(&raw)?;
    ensure!(restored.id == "inv_prx_0091", "correlation id must round-trip intact");
    ensure!(restored.name == "file_read", "tool name must round-trip intact");

    let arg_doc: serde_json::Value = serde_json::from_str(&restored.arguments)?;
    ensure!(
        arg_doc.get("path").and_then(serde_json::Value::as_str) == Some("Cargo.toml"),
        "decoded arguments payload must remain valid JSON"
    );
    ensure!(
        arg_doc.get("limit").and_then(serde_json::Value::as_u64) == Some(25),
        "numeric argument field must remain intact"
    );
    Ok(())
}

#[core::prelude::v1::test]
fn tool_turn_payload_preserves_embedded_correlation_envelope() -> anyhow::Result<()> {
    let envelope = ChatMessage::tool(r#"{"tool_call_id":"inv_77","content":"directory clean"}"#);
    ensure!(envelope.role == "tool", "tool output turn must carry tool role");

    let doc: serde_json::Value = serde_json::from_str(&envelope.content)?;
    ensure!(
        doc.get("tool_call_id").and_then(serde_json::Value::as_str) == Some("inv_77"),
        "embedded tool_call_id must be preserved for OpenAI-compatible backends"
    );
    ensure!(
        doc.get("content").and_then(serde_json::Value::as_str) == Some("directory clean"),
        "embedded tool output text must be preserved"
    );
    Ok(())
}

#[core::prelude::v1::test]
fn chat_response_accessors_distinguish_prose_empty_and_multi_tool_replies() -> anyhow::Result<()> {
    let prose_only = make_chat_reply(Some("ready"), Vec::new(), Some("checked state"));
    ensure!(prose_only.text_or_empty() == "ready", "expected visible prose slice");
    ensure!(
        !prose_only.has_tool_calls(),
        "prose-only reply must report zero tool calls"
    );

    let silent = make_chat_reply(None, Vec::new(), None);
    ensure!(
        silent.text_or_empty().is_empty(),
        "None text must fall back to empty string slice"
    );

    let batch = vec![
        make_tool_invocation("slot_a", "memory_recall", r#"{"query":"release"}"#),
        make_tool_invocation("slot_b", "memory_store", r#"{"key":"tag","content":"v0.9.6"}"#),
    ];
    let dual_tools = make_chat_reply(None, batch, None);
    ensure!(
        dual_tools.has_tool_calls(),
        "reply carrying tool invocations must report has_tool_calls() == true"
    );
    ensure!(dual_tools.tool_calls.len() == 2, "expected both queued tool calls");
    let first_id = dual_tools.tool_calls.first().map(|c| c.id.as_str());
    let second_id = dual_tools.tool_calls.get(1).map(|c| c.id.as_str());
    ensure!(first_id != second_id, "distinct tool slots must retain distinct IDs");
    Ok(())
}

#[core::prelude::v1::test]
fn auth_style_variants_and_compatible_adapter_accept_all_header_modes() -> anyhow::Result<()> {
    let styles = [
        AuthStyle::Bearer,
        AuthStyle::XApiKey,
        AuthStyle::Custom(String::from("X-PRX-Gateway-Token")),
    ];

    ensure!(matches!(styles.first(), Some(AuthStyle::Bearer)));
    ensure!(matches!(styles.get(1), Some(AuthStyle::XApiKey)));
    let Some(AuthStyle::Custom(header_name)) = styles.get(2) else {
        anyhow::bail!("expected third style entry to be AuthStyle::Custom");
    };
    ensure!(header_name == "X-PRX-Gateway-Token", "custom header label must match");

    for (idx, style) in styles.into_iter().enumerate() {
        let label = format!("prx-compat-{idx}");
        let _with_cred = OpenAiCompatibleProvider::new(
            &label,
            "https://llm.example.invalid/v1",
            Some("synthetic-cred"),
            style.clone(),
        );
        let _keyless = OpenAiCompatibleProvider::new(&label, "http://127.0.0.1:11434/v1/", None, style);
    }
    Ok(())
}

#[core::prelude::v1::test]
fn multi_turn_transcript_slice_preserves_interleaved_tool_order() -> anyhow::Result<()> {
    let transcript = [
        ChatMessage::system("operate deterministically"),
        ChatMessage::user("check workspace"),
        ChatMessage::assistant(""),
        ChatMessage::tool(r#"{"tool_call_id":"c1","content":"ok"}"#),
        ChatMessage::assistant("workspace verified"),
    ];

    let roles: Vec<&str> = transcript.iter().map(|m| m.role.as_str()).collect();
    ensure!(
        roles == ["system", "user", "assistant", "tool", "assistant"],
        "transcript sequence must retain exact turn ordering"
    );

    let fourth = transcript
        .get(3)
        .ok_or_else(|| anyhow::anyhow!("missing tool entry at index 3"))?;
    let payload: serde_json::Value = serde_json::from_str(&fourth.content)?;
    ensure!(
        payload.get("tool_call_id").and_then(serde_json::Value::as_str) == Some("c1"),
        "tool turn inside transcript must keep call correlation"
    );
    Ok(())
}
