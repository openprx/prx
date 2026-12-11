#![allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::agent::runtime_prompt::build_chat_system_prompt;
use crate::chat::bootstrap::{startup_banner, startup_banner_for_config};
use crate::chat::commands::project::{
    ProjectSlashCommand, format_project_list_for_config_in, format_project_status_for_config_in,
    parse_project_slash_command,
};
use crate::chat::session::ChatSession;
use crate::chat::session_store::{
    bind_session_project_attribution, load_latest_session_for_config, save_session, saved_chat_sessions_for_config,
};
use crate::config::project_identity::{
    ChatProjectResolution, EffectiveProjectTrust, ProjectAnchorKind, ProjectTrustStatus, confirm_project_trust,
    discover_chat_project_candidate, discover_external_project_at, list_registered_projects, registry_file_path,
    revoke_project_trust,
};
use crate::i18n::LocaleId;
use crate::memory::{Memory, SqliteMemory};
use crate::runtime::bootstrap::build_security_policy;
use crate::security::AutonomyLevel;
use crate::tools::{
    FileEditTool, FileWriteTool, MemoryRecallTool, MemorySearchTool, MemoryStoreTool, ProjectCoordTool, Tool,
};

struct WorkspaceFixture {
    _root: TempDir,
    home_dir: PathBuf,
    config_dir: PathBuf,
    workspace_dir: PathBuf,
    external_base: PathBuf,
}

impl WorkspaceFixture {
    fn new() -> Self {
        let root = TempDir::new().expect("test: tempdir");
        let home_dir = root.path().join("home");
        let config_dir = home_dir.join(".openprx");
        let workspace_dir = config_dir.join("workspace");
        let external_base = root.path().join("external");
        for dir in [&home_dir, &config_dir, &workspace_dir, &external_base] {
            fs::create_dir_all(dir).expect("test: create fixture dir");
        }
        Self {
            _root: root,
            home_dir,
            config_dir,
            workspace_dir,
            external_base,
        }
    }

    fn base_config(&self) -> Config {
        let mut cfg = Config::default();
        cfg.workspace_dir = self.workspace_dir.clone();
        cfg.config_path = self.config_dir.join("config.toml");
        cfg
    }
}

fn trusted_scope_args(mut base: serde_json::Value, workspace_id: &str, project_id: Option<&str>) -> serde_json::Value {
    if let Some(obj) = base.as_object_mut() {
        obj.insert("_prx_scope_vouched".to_string(), json!(true));
        obj.insert(
            "_prx_scope".to_string(),
            json!({
                "workspace_id": workspace_id,
                "project_id": project_id,
                "channel": "terminal",
                "chat_type": "private",
                "chat_id": "terminal:user",
                "sender": "local-user",
                "owner_id": "local-user",
                "session_key": "chat:terminal:local-user:test-session",
            }),
        );
    }
    base
}

#[test]
fn matrix_01_personal_workspace_config_dir_and_unanchored_home_preserve_original_behavior() {
    let fx = WorkspaceFixture::new();
    let ws_sub = fx.workspace_dir.join("docs");
    fs::create_dir_all(&ws_sub).expect("test: create workspace/docs");
    fs::write(
        fx.workspace_dir.join("MEMORY.md"),
        "# Personal Memory\nPrefer concise Rust.\n",
    )
    .expect("test: write personal MEMORY.md");
    fs::write(fx.workspace_dir.join("USER.md"), "# Operator\nTimezone: Asia/Tbilisi\n").expect("test: write USER.md");

    for cwd in [&fx.workspace_dir, &ws_sub, &fx.config_dir, &fx.home_dir] {
        let mut cfg = fx.base_config();
        let mut input = Cursor::new(Vec::<u8>::new());
        let mut output = Vec::<u8>::new();
        let outcome = gate_chat_project_startup_with_io(
            &mut cfg,
            None,
            Some(cwd.as_path()),
            Some(fx.home_dir.as_path()),
            false,
            &mut input,
            &mut output,
        )
        .expect("test: personal workspace gate succeeds without TTY");
        assert_eq!(outcome, ProjectStartupOutcome::Proceed);
        assert!(output.is_empty(), "personal workspace must emit zero prompt");
        assert_eq!(cfg.runtime.workdir, None);
        assert_eq!(cfg.active_project_id, None);
        assert!(cfg.runtime_project_context.is_none());
        assert!(!registry_file_path(&fx.workspace_dir).exists());

        let prompt = build_chat_system_prompt(&cfg, "test-model", &[], true);
        assert!(
            prompt.contains("Prefer concise Rust."),
            "personal MEMORY.md must stay loaded"
        );
        assert!(prompt.contains("Timezone: Asia/Tbilisi"), "USER.md must stay loaded");
        assert_eq!(
            startup_banner_for_config(&cfg, "openrouter", "model-x"),
            startup_banner("openrouter", "model-x"),
            "personal workspace startup banner must remain byte-identical"
        );
    }
}

