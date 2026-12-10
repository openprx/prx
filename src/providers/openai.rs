//! Native OpenAI Chat Completions adapter with prompt-cache keys, attempt accounting, and SSE streaming.

mod client;
mod stream;
mod wire;

pub use self::client::OpenAiProvider;

#[cfg(test)] // unit test re-exports
use {
    self::stream::{
        MAX_STREAMED_TOOL_CALL_INDEX, STREAM_DECODER_LABEL, StreamSseFunction, StreamSseToolCall, ToolCallBuffer,
        apply_tool_call_deltas, flush_tool_call_buffer, parse_openai_sse_line,
    },
    self::wire::{ChatRequest, ChatResponse, Message, NativeChatResponse, parse_native_tool_spec},
    crate::providers::traits::{
        ChatMessage, ChatRequest as ProviderChatRequest, Provider, StreamChunk, StreamError, StreamOptions,
        StreamResult, ToolCallChunk,
    },
    crate::providers::utf8_stream::SseTextDecoder,
    crate::tools::ToolSpec,
    futures_util::StreamExt,
};

#[allow(clippy::indexing_slicing)]
#[cfg(test)] // unit test suite
mod tests;
