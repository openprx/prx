//! `Signal` messaging channel adapter (`signal-cli` `JSON-RPC` + `SSE` and `REST` daemon modes).

mod client;
mod documents;
mod event_prefixes;
mod inbound;
mod storm_guard;
mod wire;

pub use client::SignalChannel;
use wire::{DataMessage, Envelope};