#[test]
fn matrix_02_03_04_05_git_root_subdir_worktree_plain_dir_and_trusted_restart() {
    let fx = WorkspaceFixture::new();

    // Git repository + nested subdirectory + linked worktree subdirectory.
    let git_repo = fx.external_base.join("alpha-service");
    let git_sub = git_repo.join("crates/api/src");
    let wt_git_admin = git_repo.join(".git/worktrees/feature-1");
    let linked_wt = fx.external_base.join("alpha-wt-feature-1");
    let linked_wt_sub = linked_wt.join("crates/api");
    fs::create_dir_all(&git_sub).expect("test: git subdir");
    fs::create_dir_all(&wt_git_admin).expect("test: worktree admin");
    fs::create_dir_all(&linked_wt_sub).expect("test: linked worktree subdir");
    fs::write(wt_git_admin.join("commondir"), "../..\n").expect("test: commondir");
    fs::write(linked_wt.join(".git"), format!("gitdir: {}\n", wt_git_admin.display()))
        .expect("test: worktree .git file");

    let canon_git_repo = fs::canonicalize(&git_repo).expect("test: canon git_repo");

    // Read-only discovery from nested subdirectory resolves repository root without writing disk.
    let cfg_probe = fx.base_config();
    let ChatProjectResolution::External(from_sub) =
        discover_chat_project_candidate(&cfg_probe, None, Some(git_sub.as_path()), Some(fx.home_dir.as_path()))
            .expect("test: discover git subdir")
    else {
        panic!("expected external project");
    };
    assert_eq!(from_sub.anchor_kind, ProjectAnchorKind::GitCommonDir);
    assert_eq!(from_sub.project_root, canon_git_repo);
    assert_eq!(from_sub.project_name, "alpha-service");
    assert!(!from_sub.is_existing_project);
    assert_eq!(from_sub.effective_trust, EffectiveProjectTrust::UntrustedNew);
    assert!(
        !registry_file_path(&fx.workspace_dir).exists(),
        "discovery probe must be strictly read-only"
    );

    // Interactive choice [1] Trust from nested subdirectory confirms root and persists decision.
    let mut cfg_trust = fx.base_config();
    let mut reader = Cursor::new(b"1\n".to_vec());
    let mut prompt_buf = Vec::new();
    let outcome = gate_chat_project_startup_with_io(
        &mut cfg_trust,
        None,
        Some(git_sub.as_path()),
        Some(fx.home_dir.as_path()),
        true,
        &mut reader,
        &mut prompt_buf,
    )
    .expect("test: confirm trust from git subdir");
    assert_eq!(outcome, ProjectStartupOutcome::Proceed);
    let rendered_prompt = String::from_utf8_lossy(&prompt_buf);
    assert!(rendered_prompt.contains("alpha-service"), "{rendered_prompt}");
    assert!(
        rendered_prompt.contains(&canon_git_repo.display().to_string()),
        "{rendered_prompt}"
    );
    assert!(
        rendered_prompt.contains("Detected from:")
            || rendered_prompt.contains(&git_sub.file_name().unwrap().to_string_lossy().into_owned())
    );
    assert_eq!(cfg_trust.runtime.workdir.as_deref(), Some(canon_git_repo.as_path()));
    let confirmed_id = cfg_trust.active_project_id().expect("test: active project id");

    // Restart from repository root reuses project_id and Trusted decision with zero prompt.
    let mut cfg_restart = fx.base_config();
    let mut empty_in = Cursor::new(Vec::<u8>::new());
    let mut restart_out = Vec::new();
    let restart_outcome = gate_chat_project_startup_with_io(
        &mut cfg_restart,
        None,
        Some(git_repo.as_path()),
        Some(fx.home_dir.as_path()),
        false,
        &mut empty_in,
        &mut restart_out,
    )
    .expect("test: restart in already-trusted project succeeds without prompt");
    assert_eq!(restart_outcome, ProjectStartupOutcome::Proceed);
    assert!(restart_out.is_empty(), "already-trusted project must not prompt again");
    assert_eq!(cfg_restart.active_project_id().as_deref(), Some(confirmed_id.as_str()));

    // Linked Git worktree shares the exact same project_id via git common dir, but because its
    // worktree root path differs from `trusted_root`, it evaluates as `PathChanged` until confirmed!
    let wt_discovered = discover_external_project_at(&fx.workspace_dir, &linked_wt_sub, Some(&fx.home_dir))
        .expect("test: discover linked worktree");
    assert_eq!(wt_discovered.project_id, confirmed_id);
    assert_eq!(
        wt_discovered.effective_trust,
        EffectiveProjectTrust::PathChanged {
            previous_trusted_root: canon_git_repo
        }
    );

    // Plain non-Git external directory anchors to its canonical directory path.
    let plain_dir = fx.external_base.join("plain-notes-folder");
    fs::create_dir_all(&plain_dir).expect("test: plain dir");
    let canon_plain = fs::canonicalize(&plain_dir).expect("test: canon plain");
    let plain_probe = discover_external_project_at(&fx.workspace_dir, &plain_dir, Some(&fx.home_dir))
        .expect("test: discover plain dir");
    assert_eq!(plain_probe.anchor_kind, ProjectAnchorKind::Directory);
    assert_eq!(plain_probe.project_root, canon_plain);
    assert_eq!(plain_probe.effective_trust, EffectiveProjectTrust::UntrustedNew);

    let mut cfg_plain = fx.base_config();
    let mut trust_in = Cursor::new(b"trust\n".to_vec());
    let mut plain_out = Vec::new();
    assert_eq!(
        gate_chat_project_startup_with_io(
            &mut cfg_plain,
            Some(&plain_dir),
            None,
            Some(&fx.home_dir),
            true,
            &mut trust_in,
            &mut plain_out,
        )
        .expect("test: confirm plain dir"),
        ProjectStartupOutcome::Proceed
    );
    assert_eq!(cfg_plain.runtime.workdir.as_deref(), Some(canon_plain.as_path()));
    assert_ne!(cfg_plain.active_project_id().as_deref(), Some(confirmed_id.as_str()));
}

