//! Static integration catalog, capability status projection, and CLI inspection entrypoints.

#![allow(clippy::print_stdout, clippy::print_stderr)]

mod catalog;
mod cli;
pub mod registry;
mod types;

pub use self::cli::handle_command;
pub use self::types::{IntegrationCategory, IntegrationEntry, IntegrationStatus};
