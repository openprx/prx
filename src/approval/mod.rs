//! Supervised-mode interactive confirmation types, session cache, and audit records.

#![allow(clippy::print_stdout, clippy::print_stderr)]

mod manager;
mod prompt;
mod types;

pub use self::manager::ApprovalManager;
pub use self::types::{ApprovalLogEntry, ApprovalRequest, ApprovalResponse, ApprovalRisk};
