//! Linq Partner v3 messaging and webhook channel adapter.

mod client;
mod webhook;

pub use self::client::LinqChannel;
pub use self::webhook::verify_linq_signature;
