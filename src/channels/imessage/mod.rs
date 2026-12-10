//! macOS Messages (`chat.db` SQLite reader + `osascript` bridge) channel adapter.

mod applescript;
mod sqlite;

pub use self::sqlite::IMessageChannel;
