#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use super::PushoverTool;
use crate::security::policy::{ApprovalGrant, RUNTIME_APPROVAL_GRANT_ARG};
use crate::security::{AutonomyLevel, SecurityPolicy, op_id};
use crate::tools::traits::{Tool, ToolCategory, ToolTier};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

fn policy_for(workspace: &Path, autonomy: AutonomyLevel) -> Arc<SecurityPolicy> {
    Arc::new(SecurityPolicy {
        autonomy,
        workspace_dir: workspace.to_path_buf(),
        ..SecurityPolicy::default()
    })
}

#[test]
fn pushover_metadata_and_schema_contract_hold() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let tool = PushoverTool::new(policy_for(tmp.path(), AutonomyLevel::Full), tmp.path().to_path_buf());

    assert_eq!(tool.name(), "pushover");
    assert!(!tool.description().is_empty(), "description must be populated");
    assert_eq!(tool.tier(), ToolTier::Standard);
    assert_eq!(tool.categories(), &[ToolCategory::Communication]);

    let schema = tool.parameters_schema();
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], json!(false));
    assert!(schema["properties"].get("message").is_some());
    assert!(schema["properties"].get("sound").is_some());
    assert_eq!(schema["properties"]["priority"]["minimum"], -2);
    assert_eq!(schema["properties"]["priority"]["maximum"], 2);

    let required = schema["required"].as_array().expect("test: required list");
    assert!(required.contains(&Value::String("message".to_owned())));
}

#[tokio::test]
async fn dotenv_loader_parses_plain_quoted_exported_and_commented_entries() {
    let tmp = TempDir::new().expect("test: create temp dir");
    fs::write(
        tmp.path().join(".env"),
        "# comment line\nexport PUSHOVER_TOKEN=\"tok_alpha\"\nPUSHOVER_USER_KEY='usr_beta'\n",
    )
    .expect("test: write .env");

    let tool = PushoverTool::new(policy_for(tmp.path(), AutonomyLevel::Full), tmp.path().to_path_buf());
    let (token, user) = tool
        .load_credentials_for_test()
        .await
        .expect("test: valid .env credentials must parse");
    assert_eq!(token, "tok_alpha");
    assert_eq!(user, "usr_beta");

    fs::write(
        tmp.path().join(".env"),
        "PUSHOVER_TOKEN=tok_inline # trailing note\nPUSHOVER_USER_KEY=usr_inline\n",
    )
    .expect("test: write inline-comment .env");
    let (inline_tok, inline_usr) = tool
        .load_credentials_for_test()
        .await
        .expect("test: inline comment should be stripped");
    assert_eq!(inline_tok, "tok_inline");
    assert_eq!(inline_usr, "usr_inline");
}

#[tokio::test]
async fn dotenv_loader_rejects_missing_file_or_incomplete_keys() {
    let missing_dir = TempDir::new().expect("test: create temp dir");
    let tool_missing = PushoverTool::new(
        policy_for(missing_dir.path(), AutonomyLevel::Full),
        missing_dir.path().to_path_buf(),
    );
    assert!(tool_missing.load_credentials_for_test().await.is_err());

    let only_user = TempDir::new().expect("test: create temp dir");
    fs::write(only_user.path().join(".env"), "PUSHOVER_USER_KEY=usr_only\n").expect("test: write .env");
    let tool_no_tok = PushoverTool::new(
        policy_for(only_user.path(), AutonomyLevel::Full),
        only_user.path().to_path_buf(),
    );
    assert!(tool_no_tok.load_credentials_for_test().await.is_err());

    let only_tok = TempDir::new().expect("test: create temp dir");
    fs::write(only_tok.path().join(".env"), "PUSHOVER_TOKEN=tok_only\n").expect("test: write .env");
    let tool_no_usr = PushoverTool::new(
        policy_for(only_tok.path(), AutonomyLevel::Full),
        only_tok.path().to_path_buf(),
    );
    assert!(tool_no_usr.load_credentials_for_test().await.is_err());
}

#[tokio::test]
async fn execute_enforces_readonly_block_and_priority_bounds() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let readonly_tool = PushoverTool::new(
        policy_for(tmp.path(), AutonomyLevel::ReadOnly),
        tmp.path().to_path_buf(),
    );
    let ro_outcome = readonly_tool
        .execute(json!({"message": "ping"}))
        .await
        .expect("test: read-only returns structured refusal");
    assert!(!ro_outcome.success);
    assert!(ro_outcome.error.unwrap_or_default().contains("read-only"));

    let full_tool = PushoverTool::new(policy_for(tmp.path(), AutonomyLevel::Full), tmp.path().to_path_buf());
    let bad_prio = full_tool
        .execute(json!({"message": "ping", "priority": 5}))
        .await
        .expect("test: invalid priority returns structured refusal");
    assert!(!bad_prio.success);
    assert!(bad_prio.error.unwrap_or_default().contains("-2..=2"));
}

#[tokio::test]
async fn side_effect_gate_requires_matching_grant_under_supervised_autonomy() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let supervised = PushoverTool::new(
        policy_for(tmp.path(), AutonomyLevel::Supervised),
        tmp.path().to_path_buf(),
    );

    let unapproved = supervised
        .execute(json!({"message": "alert"}))
        .await
        .expect("test: supervised call without grant returns gate refusal");
    assert!(!unapproved.success);
    assert!(
        unapproved
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("requires runtime approval grant"),
        "expected gate denial, got {:?}",
        unapproved.error
    );

    let operation = op_id::op_id("pushover", "notify", &[]);
    assert_eq!(operation, "pushover:notify");
    let approved = supervised
        .execute(json!({
            "message": "alert",
            RUNTIME_APPROVAL_GRANT_ARG: ApprovalGrant::for_resource_operation(
                "pushover",
                &operation,
                "test",
                None,
            ),
        }))
        .await;

    match approved {
        Ok(res) => assert!(
            !res.error
                .as_deref()
                .unwrap_or_default()
                .contains("requires runtime approval grant"),
            "matching grant must clear gate, got {:?}",
            res.error
        ),
        Err(err) => assert!(
            !err.to_string().contains("requires runtime approval grant"),
            "expected downstream missing-.env error rather than gate refusal: {err}"
        ),
    }
}
