//! OpenRouter multi-model Chat Completions adapter with cache marks and app-identity headers.

mod client;
mod wire;

pub use self::client::OpenRouterProvider;

#[cfg(test)] // unit test re-exports
use {crate::llm::route_decision::TokenUsage, crate::providers::traits::ChatMessage};

#[cfg(test)] // unit test suite
mod tests;

#[cfg(test)] // loopback metering suite
mod metering_tests;
