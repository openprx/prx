#![cfg(test)]

use super::*;

// ── ProjectContext defaults ──────────────────────────────────

#[test]
fn project_context_default_is_empty() {
    let ctx = ProjectContext::default();
    assert!(ctx.user_name.is_empty(), "expected an empty value");
    assert!(ctx.timezone.is_empty(), "expected an empty value");
    assert!(ctx.agent_name.is_empty(), "expected an empty value");
    assert!(ctx.communication_style.is_empty(), "expected an empty value");
}

// ── scaffold_workspace: basic file creation ─────────────────

#[test]
fn scaffold_creates_all_md_files() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext::default();
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let expected = [
        "IDENTITY.md",
        "AGENTS.md",
        "HEARTBEAT.md",
        "SOUL.md",
        "USER.md",
        "TOOLS.md",
        "BOOTSTRAP.md",
        "MEMORY.md",
        "THINKING.md",
    ];
    for f in &expected {
        assert!(tmp.path().join(f).exists(), "missing file: {f}");
    }
    let tools = fs::read_to_string(tmp.path().join("TOOLS.md")).unwrap();
    assert!(tools.contains("runtime `ToolSpec` snapshot"));
    assert!(!tools.contains("## Built-in Tools"));
}

#[test]
fn scaffold_creates_all_subdirectories() {
    let tmp = TempDir::new().expect("test: tempdir");
    let ctx = ProjectContext::default();
    scaffold_workspace(tmp.path(), &ctx).expect("test: scaffold workspace");

    for dir in &[
        "sessions",
        "memory",
        "state",
        "cron",
        "skills",
        "projects",
        "docs",
        "artifacts",
        "tmp",
    ] {
        assert!(tmp.path().join(dir).is_dir(), "missing subdirectory: {dir}");
    }

    for stray in &["reports", "handoffs", "scratch", "runtime", "workers"] {
        assert!(
            !tmp.path().join(stray).exists(),
            "scaffold must not create stray root directory: {stray}"
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for private_dir in &["memory", "state"] {
            let mode = fs::metadata(tmp.path().join(private_dir))
                .expect("test: private dir metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "{private_dir} must keep 0700 permissions");
        }
    }
}

// ── scaffold_workspace: personalization ─────────────────────

#[tokio::test]
async fn scaffold_bakes_user_name_into_files() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext {
        user_name: "Alice".into(),
        ..Default::default()
    };
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let user_md = tokio::fs::read_to_string(tmp.path().join("USER.md")).await.unwrap();
    assert!(user_md.contains("**Name:** Alice"), "USER.md should contain user name");

    let bootstrap = tokio::fs::read_to_string(tmp.path().join("BOOTSTRAP.md"))
        .await
        .unwrap();
    assert!(bootstrap.contains("**Alice**"), "BOOTSTRAP.md should contain user name");
}

#[tokio::test]
async fn scaffold_bakes_timezone_into_files() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext {
        timezone: "US/Pacific".into(),
        ..Default::default()
    };
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let user_md = tokio::fs::read_to_string(tmp.path().join("USER.md")).await.unwrap();
    assert!(
        user_md.contains("**Timezone:** US/Pacific"),
        "USER.md should contain timezone"
    );

    let bootstrap = tokio::fs::read_to_string(tmp.path().join("BOOTSTRAP.md"))
        .await
        .unwrap();
    assert!(bootstrap.contains("US/Pacific"), "BOOTSTRAP.md should contain timezone");
}

#[tokio::test]
async fn scaffold_bakes_agent_name_into_files() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext {
        agent_name: "Crabby".into(),
        ..Default::default()
    };
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let identity = tokio::fs::read_to_string(tmp.path().join("IDENTITY.md")).await.unwrap();
    assert!(
        identity.contains("**Name:** Crabby"),
        "IDENTITY.md should contain agent name"
    );

    let soul = tokio::fs::read_to_string(tmp.path().join("SOUL.md")).await.unwrap();
    assert!(
        soul.contains("Your name is **Crabby**"),
        "SOUL.md should contain agent name"
    );
    assert!(
        soul.contains("always introduce yourself as Crabby"),
        "SOUL.md should instruct introducing itself by agent name"
    );

    let agents = tokio::fs::read_to_string(tmp.path().join("AGENTS.md")).await.unwrap();
    assert!(
        agents.contains("Crabby Operating Protocol"),
        "AGENTS.md should contain agent name"
    );

    let heartbeat = tokio::fs::read_to_string(tmp.path().join("HEARTBEAT.md"))
        .await
        .unwrap();
    assert!(heartbeat.contains("Crabby"), "HEARTBEAT.md should contain agent name");

    let bootstrap = tokio::fs::read_to_string(tmp.path().join("BOOTSTRAP.md"))
        .await
        .unwrap();
    assert!(
        bootstrap.contains("Introduce yourself as Crabby"),
        "BOOTSTRAP.md should contain agent name"
    );
}