#[tokio::test]
async fn matrix_06_07_08_readonly_reject_and_noninteractive_safety_stop() {
    let fx = WorkspaceFixture::new();
    let untrusted_repo = fx.external_base.join("untrusted-repo");
    fs::create_dir_all(untrusted_repo.join(".git")).expect("test: untrusted .git");
    fs::write(
        untrusted_repo.join("AGENTS.md"),
        "UNTRUSTED_REPO_AGENTS_SENTINEL_DO_NOT_LOAD",
    )
    .expect("test: write untrusted AGENTS.md");
    fs::write(
        untrusted_repo.join("CLAUDE.md"),
        "UNTRUSTED_REPO_CLAUDE_SENTINEL_DO_NOT_LOAD",
    )
    .expect("test: write untrusted CLAUDE.md");
    fs::write(fx.workspace_dir.join("MEMORY.md"), "PERSONAL_MEMORY_SENTINEL").expect("test: write personal MEMORY.md");

    // Matrix 8: Non-interactive mode stops safely before bootstrap with zero writes.
    let mut cfg_nonint = fx.base_config();
    let mut empty_in = Cursor::new(Vec::<u8>::new());
    let mut err_buf = Vec::new();
    let err = gate_chat_project_startup_with_io(
        &mut cfg_nonint,
        Some(&untrusted_repo),
        None,
        Some(&fx.home_dir),
        false,
        &mut empty_in,
        &mut err_buf,
    )
    .expect_err("test: non-interactive untrusted project must fail safely");
    let msg = err.to_string();
    assert!(msg.contains("untrusted-repo"), "{msg}");
    assert!(msg.contains("prx project trust"), "{msg}");
    assert!(!registry_file_path(&fx.workspace_dir).exists());
    assert!(!untrusted_repo.join(".prx-project-id").exists());
    assert!(!untrusted_repo.join(".git/prx-project-id").exists());

    // Matrix 7: Reject choice (`3`) exits cleanly (`ExitCleanly`) with zero disk writes.
    let mut cfg_reject = fx.base_config();
    let mut reject_in = Cursor::new(b"invalid_token\n3\n".to_vec());
    let mut reject_out = Vec::new();
    let outcome = gate_chat_project_startup_with_io(
        &mut cfg_reject,
        None,
        Some(&untrusted_repo),
        Some(&fx.home_dir),
        true,
        &mut reject_in,
        &mut reject_out,
    )
    .expect("test: reject choice must return Ok(ExitCleanly)");
    assert_eq!(outcome, ProjectStartupOutcome::ExitCleanly);
    assert!(!registry_file_path(&fx.workspace_dir).exists());
    assert!(!untrusted_repo.join(".prx-project-id").exists());
    assert!(!untrusted_repo.join(".git/prx-project-id").exists());

    // Matrix 6: Read-only choice (`2`) clamps AutonomyLevel::ReadOnly, skips project instructions,
    // writes zero files to registry/markers/project, and denies mutating tools!
    let mut cfg_ro = fx.base_config();
    cfg_ro.autonomy.level = AutonomyLevel::Full;
    let mut ro_in = Cursor::new(b"2\n".to_vec());
    let mut ro_out = Vec::new();
    let ro_outcome = gate_chat_project_startup_with_io(
        &mut cfg_ro,
        None,
        Some(&untrusted_repo),
        Some(&fx.home_dir),
        true,
        &mut ro_in,
        &mut ro_out,
    )
    .expect("test: read-only choice succeeds");
    assert_eq!(ro_outcome, ProjectStartupOutcome::Proceed);
    assert!(cfg_ro.is_read_only_external_project());
    assert_eq!(cfg_ro.autonomy.level, AutonomyLevel::ReadOnly);
    assert_eq!(
        cfg_ro.active_project_id(),
        None,
        "read-only mode must not mint or persist active_project_id"
    );
    assert!(!registry_file_path(&fx.workspace_dir).exists());
    assert!(!untrusted_repo.join(".prx-project-id").exists());
    assert!(!untrusted_repo.join(".git/prx-project-id").exists());

    let ro_prompt = build_chat_system_prompt(&cfg_ro, "test-model", &[], true);
    assert!(
        !ro_prompt.contains("UNTRUSTED_REPO_AGENTS_SENTINEL_DO_NOT_LOAD"),
        "read-only mode must never inject external AGENTS.md"
    );
    assert!(
        !ro_prompt.contains("UNTRUSTED_REPO_CLAUDE_SENTINEL_DO_NOT_LOAD"),
        "read-only mode must never inject external CLAUDE.md"
    );
    assert!(
        !ro_prompt.contains("PERSONAL_MEMORY_SENTINEL"),
        "external read-only mode must not leak personal MEMORY.md"
    );
    assert!(ro_prompt.contains("Project trust: `read-only`"));

    let ro_security = build_security_policy(&cfg_ro);
    assert_eq!(ro_security.autonomy, AutonomyLevel::ReadOnly);
    let mem: Arc<dyn Memory> = Arc::new(SqliteMemory::new(&fx.workspace_dir).expect("test: sqlite"));
    let writer_tool = FileWriteTool::new(Arc::clone(&ro_security));
    let editor_tool = FileEditTool::new(Arc::clone(&ro_security));
    let mem_store_tool = MemoryStoreTool::new(Arc::clone(&mem), Arc::clone(&ro_security));

    let target_file = untrusted_repo.join("should_not_exist.txt");
    let w_res = writer_tool
        .execute(json!({ "path": target_file.to_string_lossy(), "content": "nope" }))
        .await
        .expect("test: file_write under read-only");
    assert!(!w_res.success, "file_write must be denied in ReadOnly mode");
    assert!(!target_file.exists());

    let e_res = editor_tool
        .execute(json!({
            "path": untrusted_repo.join("AGENTS.md").to_string_lossy(),
            "old_string": "UNTRUSTED",
            "new_string": "MODIFIED"
        }))
        .await
        .expect("test: file_edit under read-only");
    assert!(!e_res.success, "file_edit must be denied in ReadOnly mode");

    let m_res = mem_store_tool
        .execute(json!({ "key": "ro_fact", "content": "blocked" }))
        .await
        .expect("test: memory_store under read-only");
    assert!(!m_res.success, "memory_store must be denied in ReadOnly mode");
}

