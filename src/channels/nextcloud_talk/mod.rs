//! Nextcloud Talk OCS REST and bot webhook channel adapter.

mod client;
mod webhook;

pub use self::client::NextcloudTalkChannel;
pub use self::webhook::verify_nextcloud_talk_signature;
