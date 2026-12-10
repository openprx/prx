//! Credential transport classification for Anthropic endpoints.

mod scheme;

pub use self::scheme::{AnthropicAuthKind, detect_auth_kind};
