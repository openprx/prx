#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use super::super::FileReadTool;
use crate::security::{AutonomyLevel, SecurityPolicy};
use crate::tools::traits::{Tool, ToolCategory, ToolSpec, ToolTier};
use serde_json::json;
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

#[test]
fn metadata_schema_and_zero_alloc_immutable_catalog_specs_hold() {
    let tmp = TempDir::new().expect("test: create temp dir");
    for acl_mode in [false, true] {
        let tool = FileReadTool::new(make_policy(tmp.path(), AutonomyLevel::Supervised), acl_mode);
        assert_eq!(tool.name(), "file_read");
        assert_eq!(tool.tier(), ToolTier::Core);
        assert_eq!(tool.categories(), &[ToolCategory::FileSystem]);

        let schema = tool.parameters_schema();
        assert!(schema["properties"]["path"].is_object());
        assert!(schema["properties"]["max_bytes"].is_object());
        assert!(
            schema["required"]
                .as_array()
                .expect("test: required array")
                .contains(&json!("path"))
        );

        let avail = tool.availability();
        assert_eq!(
            tool.catalog_availability_is_configured(),
            avail.level >= crate::capability::CapabilityAvailabilityLevel::Configured || avail.reason.trim().is_empty()
        );
        let (_, alloc_count) = crate::decision_engine::prediction::builtin::allocation_counter::count(|| {
            tool.catalog_availability_is_configured()
        });
        assert_eq!(alloc_count, 0, "availability check must not allocate");

        let owned_specs = tool.catalog_specs();
        let borrowed_specs = tool.immutable_catalog_specs().expect("test: immutable catalog specs");
        assert_eq!(borrowed_specs.len(), 1);
        assert_eq!(borrowed_specs[0].name, owned_specs[0].name);
        assert_eq!(borrowed_specs[0].description, owned_specs[0].description);
        assert_eq!(borrowed_specs[0].parameters, owned_specs[0].parameters);

        let hash_spec = |spec: &ToolSpec| {
            crate::tools::capability::fingerprint::tool_spec_fingerprint(
                &spec.name,
                &spec.description,
                &spec.parameters,
            )
        };
        assert_eq!(hash_spec(&borrowed_specs[0]), hash_spec(&owned_specs[0]));
    }
}

#[tokio::test]
async fn execute_reads_plain_empty_nested_readonly_and_max_bytes_truncated_files() {
    let tmp = TempDir::new().expect("test: create temp dir");
    tokio::fs::create_dir_all(tmp.path().join("a/b"))
        .await
        .expect("test: create nested dirs");
    tokio::fs::write(tmp.path().join("hello.txt"), "hello world")
        .await
        .expect("test: write hello.txt");
    tokio::fs::write(tmp.path().join("empty.txt"), "")
        .await
        .expect("test: write empty.txt");
    tokio::fs::write(tmp.path().join("a/b/deep.txt"), "deep payload")
        .await
        .expect("test: write deep.txt");
    tokio::fs::write(tmp.path().join("bounded.txt"), "abcdef")
        .await
        .expect("test: write bounded.txt");

    let supervised = FileReadTool::new(make_policy(tmp.path(), AutonomyLevel::Supervised), false);
    assert!(supervised.execute(json!({})).await.is_err());

    let plain = supervised
        .execute(json!({"path": "hello.txt"}))
        .await
        .expect("test: read hello.txt");
    assert!(plain.success);
    assert_eq!(plain.output, "hello world");

    let empty = supervised
        .execute(json!({"path": "empty.txt"}))
        .await
        .expect("test: read empty.txt");
    assert!(empty.success);
    assert_eq!(empty.output, "");

    let nested = supervised
        .execute(json!({"path": "a/b/deep.txt"}))
        .await
        .expect("test: read deep.txt");
    assert!(nested.success);
    assert_eq!(nested.output, "deep payload");

    let truncated = supervised
        .execute(json!({"path": "bounded.txt", "max_bytes": 3}))
        .await
        .expect("test: read bounded.txt");
    assert!(truncated.success);
    assert!(truncated.output.starts_with("abc"));
    assert!(!truncated.output.contains("def"));
    assert!(truncated.output.contains("content truncated: 3 byte limit"));

    let readonly = FileReadTool::new(make_policy(tmp.path(), AutonomyLevel::ReadOnly), false);
    let ro_read = readonly
        .execute(json!({"path": "hello.txt"}))
        .await
        .expect("test: read in ReadOnly autonomy");
    assert!(ro_read.success);
    assert_eq!(ro_read.output, "hello world");
}

