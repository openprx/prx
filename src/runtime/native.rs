//! Direct host-OS [`RuntimeAdapter`] implementation (`runtime.kind = "native"`).

use super::traits::RuntimeAdapter;
use std::path::{Path, PathBuf};

mod adapter {
    /// Host runtime adapter with direct shell, filesystem, and resident-daemon capabilities.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct HostRuntime;
}

pub use self::adapter::HostRuntime as NativeRuntime;

impl adapter::HostRuntime {
    /// Construct a stateless host runtime adapter.
    #[must_use]
    pub const fn new() -> Self {
        Self {}
    }
}

impl RuntimeAdapter for adapter::HostRuntime {
    fn name(&'_ self) -> &'_ str {
        const ADAPTER_NAME: &str = "native";
        ADAPTER_NAME
    }

    fn has_shell_access(&'_ self) -> bool {
        true
    }

    fn has_filesystem_access(&'_ self) -> bool {
        true
    }

    fn storage_path(&'_ self) -> PathBuf {
        crate::config::default_openprx_dir().unwrap_or_else(|| PathBuf::from(".openprx"))
    }

    fn supports_long_running(&'_ self) -> bool {
        true
    }

    fn build_shell_command(
        &'_ self,
        shell_cmd: &'_ str,
        working_dir: &'_ Path,
    ) -> anyhow::Result<tokio::process::Command> {
        // Resolve symlinks when `working_dir` exists on disk so child processes
        // launch inside the canonical target directory.
        let resolved_dir = working_dir.canonicalize().unwrap_or_else(|_| working_dir.to_path_buf());
        let mut shell_proc = tokio::process::Command::new("sh");
        shell_proc
            .arg("-c")
            .arg(shell_cmd)
            .current_dir(resolved_dir)
            .kill_on_drop(true);
        Ok(shell_proc)
    }
}

#[cfg(test)] // native-runtime-tests
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn host_runtime_advertises_full_capabilities_and_openprx_storage() {
        let host = NativeRuntime::new();
        assert_eq!(host.name(), "native", "test: runtime identifier");
        assert!(host.has_shell_access(), "test: shell enabled");
        assert!(host.has_filesystem_access(), "test: filesystem enabled");
        assert!(host.supports_long_running(), "test: daemon enabled");
        assert_eq!(host.memory_budget(), 0_u64, "test: unbounded host memory");

        let state_dir = host.storage_path();
        assert!(
            state_dir.to_string_lossy().contains("openprx"),
            "test: storage path references openprx directory: {}",
            state_dir.display()
        );
    }

    #[core::prelude::v1::test]
    fn host_runtime_shell_command_invokes_sh_c_in_resolved_directory() {
        let temp = tempfile::tempdir().expect("test: create temp dir");
        let host = NativeRuntime::new();
        let built = host
            .build_shell_command("printf ok", temp.path())
            .expect("test: build sh command");

        let std_view = built.as_std();
        assert_eq!(std_view.get_program(), "sh", "test: uses POSIX sh");
        let collected_args: Vec<_> = std_view.get_args().collect();
        assert_eq!(
            collected_args.as_slice(),
            [std::ffi::OsStr::new("-c"), std::ffi::OsStr::new("printf ok")],
            "test: passes -c and command string"
        );
        let expected_cwd = temp.path().canonicalize().unwrap_or_else(|_| temp.path().to_path_buf());
        assert_eq!(
            std_view.get_current_dir(),
            Some(expected_cwd.as_path()),
            "test: canonicalizes existing working directory"
        );
    }

    #[core::prelude::v1::test]
    fn host_runtime_falls_back_to_original_path_when_directory_is_absent() {
        let temp = tempfile::tempdir().expect("test: create temp dir");
        let missing = temp.path().join("uncreated-subdir");
        let built = NativeRuntime::new()
            .build_shell_command("true", &missing)
            .expect("test: non-existent directory still constructs Command");
        assert_eq!(
            built.as_std().get_current_dir(),
            Some(missing.as_path()),
            "test: falls back to uncanonicalized path"
        );
    }
}
