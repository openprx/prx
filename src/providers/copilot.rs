//! GitHub Copilot inference adapter with disabled VS Code OAuth device login policy.

mod client;

pub use self::client::CopilotProvider;

#[cfg(test)] // unit test suite
mod tests;
