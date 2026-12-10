//! AWS Bedrock Converse and ConverseStream inference adapter with manual SigV4 signing.

mod client;
mod eventstream;
mod sigv4;
mod wire;

pub use self::client::BedrockProvider;

#[cfg(test)] // unit test re-exports
use {
    self::eventstream::{
        BedrockStreamState, EventStreamMessage, bedrock_event_error_message, eventstream_crc,
        handle_bedrock_stream_message, try_parse_eventstream_message,
    },
    self::sigv4::{AwsCredentials, build_authorization_header, derive_signing_key, hmac_sha256, sha256_hex},
    self::wire::{
        CachePoint, CachePointWrapper, ContentBlock, ConverseMessage, ConverseRequest, ConverseResponse,
        InferenceConfig, TextBlock, ToolUseBlock, ToolUseWrapper,
    },
    crate::providers::traits::{Provider, StreamChunk, StreamResult},
    crate::tools::ToolSpec,
};

#[allow(clippy::indexing_slicing)]
#[cfg(test)] // unit test suite
mod tests;
