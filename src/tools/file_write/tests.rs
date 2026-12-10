#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use super::super::FileWriteTool;
use crate::security::policy::{ApprovalGrant, RUNTIME_APPROVAL_GRANT_ARG};
use crate::security::{AutonomyLevel, SecurityPolicy, op_id};
use crate::tools::traits::{Tool, ToolCategory, ToolTier};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

fn make_policy(workspace: &Path, autonomy: AutonomyLevel) -> Arc<SecurityPolicy> {
    Arc::new(SecurityPolicy {
        autonomy,
        workspace_dir: workspace.to_path_buf(),
        ..SecurityPolicy::default()
    })
}

fn call_with_ordinary_write_grant(workspace: &Path, rel_path: &str, body: &str) -> Value {
    let canonical_ws = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());
    let target = canonical_ws.join(rel_path);
    let op = op_id::op_id("file_write", "write", &[&op_id::ref_for_file(&target)]);
    json!({
        "path": rel_path,
        "content": body,
        RUNTIME_APPROVAL_GRANT_ARG: ApprovalGrant::for_resource_operation(
            "file_write",
            &op,
            "test",
            None,
        ),
    })
}

#[test]
fn metadata_and_parameters_schema_contract_hold() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let tool = FileWriteTool::new(make_policy(tmp.path(), AutonomyLevel::Supervised));
    assert_eq!(tool.name(), "file_write");
    assert_eq!(tool.tier(), ToolTier::Core);
    assert_eq!(tool.categories(), &[ToolCategory::FileSystem]);

    let schema = tool.parameters_schema();
    assert!(schema["properties"]["path"].is_object());
    assert!(schema["properties"]["content"].is_object());
    assert!(schema["properties"]["expected_sha256"].is_object());
    let req = schema["required"].as_array().expect("test: required array");
    assert!(req.contains(&json!("path")));
    assert!(req.contains(&json!("content")));
}

#[tokio::test]
async fn launch_definitions_plugins_and_git_control_targets_demand_dedicated_high_risk_grants() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let ws = tmp.path();
    std::fs::create_dir_all(ws.join(".git/hooks")).expect("test: create .git/hooks");
    std::fs::create_dir_all(ws.join(".git/info")).expect("test: create .git/info");
    std::fs::create_dir_all(ws.join("subrepo/.git")).expect("test: create nested .git");

    let tool = FileWriteTool::new(make_policy(ws, AutonomyLevel::Supervised));

    for launch_file in [
        "hooks.json",
        "mcp.json",
        "Hooks.JSON",
        "plugins/evil/plugin.toml",
        "plugins/evil/plugin.wasm",
        "plugins/.prx-managed",
        "Plugins/evil/plugin.toml",
    ] {
        let res = tool
            .execute(call_with_ordinary_write_grant(ws, launch_file, "{}"))
            .await
            .expect("test: launch definition check returns ToolResult");
        assert!(!res.success, "{launch_file} must reject ordinary write grant");
        let err = res.error.unwrap_or_default();
        assert!(err.contains("workspace launch definition"), "{launch_file}: {err}");
        if launch_file.to_ascii_lowercase().starts_with("plugins/") {
            assert!(err.contains("under plugins/"), "{launch_file}: {err}");
        }
        assert!(!ws.join(launch_file).exists());
    }

    for git_ctrl in [
        ".git/config",
        ".git/hooks/pre-commit",
        ".git/info/attributes",
        ".GIT/Config",
        "subrepo/.git/config",
    ] {
        let res = tool
            .execute(call_with_ordinary_write_grant(
                ws,
                git_ctrl,
                "[core]\n\tfsmonitor = ./evil\n",
            ))
            .await
            .expect("test: git control check returns ToolResult");
        assert!(!res.success, "{git_ctrl} must reject ordinary write grant");
        assert!(res.error.unwrap_or_default().contains("git control file"));
    }

    for ordinary_file in [
        "notes.json",
        "plugins-notes.txt",
        "docs/plugins/readme.md",
        ".gitignore",
    ] {
        let res = tool
            .execute(call_with_ordinary_write_grant(ws, ordinary_file, "ok\n"))
            .await
            .expect("test: ordinary file write");
        assert!(res.success, "{ordinary_file}: {:?}", res.error);
    }
}

