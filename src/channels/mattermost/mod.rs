//! Mattermost REST v4 polling and threaded reply channel adapter.

mod client;
mod mentions;

pub use self::client::MattermostChannel;
