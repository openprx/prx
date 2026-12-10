//! Container-isolated [`RuntimeAdapter`] backed by the `docker` CLI (`runtime.kind = "docker"`).

use super::traits::RuntimeAdapter;
use crate::config::DockerRuntimeConfig;
use anyhow::{Context, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const BYTES_PER_MIB: u64 = 1024 * 1024;
const CONTAINER_WORKSPACE_STORAGE: &str = "/workspace/.openprx";
const CONTAINER_EPHEMERAL_STORAGE: &str = "/tmp/.openprx";

mod adapter {
    use crate::config::DockerRuntimeConfig;

    /// Ephemeral Docker container runtime adapter for isolated shell commands.
    #[derive(Clone, Debug)]
    pub struct ContainerRuntime {
        pub(super) settings: DockerRuntimeConfig,
    }
}

pub use self::adapter::ContainerRuntime as DockerRuntime;

impl adapter::ContainerRuntime {
    /// Wrap a [`DockerRuntimeConfig`] in a container runtime adapter.
    #[must_use]
    pub const fn new(settings: DockerRuntimeConfig) -> Self {
        Self { settings }
    }

    /// Validate and resolve `workspace_dir` before bind-mounting it into a container.
    ///
    /// Refuses relative paths, refuses mounting `/`, and enforces
    /// `runtime.docker.allowed_workspace_roots` when non-empty.
    pub(crate) fn workspace_mount_path(&'_ self, workspace_dir: &'_ Path) -> Result<PathBuf> {
        let canonical = std::fs::canonicalize(workspace_dir).unwrap_or_else(|_| PathBuf::from(workspace_dir));

        anyhow::ensure!(
            canonical.is_absolute(),
            "Docker runtime requires an absolute workspace directory (got {})",
            canonical.display()
        );
        anyhow::ensure!(
            canonical != Path::new("/"),
            "Docker runtime refuses to bind-mount the filesystem root (/)"
        );

        let roots = &self.settings.allowed_workspace_roots;
        if roots.is_empty() {
            return Ok(canonical);
        }

        let within_allowed_root = roots.iter().any(|entry| {
            let candidate = Path::new(entry).canonicalize().unwrap_or_else(|_| PathBuf::from(entry));
            canonical.starts_with(&candidate)
        });
        anyhow::ensure!(
            within_allowed_root,
            "Workspace directory {} lies outside runtime.docker.allowed_workspace_roots",
            canonical.display()
        );

        return Ok(canonical);
    }

    fn build_command(
        &'_ self,
        shell_cmd: &'_ str,
        workspace_dir: &'_ Path,
        env_bindings: &'_ [(OsString, OsString)],
    ) -> Result<tokio::process::Command> {
        let mut container_cmd = tokio::process::Command::new("docker");
        container_cmd.args(["run", "--rm", "--init", "--interactive"]);
        let run_label = format!("org.openprx.shell={}", uuid::Uuid::new_v4());
        container_cmd.args(["--label", &run_label]);

        let net_mode = self.settings.network.trim();
        if !net_mode.is_empty() {
            container_cmd.args(["--network", net_mode]);
        }

        if let Some(limit_mib) = self.settings.memory_limit_mb.filter(|mib| *mib > 0) {
            let mem_arg = format!("{limit_mib}m");
            container_cmd.args(["--memory", &mem_arg]);
        }

        if let Some(cpus) = self.settings.cpu_limit.filter(|quota| *quota > 0.0) {
            let cpu_arg = cpus.to_string();
            container_cmd.args(["--cpus", &cpu_arg]);
        }

        if self.settings.read_only_rootfs {
            container_cmd.arg("--read-only");
        }

        if self.settings.mount_workspace {
            let verified_host_dir = self.workspace_mount_path(workspace_dir).with_context(|| {
                format!(
                    "invalid Docker workspace bind-mount source: {}",
                    workspace_dir.display()
                )
            })?;
            let volume_spec = format!("{}:/workspace:rw", verified_host_dir.display());
            container_cmd.args(["--volume", &volume_spec, "--workdir", "/workspace"]);
        }

        for (var_key, var_val) in env_bindings {
            let valid_key = var_key.to_str().filter(|raw| {
                !raw.is_empty()
                    && raw
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            });
            let Some(key_str) = valid_key else {
                anyhow::bail!("Docker shell environment variable name must be non-empty uppercase ASCII");
            };
            // Pass only `--env KEY` on argv and attach the value to the `docker`
            // client's process environment so secrets never leak via `ps` argv.
            container_cmd.args(["--env", key_str]).env(var_key, var_val);
        }

        container_cmd.args([self.settings.image.trim(), "sh", "-c", shell_cmd]);
        container_cmd.kill_on_drop(true);
        Ok(container_cmd)
    }
}

impl RuntimeAdapter for adapter::ContainerRuntime {
    fn name(&'_ self) -> &'_ str {
        const ADAPTER_NAME: &str = "docker";
        ADAPTER_NAME
    }

    fn has_shell_access(&'_ self) -> bool {
        true
    }

    fn has_filesystem_access(&'_ self) -> bool {
        self.settings.mount_workspace
    }

    fn storage_path(&'_ self) -> PathBuf {
        let raw = if self.settings.mount_workspace {
            CONTAINER_WORKSPACE_STORAGE
        } else {
            CONTAINER_EPHEMERAL_STORAGE
        };
        PathBuf::from(raw)
    }

    fn supports_long_running(&'_ self) -> bool {
        false
    }

    fn memory_budget(&'_ self) -> u64 {
        self.settings
            .memory_limit_mb
            .map_or(0_u64, |mib| mib.saturating_mul(BYTES_PER_MIB))
    }

    fn build_shell_command(
        &'_ self,
        shell_cmd: &'_ str,
        workspace_dir: &'_ Path,
    ) -> anyhow::Result<tokio::process::Command> {
        self.build_command(shell_cmd, workspace_dir, &[])
    }

    fn build_shell_command_with_env(
        &'_ self,
        shell_cmd: &'_ str,
        workspace_dir: &'_ Path,
        env_bindings: &'_ [(OsString, OsString)],
    ) -> anyhow::Result<tokio::process::Command> {
        self.build_command(shell_cmd, workspace_dir, env_bindings)
    }
}

#[cfg(test)] // container-runtime-tests
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn container_runtime_reports_capabilities_and_scaled_memory_budget() {
        let default_rt = DockerRuntime::new(DockerRuntimeConfig::default());
        assert_eq!(default_rt.name(), "docker", "test: adapter identifier");
        assert!(default_rt.has_shell_access(), "test: shell enabled");
        assert!(!default_rt.supports_long_running(), "test: ephemeral per command");
        let mut no_mem_cfg = DockerRuntimeConfig::default();
        no_mem_cfg.memory_limit_mb = Option::None;
        let no_mem_rt = DockerRuntime::new(no_mem_cfg);
        assert_eq!(no_mem_rt.memory_budget(), 0_u64, "test: no limit when None");

        let mut capped_cfg = DockerRuntimeConfig::default();
        capped_cfg.memory_limit_mb = Some(256);
        capped_cfg.mount_workspace = false;
        let capped_rt = DockerRuntime::new(capped_cfg);
        assert_eq!(
            capped_rt.memory_budget(),
            256 * BYTES_PER_MIB,
            "test: MiB converted to bytes"
        );
        let no_fs = !capped_rt.has_filesystem_access();
        assert!(no_fs, "test: filesystem disabled when mount_workspace is false");
        assert_eq!(
            capped_rt.storage_path(),
            PathBuf::from(CONTAINER_EPHEMERAL_STORAGE),
            "test: unmounted storage path"
        );
    }

    #[core::prelude::v1::test]
    fn container_command_serializes_isolation_limits_and_omits_unset_memory() {
        let workdir = tempfile::tempdir().expect("test: create workspace tempdir");
        let mut full_cfg = DockerRuntimeConfig::default();
        full_cfg.image = String::from("alpine:3.20");
        full_cfg.network = String::from("none");
        full_cfg.memory_limit_mb = Some(128);
        full_cfg.cpu_limit = Some(1.5);
        full_cfg.read_only_rootfs = true;
        full_cfg.mount_workspace = true;
        full_cfg.allowed_workspace_roots.clear();
        let full_rt = DockerRuntime::new(full_cfg);
        let built = full_rt
            .build_shell_command("printf container", workdir.path())
            .expect("test: construct docker run command");
        let argv: Vec<String> = built
            .as_std()
            .get_args()
            .map(|item| item.to_string_lossy().into_owned())
            .collect();

        assert_eq!(built.as_std().get_program(), "docker", "test: invokes docker CLI");
        for expected_pair in [
            ["--network", "none"],
            ["--memory", "128m"],
            ["--cpus", "1.5"],
            ["--workdir", "/workspace"],
        ] {
            let pair_present = argv
                .windows(2)
                .any(|pair| pair[0] == expected_pair[0] && pair[1] == expected_pair[1]);
            assert!(pair_present, "test: expected flag pair {expected_pair:?}");
        }
        let ro_present = argv.iter().any(|arg| arg == "--read-only");
        assert!(ro_present, "test: --read-only present when read_only_rootfs=true");
        let expected_tail = [
            String::from("alpine:3.20"),
            String::from("sh"),
            String::from("-c"),
            String::from("printf container"),
        ];
        let tail_matches = argv.ends_with(&expected_tail);
        assert!(tail_matches, "test: trailing image and shell invocation");

        let mut unbounded_cfg = DockerRuntimeConfig::default();
        unbounded_cfg.memory_limit_mb = None;
        let unbounded_rt = DockerRuntime::new(unbounded_cfg);
        let unbounded_cmd = unbounded_rt
            .build_shell_command("true", workdir.path())
            .expect("test: construct unbounded command");
        let has_mem_flag = unbounded_cmd.as_std().get_args().any(|a| a == "--memory");
        assert!(!has_mem_flag, "test: --memory omitted when memory_limit_mb is None");
    }

    #[core::prelude::v1::test]
    fn container_workspace_allowlist_and_root_mount_guards_reject_unsafe_paths() {
        let allowed_dir = tempfile::tempdir().expect("test: allowed tempdir");
        let blocked_dir = tempfile::tempdir().expect("test: blocked tempdir");
        let mut guarded_cfg = DockerRuntimeConfig::default();
        guarded_cfg.mount_workspace = true;
        guarded_cfg.allowed_workspace_roots = vec![allowed_dir.path().to_string_lossy().into_owned()];
        let guarded_rt = DockerRuntime::new(guarded_cfg);
        let allowed_ok = guarded_rt.build_shell_command("true", allowed_dir.path()).is_ok();
        assert!(allowed_ok, "test: path inside allowed_workspace_roots succeeds");
        let blocked_err = guarded_rt.build_shell_command("true", blocked_dir.path()).is_err();
        assert!(blocked_err, "test: path outside allowed_workspace_roots is rejected");

        #[cfg(target_family = "unix")]
        {
            let mut root_cfg = DockerRuntimeConfig::default();
            root_cfg.mount_workspace = true;
            let root_rt = DockerRuntime::new(root_cfg);
            let root_err = root_rt
                .build_shell_command("true", Path::new("/"))
                .expect_err("test: mounting / must fail");
            let rendered = format!("{root_err:#}");
            let mentions_root = rendered.contains("root");
            assert!(mentions_root, "test: root mount rejection diagnostic: {rendered}");
        }
    }

    #[core::prelude::v1::test]
    fn container_env_forwarding_keeps_secret_values_out_of_docker_argv() {
        let workdir = tempfile::tempdir().expect("test: create workspace tempdir");
        let adapter = DockerRuntime::new(DockerRuntimeConfig::default());
        let git_env = [
            (OsString::from("GIT_CONFIG_COUNT"), OsString::from("1")),
            (OsString::from("GIT_CONFIG_KEY_0"), OsString::from("core.hooksPath")),
            (OsString::from("GIT_CONFIG_VALUE_0"), OsString::from("/dev/null")),
            (OsString::from("GIT_NO_LAZY_FETCH"), OsString::from("1")),
        ];
        let built = adapter
            .build_shell_command_with_env("git status", workdir.path(), &git_env)
            .expect("test: build docker command with git env");
        let argv: Vec<_> = built.as_std().get_args().collect();

        for (var_name, var_value) in &git_env {
            let passed_key_flag = argv
                .windows(2)
                .any(|pair| pair[0] == std::ffi::OsStr::new("--env") && pair[1] == var_name.as_os_str());
            assert!(passed_key_flag, "test: missing --env for {var_name:?}");

            if var_value != "1" {
                assert!(
                    !argv.contains(&var_value.as_os_str()),
                    "test: value for {var_name:?} leaked into docker argv"
                );
            }
            let in_client_env = built
                .as_std()
                .get_envs()
                .any(|(k, v)| k == var_name.as_os_str() && v == Some(var_value.as_os_str()));
            assert!(in_client_env, "test: client process env carries {var_name:?}");
        }
    }
}
