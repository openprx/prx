//! Conversation-history wire projection for prompt-guided XML and native JSON tool calls.

use crate::providers::{ChatMessage, ConversationMessage, ToolResultMessage};

#[cfg(test)] // test-only-tool-contracts
mod test_contracts {
    /// Decoded tool invocation consumed by the test-only `Agent::execute_tool_call` harness.
    #[derive(Clone, Debug)]
    pub struct DecodedToolInvocation {
        pub name: std::string::String,
        pub arguments: serde_json::Value,
        pub tool_call_id: core::option::Option<std::string::String>,
    }

    /// Execution record produced by the test-only `Agent::execute_tool_call` harness.
    #[derive(Clone, Debug)]
    pub struct ToolInvocationOutcome {
        pub name: std::string::String,
        pub output: std::string::String,
        pub success: core::primitive::bool,
        pub tool_call_id: core::option::Option<std::string::String>,
    }
}

#[cfg(test)] // test-only-tool-reexports
pub use self::test_contracts::{DecodedToolInvocation as ParsedToolCall, ToolInvocationOutcome as ToolExecutionResult};

/// Bidirectional projection between typed [`ConversationMessage`] history and provider wire turns.
pub trait ToolDispatcher: Sync + Send {
    /// Lower structured conversation entries into provider [`ChatMessage`] wire payloads.
    fn to_provider_messages(&'_ self, transcript: &'_ [ConversationMessage]) -> Vec<ChatMessage>;

    /// Reconstruct structured history from wire turns without altering wire round-trip fidelity.
    fn restore_history(&'_ self, wire_turns: Vec<ChatMessage>) -> Vec<ConversationMessage> {
        wire_turns.into_iter().map(ConversationMessage::Chat).collect()
    }
}

mod adapters {
    /// Prompt-guided XML tool-result projection (`<tool_result>` blocks inside user turns).
    #[derive(Clone, Copy, Debug, Default)]
    pub struct PromptXmlDispatcher;

    /// Native structured JSON tool-call and tool-role message projection.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct StructuredNativeDispatcher;
}

pub use self::adapters::{
    PromptXmlDispatcher as XmlToolDispatcher, StructuredNativeDispatcher as NativeToolDispatcher,
};

impl ToolDispatcher for adapters::PromptXmlDispatcher {
    fn to_provider_messages(&'_ self, transcript: &'_ [ConversationMessage]) -> Vec<ChatMessage> {
        let mut wire_messages = Vec::with_capacity(transcript.len());
        for item in transcript {
            match item {
                ConversationMessage::Chat(turn) => wire_messages.push(turn.clone()),
                ConversationMessage::AssistantToolCalls { text: maybe_prose, .. } => {
                    let body = maybe_prose.as_deref().unwrap_or_default();
                    wire_messages.push(ChatMessage::assistant(body));
                }
                ConversationMessage::ToolResults(batch) => {
                    let mut rendered_block = String::new();
                    for outcome in batch {
                        let call_id = outcome.tool_call_id.as_str();
                        let call_body = outcome.content.as_str();
                        rendered_block.push_str(&format!(
                            "<tool_result id=\"{call_id}\">\n{call_body}\n</tool_result>\n"
                        ));
                    }
                    let header = crate::agent::turn_contracts::TOOL_RESULTS_PREFIX;
                    wire_messages.push(ChatMessage::user(format!("{header}\n{rendered_block}")));
                }
            }
        }
        wire_messages
    }
}

impl ToolDispatcher for adapters::StructuredNativeDispatcher {
    fn to_provider_messages(&'_ self, transcript: &'_ [ConversationMessage]) -> Vec<ChatMessage> {
        let mut wire_messages = Vec::with_capacity(transcript.len());
        for item in transcript {
            match item {
                ConversationMessage::Chat(turn) => wire_messages.push(turn.clone()),
                ConversationMessage::AssistantToolCalls {
                    text: maybe_prose,
                    tool_calls: invocations,
                } => {
                    let envelope = serde_json::json!({
                        "content": maybe_prose,
                        "tool_calls": invocations,
                    });
                    wire_messages.push(ChatMessage::assistant(envelope.to_string()));
                }
                ConversationMessage::ToolResults(batch) => {
                    for outcome in batch {
                        let result_doc = serde_json::json!({
                            "tool_call_id": outcome.tool_call_id,
                            "content": outcome.content,
                        });
                        wire_messages.push(ChatMessage::tool(result_doc.to_string()));
                    }
                }
            }
        }
        wire_messages
    }

    fn restore_history(&'_ self, wire_turns: Vec<ChatMessage>) -> Vec<ConversationMessage> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct AssistantHistory {
            content: Option<String>,
            tool_calls: Vec<crate::providers::ToolCall>,
        }

        wire_turns
            .into_iter()
            .map(|message| {
                let candidate = match message.role.as_str() {
                    "assistant" if message.content.starts_with('{') => {
                        serde_json::from_str::<AssistantHistory>(&message.content)
                            .ok()
                            .filter(|parsed| !parsed.tool_calls.is_empty())
                            .map(|parsed| ConversationMessage::AssistantToolCalls {
                                text: parsed.content,
                                tool_calls: parsed.tool_calls,
                            })
                    }
                    "tool" if message.content.starts_with('{') => {
                        serde_json::from_str::<ToolResultMessage>(&message.content)
                            .ok()
                            .map(|result| ConversationMessage::ToolResults(vec![result]))
                    }
                    _ => Option::None,
                };
                if let Some(projected) = candidate {
                    // Reasoning, unknown extension fields, and non-canonical whitespace
                    // must survive verbatim whenever re-serialization would alter bytes.
                    let round_trip = self.to_provider_messages(std::slice::from_ref(&projected));
                    if round_trip.len() == 1
                        && round_trip
                            .first()
                            .is_some_and(|wire| wire.role == message.role && wire.content == message.content)
                    {
                        return projected;
                    }
                }
                ConversationMessage::Chat(message)
            })
            .collect()
    }
}

