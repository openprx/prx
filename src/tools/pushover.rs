//! Pushover device notification tool backed by workspace `.env` credentials.

mod credentials;
mod tool;

pub use self::tool::PushoverTool;
