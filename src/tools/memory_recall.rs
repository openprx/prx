//! Ranked long-term memory query tool (`memory_recall`) with project scoping and principal ACL filtering.

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::memory::principal::MemoryWriteContext;
use crate::memory::{Memory, MemoryEntry, MemoryReadMode};
use async_trait::async_trait as prx_async_trait;
use serde_json::{Map, Value as JsonValue};
use std::fmt::Write as _;
use std::sync::Arc;

const MEMORY_RECALL_NAME: &str = "memory_recall";
const MEMORY_RECALL_DESCRIPTION: &str = "Retrieve saved facts, preferences, or context from durable long-term memory by search query. Returns stored content ranked by relevance (scoped to active project + global by default; set cross_project=true for all projects); use memory_get for a known exact key.";
const MEMORY_RECALL_CATEGORIES: &[ToolCategory] = &[ToolCategory::Memory];
const DEFAULT_RECALL_LIMIT: usize = 5;

fn recall_ok_result(body: String) -> ToolResult {
    ToolResult::succeeded(body)
}

fn recall_error_result(message: String) -> ToolResult {
    ToolResult::failed(message)
}

fn typed_schema_field(json_type: &str, summary: &str) -> JsonValue {
    let mut obj = Map::new();
    obj.insert("type".to_owned(), JsonValue::String(json_type.to_owned()));
    obj.insert("description".to_owned(), JsonValue::String(summary.to_owned()));
    JsonValue::Object(obj)
}

fn build_memory_recall_schema() -> JsonValue {
    let mut props = Map::new();
    props.insert(
        "query".to_owned(),
        typed_schema_field("string", "Keywords or phrase to search for in durable memory"),
    );
    props.insert(
        "limit".to_owned(),
        typed_schema_field("integer", ["Max results to return", " (default: 5)"].concat().as_str()),
    );
    props.insert(
        "session_id".to_owned(),
        typed_schema_field(
            "string",
            "Optional session scope; required as self_system for reserved router/ queries",
        ),
    );
    props.insert(
        "cross_project".to_owned(),
        typed_schema_field(
            "boolean",
            "Search across all projects in this workspace with [project:<id>] provenance labels (default: false)",
        ),
    );
    props.insert(
        "project_id".to_owned(),
        typed_schema_field("string", "Optional explicit project_id override (e.g. 'proj-...')"),
    );

    let mut root = Map::new();
    root.insert("type".to_owned(), JsonValue::String("object".to_owned()));
    root.insert("properties".to_owned(), JsonValue::Object(props));
    root.insert(
        "required".to_owned(),
        JsonValue::Array(vec![JsonValue::String("query".to_owned())]),
    );
    JsonValue::Object(root)
}

fn extract_recall_query(arguments: &JsonValue) -> anyhow::Result<&str> {
    arguments
        .get("query")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| anyhow::anyhow!("Missing '{}' parameter", "query"))
}

fn resolve_recall_limit(arguments: &JsonValue) -> usize {
    arguments
        .get("limit")
        .and_then(JsonValue::as_u64)
        .map_or(DEFAULT_RECALL_LIMIT, |raw| usize::try_from(raw).unwrap_or(usize::MAX))
}

fn render_recalled_entries(matches: &[MemoryEntry]) -> String {
    if matches.is_empty() {
        return ["No memories found ", "matching that query."].concat();
    }
    let count = matches.len();
    let mut buffer = String::new();
    let _ = writeln!(buffer, "Found {count} memories:");
    for item in matches {
        let score_suffix = item.score.map_or_else(String::new, |pct| format!(" [{pct:.0}%]"));
        let _ = writeln!(
            buffer,
            "- key: {}\n  category: {}\n  content: {}{score_suffix}",
            item.key, item.category, item.content
        );
    }
    buffer
}