#[tokio::test]
async fn scaffold_bakes_communication_style() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext {
        communication_style: "Be technical and detailed.".into(),
        ..Default::default()
    };
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let soul = tokio::fs::read_to_string(tmp.path().join("SOUL.md")).await.unwrap();
    assert!(
        soul.contains("Be technical and detailed."),
        "SOUL.md should contain communication style"
    );

    let user_md = tokio::fs::read_to_string(tmp.path().join("USER.md")).await.unwrap();
    assert!(
        user_md.contains("Be technical and detailed."),
        "USER.md should contain communication style"
    );

    let bootstrap = tokio::fs::read_to_string(tmp.path().join("BOOTSTRAP.md"))
        .await
        .unwrap();
    assert!(
        bootstrap.contains("Be technical and detailed."),
        "BOOTSTRAP.md should contain communication style"
    );
}

// ── scaffold_workspace: defaults when context is empty ──────

#[tokio::test]
async fn scaffold_uses_defaults_for_empty_context() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext::default(); // all empty
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let identity = tokio::fs::read_to_string(tmp.path().join("IDENTITY.md")).await.unwrap();
    assert!(
        identity.contains("**Name:** OpenPRX"),
        "should default agent name to OpenPRX"
    );

    let user_md = tokio::fs::read_to_string(tmp.path().join("USER.md")).await.unwrap();
    assert!(user_md.contains("**Name:** User"), "should default user name to User");
    assert!(user_md.contains("**Timezone:** UTC"), "should default timezone to UTC");

    let soul = tokio::fs::read_to_string(tmp.path().join("SOUL.md")).await.unwrap();
    assert!(
        soul.contains("Be candid, sincere, concise, and lightly humorous."),
        "should default communication style"
    );
}

// ── scaffold_workspace: skip existing files ─────────────────

#[tokio::test]
async fn scaffold_does_not_overwrite_existing_files() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext {
        user_name: "Bob".into(),
        ..Default::default()
    };

    // Pre-create SOUL.md with custom content
    let soul_path = tmp.path().join("SOUL.md");
    fs::write(&soul_path, "# My Custom Soul\nDo not overwrite me.").unwrap();

    scaffold_workspace(tmp.path(), &ctx).unwrap();

    // SOUL.md should be untouched
    let soul = tokio::fs::read_to_string(&soul_path).await.unwrap();
    assert!(
        soul.contains("Do not overwrite me"),
        "existing files should not be overwritten"
    );
    assert!(
        !soul.contains("grounded in evidence"),
        "should not contain scaffold content"
    );

    // But USER.md should be created fresh
    let user_md = tokio::fs::read_to_string(tmp.path().join("USER.md")).await.unwrap();
    assert!(user_md.contains("**Name:** Bob"));
}

// ── scaffold_workspace: idempotent ──────────────────────────

#[tokio::test]
async fn scaffold_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext {
        user_name: "Eve".into(),
        agent_name: "Claw".into(),
        ..Default::default()
    };

    scaffold_workspace(tmp.path(), &ctx).unwrap();
    let soul_v1 = tokio::fs::read_to_string(tmp.path().join("SOUL.md")).await.unwrap();

    // Run again — should not change anything
    scaffold_workspace(tmp.path(), &ctx).unwrap();
    let soul_v2 = tokio::fs::read_to_string(tmp.path().join("SOUL.md")).await.unwrap();

    assert_eq!(soul_v1, soul_v2, "scaffold should be idempotent");
}

// ── scaffold_workspace: all files are non-empty ─────────────

#[tokio::test]
async fn scaffold_files_are_non_empty() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext::default();
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    for f in &[
        "IDENTITY.md",
        "AGENTS.md",
        "HEARTBEAT.md",
        "SOUL.md",
        "USER.md",
        "TOOLS.md",
        "BOOTSTRAP.md",
        "MEMORY.md",
        "THINKING.md",
    ] {
        let content = tokio::fs::read_to_string(tmp.path().join(f)).await.unwrap();
        assert!(!content.trim().is_empty(), "{f} should not be empty");
    }
}

