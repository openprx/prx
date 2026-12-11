//! Durable long-term memory removal tool (`memory_forget`) with copy-sweep reporting and owner isolation.

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::memory::Memory;
use crate::memory::principal::MemoryWriteContext;
#[cfg(all(test, not(doctest)))]
use crate::security::op_id;
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel};
use crate::security::{SecurityPolicy, SideEffectGate};
use async_trait::async_trait as prx_async_trait;
use serde_json::{Map, Value as JsonValue};
use std::sync::Arc;

const MEMORY_FORGET_NAME: &str = "memory_forget";
const MEMORY_FORGET_DESCRIPTION: &str = "Remove a memory by key, with its derived copies (embeddings, index entries, autosaved copies of its value, snapshot entry). Conversation transcripts, workspace MEMORY.md text and backups are not changed. Returns whether the memory was found and removed.";
const MEMORY_FORGET_CATEGORIES: &[ToolCategory] = &[ToolCategory::Memory];

fn forget_ok_result(message: String) -> ToolResult {
    ToolResult::succeeded(message)
}

fn forget_error_result(message: String) -> ToolResult {
    ToolResult::failed(message)
}

fn build_memory_forget_schema() -> JsonValue {
    let mut key_prop = Map::new();
    key_prop.insert("type".to_owned(), JsonValue::String("string".to_owned()));
    key_prop.insert(
        "description".to_owned(),
        JsonValue::String(["The key of the memory", " to forget"].concat()),
    );

    let mut props = Map::new();
    props.insert("key".to_owned(), JsonValue::Object(key_prop));

    let mut root = Map::new();
    root.insert("type".to_owned(), JsonValue::String("object".to_owned()));
    root.insert("properties".to_owned(), JsonValue::Object(props));
    root.insert(
        "required".to_owned(),
        JsonValue::Array(vec![JsonValue::String("key".to_owned())]),
    );
    JsonValue::Object(root)
}

fn extract_forget_key(arguments: &JsonValue) -> anyhow::Result<&str> {
    arguments
        .get("key")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| anyhow::anyhow!("Missing '{}' parameter", "key"))
}

/// Native capability that deletes a keyed durable memory entry and sweeps derived autosaved copies.
pub struct DurableMemoryForgetTool {
    backend: Arc<dyn Memory>,
    policy: Arc<SecurityPolicy>,
    acl_guard: bool,
}

/// Public alias preserving `MemoryForgetTool` across registries and external callers.
pub type MemoryForgetTool = DurableMemoryForgetTool;

impl DurableMemoryForgetTool {
    #[must_use]
    pub fn new(backend: Arc<dyn Memory>, policy: Arc<SecurityPolicy>) -> Self {
        Self {
            backend,
            policy,
            acl_guard: true,
        }
    }

    /// Match the read visibility mode of `memory_recall`: when `memory.acl_enabled` is false,
    /// non-isolated in-process callers delete within their partition without an owner predicate.
    #[must_use]
    pub const fn with_acl(mut self, acl_enabled: bool) -> Self {
        self.acl_guard = acl_enabled;
        self
    }
}

/// Parse a delete [`MemoryWriteContext`] from the service-authored `_prx_scope` block.
///
/// `require_owner_match` is set separately in [`Tool::execute`] from
/// [`crate::tools::execution::scope_requires_owner_match`] so a missing or malformed
/// scope block still fails closed for isolated callers.
fn parse_scope_ctx(args: &JsonValue) -> Option<MemoryWriteContext> {
    let trusted = args
        .get("_prx_scope_vouched")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    if !trusted {
        return None;
    }

    let scope = args.get("_prx_scope").and_then(JsonValue::as_object)?;
    let channel = scope.get("channel").and_then(JsonValue::as_str).map(str::to_string);
    let chat_type = scope.get("chat_type").and_then(JsonValue::as_str).map(str::to_string);
    let chat_id = scope.get("chat_id").and_then(JsonValue::as_str).map(str::to_string);
    let sender = scope.get("sender").and_then(JsonValue::as_str).map(str::to_string);
    let workspace_id = scope
        .get("workspace_id")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    let owner_id = scope.get("owner_id").and_then(JsonValue::as_str).map(str::to_string);
    let owner_anchor = owner_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    Some(MemoryWriteContext {
        agent_partition: None,
        session_key: None,
        workspace_id,
        channel,
        chat_type,
        chat_id,
        sender_id: owner_id,
        raw_sender: sender,
        owner_id: owner_anchor,
        require_owner_match: false,
    })
}

