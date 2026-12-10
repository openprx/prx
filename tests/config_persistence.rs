//! Integration tests for `Config` defaults, TOML persistence round-trips, and CLI schema export.

use anyhow::ensure;
use openprx::config::{AgentConfig, Config, MemoryConfig};
use std::fs::{self, File};
use std::io::Read;
use std::time::Duration;

const MAX_CONFIG_FILE_BYTES: u64 = 262_144;
const CLI_SCHEMA_TIMEOUT: Duration = Duration::from_secs(30);

#[core::prelude::v1::test]
fn baseline_config_defaults_are_populated_and_self_consistent() -> anyhow::Result<()> {
    let root_cfg = Config::default();
    ensure!(
        root_cfg
            .default_provider
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty()),
        "Config::default() must specify a non-empty default_provider"
    );
    ensure!(
        root_cfg.default_model.as_deref().is_some_and(|m| !m.trim().is_empty()),
        "Config::default() must specify a non-empty default_model"
    );
    ensure!(
        root_cfg.default_temperature > 0.0,
        "Config::default() must carry a positive default_temperature"
    );

    let agent_cfg = AgentConfig::default();
    ensure!(
        !agent_cfg.compact_context,
        "AgentConfig::compact_context must default to false"
    );

    let mem_cfg = MemoryConfig::default();
    ensure!(
        !mem_cfg.backend.is_empty(),
        "MemoryConfig::backend must carry a non-empty default identifier"
    );
    ensure!(mem_cfg.embedding_provider == "local");
    ensure!(mem_cfg.embedding_model == "prx-local-hash-v1");
    ensure!(mem_cfg.embedding_dimensions == 384);
    let weight_total = mem_cfg.vector_weight + mem_cfg.keyword_weight;
    ensure!(
        (weight_total - 1.0).abs() < 1e-4,
        "default hybrid recall weights must sum to 1.0, observed {weight_total}"
    );
    Ok(())
}

#[core::prelude::v1::test]
fn in_memory_toml_serialization_preserves_provider_agent_and_memory_overrides() -> anyhow::Result<()> {
    let mut customized = Config {
        default_provider: Some(String::from("deepseek")),
        default_model: Some(String::from("deepseek-reasoner")),
        default_temperature: 0.35,
        ..Config::default()
    };
    customized.agent.compact_context = true;
    customized.agent.read_only_tool_concurrency_window = 12;
    customized.agent.compaction.max_context_tokens = 96_000;
    customized.memory.embedding_provider = String::from("openai");
    customized.memory.embedding_model = String::from("text-embedding-3-large");
    customized.memory.vector_weight = 0.75;
    customized.memory.keyword_weight = 0.25;

    let encoded = toml::to_string(&customized)?;
    let hydrated: Config = toml::from_str(&encoded)?;

    ensure!(hydrated.default_provider.as_deref() == Some("deepseek"));
    ensure!(hydrated.default_model.as_deref() == Some("deepseek-reasoner"));
    ensure!((hydrated.default_temperature - 0.35).abs() < 1e-9);
    ensure!(hydrated.agent.compact_context);
    ensure!(hydrated.agent.read_only_tool_concurrency_window == 12);
    ensure!(hydrated.agent.compaction.max_context_tokens == 96_000);
    ensure!(hydrated.memory.embedding_provider == "openai");
    ensure!(hydrated.memory.embedding_model == "text-embedding-3-large");
    ensure!((hydrated.memory.vector_weight - 0.75).abs() < 1e-9);
    ensure!((hydrated.memory.keyword_weight - 0.25).abs() < 1e-9);
    Ok(())
}

#[core::prelude::v1::test]
fn filesystem_config_round_trip_and_sparse_toml_fallback_in_isolated_sandbox() -> anyhow::Result<()> {
    let sandbox = tempfile::TempDir::new()?;
    let deep_workspace = sandbox.path().join("tier1").join("tier2").join("workspace");
    fs::create_dir_all(&deep_workspace)?;
    ensure!(
        deep_workspace.is_dir(),
        "nested workspace hierarchy must be created inside sandbox"
    );

    let toml_file = sandbox.path().join("config.toml");
    let authored = Config {
        default_provider: Some(String::from("mistral")),
        default_model: Some(String::from("mistral-medium")),
        ..Config::default()
    };
    fs::write(&toml_file, toml::to_string(&authored)?)?;

    let mut disk_text = String::new();
    File::open(&toml_file)?
        .take(MAX_CONFIG_FILE_BYTES)
        .read_to_string(&mut disk_text)?;
    let reloaded: Config = toml::from_str(&disk_text)?;
    ensure!(reloaded.default_provider.as_deref() == Some("mistral"));
    ensure!(reloaded.default_model.as_deref() == Some("mistral-medium"));

    let sparse: Config = toml::from_str("default_temperature = 0.65\n")?;
    ensure!(!sparse.agent.compact_context);
    ensure!((sparse.default_temperature - 0.65).abs() < 1e-9);

    let agent_override: Config = toml::from_str("default_temperature = 0.65\n\n[agent]\ncompact_context = true\n")?;
    ensure!(agent_override.agent.compact_context);
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn cli_config_schema_output_matches_checked_in_golden_fixture() -> anyhow::Result<()> {
    let sandbox = tempfile::TempDir::new()?;
    let isolated_cfg_dir = sandbox.path().join("cfg");
    let isolated_home = sandbox.path().join("home");
    let isolated_ws = sandbox.path().join("ws");
    fs::create_dir_all(&isolated_cfg_dir)?;
    fs::create_dir_all(&isolated_home)?;
    fs::create_dir_all(&isolated_ws)?;

    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_prx"));
    cmd.kill_on_drop(true)
        .arg("--config-dir")
        .arg(&isolated_cfg_dir)
        .args(["config", "schema"])
        .env("HOME", &isolated_home)
        .env("XDG_CONFIG_HOME", isolated_home.join("xdg"))
        .env("OPENPRX_CONFIG_DIR", &isolated_cfg_dir)
        .env("OPENPRX_WORKSPACE", &isolated_ws);

    let proc_out = tokio::time::timeout(CLI_SCHEMA_TIMEOUT, cmd.output()).await??;
    ensure!(
        proc_out.status.success(),
        "prx config schema exited non-zero: {}",
        String::from_utf8_lossy(&proc_out.stderr)
    );

    let emitted_schema: serde_json::Value = serde_json::from_slice(&proc_out.stdout)?;
    let golden_schema: serde_json::Value = serde_json::from_str(include_str!("fixtures/config-schema.json"))?;
    ensure!(
        emitted_schema == golden_schema,
        "emitted CLI JSON schema diverged from tests/fixtures/config-schema.json"
    );
    Ok(())
}
