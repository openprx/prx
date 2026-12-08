#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::needless_collect,
    clippy::unreadable_literal
)]

use super::*;
use crate::config::Config;
use tempfile::TempDir;

#[test]
fn runtime_base_prompt_excludes_request_local_tool_catalog() {
    let workspace = TempDir::new().unwrap();
    let mut config = Config::default();
    config.workspace_dir = workspace.path().to_path_buf();
    let prompt = build_runtime_system_prompt(&config, "small-model", &[], true);
    assert!(!prompt.contains("**shell**"));
    assert!(!prompt.contains("**file_read**"));
}

/// The chat prompt of a build whose turns replay handoffs compactly states the
/// handoff rule exactly once, right after the tool-evidence rule, and the
/// paragraph is part of the system message every budget estimate counts.
#[test]
fn chat_prompt_states_the_handoff_rule_once() {
    let workspace = TempDir::new().unwrap();
    let mut config = Config::default();
    config.workspace_dir = workspace.path().to_path_buf();
    let rule = crate::agent::compaction::CONTEXT_HANDOFF_PROMPT_RULE;

    let chat = build_chat_system_prompt(&config, "model", &[], true);
    let runtime = build_runtime_system_prompt(&config, "model", &[], true);

    assert_eq!(chat.matches(rule).count(), 1, "the chat prompt states the rule once");
    assert_eq!(runtime.matches(rule).count(), 1, "every runtime prompt states it once");
    if cfg!(feature = "terminal-tui") {
        let evidence = chat
            .find(crate::agent::tool_evidence::TOOL_EVIDENCE_PROMPT_RULE)
            .expect("the evidence rule");
        let handoff = chat.find(rule).expect("the handoff rule");
        assert!(evidence < handoff, "the handoff rule follows the evidence rule");
        assert_eq!(
            build_chat_system_prompt(&config, "model", &[], true),
            chat,
            "the prompt is byte-stable between turns"
        );
    }
}

fn assert_workspace_organization_contract(prompt: &str, label: &str, expected_project_dir: &str) {
    for needle in [
        "### Workspace Organization",
        expected_project_dir,
        "`docs/`",
        "`artifacts/`",
        "`tmp/`",
        "`expected_sha256`",
        "Explicit user-provided paths take precedence within authorized boundaries.",
        "apply the exact same rules in main and worker sessions",
        "keep legacy files readable in place",
    ] {
        assert!(prompt.contains(needle), "{label} prompt must contain `{needle}`");
    }
}

