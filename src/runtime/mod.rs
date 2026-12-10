//! Execution runtime adapters, lifecycle registries, and process supervision.

pub(crate) mod agent_admission;
pub(crate) mod auxiliary_call;
pub mod blocking;
pub mod bootstrap;
pub mod chat_sessions;
pub(crate) mod child_source;
pub(crate) mod child_turn;
pub mod control_ladder;
pub(crate) mod cost_recovery;
pub(crate) mod decision_accounting;
pub(crate) mod decision_advisory;
pub(crate) mod descendant_groups;
pub mod docker;
pub mod envelope;
pub(crate) mod evolution_model;
pub(crate) mod experiment_stage;
pub(crate) mod h2_entry;
pub mod host_bootstrap;
pub(crate) mod ingress_recovery;
pub(crate) mod lesson_delivery;
pub(crate) mod logical_clock;
pub(crate) mod mailbox_child;
pub mod native;
pub(crate) mod operator_notice;
pub(crate) mod operator_spawn;
pub(crate) mod provider_activity;
pub mod registry;
pub mod remote_tree;
mod shell_cgroup;
mod shell_container;
pub mod shell_process;
pub mod shutdown;
pub mod sqlite_pool;
pub mod tasks_cli;
pub mod traits;
pub(crate) mod turn_cleanup;
pub(crate) mod turn_context;
pub(crate) mod turn_model;
pub(crate) mod turn_publication;
pub(crate) mod turn_source;
pub(crate) mod turn_terminal;
pub mod workflow_lineage;

pub use self::{docker::DockerRuntime, native::NativeRuntime, traits::RuntimeAdapter};

use crate::config::RuntimeConfig;

/// Instantiate the configured [`RuntimeAdapter`] implementation for `runtime_cfg`.
///
/// # Errors
///
/// Fails when `runtime_cfg.kind` is blank, names an unimplemented target such
/// as `"cloudflare"`, or specifies an unrecognized adapter identifier.
pub fn create_runtime(runtime_cfg: &'_ RuntimeConfig) -> anyhow::Result<Box<dyn RuntimeAdapter>> {
    let raw_kind = runtime_cfg.kind.as_str();
    match raw_kind {
        "native" => {
            let adapter = NativeRuntime::new();
            Ok(Box::new(adapter))
        }
        "docker" => {
            let adapter = DockerRuntime::new(runtime_cfg.docker.clone());
            Ok(Box::new(adapter))
        }
        "cloudflare" => {
            anyhow::bail!("runtime.kind='cloudflare' is not implemented; select 'native' or 'docker'")
        }
        empty if empty.trim().is_empty() => {
            anyhow::bail!("runtime.kind must not be blank (valid adapters: native, docker)")
        }
        unrecognized => {
            anyhow::bail!("Unknown runtime kind '{unrecognized}' (valid adapters: native, docker)")
        }
    }
}

#[cfg(test)] // runtime-factory-tests
mod tests {
    use super::*;

    fn runtime_cfg_for(kind_label: &str) -> RuntimeConfig {
        let mut cfg = RuntimeConfig::default();
        cfg.kind = String::from(kind_label);
        cfg
    }

    #[core::prelude::v1::test]
    fn runtime_factory_constructs_native_and_docker_adapters() {
        let host_cfg = runtime_cfg_for("native");
        let host_adapter = create_runtime(&host_cfg).expect("test: native runtime should build");
        assert_eq!(host_adapter.name(), "native", "test: native adapter label");
        assert!(host_adapter.has_shell_access(), "test: native shell capability");

        let container_cfg = runtime_cfg_for("docker");
        let container_adapter = create_runtime(&container_cfg).expect("test: docker runtime should build");
        assert_eq!(container_adapter.name(), "docker", "test: docker adapter label");
        assert!(container_adapter.has_shell_access(), "test: docker shell capability");
    }

    #[core::prelude::v1::test]
    fn runtime_factory_rejects_unsupported_and_blank_kinds() {
        let cf_cfg = runtime_cfg_for("cloudflare");
        let cf_err = create_runtime(&cf_cfg).err().expect("test: cloudflare kind must fail");
        assert!(
            cf_err.to_string().contains("not implemented"),
            "test: cloudflare error reason: {cf_err}"
        );

        let bogus_cfg = runtime_cfg_for("sandbox-invalid");
        let bogus_err = create_runtime(&bogus_cfg)
            .err()
            .expect("test: invalid runtime kind must fail");
        assert!(
            bogus_err.to_string().contains("Unknown runtime kind"),
            "test: invalid kind error reason: {bogus_err}"
        );

        let blank_cfg = runtime_cfg_for("   ");
        let blank_err = create_runtime(&blank_cfg)
            .err()
            .expect("test: blank runtime kind must fail");
        assert!(
            blank_err.to_string().contains("must not be blank"),
            "test: blank kind error reason: {blank_err}"
        );
    }
}
