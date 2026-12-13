//! `xin` — the autonomous task heartbeat engine.
//!
//! An event-driven engine that manages system-level autonomous tasks (health
//! checks, stale cleanup, memory hygiene), user-defined tasks and goals whose
//! steps form a dependency graph.
//! Tasks follow a lifecycle (pending → running → completed/failed/stale) and are
//! persisted in SQLite for crash recovery.

pub(crate) mod builtin;
mod cli;
pub mod config;
pub mod plan_bridge;
mod run_envelope;
pub(crate) mod runner;
pub(crate) mod store;
pub(crate) mod types;
pub(crate) mod wake;

pub use cli::handle_command;
pub use config::XinConfig;
