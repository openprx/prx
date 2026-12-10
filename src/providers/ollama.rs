//! Ollama local and remote `/api/chat` inference provider.

mod client;
mod wire;

#[cfg(all(test, not(doctest)))]
mod tests;

pub use self::client::OllamaProvider;