/// Construct an owner-scoped [`MemoryWriteContext`] from the runtime-injected `_prx_scope` envelope.
///
/// Untrusted model-supplied scope fields are ignored. When no trusted scope exists, returns `None`
/// so ACL-enabled recall falls back to an empty anonymous principal context.
fn parse_scope_ctx(args: &JsonValue) -> Option<MemoryWriteContext> {
    let trusted = args
        .get("_prx_scope_vouched")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    if !trusted {
        return None;
    }
    let scope = args.get("_prx_scope").and_then(JsonValue::as_object)?;
    let str_field = |key: &str| {
        scope
            .get(key)
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let owner_id = str_field("owner_id");
    Some(MemoryWriteContext {
        agent_partition: None,
        session_key: None,
        workspace_id: str_field("workspace_id"),
        channel: str_field("channel"),
        chat_type: str_field("chat_type"),
        chat_id: str_field("chat_id"),
        sender_id: owner_id.clone().or_else(|| str_field("sender_id")),
        raw_sender: str_field("sender").or_else(|| str_field("raw_sender")),
        owner_id,
        require_owner_match: false,
    })
}

/// Native capability that searches durable memory entries ranked by relevance.
pub struct DurableMemoryRecallTool {
    backend: Arc<dyn Memory>,
    acl_guard: bool,
}

/// Public alias preserving `MemoryRecallTool` across registries and external callers.
pub type MemoryRecallTool = DurableMemoryRecallTool;

impl DurableMemoryRecallTool {
    #[must_use]
    pub fn new(backend: Arc<dyn Memory>, acl_enabled: bool) -> Self {
        Self {
            backend,
            acl_guard: acl_enabled,
        }
    }
}

#[prx_async_trait]
impl Tool for DurableMemoryRecallTool {
    fn name(&'_ self) -> &'_ str {
        MEMORY_RECALL_NAME
    }

    fn description(&'_ self) -> &'_ str {
        MEMORY_RECALL_DESCRIPTION
    }

    fn parameters_schema(&'_ self) -> JsonValue {
        build_memory_recall_schema()
    }

    async fn execute(&self, arguments: JsonValue) -> anyhow::Result<ToolResult> {
        let active_view = crate::memory::active_view::current();
        let is_base_read = active_view.is_none();
        let base_memory = active_view.unwrap_or_else(|| Arc::clone(&self.backend));
        let cross_project = arguments
            .get("cross_project")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let explicit_pid = arguments
            .get("project_id")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let effective_pid = explicit_pid.or_else(|| super::memory_store::trusted_scope_project_id(&arguments));
        let scoped_memory = if cross_project {
            base_memory
                .with_project_scope(crate::memory::project_scope::ProjectScopeMode::CrossProject {
                    active_project_id: effective_pid,
                })
                .unwrap_or(base_memory)
        } else {
            crate::memory::project_scope::apply_project_id(&base_memory, effective_pid.as_deref())
        };

        let search_text = extract_recall_query(&arguments)?;
        let session_id = arguments
            .get("session_id")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if search_text.starts_with("router/") && session_id != Some(crate::self_system::SELF_SYSTEM_SESSION_ID) {
            return Ok(recall_error_result(
                "router/ memory requires session_id=\"self_system\"".to_owned(),
            ));
        }

        let max_items = resolve_recall_limit(&arguments);
        let isolated = crate::tools::execution::scope_requires_owner_match(&arguments);
        let partition = crate::tools::execution::trusted_scope_read_partition(&arguments)?;

        let query_outcome = if self.acl_guard || isolated {
            let mut scope_ctx = parse_scope_ctx(&arguments).unwrap_or_default();
            scope_ctx.require_owner_match = isolated;
            scope_ctx.agent_partition = partition;
            scoped_memory
                .recall_with_context(search_text, max_items, session_id, Some(&scope_ctx))
                .await
        } else if let Some(active_partition) = partition {
            let mut scope_ctx = parse_scope_ctx(&arguments).unwrap_or_default();
            scope_ctx.agent_partition = Some(active_partition);
            scoped_memory
                .recall_with_context_mode(
                    search_text,
                    max_items,
                    session_id,
                    Some(&scope_ctx),
                    MemoryReadMode::Observe,
                )
                .await
        } else {
            scoped_memory.recall(search_text, max_items, session_id).await
        };

        let filtered = query_outcome.map(|mut rows| {
            if is_base_read {
                rows.retain(|row| !crate::memory::is_ramflux_scoped_key(&row.key));
            }
            rows
        });

        match filtered {
            Ok(rows) => Ok(recall_ok_result(render_recalled_entries(&rows))),
            Err(recall_err) => Ok(recall_error_result(
                ["Memory recall failed: ", &recall_err.to_string()].concat(),
            )),
        }
    }

    fn tier(&'_ self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&'_ self) -> &'static [ToolCategory] {
        MEMORY_RECALL_CATEGORIES
    }
}

#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::memory::{MemoryCategory, SqliteMemory};
    use core::prelude::v1::test as unit_test;
    use serde_json::json;
    use tempfile::TempDir;

    fn open_sqlite_fixture() -> (TempDir, Arc<dyn Memory>) {
        let dir = TempDir::new().expect("test: create temp dir");
        let sqlite = SqliteMemory::new(dir.path()).expect("test: open sqlite memory");
        let handle: Arc<dyn Memory> = Arc::new(sqlite);
        (dir, handle)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn empty_store_reports_no_matching_memories() {
        let (_dir, backend) = open_sqlite_fixture();
        let recall_tool = MemoryRecallTool::new(backend, false);
        let outcome = recall_tool
            .execute(json!({"query": "unmatched_token"}))
            .await
            .expect("test: execute empty recall");
        assert!(outcome.success, "empty recall must still succeed");
        assert!(
            outcome.output.contains("No memories found"),
            "empty output must report absence of matches"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recall_locates_relevant_seeded_entry() {
        let (_dir, backend) = open_sqlite_fixture();
        let seed_a = backend
            .store("stack_choice", "Runtime prefers Rust async", MemoryCategory::Core, None)
            .await;
        seed_a.expect("test: seed stack_choice");
        let seed_b = backend
            .store("region_zone", "Deployment zone UTC+4", MemoryCategory::Core, None)
            .await;
        seed_b.expect("test: seed region_zone");

        let recall_tool = MemoryRecallTool::new(backend, false);
        let outcome = recall_tool
            .execute(json!({"query": "Rust"}))
            .await
            .expect("test: execute matching recall");
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(outcome.output.contains("Rust"), "matched content must appear");
        assert!(outcome.output.contains("Found 1"), "exact match count expected");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recall_caps_returned_entries_at_requested_limit() {
        let (_dir, backend) = open_sqlite_fixture();
        for idx in 0..10_u32 {
            let entry_key = format!("fact_{idx}");
            let entry_text = format!("Rust architecture note {idx}");
            let seeded = backend.store(&entry_key, &entry_text, MemoryCategory::Core, None).await;
            seeded.expect("test: seed numbered row");
        }

        let recall_tool = MemoryRecallTool::new(backend, false);
        let outcome = recall_tool
            .execute(json!({"query": "Rust", "limit": 3}))
            .await
            .expect("test: execute bounded recall");
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(
            outcome.output.contains("Found 3"),
            "output must cap matches at limit=3: {}",
            outcome.output
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recall_errors_when_query_argument_is_missing() {
        let (_dir, backend) = open_sqlite_fixture();
        let recall_tool = MemoryRecallTool::new(backend, false);
        let missing = recall_tool.execute(json!({})).await;
        assert!(missing.is_err(), "omitting required query must fail");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recall_acl_mode_performs_owner_scoped_lookup_without_legacy_disable_error() {
        let (_dir, backend) = open_sqlite_fixture();
        let recall_tool = MemoryRecallTool::new(backend, true);
        let outcome = recall_tool
            .execute(json!({"query": "Rust"}))
            .await
            .expect("test: execute ACL-scoped recall");
        assert!(outcome.success, "ACL recall should succeed, not be disabled");
        assert!(
            outcome.error.as_deref().is_none_or(|msg| !msg.contains("disabled")),
            "ACL recall must not return the legacy disabled error"
        );
        assert!(
            outcome.output.contains("No memories found"),
            "anonymous scoped lookup over empty store reports no matches"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_owner_isolated_recall_is_scoped_with_the_acl_flag_off() {
        let (_dir, backend) = open_sqlite_fixture();
        backend
            .store("unowned_pref", "Operator prefers Rust", MemoryCategory::Core, None)
            .await
            .expect("test: seed unattributed row");

        let recall_tool = MemoryRecallTool::new(backend, false);
        let scoped_payload = json!({
            "query": "Rust",
            "_prx_scope_vouched": true,
            "_prx_scope": {
                "channel": "mcp",
                "chat_type": "gateway",
                "chat_id": "mcp:shared-subject",
                "sender": "shared-subject",
                "owner_id": "owner:ws:agent:issuer-a.example:shared-subject",
                "owner_isolated": true
            }
        });
        let outcome = recall_tool
            .execute(scoped_payload)
            .await
            .expect("test: execute owner-isolated recall");

        assert!(outcome.success);
        assert!(
            outcome.output.contains("No memories found"),
            "an unattributed row must not reach an owner-isolated caller: {}",
            outcome.output
        );
    }

    #[unit_test]
    fn memory_recall_metadata_and_parameter_contract() {
        let (_dir, backend) = open_sqlite_fixture();
        let recall_tool = MemoryRecallTool::new(backend, false);
        assert_eq!(
            recall_tool.name(),
            MEMORY_RECALL_NAME,
            "tool name must remain memory_recall"
        );
        let schema = recall_tool.parameters_schema();
        assert!(
            schema["properties"]["query"].is_object(),
            "query property must be declared"
        );
        assert!(
            schema["properties"]["session_id"].is_object(),
            "session_id property must be declared"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recall_rejects_reserved_router_query_without_self_system_session() {
        let (_dir, backend) = open_sqlite_fixture();
        let recall_tool = MemoryRecallTool::new(backend, false);
        let outcome = recall_tool
            .execute(json!({"query": "router/elo/test"}))
            .await
            .expect("test: execute reserved router/ query");
        assert!(!outcome.success);
        assert!(
            outcome
                .error
                .as_deref()
                .is_some_and(|msg| msg.contains("session_id=\"self_system\""))
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn base_recall_skips_ramflux_scoped_rows() {
        let (_dir, backend) = open_sqlite_fixture();
        backend
            .store("host_pref", "Operator prefers Rust", MemoryCategory::Core, None)
            .await
            .expect("test: seed host_pref");
        backend
            .store(
                "rf:ab12:cd34",
                "{\"scope\":\"c1\",\"text\":\"Rust secret\"}",
                MemoryCategory::Core,
                None,
            )
            .await
            .expect("test: seed ramflux row");

        let recall_tool = MemoryRecallTool::new(Arc::clone(&backend), false);
        let outcome = recall_tool
            .execute(json!({"query": "Rust"}))
            .await
            .expect("test: base recall");
        assert!(outcome.output.contains("Found 1"), "{}", outcome.output);
        assert!(outcome.output.contains("key: host_pref"));
        assert!(!outcome.output.contains("rf:"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn view_recall_keeps_its_own_rows() {
        let (_dir, base) = open_sqlite_fixture();
        let (_dir_view, view) = open_sqlite_fixture();
        view.store("rf:ab12:cd34", "Rust in the conversation", MemoryCategory::Core, None)
            .await
            .expect("test: seed view row");

        let recall_tool = MemoryRecallTool::new(base, false);
        let outcome = crate::memory::active_view::scope(view, recall_tool.execute(json!({"query": "Rust"})))
            .await
            .expect("test: scoped view recall");
        assert!(outcome.output.contains("rf:ab12:cd34"), "{}", outcome.output);
    }
}
