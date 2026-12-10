//! Electronic mail channel adapter backed by IMAP IDLE and SMTP.

mod client;
mod config;
mod mime;

pub use self::client::EmailChannel;
pub use self::config::EmailConfig;
