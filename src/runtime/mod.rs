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
#[cfg(unix)]
pub(crate) mod descendant_groups;
pub mod docker;
pub mod envelope;
pub(crate) mod evolution_model;
pub(crate) mod experiment_stage;
pub(crate) mod h2_entry;
pub mod host_bootstrap;
pub(crate) mod lesson_delivery;
pub(crate) mod logical_clock;
pub mod native;
pub(crate) mod operator_notice;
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

pub use docker::DockerRuntime;
pub use native::NativeRuntime;
pub use traits::RuntimeAdapter;

use crate::config::RuntimeConfig;

/// Factory: create the right runtime from config
pub fn create_runtime(config: &RuntimeConfig) -> anyhow::Result<Box<dyn RuntimeAdapter>> {
    match config.kind.as_str() {
        "native" => Ok(Box::new(NativeRuntime::new())),
        "docker" => Ok(Box::new(DockerRuntime::new(config.docker.clone()))),
        "cloudflare" => {
            anyhow::bail!("runtime.kind='cloudflare' is not implemented yet. Use runtime.kind='native' for now.")
        }
        other if other.trim().is_empty() => {
            anyhow::bail!("runtime.kind cannot be empty. Supported values: native, docker")
        }
        other => anyhow::bail!("Unknown runtime kind '{other}'. Supported values: native, docker"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_native() {
        let cfg = RuntimeConfig {
            kind: "native".into(),
            ..RuntimeConfig::default()
        };
        let rt = create_runtime(&cfg).unwrap();
        assert_eq!(rt.name(), "native");
        assert!(rt.has_shell_access());
    }

    #[test]
    fn factory_docker() {
        let cfg = RuntimeConfig {
            kind: "docker".into(),
            ..RuntimeConfig::default()
        };
        let rt = create_runtime(&cfg).unwrap();
        assert_eq!(rt.name(), "docker");
        assert!(rt.has_shell_access());
    }

    #[test]
    fn factory_cloudflare_errors() {
        let cfg = RuntimeConfig {
            kind: "cloudflare".into(),
            ..RuntimeConfig::default()
        };
        match create_runtime(&cfg) {
            Err(err) => assert!(err.to_string().contains("not implemented")),
            Ok(_) => panic!("cloudflare runtime should error"),
        }
    }

    #[test]
    fn factory_unknown_errors() {
        let cfg = RuntimeConfig {
            kind: "wasm-edge-unknown".into(),
            ..RuntimeConfig::default()
        };
        match create_runtime(&cfg) {
            Err(err) => assert!(err.to_string().contains("Unknown runtime kind")),
            Ok(_) => panic!("unknown runtime should error"),
        }
    }

    #[test]
    fn factory_empty_errors() {
        let cfg = RuntimeConfig {
            kind: String::new(),
            ..RuntimeConfig::default()
        };
        match create_runtime(&cfg) {
            Err(err) => assert!(err.to_string().contains("cannot be empty")),
            Ok(_) => panic!("empty runtime should error"),
        }
    }
}

pub(crate) mod mailbox_child;
pub(crate) mod operator_spawn;

pub(crate) mod ingress_recovery;