#[test]
fn matrix_09_10_11_13_14_inspect_revoke_move_legacy_registry_and_permission_invariance() {
    let fx = WorkspaceFixture::new();
    let proj_dir = fx.external_base.join("service-beta");
    fs::create_dir_all(&proj_dir).expect("test: create service-beta");
    let canon_proj = fs::canonicalize(&proj_dir).expect("test: canon service-beta");

    // Matrix 13: Legacy `state/projects.json` entry without `trust_status` / `trusted_root`
    // deserializes without migration and evaluates as `LegacyUnconfirmed` (never presumed trusted!).
    fs::create_dir_all(fx.workspace_dir.join("state")).expect("test: state dir");
    let legacy_json = serde_json::json!({
        "version": 1,
        "projects": {
            "proj-legacy0000000001": {
                "project_id": "proj-legacy0000000001",
                "anchor_kind": "directory",
                "canonical_anchor": canon_proj,
                "project_root": canon_proj,
                "known_roots": [canon_proj],
                "created_at": "2026-12-01T00:00:00Z",
                "updated_at": "2026-12-01T00:00:00Z"
            }
        }
    });
    fs::write(
        registry_file_path(&fx.workspace_dir),
        serde_json::to_string_pretty(&legacy_json).expect("test: serialize legacy json"),
    )
    .expect("test: write legacy projects.json");

    let legacy_entries = list_registered_projects(&fx.workspace_dir).expect("test: parse legacy projects.json");
    let first_legacy = legacy_entries.first().expect("test: legacy entry present");
    assert_eq!(legacy_entries.len(), 1);
    assert_eq!(first_legacy.trust_status, ProjectTrustStatus::Untrusted);
    assert_eq!(first_legacy.trusted_root, None);

    let legacy_discovered = discover_external_project_at(&fx.workspace_dir, &proj_dir, Some(&fx.home_dir))
        .expect("test: discover legacy entry");
    assert!(legacy_discovered.is_existing_project);
    assert_eq!(legacy_discovered.project_id, "proj-legacy0000000001");
    assert_eq!(
        legacy_discovered.effective_trust,
        EffectiveProjectTrust::LegacyUnconfirmed
    );
    assert!(!legacy_discovered.effective_trust.is_trusted());

    // Matrix 14: Permissions invariant before vs after confirming project trust.
    for level in [AutonomyLevel::Full, AutonomyLevel::Supervised, AutonomyLevel::ReadOnly] {
        let mut before_cfg = fx.base_config();
        before_cfg.autonomy.level = level;
        before_cfg.autonomy.workspace_only = level != AutonomyLevel::Full;
        before_cfg.autonomy.forbidden_paths = vec!["/etc/shadow".to_string()];
        let policy_before = build_security_policy(&before_cfg);

        let mut after_cfg = before_cfg.clone();
        let mut yes_in = Cursor::new(b"1\n".to_vec());
        let mut sink = Vec::new();
        assert_eq!(
            gate_chat_project_startup_with_io(
                &mut after_cfg,
                Some(&proj_dir),
                None,
                Some(&fx.home_dir),
                true,
                &mut yes_in,
                &mut sink,
            )
            .expect("test: confirm legacy project"),
            ProjectStartupOutcome::Proceed
        );
        let policy_after = build_security_policy(&after_cfg);

        assert_eq!(policy_before.autonomy, policy_after.autonomy);
        assert_eq!(policy_before.workspace_only, policy_after.workspace_only);
        assert_eq!(policy_before.forbidden_paths, policy_after.forbidden_paths);
        assert_eq!(after_cfg.agent.tool_approvals, before_cfg.agent.tool_approvals);
    }

    // Matrix 11: Project switch / list UI shows path, project name, ID, and trust status.
    let mut trusted_cfg = fx.base_config();
    apply_trusted_external_project_context(
        &mut trusted_cfg,
        "proj-legacy0000000001".to_string(),
        "service-beta".to_string(),
        canon_proj.clone(),
        true,
    );
    let status_text = format_project_status_for_config_in(&trusted_cfg, LocaleId::En);
    assert!(status_text.contains("service-beta"), "{status_text}");
    assert!(status_text.contains(&canon_proj.display().to_string()), "{status_text}");
    assert!(status_text.contains("trusted"), "{status_text}");

    let list_text = format_project_list_for_config_in(&trusted_cfg, LocaleId::En);
    assert!(list_text.contains("Personal workspace [personal]"), "{list_text}");
    assert!(
        list_text.contains("* service-beta (proj-legacy0000000001) [trusted]"),
        "{list_text}"
    );
    assert!(list_text.contains(&canon_proj.display().to_string()), "{list_text}");

    // Matrix 10: Moving / renaming a trusted project directory yields `PathChanged` and requires re-confirmation!
    let moved_dir = fx.external_base.join("service-beta-relocated");
    fs::rename(&proj_dir, &moved_dir).expect("test: move project dir");
    let canon_moved = fs::canonicalize(&moved_dir).expect("test: canon moved");

    let list_after_move = format_project_list_for_config_in(&fx.base_config(), LocaleId::En);
    assert!(
        list_after_move.contains("[path-changed]"),
        "list UI must flag moved trusted root as path-changed: {list_after_move}"
    );

    let moved_discovered = discover_external_project_at(&fx.workspace_dir, &moved_dir, Some(&fx.home_dir))
        .expect("test: discover moved dir");
    assert_eq!(moved_discovered.project_id, "proj-legacy0000000001");
    assert_eq!(
        moved_discovered.effective_trust,
        EffectiveProjectTrust::PathChanged {
            previous_trusted_root: canon_proj
        }
    );

    // Re-confirming trust at the new path updates `trusted_root` to `canon_moved`.
    let reconfirmed = confirm_project_trust(&fx.workspace_dir, &moved_discovered).expect("test: reconfirm moved");
    assert_eq!(reconfirmed.trusted_root.as_deref(), Some(canon_moved.as_path()));
    assert_eq!(
        discover_external_project_at(&fx.workspace_dir, &moved_dir, Some(&fx.home_dir))
            .expect("test: rediscover moved")
            .effective_trust,
        EffectiveProjectTrust::Trusted
    );

    // Matrix 9: Revoking trust updates `state/projects.json` so next startup asks for confirmation again.
    let revoked = revoke_project_trust(&fx.workspace_dir, "proj-legacy0000000001", None)
        .expect("test: revoke trust")
        .expect("test: entry found");
    assert_eq!(revoked.trust_status, ProjectTrustStatus::Untrusted);
    assert_eq!(revoked.trusted_root, None);
    assert!(revoked.trust_updated_at.is_some());

    let after_revoke = discover_external_project_at(&fx.workspace_dir, &moved_dir, Some(&fx.home_dir))
        .expect("test: discover after revoke");
    assert_eq!(after_revoke.effective_trust, EffectiveProjectTrust::Revoked);

    let mut cfg_next = fx.base_config();
    let mut no_tty_in = Cursor::new(Vec::<u8>::new());
    let mut no_tty_out = Vec::new();
    assert!(
        gate_chat_project_startup_with_io(
            &mut cfg_next,
            Some(&moved_dir),
            None,
            Some(&fx.home_dir),
            false,
            &mut no_tty_in,
            &mut no_tty_out,
        )
        .is_err(),
        "revoked project must require confirmation on next startup"
    );

    assert_eq!(
        parse_project_slash_command("/project switch personal"),
        Some(ProjectSlashCommand::Switch {
            target: "personal".to_string()
        })
    );
}