#[tokio::test]
async fn execute_rejects_missing_oversized_traversal_absolute_and_symlink_escapes() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let workspace = tmp.path().join("ws");
    let external = tmp.path().join("ext");
    tokio::fs::create_dir_all(&workspace).await.expect("test: create ws");
    tokio::fs::create_dir_all(&external).await.expect("test: create ext");

    let tool = FileReadTool::new(make_policy(&workspace, AutonomyLevel::Supervised), false);

    let missing = tool
        .execute(json!({"path": "absent.txt"}))
        .await
        .expect("test: missing file returns ToolResult");
    assert!(!missing.success);
    assert!(missing.error.unwrap_or_default().contains("Failed to resolve"));

    let traversal = tool
        .execute(json!({"path": "../../../etc/passwd"}))
        .await
        .expect("test: traversal returns ToolResult");
    assert!(!traversal.success);
    assert!(traversal.error.unwrap_or_default().contains("not allowed"));

    let absolute = tool
        .execute(json!({"path": "/etc/passwd"}))
        .await
        .expect("test: absolute path returns ToolResult");
    assert!(!absolute.success);
    assert!(absolute.error.unwrap_or_default().contains("not allowed"));

    let oversized = vec![b'a'; 10 * 1024 * 1024 + 1];
    tokio::fs::write(workspace.join("oversized.bin"), &oversized)
        .await
        .expect("test: write oversized file");
    let big_res = tool
        .execute(json!({"path": "oversized.bin"}))
        .await
        .expect("test: oversized file returns ToolResult");
    assert!(!big_res.success);
    assert!(big_res.error.unwrap_or_default().contains("File too large"));

    #[cfg(unix)]
    {
        tokio::fs::write(external.join("outside.txt"), "secret")
            .await
            .expect("test: write external file");
        std::os::unix::fs::symlink(external.join("outside.txt"), workspace.join("escape.txt"))
            .expect("test: create symlink");
        let sym_res = tool
            .execute(json!({"path": "escape.txt"}))
            .await
            .expect("test: symlink escape returns ToolResult");
        assert!(!sym_res.success);
        assert!(sym_res.error.unwrap_or_default().contains("through a symlink"));
    }
}

#[tokio::test]
async fn memory_acl_blocks_protected_files_and_aliases_when_enabled_only() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let ws = tmp.path();
    tokio::fs::create_dir_all(ws.join("MeMoRy/Sub"))
        .await
        .expect("test: create mixed-case memory dir");
    tokio::fs::write(ws.join("MEMORY.md"), "root memory")
        .await
        .expect("test: write MEMORY.md");
    tokio::fs::write(ws.join("MEMORY_SNAPSHOT.md"), "snapshot")
        .await
        .expect("test: write MEMORY_SNAPSHOT.md");
    tokio::fs::write(ws.join("MeMoRy/Sub/topic.MD"), "nested topic")
        .await
        .expect("test: write nested topic");
    tokio::fs::write(ws.join("MeMoRy/brain.db"), b"sqlite")
        .await
        .expect("test: write brain.db");
    tokio::fs::write(ws.join("MeMoRy/brain.db-wal"), b"wal")
        .await
        .expect("test: write brain.db-wal");

    #[cfg(unix)]
    std::os::unix::fs::symlink(ws.join("MeMoRy/Sub/topic.MD"), ws.join("alias.md"))
        .expect("test: create alias symlink");

    let guarded = FileReadTool::new(make_policy(ws, AutonomyLevel::Supervised), true);
    let mut protected_targets = vec![
        "MEMORY.md",
        "MEMORY_SNAPSHOT.md",
        "MeMoRy/Sub/topic.MD",
        "MeMoRy/brain.db",
        "MeMoRy/brain.db-wal",
    ];
    #[cfg(unix)]
    protected_targets.push("alias.md");

    for rel in protected_targets {
        let res = guarded
            .execute(json!({"path": rel}))
            .await
            .expect("test: ACL refusal returns ToolResult");
        assert!(!res.success, "{rel} must be blocked when ACL is enabled");
        assert_eq!(
            res.error.as_deref(),
            Some("Access denied: memory files are protected by ACL policy")
        );
    }

    let unguarded = FileReadTool::new(make_policy(ws, AutonomyLevel::Supervised), false);
    for (rel, expected) in [("MEMORY.md", "root memory"), ("MeMoRy/Sub/topic.MD", "nested topic")] {
        let res = unguarded
            .execute(json!({"path": rel}))
            .await
            .expect("test: unguarded read succeeds");
        assert!(res.success);
        assert_eq!(res.output, expected);
    }
}