/// Render the count-only suffix describing swept autosaved conversation copies.
fn copies_note(copies: Option<crate::memory::CopySweep>) -> String {
    let Some(copies) = copies else {
        return String::new();
    };
    let mut note = if copies.value_unreadable {
        ". Its value is sealed here, so saved conversation copies of it were not searched".to_string()
    } else if copies.value_too_short {
        ". Its value is shorter than 8 characters, so only the memory itself was forgotten; saved conversation copies were not searched".to_string()
    } else {
        format!(
            ". Removed {} saved conversation {} of its value from recall and search",
            copies.removed,
            if copies.removed == 1 { "copy" } else { "copies" }
        )
    };
    if copies.unreadable > 0 {
        note.push_str(&format!(
            "; {} sealed saved {} could not be read here and were left",
            copies.unreadable,
            if copies.unreadable == 1 { "copy" } else { "copies" }
        ));
    }
    note.push('.');
    note
}

#[prx_async_trait]
impl Tool for DurableMemoryForgetTool {
    fn name(&'_ self) -> &'_ str {
        MEMORY_FORGET_NAME
    }

    fn description(&'_ self) -> &'_ str {
        MEMORY_FORGET_DESCRIPTION
    }

    fn parameters_schema(&'_ self) -> JsonValue {
        build_memory_forget_schema()
    }

    async fn execute(&self, arguments: JsonValue) -> anyhow::Result<ToolResult> {
        let active_view = crate::memory::active_view::current();
        let is_base_read = active_view.is_none();
        let memory = active_view.unwrap_or_else(|| Arc::clone(&self.backend));
        let target_key = extract_forget_key(&arguments)?;

        let operation_name = crate::security::approval_operation::memory_delete_operation(
            arguments.get("_prx_principal").and_then(JsonValue::as_str),
            target_key,
        );
        let approval_grant = ApprovalGrant::from_runtime_args(self.name(), &arguments);
        if let Err(gate_denial) = SideEffectGate::new(&crate::tools::effective_autonomy::call_policy(&self.policy))
            .authorize_resource_operation(
                self.name(),
                &operation_name,
                ResourceRiskLevel::High,
                approval_grant.as_ref(),
            )
        {
            return Ok(forget_error_result(gate_denial));
        }

        let isolated = crate::tools::execution::scope_requires_owner_match(&arguments);
        let partition = crate::tools::execution::trusted_scope_read_partition(&arguments)?;
        let mut scope_ctx = parse_scope_ctx(&arguments);
        let in_partition = !isolated && !self.acl_guard && partition.is_some();
        if isolated || partition.is_some() {
            let mut context = scope_ctx.unwrap_or_default();
            context.require_owner_match = isolated;
            context.agent_partition = partition;
            scope_ctx = Some(context);
        }

        let forget_outcome = if is_base_read && crate::memory::is_ramflux_scoped_key(target_key) {
            Ok(crate::memory::ForgetReport::default())
        } else {
            memory
                .forget_reporting(target_key, scope_ctx.as_ref(), in_partition)
                .await
        };

        match forget_outcome {
            Ok(report) if report.removed => {
                let sweep_suffix = copies_note(report.copies);
                Ok(forget_ok_result(
                    ["Forgot memory: ", target_key, &sweep_suffix].concat(),
                ))
            }
            Ok(_) => Ok(forget_ok_result(["No memory found with key: ", target_key].concat())),
            Err(forget_err) => Ok(forget_error_result(
                ["Failed to forget memory: ", &forget_err.to_string()].concat(),
            )),
        }
    }

    fn tier(&'_ self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&'_ self) -> &'static [ToolCategory] {
        MEMORY_FORGET_CATEGORIES
    }
}

#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::memory::{MemoryCategory, SqliteMemory};
    use crate::security::{AutonomyLevel, SecurityPolicy};
    use core::prelude::v1::test as unit_test;
    use serde_json::json;
    use tempfile::TempDir;