#[tokio::test]
async fn matrix_12_two_projects_and_personal_workspace_isolate_memories_sessions_qa_and_share_global_preferences() {
    let fx = WorkspaceFixture::new();
    let proj_a_dir = fx.external_base.join("project-alpha");
    let proj_b_dir = fx.external_base.join("project-beta");
    fs::create_dir_all(proj_a_dir.join(".git")).expect("test: alpha .git");
    fs::create_dir_all(proj_b_dir.join(".git")).expect("test: beta .git");

    // Seed personal workspace files + project-specific instruction & memory files.
    fs::write(
        fx.workspace_dir.join("USER.md"),
        "GLOBAL_OPERATOR_PREF: reply with concise bullet points",
    )
    .expect("test: write USER.md");
    fs::write(
        fx.workspace_dir.join("MEMORY.md"),
        "PERSONAL_ONLY_SECRET_NOTE: weekend travel plan",
    )
    .expect("test: write personal MEMORY.md");
    fs::write(
        proj_a_dir.join("AGENTS.md"),
        "ALPHA_REPO_RULE: run cargo check -p alpha",
    )
    .expect("test: write alpha AGENTS.md");
    fs::write(proj_b_dir.join("AGENTS.md"), "BETA_REPO_RULE: run pytest tests/beta")
        .expect("test: write beta AGENTS.md");

    let disc_a = discover_external_project_at(&fx.workspace_dir, &proj_a_dir, Some(&fx.home_dir)).expect("disc A");
    let disc_b = discover_external_project_at(&fx.workspace_dir, &proj_b_dir, Some(&fx.home_dir)).expect("disc B");
    let entry_a = confirm_project_trust(&fx.workspace_dir, &disc_a).expect("trust A");
    let entry_b = confirm_project_trust(&fx.workspace_dir, &disc_b).expect("trust B");
    assert_ne!(entry_a.project_id, entry_b.project_id);

    let cfg_personal = fx.base_config();
    let mut cfg_a = fx.base_config();
    apply_trusted_external_project_context(
        &mut cfg_a,
        entry_a.project_id.clone(),
        disc_a.project_name,
        entry_a.project_root.clone(),
        true,
    );
    let mut cfg_b = fx.base_config();
    apply_trusted_external_project_context(
        &mut cfg_b,
        entry_b.project_id.clone(),
        disc_b.project_name,
        entry_b.project_root.clone(),
        true,
    );

    // 1. Prompt isolation + shared global USER.md preference.
    let prompt_personal = build_chat_system_prompt(&cfg_personal, "test-model", &[], true);
    let prompt_a = build_chat_system_prompt(&cfg_a, "test-model", &[], true);
    let prompt_b = build_chat_system_prompt(&cfg_b, "test-model", &[], true);

    assert!(prompt_personal.contains("PERSONAL_ONLY_SECRET_NOTE"));
    assert!(!prompt_a.contains("PERSONAL_ONLY_SECRET_NOTE"));
    assert!(!prompt_b.contains("PERSONAL_ONLY_SECRET_NOTE"));

    assert!(prompt_a.contains("GLOBAL_OPERATOR_PREF") && prompt_b.contains("GLOBAL_OPERATOR_PREF"));
    assert!(prompt_a.contains("ALPHA_REPO_RULE") && !prompt_a.contains("BETA_REPO_RULE"));
    assert!(prompt_b.contains("BETA_REPO_RULE") && !prompt_b.contains("ALPHA_REPO_RULE"));

    // 2. Durable memory isolation + global memory preference sharing in shared `brain.db`.
    let sqlite = Arc::new(SqliteMemory::new(&fx.workspace_dir).expect("test: sqlite"));
    let mem: Arc<dyn Memory> = sqlite.clone();
    let security = build_security_policy(&cfg_personal);
    let store_tool = MemoryStoreTool::new(Arc::clone(&mem), Arc::clone(&security));
    let recall_tool = MemoryRecallTool::new(Arc::clone(&mem), false);
    let search_tool = MemorySearchTool::new(fx.workspace_dir.clone(), Arc::clone(&mem), false);
    let ws_id = cfg_personal.workspace_id().into_owned();

    // Store project-scoped memories in Project A and Project B, plus one explicit global preference.
    assert!(
        store_tool
            .execute(trusted_scope_args(
                json!({
                    "key": "alpha_arch",
                    "content": "Alpha uses hexagonal ports architecture",
                    "verification_status": "verified"
                }),
                &ws_id,
                Some(&entry_a.project_id),
            ))
            .await
            .expect("store alpha")
            .success
    );
    assert!(
        store_tool
            .execute(trusted_scope_args(
                json!({
                    "key": "beta_arch",
                    "content": "Beta uses event-sourced actors architecture",
                    "verification_status": "verified"
                }),
                &ws_id,
                Some(&entry_b.project_id),
            ))
            .await
            .expect("store beta")
            .success
    );
    assert!(
        store_tool
            .execute(trusted_scope_args(
                json!({
                    "key": "shared_style_pref",
                    "content": "Global preference architecture uses strict error types",
                    "scope": "global"
                }),
                &ws_id,
                Some(&entry_a.project_id),
            ))
            .await
            .expect("store global")
            .success
    );

    let recall_a = recall_tool
        .execute(trusted_scope_args(
            json!({ "query": "architecture", "limit": 10 }),
            &ws_id,
            Some(&entry_a.project_id),
        ))
        .await
        .expect("recall A")
        .output;
    assert!(recall_a.contains("Alpha uses hexagonal ports"), "{recall_a}");
    assert!(recall_a.contains("Global preference architecture"), "{recall_a}");
    assert!(!recall_a.contains("Beta uses event-sourced"), "{recall_a}");

    let search_b = search_tool
        .execute(trusted_scope_args(
            json!({ "query": "architecture" }),
            &ws_id,
            Some(&entry_b.project_id),
        ))
        .await
        .expect("search B")
        .output;
    assert!(search_b.contains("Beta uses event-sourced"), "{search_b}");
    assert!(search_b.contains("Global preference architecture"), "{search_b}");
    assert!(!search_b.contains("Alpha uses hexagonal ports"), "{search_b}");

    // 3. Session index isolation across Personal Workspace, Project A, and Project B.
    let mut sess_personal = ChatSession::new("openrouter", "m1");
    bind_session_project_attribution(&mut sess_personal, &cfg_personal);
    sess_personal.add_user_turn("personal note");
    save_session(mem.as_ref(), &sess_personal).await.expect("save personal");

    let mut sess_a = ChatSession::new("openrouter", "m1");
    bind_session_project_attribution(&mut sess_a, &cfg_a);
    sess_a.add_user_turn("alpha work");
    save_session(mem.as_ref(), &sess_a).await.expect("save A");

    let mut sess_b = ChatSession::new("openrouter", "m1");
    bind_session_project_attribution(&mut sess_b, &cfg_b);
    sess_b.add_user_turn("beta work");
    save_session(mem.as_ref(), &sess_b).await.expect("save B");

    let list_personal = saved_chat_sessions_for_config(mem.as_ref(), &cfg_personal)
        .await
        .expect("list personal");
    let list_a = saved_chat_sessions_for_config(mem.as_ref(), &cfg_a)
        .await
        .expect("list A");
    let list_b = saved_chat_sessions_for_config(mem.as_ref(), &cfg_b)
        .await
        .expect("list B");

    assert_eq!(
        list_personal.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        vec![sess_personal.id.as_str()]
    );
    assert_eq!(
        list_a.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        vec![sess_a.id.as_str()]
    );
    assert_eq!(
        list_b.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        vec![sess_b.id.as_str()]
    );

    assert_eq!(
        load_latest_session_for_config(mem.as_ref(), &cfg_personal)
            .await
            .expect("latest personal")
            .expect("some personal")
            .id,
        sess_personal.id
    );
    assert_eq!(
        load_latest_session_for_config(mem.as_ref(), &cfg_a)
            .await
            .expect("latest A")
            .expect("some A")
            .id,
        sess_a.id
    );
    assert_eq!(
        load_latest_session_for_config(mem.as_ref(), &cfg_b)
            .await
            .expect("latest B")
            .expect("some B")
            .id,
        sess_b.id
    );

    // 4. QA, defect, and distilled handoff records isolated under `projects/<project_id>/` while code dirs stay clean.
    let coord_a = ProjectCoordTool::new(
        crate::config::new_shared(cfg_a.clone()),
        Arc::clone(&mem),
        Arc::clone(&security),
    );
    let coord_b = ProjectCoordTool::new(
        crate::config::new_shared(cfg_b.clone()),
        Arc::clone(&mem),
        Arc::clone(&security),
    );

    assert!(
        coord_a
            .execute(trusted_scope_args(
                json!({
                    "action": "defect_upsert",
                    "title": "Alpha QA regression",
                    "severity": "P1",
                    "evidence": "alpha_qa_trace.log"
                }),
                &ws_id,
                Some(&entry_a.project_id),
            ))
            .await
            .expect("defect A")
            .success
    );
    assert!(
        coord_b
            .execute(trusted_scope_args(
                json!({
                    "action": "defect_upsert",
                    "title": "Beta handoff checklist item",
                    "severity": "P2",
                    "evidence": "beta_handoff.md"
                }),
                &ws_id,
                Some(&entry_b.project_id),
            ))
            .await
            .expect("defect B")
            .success
    );

    assert!(
        coord_a
            .execute(trusted_scope_args(
                json!({ "action": "distill_to_md" }),
                &ws_id,
                Some(&entry_a.project_id),
            ))
            .await
            .expect("distill A")
            .success
    );
    assert!(
        coord_b
            .execute(trusted_scope_args(
                json!({ "action": "distill_to_md" }),
                &ws_id,
                Some(&entry_b.project_id),
            ))
            .await
            .expect("distill B")
            .success
    );

    let list_defects_a = coord_a
        .execute(trusted_scope_args(
            json!({ "action": "defect_list" }),
            &ws_id,
            Some(&entry_a.project_id),
        ))
        .await
        .expect("defect_list A")
        .output;
    let list_defects_b = coord_b
        .execute(trusted_scope_args(
            json!({ "action": "defect_list" }),
            &ws_id,
            Some(&entry_b.project_id),
        ))
        .await
        .expect("defect_list B")
        .output;
    assert!(list_defects_a.contains("Alpha QA regression") && !list_defects_a.contains("Beta handoff checklist"));
    assert!(list_defects_b.contains("Beta handoff checklist") && !list_defects_b.contains("Alpha QA regression"));

    let distilled_a_dir = fx.workspace_dir.join("projects").join(&entry_a.project_id);
    let distilled_b_dir = fx.workspace_dir.join("projects").join(&entry_b.project_id);
    fs::write(distilled_a_dir.join("QA-HANDOFF.md"), "# Alpha QA Handoff\nPASS\n").expect("write alpha QA handoff");
    fs::write(distilled_b_dir.join("QA-HANDOFF.md"), "# Beta QA Handoff\nPASS\n").expect("write beta QA handoff");

    let md_a = fs::read_to_string(distilled_a_dir.join("MEMORY.md")).expect("read distilled A MEMORY.md");
    let qa_a = fs::read_to_string(distilled_a_dir.join("QA-HANDOFF.md")).expect("read A QA-HANDOFF.md");
    let md_b = fs::read_to_string(distilled_b_dir.join("MEMORY.md")).expect("read distilled B MEMORY.md");
    let qa_b = fs::read_to_string(distilled_b_dir.join("QA-HANDOFF.md")).expect("read B QA-HANDOFF.md");

    assert!(md_a.contains("Alpha uses hexagonal ports") && !md_a.contains("Beta uses event-sourced"));
    assert!(qa_a.contains("Alpha QA Handoff") && !qa_a.contains("Beta QA Handoff"));
    assert!(md_b.contains("Beta uses event-sourced") && !md_b.contains("Alpha uses hexagonal ports"));
    assert!(qa_b.contains("Beta QA Handoff") && !qa_b.contains("Alpha QA Handoff"));

    // External project prompt automatically loads its own `projects/<id>/MEMORY.md` without cross-contamination!
    let refreshed_prompt_a = build_chat_system_prompt(&cfg_a, "test-model", &[], true);
    assert!(refreshed_prompt_a.contains("Alpha uses hexagonal ports"));
    assert!(!refreshed_prompt_a.contains("Beta uses event-sourced"));

    // Repository directories contain only their own files (`.git`, `AGENTS.md`), zero QA/handoff clutter.
    assert!(!proj_a_dir.join("QA-HANDOFF.md").exists());
    assert!(!proj_b_dir.join("QA-HANDOFF.md").exists());
}
