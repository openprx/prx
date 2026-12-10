//! IRC over TLS channel adapter with SASL PLAIN authentication and generation-safe reconnects.

mod client;
mod protocol;

pub use self::client::{IrcChannel, IrcChannelConfig};
