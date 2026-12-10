//! OpenAI Codex OAuth provider over the `/v1/responses` SSE protocol.

mod client;
mod input;
mod stream;
mod wire;

pub use self::client::OpenAiCodexProvider;

use self::wire::{DEFAULT_CODEX_INSTRUCTIONS, first_nonempty, sanitize_codex_tool_name};

#[cfg(test)] // unit test re-exports
use {
    self::client::default_openprx_dir,
    self::input::build_responses_input,
    self::stream::{
        STREAM_DECODER_LABEL, contains_done_event, contains_terminal_response_event, decode_responses_payload,
        parse_sse_text, process_responses_stream_block, process_responses_stream_event,
    },
    self::wire::{
        ResponsesContent, ResponsesOutputItem, ResponsesResponse, extract_responses_text, extract_tool_calls,
        request_options, resolve_instructions, sanitize_codex_tools,
    },
    crate::auth::AuthService,
    crate::providers::ProviderRuntimeOptions,
    crate::providers::traits::{
        ChatMessage, ChatRequest as ProviderChatRequest, Provider, StreamChunk, StreamError, StreamOptions,
        StreamResult,
    },
    crate::providers::utf8_stream::SseTextDecoder,
    futures_util::StreamExt,
    serde_json::Value,
    std::collections::HashMap,
};

#[allow(clippy::indexing_slicing)]
#[cfg(test)] // unit test suite
mod tests;
