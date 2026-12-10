//! Cross-platform OS service registration and lifecycle management (`launchd`, `systemd`, `OpenRC`, Windows Task Scheduler).
#![allow(clippy::print_stdout, clippy::print_stderr)]

mod common;
mod linux;
mod macos;
mod windows;

pub use self::common::{InitSystem, ServiceState, ServiceStatus, handle_command, query_status};