    fn default_policy() -> Arc<SecurityPolicy> {
        Arc::from(SecurityPolicy::default())
    }

    fn supervised_high_risk_policy() -> Arc<SecurityPolicy> {
        let mut policy = SecurityPolicy::default();
        policy.autonomy = AutonomyLevel::Supervised;
        Arc::new(policy)
    }

    fn open_sqlite_fixture() -> (TempDir, Arc<dyn Memory>) {
        let dir = TempDir::new().expect("test: create temp dir");
        let sqlite = SqliteMemory::new(dir.path()).expect("test: open sqlite memory");
        let handle: Arc<dyn Memory> = Arc::new(sqlite);
        (dir, handle)
    }

    fn approved_forget_args(key: &str) -> JsonValue {
        let key_ref = op_id::fingerprint16(key);
        let operation = op_id::op_id("memory_forget", "delete", &["default", &key_ref]);
        json!({
            "key": key,
            crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG: ApprovalGrant::for_resource_operation(
                "memory_forget",
                &operation,
                "test",
                None,
            )
        })
    }

    #[unit_test]
    fn memory_forget_metadata_and_parameter_contract() {
        let (_dir, backend) = open_sqlite_fixture();
        let forget_tool = MemoryForgetTool::new(backend, default_policy());
        assert_eq!(
            forget_tool.name(),
            MEMORY_FORGET_NAME,
            "tool name must remain memory_forget"
        );
        let contract = forget_tool.parameters_schema();
        assert!(
            contract["properties"]["key"].is_object(),
            "key property must be declared"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn forget_deletes_existing_memory_entry() {
        let (_dir, backend) = open_sqlite_fixture();
        let seeded = backend
            .store("ephemeral_item", "scratch text", MemoryCategory::Conversation, None)
            .await;
        seeded.expect("test: seed ephemeral_item");

        let forget_tool = MemoryForgetTool::new(Arc::clone(&backend), supervised_high_risk_policy());
        let outcome = forget_tool
            .execute(approved_forget_args("ephemeral_item"))
            .await
            .expect("test: execute forget");
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(
            outcome.output.contains("Forgot"),
            "output must confirm deletion: {}",
            outcome.output
        );
        assert!(
            backend
                .get("ephemeral_item")
                .await
                .expect("test: lookup after delete")
                .is_none(),
            "deleted row must be absent"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn forget_reports_missing_key_without_failing() {
        let (_dir, backend) = open_sqlite_fixture();
        let forget_tool = MemoryForgetTool::new(backend, supervised_high_risk_policy());
        let outcome = forget_tool
            .execute(approved_forget_args("absent_key"))
            .await
            .expect("test: forget absent key");
        assert!(outcome.success, "absent key remains a successful tool call");
        assert!(
            outcome.output.contains("No memory found"),
            "output must report missing key: {}",
            outcome.output
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn forget_denies_cross_scope_delete() {
        let dir = TempDir::new().expect("test: temp dir");
        let mem = Arc::new(SqliteMemory::new_with_path(dir.path().join("brain.db")).expect("test: open db"));
        let owner_ctx = MemoryWriteContext {
            agent_partition: None,
            session_key: None,
            workspace_id: Some("workspace-a".into()),
            channel: Some("telegram".into()),
            chat_type: Some("private".into()),
            chat_id: Some("dm-user-a".into()),
            sender_id: None,
            raw_sender: Some("user_a".into()),
            owner_id: None,
            require_owner_match: false,
        };
        mem.store_with_context(
            "user-a-private",
            "User A private note",
            MemoryCategory::Conversation,
            None,
            Some(&owner_ctx),
        )
        .await
        .expect("test: store scoped row");

        let forget_tool = MemoryForgetTool::new(mem.clone(), supervised_high_risk_policy());
        let mut args = approved_forget_args("user-a-private");
        args["_prx_scope_vouched"] = json!(true);
        args["_prx_scope"] = json!({
            "sender": "user_b",
            "channel": "telegram",
            "chat_type": "private",
            "chat_id": "dm-user-b"
        });
        let outcome = forget_tool.execute(args).await.expect("test: cross-scope delete");

        assert!(outcome.success, "cross-scope refusal uses ordinary missing-key reply");
        assert!(
            outcome.output.contains("No memory found"),
            "cross-scope caller must not observe row removal"
        );
        assert!(mem.get("user-a-private").await.expect("test: check row").is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn forget_allows_same_scope_delete() {
        let dir = TempDir::new().expect("test: temp dir");
        let mem = Arc::new(SqliteMemory::new_with_path(dir.path().join("brain.db")).expect("test: open db"));
        let owner_ctx = MemoryWriteContext {
            agent_partition: None,
            session_key: None,
            workspace_id: Some("workspace-a".into()),
            channel: Some("telegram".into()),
            chat_type: Some("private".into()),
            chat_id: Some("dm-user-a".into()),
            sender_id: None,
            raw_sender: Some("user_a".into()),
            owner_id: None,
            require_owner_match: false,
        };
        mem.store_with_context(
            "user-a-private",
            "User A private note",
            MemoryCategory::Conversation,
            None,
            Some(&owner_ctx),
        )
        .await
        .expect("test: store scoped row");

        let forget_tool = MemoryForgetTool::new(mem.clone(), supervised_high_risk_policy());
        let mut args = approved_forget_args("user-a-private");
        args["_prx_scope_vouched"] = json!(true);
        args["_prx_scope"] = json!({
            "sender": "user_a",
            "channel": "telegram",
            "chat_type": "private",
            "chat_id": "dm-user-a"
        });
        let outcome = forget_tool.execute(args).await.expect("test: same-scope delete");

        assert!(outcome.success, "{:?}", outcome.error);
        assert!(outcome.output.contains("Forgot"));
        assert!(mem.get("user-a-private").await.expect("test: check deleted").is_none());
    }

    // ── R-B1d D-1: the isolation bit reaches the delete ──────────

    const OWNER_A: &str = "owner:ws-isolation:agent:issuer-a.example:shared-subject";
    const OWNER_B: &str = "owner:ws-isolation:agent:issuer-b.example:shared-subject";

    fn isolated_args(key: &str, owner_id: &str, isolated: bool) -> JsonValue {
        let mut args = approved_forget_args(key);
        args["_prx_scope_vouched"] = json!(true);
        args["_prx_scope"] = json!({
            "owner_id": owner_id,
            "sender": "shared-subject",
            "channel": "mcp",
            "chat_type": "gateway",
            "chat_id": "mcp:shared-subject",
            "workspace_id": "ws-isolation",
        });
        if isolated {
            args["_prx_scope"]["owner_isolated"] = json!(true);
        }
        args
    }

    async fn seed_owned(mem: &Arc<SqliteMemory>, owner_id: &str, key: &str) {
        let context = MemoryWriteContext {
            agent_partition: None,
            session_key: None,
            workspace_id: Some("ws-isolation".into()),
            channel: Some("mcp".into()),
            chat_type: Some("gateway".into()),
            chat_id: Some("mcp:shared-subject".into()),
            sender_id: Some(owner_id.to_string()),
            raw_sender: Some("shared-subject".into()),
            owner_id: Some(owner_id.to_string()),
            require_owner_match: false,
        };
        mem.store_with_context(
            key,
            "first issuer note",
            MemoryCategory::Conversation,
            None,
            Some(&context),
        )
        .await
        .expect("test: store an owner-attributed row");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_owner_isolated_delete_cannot_reach_another_owners_row() {
        let dir = TempDir::new().expect("test: temp dir");
        let mem = Arc::new(SqliteMemory::new_with_path(dir.path().join("brain.db")).expect("test: open db"));
        seed_owned(&mem, OWNER_A, "issuer-a-note").await;

        let tool = MemoryForgetTool::new(mem.clone(), supervised_high_risk_policy());
        let refused = tool
            .execute(isolated_args("issuer-a-note", OWNER_B, true))
            .await
            .expect("test: isolated delete");
        assert!(refused.success, "the refusal is the ordinary no-entry answer");
        assert!(refused.output.contains("No memory found"));
        assert!(
            mem.get("issuer-a-note").await.expect("test: check row").is_some(),
            "an owner-isolated caller must not delete another owner's row"
        );

        let removed = tool
            .execute(isolated_args("issuer-a-note", OWNER_A, true))
            .await
            .expect("test: isolated delete by the owner");
        assert!(removed.output.contains("Forgot"));
        assert!(mem.get("issuer-a-note").await.expect("test: check removed").is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_non_isolated_delete_keeps_the_historical_scope() {
        let dir = TempDir::new().expect("test: temp dir");
        let mem = Arc::new(SqliteMemory::new_with_path(dir.path().join("brain.db")).expect("test: open db"));
        seed_owned(&mem, OWNER_A, "issuer-a-note").await;

        let tool = MemoryForgetTool::new(mem.clone(), supervised_high_risk_policy());
        let removed = tool
            .execute(isolated_args("issuer-a-note", OWNER_B, false))
            .await
            .expect("test: non-isolated delete");
        assert!(
            removed.output.contains("Forgot"),
            "without the isolation marker the historical channel/sender scope still applies: {}",
            removed.output
        );
        assert!(mem.get("issuer-a-note").await.expect("test: check removed").is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_owner_isolated_delete_without_an_owner_id_removes_nothing() {
        let dir = TempDir::new().expect("test: temp dir");
        let mem = Arc::new(SqliteMemory::new_with_path(dir.path().join("brain.db")).expect("test: open db"));
        seed_owned(&mem, OWNER_A, "issuer-a-note").await;

        let tool = MemoryForgetTool::new(mem.clone(), supervised_high_risk_policy());
        for blank in ["", "   "] {
            let refused = tool
                .execute(isolated_args("issuer-a-note", blank, true))
                .await
                .expect("test: isolated delete with no owner id");
            assert!(refused.output.contains("No memory found"), "owner {blank:?}");
        }
        assert!(mem.get("issuer-a-note").await.expect("test: check row").is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_call_without_a_trusted_scope_still_reaches_the_unscoped_delete() {
        let dir = TempDir::new().expect("test: temp dir");
        let mem = Arc::new(SqliteMemory::new_with_path(dir.path().join("brain.db")).expect("test: open db"));
        seed_owned(&mem, OWNER_A, "issuer-a-note").await;

        let tool = MemoryForgetTool::new(mem.clone(), supervised_high_risk_policy());
        let removed = tool
            .execute(approved_forget_args("issuer-a-note"))
            .await
            .expect("test: untrusted-scope delete");
        assert!(removed.output.contains("Forgot"), "{}", removed.output);
        assert!(mem.get("issuer-a-note").await.expect("test: check removed").is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn forget_errors_when_key_argument_is_missing() {
        let (_dir, backend) = open_sqlite_fixture();
        let forget_tool = MemoryForgetTool::new(backend, default_policy());
        let missing = forget_tool.execute(json!({})).await;
        assert!(missing.is_err(), "omitting required key must fail");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn readonly_autonomy_denies_memory_forget_deletes() {
        let (_dir, backend) = open_sqlite_fixture();
        let seeded = backend
            .store("protected_row", "keep intact", MemoryCategory::Conversation, None)
            .await;
        seeded.expect("test: seed protected_row");
        let mut ro_policy = SecurityPolicy::default();
        ro_policy.autonomy = AutonomyLevel::ReadOnly;
        let forget_tool = MemoryForgetTool::new(Arc::clone(&backend), Arc::new(ro_policy));

        let ro_args = json!({"key": "protected_row"});
        let del_res = forget_tool.execute(ro_args).await;
        let outcome = del_res.expect("test: readonly delete");
        assert!(!outcome.success, "ReadOnly mode must deny memory_forget");
        assert!(
            outcome.error.as_deref().unwrap_or("").contains("read-only mode"),
            "denial message must mention read-only mode"
        );
        assert!(
            backend.get("protected_row").await.expect("test: check row").is_some(),
            "denied delete must leave row intact"
        );
    }
}