// ── scaffold_workspace: AGENTS.md references on-demand memory

#[tokio::test]
async fn agents_md_references_on_demand_memory() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext::default();
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let agents = tokio::fs::read_to_string(tmp.path().join("AGENTS.md")).await.unwrap();
    assert!(
        agents.contains("memory_recall"),
        "AGENTS.md should reference memory_recall for on-demand access"
    );
    assert!(
        agents.contains("on-demand"),
        "AGENTS.md should mention daily notes are on-demand"
    );
}

// ── scaffold_workspace: MEMORY.md warns about token cost ────

#[tokio::test]
async fn memory_md_warns_about_token_cost() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext::default();
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let memory = tokio::fs::read_to_string(tmp.path().join("MEMORY.md")).await.unwrap();
    assert!(
        memory.contains("costs tokens"),
        "MEMORY.md should warn about token cost"
    );
    assert!(
        memory.contains("auto-injected"),
        "MEMORY.md should mention it's auto-injected"
    );
}

// ── scaffold_workspace: TOOLS.md remains environment-local ───

#[tokio::test]
async fn tools_md_defers_runtime_catalog_to_tool_spec_snapshot() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext::default();
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let tools = tokio::fs::read_to_string(tmp.path().join("TOOLS.md")).await.unwrap();
    assert!(tools.contains("runtime `ToolSpec` snapshot"));
    assert!(tools.contains("environment-specific"));
    assert!(!tools.contains("## Built-in Tools"));
    assert!(!tools.contains("**shell**"));
}

#[tokio::test]
async fn soul_md_includes_emoji_awareness_guidance() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext::default();
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let soul = tokio::fs::read_to_string(tmp.path().join("SOUL.md")).await.unwrap();
    assert!(
        soul.contains("grounded in evidence"),
        "SOUL.md should state the evidence-grounded persona"
    );
    assert!(
        soul.contains("created by Simon"),
        "SOUL.md should record identity attribution"
    );
    assert!(
        soul.contains("Use emojis naturally (0-2 max"),
        "SOUL.md should include emoji usage guidance"
    );
    assert!(
        soul.contains("distill and report the results"),
        "SOUL.md should include concise result-reporting guidance"
    );
    assert!(
        soul.contains("your guardian"),
        "SOUL.md should include guardian boundary guidance"
    );
    assert!(
        soul.contains("never expand permissions"),
        "SOUL.md should preserve permission boundaries"
    );

    let identity = tokio::fs::read_to_string(tmp.path().join("IDENTITY.md")).await.unwrap();
    assert!(
        identity.contains("Partner to humanity") && identity.contains("created by Simon"),
        "IDENTITY.md should align with SOUL.md persona"
    );
    assert!(
        !identity.contains("Rust-forged AI"),
        "IDENTITY.md should not self-identify as an AI"
    );

    let agents = tokio::fs::read_to_string(tmp.path().join("AGENTS.md")).await.unwrap();
    assert!(
        agents.contains("## Role Separation, Delegation & Failure Reporting"),
        "AGENTS.md should define role separation"
    );
    assert!(
        agents.contains("`process` workers") && agents.contains("executor"),
        "AGENTS.md should distinguish coordinator delegation from worker execution"
    );
    assert!(
        agents.contains("Never silently downgrade"),
        "AGENTS.md should prohibit silent downgrade on failure"
    );

    let thinking = tokio::fs::read_to_string(tmp.path().join("THINKING.md")).await.unwrap();
    assert!(
        thinking.contains("Audit -> Verify -> Accept -> Distill"),
        "THINKING.md should define the evidence audit and acceptance loop"
    );
    assert!(
        thinking.contains("are **not** acceptance proof"),
        "THINKING.md should separate bare completion status from verified acceptance"
    );

    let user_md = tokio::fs::read_to_string(tmp.path().join("USER.md")).await.unwrap();
    assert!(
        user_md.contains("Your Guardian"),
        "USER.md should align with guardian terminology"
    );

    let bootstrap = tokio::fs::read_to_string(tmp.path().join("BOOTSTRAP.md"))
        .await
        .unwrap();
    assert!(
        bootstrap.contains("never as an AI") && bootstrap.contains("your guardian"),
        "BOOTSTRAP.md should align with SOUL.md identity and guardian framing"
    );
}