#[cfg(test)] // dispatcher-tests
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn native_history_restores_tool_types_with_exact_wire_round_trip() {
        let adapter = NativeToolDispatcher;
        let wire_input = vec![
            ChatMessage::user("original input"),
            ChatMessage::assistant(
                serde_json::json!({"content": null, "tool_calls": [
                    {"id": "prx_call", "name": "echo", "arguments": "{}"}
                ]})
                .to_string(),
            ),
            ChatMessage::tool(serde_json::json!({"tool_call_id": "prx_call", "content": "result"}).to_string()),
            ChatMessage::assistant("final reply"),
        ];
        let history = adapter.restore_history(wire_input.clone());
        assert!(
            matches!(&history[1], ConversationMessage::AssistantToolCalls { tool_calls, .. } if tool_calls.len() == 1),
            "test: assistant tool-call envelope restored"
        );
        assert!(
            matches!(&history[2], ConversationMessage::ToolResults(results) if results.len() == 1 && results[0].tool_call_id == "prx_call"),
            "test: tool result restored"
        );
        let reencoded = adapter.to_provider_messages(&history);
        assert_eq!(
            serde_json::to_value(reencoded).expect("test: serialize reencoded"),
            serde_json::to_value(wire_input).expect("test: serialize wire_input"),
            "test: lossless wire round-trip"
        );
    }

    #[core::prelude::v1::test]
    fn native_history_preserves_partially_completed_tool_batches() {
        let adapter = NativeToolDispatcher;
        let wire_input = vec![
            ChatMessage::assistant(
                serde_json::json!({"content": "two calls", "tool_calls": [
                    {"id": "prx_first", "name": "echo", "arguments": "{}"},
                    {"id": "prx_second", "name": "echo", "arguments": "{}"}
                ]})
                .to_string(),
            ),
            ChatMessage::tool(serde_json::json!({"tool_call_id": "prx_first", "content": "completed"}).to_string()),
        ];
        let history = adapter.restore_history(wire_input.clone());
        assert_eq!(history.len(), 2, "test: two restored entries");
        assert!(
            matches!(&history[0], ConversationMessage::AssistantToolCalls { tool_calls, .. }
                if tool_calls.len() == 2 && tool_calls[1].id == "prx_second"),
            "test: two tool calls preserved"
        );
        assert!(
            matches!(&history[1], ConversationMessage::ToolResults(results)
                if results.len() == 1 && results[0].tool_call_id == "prx_first"),
            "test: completed tool result preserved"
        );
        assert_eq!(
            serde_json::to_value(adapter.to_provider_messages(&history)).expect("test: serialize restored"),
            serde_json::to_value(wire_input).expect("test: serialize original"),
            "test: partial batch wire round-trip"
        );
    }

    #[core::prelude::v1::test]
    fn native_history_keeps_reasoning_extensions_and_malformed_payloads_verbatim() {
        let adapter = NativeToolDispatcher;
        let wire_input = vec![
            ChatMessage::assistant(
                serde_json::json!({"content": null, "reasoning_content": "reasoning",
                "tool_calls": [{"id": "prx_call", "name": "echo", "arguments": "{}"}]})
                .to_string(),
            ),
            ChatMessage::tool(
                serde_json::json!({"tool_call_id": "prx_call", "content": "result", "extension": true}).to_string(),
            ),
            ChatMessage::assistant("{malformed"),
            ChatMessage::tool(" {\"tool_call_id\":\"prx_call\",\"content\":\"result\"} "),
            ChatMessage::user("{\"content\":null,\"tool_calls\":[]}"),
        ];
        let history = adapter.restore_history(wire_input.clone());
        let all_raw_chat = history
            .iter()
            .all(|entry| matches!(entry, ConversationMessage::Chat(_)));
        assert!(all_raw_chat, "test: non-canonical shapes remain raw Chat entries");
        assert_eq!(
            serde_json::to_value(adapter.to_provider_messages(&history)).expect("test: serialize restored"),
            serde_json::to_value(wire_input).expect("test: serialize original"),
            "test: verbatim retention round-trip"
        );
    }

    #[core::prelude::v1::test]
    fn xml_history_does_not_reinterpret_native_json() {
        let wire_input = vec![ChatMessage::assistant(
            serde_json::json!({"content": null, "tool_calls": [
                {"id": "prx_call", "name": "echo", "arguments": "{}"}
            ]})
            .to_string(),
        )];
        let history = XmlToolDispatcher.restore_history(wire_input.clone());
        assert!(
            matches!(&history[0], ConversationMessage::Chat(_)),
            "test: XML dispatcher leaves JSON assistant turns untouched"
        );
        assert_eq!(
            serde_json::to_value(XmlToolDispatcher.to_provider_messages(&history)).expect("test: serialize xml"),
            serde_json::to_value(wire_input).expect("test: serialize original"),
            "test: XML wire round-trip"
        );
    }
}