#[test]
fn main_named_and_delegated_prompts_inject_workspace_organization_across_identity_modes() {
    let workspace = TempDir::new().expect("test: workspace tempdir");
    crate::identity::root::initialize(workspace.path(), &crate::identity::scaffold::ProjectContext::default())
        .expect("test: initialize workspace");

    // Overwrite AGENTS.md with custom content that omits Workspace Organization to verify
    // runtime Slot::Workspace still injects the contract unconditionally.
    std::fs::write(
        workspace.path().join("identities/main/AGENTS.md"),
        "# Custom Operator Protocol\nFollow concise verification rules.\n",
    )
    .expect("test: write custom AGENTS.md");

    let mut config = Config::default();
    config.workspace_dir = workspace.path().to_path_buf();
    config.active_project_id = Some("proj-alpha".to_owned());

    let chat_prompt = build_chat_system_prompt(&config, "test-model", &[], true);
    let runtime_prompt = build_runtime_system_prompt(&config, "test-model", &[], true);
    let named_prompt = build_named_agent_system_prompt(
        &config,
        crate::security::AutonomyLevel::Full,
        "test-model",
        &[],
        true,
        &NamedAgentRole {
            name: "auditor",
            identity: "Custom named-agent role identity without workspace rules.",
            skills: None,
        },
    );
    let default_leaf_delegated = build_delegated_system_prompt(
        &config,
        "test-model",
        &[],
        true,
        &crate::identity::delegated::compose(None, None),
        None,
    );
    let custom_delegated = build_delegated_system_prompt(
        &config,
        "test-model",
        &[],
        true,
        "Execute the assigned implementation slice and report factual results.",
        None,
    );

    assert_workspace_organization_contract(&chat_prompt, "chat main", "`projects/proj-alpha/`");
    assert_workspace_organization_contract(&runtime_prompt, "runtime main", "`projects/proj-alpha/`");
    assert_workspace_organization_contract(&named_prompt, "named agent", "`projects/proj-alpha/`");
    assert_workspace_organization_contract(
        &default_leaf_delegated,
        "delegated default leaf worker",
        "`projects/proj-alpha/`",
    );
    assert_workspace_organization_contract(&custom_delegated, "delegated custom worker", "`projects/proj-alpha/`");

    // Verify compact_context = true (`bootstrap_max_chars = Some(6000)`) still injects Workspace Organization.
    let mut compact_config = config.clone();
    compact_config.agent.compact_context = true;
    let compact_main = build_runtime_system_prompt(&compact_config, "test-model", &[], true);
    let compact_worker = build_delegated_system_prompt(&compact_config, "test-model", &[], true, "Run checks.", None);
    assert_workspace_organization_contract(&compact_main, "compact main", "`projects/proj-alpha/`");
    assert_workspace_organization_contract(&compact_worker, "compact worker", "`projects/proj-alpha/`");

    // Verify AIEOS identity (`identity.format = "aieos"`) still injects Workspace Organization.
    let mut aieos_config = config;
    aieos_config.identity = crate::config::IdentityConfig {
        format: "aieos".to_owned(),
        aieos_path: None,
        aieos_inline: Some(r#"{"identity":{"names":{"first":"PRXAgent"}}}"#.to_owned()),
    };
    let aieos_main = build_runtime_system_prompt(&aieos_config, "test-model", &[], true);
    let aieos_worker = build_delegated_system_prompt(&aieos_config, "test-model", &[], true, "Run checks.", None);
    assert_workspace_organization_contract(&aieos_main, "aieos main", "`projects/proj-alpha/`");
    assert_workspace_organization_contract(&aieos_worker, "aieos worker", "`projects/proj-alpha/`");

    // Verify empty-tool fitting on a fixed compiled system prompt (no user Markdown files)
    // strips tool-dependent clauses without dropping Workspace Organization and leaks zero
    // unbacked tool names from fixed sections.
    let clean_ws = TempDir::new().expect("test: clean workspace tempdir");
    let mut clean_config = Config::default();
    clean_config.workspace_dir = clean_ws.path().to_path_buf();
    clean_config.active_project_id = Some("proj-alpha".to_owned());
    let fixed_runtime_prompt = build_runtime_system_prompt(&clean_config, "test-model", &[], true);

    let mut messages = vec![crate::providers::ChatMessage::system(fixed_runtime_prompt)];
    crate::agent::tool_mentions::fit_system_prompt_to_tools(&mut messages, &[]);
    let fitted = &messages.first().expect("test: fitted system message").content;
    assert_workspace_organization_contract(fitted, "empty-tool fitted main", "`projects/proj-alpha/`");
    for unbacked_tool in [
        "file_edit",
        "file_write",
        "file_read",
        "project_coord",
        "memory_store",
        "memory_recall",
        "sessions_spawn",
        "delegate",
        "shell",
        "capability_search",
    ] {
        assert!(
            !fitted.contains(unbacked_tool),
            "empty-tool fitted fixed prompt must not mention unbacked tool `{unbacked_tool}`"
        );
    }
}

#[tokio::test]
async fn multi_project_isolation_cas_index_dedup_and_legacy_readability() {
    use crate::security::{AutonomyLevel, SecurityPolicy};
    use crate::tools::{FileEditTool, FileReadTool, FileWriteTool, Tool};
    use serde_json::json;
    use std::sync::Arc;

    let workspace = TempDir::new().expect("test: workspace tempdir");
    let ws_dir = workspace.path();

    // Seed a legacy root handoff file before initializing workspace organization.
    let legacy_handoff_rel = "PRX-LEGACY-HANDOFF.md";
    let legacy_handoff_body = "# Legacy Handoff\nVersion: v0.9.0\nStatus: preserved at root\n";
    std::fs::write(ws_dir.join(legacy_handoff_rel), legacy_handoff_body).expect("test: seed legacy root handoff");

    crate::identity::root::initialize(ws_dir, &crate::identity::scaffold::ProjectContext::default())
        .expect("test: initialize workspace");

    // Verify isolated prompt bindings for two distinct projects.
    let mut alpha_cfg = Config::default();
    alpha_cfg.workspace_dir = ws_dir.to_path_buf();
    alpha_cfg.active_project_id = Some("proj-alpha".to_owned());

    let mut beta_cfg = Config::default();
    beta_cfg.workspace_dir = ws_dir.to_path_buf();
    beta_cfg.active_project_id = Some("proj-beta".to_owned());

    let alpha_prompt = build_runtime_system_prompt(&alpha_cfg, "test-model", &[], true);
    let beta_prompt = build_delegated_system_prompt(&beta_cfg, "test-model", &[], true, "Execute beta task.", None);
    assert!(alpha_prompt.contains("`projects/proj-alpha/`") && !alpha_prompt.contains("proj-beta"));
    assert!(beta_prompt.contains("`projects/proj-beta/`") && !beta_prompt.contains("proj-alpha"));

    let security = Arc::new(SecurityPolicy {
        autonomy: AutonomyLevel::Full,
        workspace_dir: ws_dir.to_path_buf(),
        ..SecurityPolicy::default()
    });
    let writer = FileWriteTool::new(Arc::clone(&security));
    let editor = FileEditTool::new(Arc::clone(&security));
    let reader = FileReadTool::new(Arc::clone(&security), false);

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        // 1. Isolated per-project indexes under `projects/proj-alpha/` and `projects/proj-beta/`.
        let alpha_index_path = "projects/proj-alpha/INDEX.md";
        let beta_index_path = "projects/proj-beta/INDEX.md";
        let alpha_initial = "# Project Alpha Index\n- Build: 0.9.1-a1\n- Status: active\n";
        let beta_initial = "# Project Beta Index\n- Build: 0.9.1-b1\n- Status: active\n";

        let w_alpha = writer
            .execute(json!({ "path": alpha_index_path, "content": alpha_initial }))
            .await
            .expect("test: write alpha index");
        assert!(w_alpha.success, "alpha write failed: {:?}", w_alpha.error);

        let w_beta = writer
            .execute(json!({ "path": beta_index_path, "content": beta_initial }))
            .await
            .expect("test: write beta index");
        assert!(w_beta.success, "beta write failed: {:?}", w_beta.error);

        // 2. Deduplicated in-place update with `expected_sha256` CAS concurrency rejects stale writers.
        let alpha_sha_v1 = crate::tools::atomic_file_cas::sha256_hex(alpha_initial.as_bytes());
        let worker_a_edit = editor
            .execute(json!({
                "path": alpha_index_path,
                "old_string": "- Build: 0.9.1-a1",
                "new_string": "- Build: 0.9.1-a2",
                "expected_sha256": alpha_sha_v1,
            }))
            .await
            .expect("test: worker A CAS edit");
        assert!(
            worker_a_edit.success,
            "worker A CAS edit failed: {:?}",
            worker_a_edit.error
        );

        // Worker B attempts a concurrent overwrite/edit using the now-stale v1 sha256 -> rejected!
        let stale_edit = editor
            .execute(json!({
                "path": alpha_index_path,
                "old_string": "- Status: active",
                "new_string": "- Status: clobbered",
                "expected_sha256": alpha_sha_v1,
            }))
            .await
            .expect("test: stale worker B edit");
        assert!(!stale_edit.success, "stale CAS edit must fail instead of clobbering");
        let stale_err = stale_edit.error.unwrap_or_default();
        assert!(
            stale_err.contains("revision_conflict"),
            "stale CAS edit must report revision_conflict: {stale_err}"
        );

        let stale_write = writer
            .execute(json!({
                "path": alpha_index_path,
                "content": "# Clobbered Index\n",
                "expected_sha256": alpha_sha_v1,
            }))
            .await
            .expect("test: stale worker B write");
        assert!(!stale_write.success, "stale CAS write must fail instead of clobbering");
        assert!(
            stale_write.error.unwrap_or_default().contains("revision_conflict"),
            "stale CAS write must report revision_conflict"
        );

        // Alpha updated once in place; Beta untouched; zero duplicate index files.
        assert_eq!(
            std::fs::read_to_string(ws_dir.join(alpha_index_path)).expect("test: read alpha index"),
            "# Project Alpha Index\n- Build: 0.9.1-a2\n- Status: active\n"
        );
        assert_eq!(
            std::fs::read_to_string(ws_dir.join(beta_index_path)).expect("test: read beta index"),
            beta_initial
        );

        // 3. Legacy root document remains directly readable in place without migration.
        let read_legacy = reader
            .execute(json!({ "path": legacy_handoff_rel }))
            .await
            .expect("test: read legacy root handoff");
        assert!(
            read_legacy.success,
            "reading legacy root file failed: {:?}",
            read_legacy.error
        );
        assert!(
            read_legacy.output.contains("Status: preserved at root"),
            "legacy root file content must remain readable: {}",
            read_legacy.output
        );
    })
    .await;
}
