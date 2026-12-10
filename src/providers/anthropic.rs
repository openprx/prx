//! Anthropic Messages API adapter with KV-cache breakpoints, schema lowering, and SSE tool streaming.

mod client;
mod stream;
mod wire;

pub use self::client::AnthropicProvider;

#[cfg(test)] // unit test re-exports
use {
    self::stream::{
        AnthropicEvent, AnthropicSseContentBlock, AnthropicSseDelta, AnthropicStreamState, DeltaOutcome,
        STREAM_DECODER_LABEL, parse_anthropic_sse_record,
    },
    self::wire::{
        AnthropicUsage, ChatRequest, ChatResponse, Message, NativeChatRequest, NativeChatResponse, NativeContentOut,
        NativeMessage, NativeToolSpec, SystemBlock, SystemPrompt, mark_last_block,
    },
    crate::providers::cache_breakpoints::CacheControl,
    crate::providers::traits::{
        ChatMessage, ChatRequest as ProviderChatRequest, Provider, StreamChunk, StreamError, StreamOptions,
        StreamResult, ToolCallChunk, ToolCallChunkStatus,
    },
    crate::providers::utf8_stream::SseTextDecoder,
    crate::tools::ToolSpec,
    futures_util::StreamExt,
    parking_lot::Mutex,
};

#[cfg(test)] // unit test suite
mod tests;