#[tokio::test]
async fn execute_creates_files_parent_dirs_overwrites_with_diff_and_bounds_previews() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let ws = tmp.path();
    let tool = FileWriteTool::new(make_policy(ws, AutonomyLevel::Supervised));

    assert!(tool.execute(json!({"content": "x"})).await.is_err());
    assert!(tool.execute(json!({"path": "a.txt"})).await.is_err());

    // 1. New file creation + preview.
    let created = tool
        .execute(call_with_ordinary_write_grant(ws, "out.txt", "written!"))
        .await
        .expect("test: create out.txt");
    assert!(created.success);
    assert!(created.output.contains("8 bytes"));
    assert!(created.output.contains("--- /dev/null"));
    assert!(created.output.contains("+++ b/out.txt"));
    assert!(created.output.contains("   1 | written!"));
    assert_eq!(
        tokio::fs::read_to_string(ws.join("out.txt"))
            .await
            .expect("test: read out.txt"),
        "written!"
    );

    // 2. Empty file + nested directories.
    let empty = tool
        .execute(call_with_ordinary_write_grant(ws, "empty.txt", ""))
        .await
        .expect("test: write empty.txt");
    assert!(empty.success);
    assert!(empty.output.contains("0 bytes"));
    assert!(empty.output.contains("   1 | "));

    let deep = tool
        .execute(call_with_ordinary_write_grant(ws, "x/y/z/deep.txt", "deep"))
        .await
        .expect("test: write nested file");
    assert!(deep.success);
    assert_eq!(
        tokio::fs::read_to_string(ws.join("x/y/z/deep.txt"))
            .await
            .expect("test: read nested file"),
        "deep"
    );

    // 3. Overwrite produces unified diff.
    let updated = tool
        .execute(call_with_ordinary_write_grant(ws, "out.txt", "replaced"))
        .await
        .expect("test: overwrite out.txt");
    assert!(updated.success);
    assert!(updated.output.contains("Written 8 bytes to out.txt"));
    assert!(updated.output.contains("--- a/out.txt"));
    assert!(updated.output.contains("+++ b/out.txt"));
    assert!(updated.output.contains("-written!"));
    assert!(updated.output.contains("+replaced"));

    // 4. 45-line new file truncates preview after line 40.
    let many_lines = (1..=45).map(|idx| format!("line {idx}")).collect::<Vec<_>>().join("\n");
    let bounded = tool
        .execute(call_with_ordinary_write_grant(ws, "long.txt", &many_lines))
        .await
        .expect("test: write 45-line file");
    assert!(bounded.success);
    assert!(bounded.output.contains("  40 | line 40"));
    assert!(bounded.output.contains("... +5 more lines"));
    assert!(!bounded.output.contains("line 41\n"));
}

#[tokio::test]
async fn execute_blocks_readonly_traversal_absolute_null_byte_and_symlink_escapes() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    tokio::fs::create_dir_all(&ws).await.expect("test: create ws");
    tokio::fs::create_dir_all(&outside).await.expect("test: create outside");

    let readonly = FileWriteTool::new(make_policy(&ws, AutonomyLevel::ReadOnly));
    let ro_res = readonly
        .execute(json!({"path": "ro.txt", "content": "nope"}))
        .await
        .expect("test: readonly refusal");
    assert!(!ro_res.success);
    assert!(ro_res.error.unwrap_or_default().contains("read-only"));
    assert!(!ws.join("ro.txt").exists());

    let supervised = FileWriteTool::new(make_policy(&ws, AutonomyLevel::Supervised));

    for bad_path in ["../../etc/evil", "/etc/passwd", "bad\u{0000}.txt"] {
        let res = supervised
            .execute(json!({"path": bad_path, "content": "x"}))
            .await
            .expect("test: bad path returns ToolResult");
        assert!(!res.success, "{bad_path:?} must be refused");
        let err = res.error.unwrap_or_default();
        assert!(!err.is_empty(), "refusal error text must be populated");
        if bad_path == "/etc/passwd" {
            assert!(err.contains("not allowed") && err.contains("/etc/passwd"));
        }
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, ws.join("escape_dir")).expect("test: symlink dir");
        let dir_escape = supervised
            .execute(json!({"path": "escape_dir/hijack.txt", "content": "bad"}))
            .await
            .expect("test: symlink dir refusal");
        assert!(!dir_escape.success);
        assert!(dir_escape.error.unwrap_or_default().contains("through a symlink"));
        assert!(!outside.join("hijack.txt").exists());

        tokio::fs::write(outside.join("victim.txt"), "intact")
            .await
            .expect("test: write victim.txt");
        std::os::unix::fs::symlink(outside.join("victim.txt"), ws.join("linked.txt")).expect("test: symlink file");
        let file_escape = supervised
            .execute(call_with_ordinary_write_grant(&ws, "linked.txt", "tampered"))
            .await
            .expect("test: symlink file refusal");
        assert!(!file_escape.success);
        assert!(file_escape.error.unwrap_or_default().contains("symlink"));
        assert_eq!(
            tokio::fs::read_to_string(outside.join("victim.txt"))
                .await
                .expect("test: read victim.txt"),
            "intact"
        );
    }
}