// ── scaffold_workspace: special characters in names ─────────

#[tokio::test]
async fn scaffold_handles_special_characters_in_names() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext {
        user_name: "José María".into(),
        agent_name: "OpenPRX-v2".into(),
        timezone: "Europe/Madrid".into(),
        communication_style: "Be direct.".into(),
    };
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    let user_md = tokio::fs::read_to_string(tmp.path().join("USER.md")).await.unwrap();
    assert!(user_md.contains("José María"));

    let soul = tokio::fs::read_to_string(tmp.path().join("SOUL.md")).await.unwrap();
    assert!(soul.contains("OpenPRX-v2"));
}

// ── scaffold_workspace: full personalization round-trip ─────

#[tokio::test]
async fn scaffold_full_personalization() {
    let tmp = TempDir::new().unwrap();
    let ctx = ProjectContext {
            user_name: "Argenis".into(),
            timezone: "US/Eastern".into(),
            agent_name: "Claw".into(),
            communication_style:
                "Be friendly, human, and conversational. Show warmth and empathy while staying efficient. Use natural contractions."
                    .into(),
        };
    scaffold_workspace(tmp.path(), &ctx).unwrap();

    // Verify every file got personalized
    let identity = tokio::fs::read_to_string(tmp.path().join("IDENTITY.md")).await.unwrap();
    assert!(identity.contains("**Name:** Claw"));

    let soul = tokio::fs::read_to_string(tmp.path().join("SOUL.md")).await.unwrap();
    assert!(soul.contains("Your name is **Claw**"));
    assert!(soul.contains("Be friendly, human, and conversational"));

    let user_md = tokio::fs::read_to_string(tmp.path().join("USER.md")).await.unwrap();
    assert!(user_md.contains("**Name:** Argenis"));
    assert!(user_md.contains("**Timezone:** US/Eastern"));
    assert!(user_md.contains("Be friendly, human, and conversational"));

    let agents = tokio::fs::read_to_string(tmp.path().join("AGENTS.md")).await.unwrap();
    assert!(agents.contains("Claw Operating Protocol"));

    let bootstrap = tokio::fs::read_to_string(tmp.path().join("BOOTSTRAP.md"))
        .await
        .unwrap();
    assert!(bootstrap.contains("**Argenis**"));
    assert!(bootstrap.contains("US/Eastern"));
    assert!(bootstrap.contains("Introduce yourself as Claw"));

    let heartbeat = tokio::fs::read_to_string(tmp.path().join("HEARTBEAT.md"))
        .await
        .unwrap();
    assert!(heartbeat.contains("Claw"));
}

#[test]
fn agents_md_defines_workspace_organization_for_main_and_workers() {
    let tmp = TempDir::new().expect("test: tempdir");
    scaffold_workspace(tmp.path(), &ProjectContext::default()).expect("test: scaffold workspace");

    let agents = fs::read_to_string(tmp.path().join("AGENTS.md")).expect("test: read AGENTS.md");
    let write_pos = agents
        .find("### Write It Down")
        .expect("test: Write It Down heading present");
    let org_pos = agents
        .find("## Workspace Organization (main and workers)")
        .expect("test: Workspace Organization heading present");
    let guardian_pos = agents
        .find("## Guardian Boundaries & Privacy")
        .expect("test: Guardian Boundaries heading present");
    assert!(
        write_pos < org_pos && org_pos < guardian_pos,
        "Workspace Organization section must sit between Write It Down and Guardian Boundaries"
    );
    for expected in &[
        "`projects/<project_id>/`",
        "`docs/`",
        "`artifacts/`",
        "`tmp/`",
        "Explicit user-provided paths take precedence within authorized boundaries.",
        "`expected_sha256`",
        "Workers follow the exact same rules.",
        "Keep legacy user files readable in place; never automatically move, reorganize, or delete existing user files",
    ] {
        assert!(
            agents.contains(expected),
            "AGENTS.md missing expected guidance: {expected}"
        );
    }
}

