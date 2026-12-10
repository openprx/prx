//! Platform capability and shell-command construction contract for execution runtimes.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Execution-environment abstraction shared across Tokio tasks. Concrete
/// implementations advertise host or container capabilities and construct
/// subprocess commands tailored to their boundary.
pub trait RuntimeAdapter: Sync + Send {
    /// Stable identifier for diagnostics and telemetry (`"native"`, `"docker"`).
    fn name(&'_ self) -> &'_ str;

    /// Whether subprocess shell commands can be launched in this environment.
    fn has_shell_access(&'_ self) -> bool;

    /// Whether workspace and persistent filesystems are accessible for read/write I/O.
    fn has_filesystem_access(&'_ self) -> bool;

    /// Root directory where runtime state and artifacts are persisted.
    fn storage_path(&'_ self) -> PathBuf;

    /// Whether background daemons, schedulers, and gateway listeners can stay resident.
    fn supports_long_running(&'_ self) -> bool;

    /// Optional memory cap in bytes (`0` denotes an unbounded host budget).
    fn memory_budget(&'_ self) -> u64 {
        0_u64
    }

    /// Construct a [`tokio::process::Command`] executing `shell_cmd` rooted at `working_dir`,
    /// returning an error when shell execution is unavailable or `working_dir` violates confinement.
    fn build_shell_command(
        &'_ self,
        shell_cmd: &'_ str,
        working_dir: &'_ Path,
    ) -> anyhow::Result<tokio::process::Command>;

    /// Construct a shell subprocess carrying explicit `env_vars` into the target shell,
    /// propagating command-construction or environment-key validation errors.
    fn build_shell_command_with_env(
        &'_ self,
        shell_cmd: &'_ str,
        working_dir: &'_ Path,
        env_vars: &'_ [(OsString, OsString)],
    ) -> anyhow::Result<tokio::process::Command> {
        let mut child_cmd = self.build_shell_command(shell_cmd, working_dir)?;
        child_cmd.envs(env_vars.iter().cloned());
        Ok(child_cmd)
    }
}

#[cfg(test)] // runtime-trait-tests
mod tests {
    use super::*;
    use std::time::Duration;

    struct StubAdapter {
        root: PathBuf,
    }

    impl RuntimeAdapter for StubAdapter {
        fn name(&'_ self) -> &'_ str {
            "stub-adapter"
        }

        fn has_shell_access(&'_ self) -> bool {
            true
        }

        fn has_filesystem_access(&'_ self) -> bool {
            true
        }

        fn storage_path(&'_ self) -> PathBuf {
            self.root.clone()
        }

        fn supports_long_running(&'_ self) -> bool {
            true
        }

        fn build_shell_command(
            &'_ self,
            shell_cmd: &'_ str,
            working_dir: &'_ Path,
        ) -> anyhow::Result<tokio::process::Command> {
            let mut proc_builder = tokio::process::Command::new("echo");
            proc_builder.arg(shell_cmd).current_dir(working_dir).kill_on_drop(true);
            Ok(proc_builder)
        }
    }

    #[core::prelude::v1::test]
    fn default_trait_methods_expose_unbounded_memory_and_env_forwarding() {
        let temp = tempfile::tempdir().expect("test: create temp dir");
        let stub = StubAdapter {
            root: temp.path().join("state"),
        };
        assert_eq!(stub.name(), "stub-adapter", "test: adapter identifier");
        assert_eq!(stub.memory_budget(), 0_u64, "test: default budget is zero");
        assert!(stub.has_shell_access(), "test: shell flag");
        assert!(stub.has_filesystem_access(), "test: filesystem flag");
        assert!(stub.supports_long_running(), "test: resident flag");
        assert_eq!(stub.storage_path(), temp.path().join("state"), "test: storage path");

        let env_bindings = [(OsString::from("PRX_PROBE"), OsString::from("enabled"))];
        let configured = stub
            .build_shell_command_with_env("probe-arg", temp.path(), &env_bindings)
            .expect("test: build command with env");
        let found_env = configured
            .as_std()
            .get_envs()
            .any(|(k, v)| k == "PRX_PROBE" && v == Some(std::ffi::OsStr::new("enabled")));
        assert!(found_env, "test: default build_shell_command_with_env forwards env");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stub_shell_command_runs_to_completion_within_deadline() {
        let temp = tempfile::tempdir().expect("test: create temp dir");
        let stub = StubAdapter {
            root: temp.path().to_path_buf(),
        };
        let mut child_cmd = stub
            .build_shell_command("adapter-ping", temp.path())
            .expect("test: construct command");
        let out = tokio::time::timeout(Duration::from_secs(5), child_cmd.output())
            .await
            .expect("test: subprocess deadline")
            .expect("test: subprocess output");
        assert!(out.status.success(), "test: echo exits zero");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("adapter-ping"), "test: stdout echoed payload: {text}");
    }
}