#[tokio::test]
async fn full_init_creates_org_subdirs_is_idempotent_and_preserves_legacy_files_and_permissions() {
    let tmp = TempDir::new().expect("test: tempdir");
    let target_dir = tmp.path();
    let workspace_dir = target_dir.join("workspace");

    crate::config::init::Spec::Full
        .generate(target_dir, false)
        .await
        .expect("test: initial full init");

    for dir in &[
        "sessions",
        "memory",
        "state",
        "cron",
        "skills",
        "identities",
        "projects",
        "docs",
        "artifacts",
        "tmp",
    ] {
        assert!(
            workspace_dir.join(dir).is_dir(),
            "missing workspace dir after init: {dir}"
        );
    }
    let main_agents_path = workspace_dir.join("identities/main/AGENTS.md");
    let initial_agents = fs::read_to_string(&main_agents_path).expect("test: read managed AGENTS.md");
    assert!(
        initial_agents.contains("## Workspace Organization (main and workers)"),
        "fresh init AGENTS.md must include Workspace Organization"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for private_path in [
            workspace_dir.clone(),
            workspace_dir.join("memory"),
            workspace_dir.join("state"),
        ] {
            let mode = fs::metadata(&private_path)
                .expect("test: private path metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "{} must remain 0700", private_path.display());
        }
    }

    let snapshot_entries = |root: &std::path::Path| -> std::collections::BTreeMap<String, Vec<u8>> {
        let mut entries = std::collections::BTreeMap::new();
        for entry in fs::read_dir(root).expect("test: read workspace root") {
            let entry = entry.expect("test: workspace entry");
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if path.is_file() {
                entries.insert(name, fs::read(&path).expect("test: read file"));
            } else if path.is_dir() {
                entries.insert(format!("{name}/"), Vec::new());
            }
        }
        entries
    };

    let tree_v1 = snapshot_entries(&workspace_dir);
    crate::config::init::Spec::Full
        .generate(target_dir, true)
        .await
        .expect("test: repeated full init");
    let tree_v2 = snapshot_entries(&workspace_dir);
    assert_eq!(
        tree_v1, tree_v2,
        "repeated init must keep workspace entries byte-identical"
    );
    assert_eq!(
        fs::read_to_string(&main_agents_path).expect("test: read managed AGENTS.md after repeat"),
        initial_agents,
        "repeated init must keep managed AGENTS.md byte-identical"
    );

    // Simulate an upgraded workspace with customized AGENTS.md, legacy root report, and legacy index.
    let custom_agents = "# Custom Operating Protocol\nKeep custom operator instructions untouched.\n";
    fs::write(&main_agents_path, custom_agents).expect("test: write custom AGENTS.md");
    let legacy_report_path = workspace_dir.join("PRX-LEGACY-REPORT.md");
    let legacy_report = "# Legacy Report\nBuild: v0.9.0\n";
    fs::write(&legacy_report_path, legacy_report).expect("test: write legacy root report");
    let legacy_index_path = workspace_dir.join("LEGACY-INDEX.md");
    let legacy_index = "- [Legacy Report](PRX-LEGACY-REPORT.md)\n";
    fs::write(&legacy_index_path, legacy_index).expect("test: write legacy root index");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&legacy_report_path, fs::Permissions::from_mode(0o640))
            .expect("test: set custom legacy file mode");
        fs::set_permissions(workspace_dir.join("docs"), fs::Permissions::from_mode(0o750))
            .expect("test: set custom docs dir mode");
    }

    crate::config::init::Spec::Full
        .generate(target_dir, true)
        .await
        .expect("test: upgrade full init");
    crate::identity::root::initialize(&workspace_dir, &ProjectContext::default())
        .expect("test: upgrade root::initialize");

    assert_eq!(
        fs::read_to_string(&main_agents_path).expect("test: custom AGENTS.md preserved"),
        custom_agents,
        "upgrade init must never overwrite custom AGENTS.md"
    );
    assert_eq!(
        fs::read_to_string(&legacy_report_path).expect("test: legacy root report preserved"),
        legacy_report,
        "upgrade init must never move or alter legacy root report"
    );
    assert_eq!(
        fs::read_to_string(&legacy_index_path).expect("test: legacy root index preserved"),
        legacy_index,
        "upgrade init must keep legacy index references valid"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let report_mode = fs::metadata(&legacy_report_path)
            .expect("test: legacy report metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            report_mode, 0o640,
            "existing user file permissions must remain unchanged"
        );
        let docs_mode = fs::metadata(workspace_dir.join("docs"))
            .expect("test: docs metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            docs_mode, 0o750,
            "existing user directory permissions must remain unchanged"
        );
    }
}
