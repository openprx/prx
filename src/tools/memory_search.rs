use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::memory::principal::MemoryWriteContext;
use crate::memory::{Memory, MemoryEntry, MemoryReadMode};
use async_trait::async_trait;
#[cfg(test)]
use rusqlite::Connection;
use serde_json::json;
use std::sync::Arc;

// Behavior-limits Phase 1: DEFAULT 5 -> 10, MAX 100 -> 500 (fuller recall).
const DEFAULT_MAX_RESULTS: usize = 10;
const MAX_RESULTS_LIMIT: usize = 500;

/// Search the configured memory backend with ACL-aware read semantics.
pub struct MemorySearchTool {
    memory: Arc<dyn Memory>,
    acl_enabled: bool,
}

impl MemorySearchTool {
    pub fn new(_workspace_dir: std::path::PathBuf, memory: Arc<dyn Memory>, acl_enabled: bool) -> Self {
        Self { memory, acl_enabled }
    }
}

fn tokenize_query(query: &str) -> Vec<String> {
    if crate::memory::topic::contains_cjk(query) {
        let extracted = crate::memory::topic::extract_search_terms(query);
        if !extracted.is_empty() {
            return extracted.into_iter().map(|s| s.to_lowercase()).collect();
        }
    }
    query
        .split_whitespace()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| part.to_lowercase())
        .collect()
}

fn compute_score(line: &str, terms: &[String]) -> f64 {
    if terms.is_empty() {
        return 0.0;
    }

    let haystack = line.to_lowercase();
    let matched = terms.iter().filter(|term| haystack.contains(term.as_str())).count();

    if matched == 0 {
        0.0
    } else {
        matched as f64 / terms.len() as f64
    }
}

fn parse_max_results(args: &serde_json::Value) -> usize {
    #[allow(clippy::cast_possible_truncation)]
    args.get("maxResults")
        .or_else(|| args.get("max_results"))
        .and_then(serde_json::Value::as_u64)
        .map_or(DEFAULT_MAX_RESULTS, |n| n as usize)
        .clamp(1, MAX_RESULTS_LIMIT)
}

fn parse_min_score(args: &serde_json::Value) -> f64 {
    args.get("minScore")
        .and_then(serde_json::Value::as_f64)
        .map_or(0.0, |score| score.clamp(0.0, 1.0))
}

/// Build a read context from the runtime-trusted scope block
/// (`_prx_scope`, guarded by `_prx_scope_vouched`).
///
/// Model- and caller-supplied scope fields never reach here: the execution
/// service strips every `_prx_*` key from the request and re-authors
/// this block from the authenticated envelope. Blank fields are treated as
/// absent so a `Some("")` can never stand in for a real anchor.
///
/// `require_owner_match` is deliberately **not** read here: the caller sets it
/// from [`crate::tools::execution::scope_requires_owner_match`] so the bit
/// survives even a missing or malformed scope block.
/// The autosave key of the running turn's input (`user_msg:<run id>`), from
/// the run id of the runtime-trusted scope block; `None` without one.
fn current_input_key(args: &serde_json::Value) -> Option<String> {
    let trusted = args
        .get("_prx_scope_vouched")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !trusted {
        return None;
    }
    let run_id = args
        .get("_prx_scope")?
        .get("run_id")?
        .as_str()
        .map(str::trim)
        .filter(|run_id| !run_id.is_empty())?;
    Some(crate::agent::context_recall::current_input_memory_key(run_id))
}

fn parse_scope_ctx(args: &serde_json::Value) -> Option<MemoryWriteContext> {
    let trusted = args
        .get("_prx_scope_vouched")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !trusted {
        return None;
    }

    let scope = args.get("_prx_scope").and_then(serde_json::Value::as_object)?;
    let str_field = |key: &str| {
        scope
            .get(key)
            .and_then(serde_json::Value::as_str)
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
        // Historical mapping: these tools have always used the scope owner as
        // the ACL `sender_id` anchor. `owner_id` below is the new, explicit
        // owner-isolation anchor; both carry the same authenticated value.
        sender_id: owner_id.clone(),
        raw_sender: str_field("sender"),
        owner_id,
        require_owner_match: false,
    })
}

#[async_trait]
impl Tool for MemorySearchTool {
    fn name(&self) -> &str {
        "memory_search"
    }

    fn description(&self) -> &str {
        "Search structured memories in SQLite / configured durable backend with ACL observe/enforce mode and project isolation by default (set cross_project=true to search across all projects)."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Text query to search for in SQLite durable memories"
                },
                "maxResults": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_RESULTS_LIMIT,
                    "description": "Maximum snippets to return (default: 10, max: 500)"
                },
                "max_results": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_RESULTS_LIMIT,
                    "description": "Alias of maxResults for compatibility"
                },
                "minScore": {
                    "type": "number",
                    "minimum": 0.0,
                    "maximum": 1.0,
                    "description": "Minimum match score between 0.0 and 1.0"
                },
                "cross_project": {
                    "type": "boolean",
                    "description": "Search across all projects in this workspace with [project:<id>] provenance labels (default: false)"
                },
                "project_id": {
                    "type": "string",
                    "description": "Optional explicit project_id override (e.g. 'proj-...')"
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let query = args
            .get("query")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Missing 'query' parameter"))?;

        let trimmed_query = query.trim();
        if trimmed_query.is_empty() {
            return Ok(ToolResult {
                success: true,
                output: "No matches found for an empty query.".to_string(),
                error: None,
            });
        }

        let max_results = parse_max_results(&args);
        let min_score = parse_min_score(&args);

        // V02-R5: the owner boundary of an externally authenticated origin is
        // not a rollout decision. `memory.acl_enabled` chooses Enforce/Observe
        // for non-isolated, in-process turns only; an owner-isolated origin is
        // enforced unconditionally, and the bit comes solely from the
        // service-authored `_prx_scope.owner_isolated` marker.
        let isolated = crate::tools::execution::scope_requires_owner_match(&args);
        let mut scope_ctx = parse_scope_ctx(&args).unwrap_or_default();
        scope_ctx.require_owner_match = isolated;
        // MA-01h: the search stays in the caller's agent partition in both modes.
        scope_ctx.agent_partition = crate::tools::execution::trusted_scope_read_partition(&args)?;
        let mode = if self.acl_enabled || isolated {
            MemoryReadMode::Enforce
        } else {
            MemoryReadMode::Observe
        };
        let terms = tokenize_query(trimmed_query);
        // The turn's memory view (a rich channel conversation), else this tool's own handle.
        let view = crate::memory::active_view::current();
        let base_read = view.is_none();
        let base_memory = view.unwrap_or_else(|| Arc::clone(&self.memory));
        let cross_project = args
            .get("cross_project")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let explicit_pid = args
            .get("project_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let effective_pid = explicit_pid.or_else(|| super::memory_store::trusted_scope_project_id(&args));
        let memory = if cross_project {
            base_memory
                .with_project_scope(crate::memory::project_scope::ProjectScopeMode::CrossProject {
                    active_project_id: effective_pid,
                })
                .unwrap_or(base_memory)
        } else {
            crate::memory::project_scope::apply_project_id(&base_memory, effective_pid.as_deref())
        };
        let mut entries = memory
            .recall_with_context_mode(
                trimmed_query,
                max_results.saturating_mul(3),
                None,
                Some(&scope_ctx),
                mode,
            )
            .await?;
        if base_read {
            entries.retain(|entry| !crate::memory::is_ramflux_scoped_key(&entry.key));
        }
        // The autosave of the turn running this search holds the query itself:
        // the prompt must not find itself. Named by the run id of the trusted
        // scope, never by text.
        if let Some(own_input) = current_input_key(&args) {
            entries.retain(|entry| entry.key != own_input);
        }
        entries.retain(|entry| {
            let score = entry
                .score
                .unwrap_or_else(|| compute_score(&entry.content, &terms))
                .max(compute_score(&entry.content, &terms));
            score > 0.0 && score >= min_score
        });
        entries.sort_by(|left, right| {
            right
                .score
                .unwrap_or_else(|| compute_score(&right.content, &terms))
                .partial_cmp(&left.score.unwrap_or_else(|| compute_score(&left.content, &terms)))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.key.cmp(&right.key))
        });
        entries.truncate(max_results);
        Ok(render_search_result(trimmed_query, entries))
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Memory]
    }
}

fn render_search_result(trimmed_query: &str, rows: Vec<MemoryEntry>) -> ToolResult {
    if rows.is_empty() {
        return ToolResult {
            success: true,
            output: format!("No matches found for query: '{trimmed_query}'"),
            error: None,
        };
    }

    let terms = tokenize_query(trimmed_query);
    let mut output = format!("Found {} matches:\n", rows.len());
    for row in rows {
        let snippet = best_snippet(&row.content, &terms);
        let content = condensed_content(&row.content);
        output.push_str(&format!(
            "- key: {}\n  content: {}\n  snippet: {}\n",
            row.key, content, snippet
        ));
    }

    ToolResult {
        success: true,
        output,
        error: None,
    }
}

fn condensed_content(content: &str) -> String {
    const MAX_CHARS: usize = 240;
    let flattened = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.chars().count() <= MAX_CHARS {
        return flattened;
    }
    let truncated = flattened.chars().take(MAX_CHARS).collect::<String>();
    format!("{truncated}...")
}

fn best_snippet(content: &str, terms: &[String]) -> String {
    const MAX_SNIPPET_CHARS: usize = 160;
    let first_match = content.lines().map(str::trim).find(|line| {
        let lower = line.to_lowercase();
        terms.iter().any(|term| lower.contains(term))
    });
    let line = first_match
        .or_else(|| content.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or_else(|| content.trim());
    if line.chars().count() <= MAX_SNIPPET_CHARS {
        return line.to_string();
    }
    let truncated = line.chars().take(MAX_SNIPPET_CHARS).collect::<String>();
    format!("{truncated}...")
}

#[cfg(test)]
mod tests {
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
    use crate::memory::{Memory, MemoryCategory, SqliteMemory};
    use chrono::Utc;
    use rusqlite::params;
    use tempfile::TempDir;

    fn test_tool(tmp: &TempDir, acl_enabled: bool) -> MemorySearchTool {
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        MemorySearchTool::new(tmp.path().to_path_buf(), memory, acl_enabled)
    }

    fn open_conn(tmp: &TempDir) -> Connection {
        Connection::open(tmp.path().join("memory").join("brain.db")).unwrap()
    }

    #[tokio::test]
    async fn search_uses_sqlite_memory_recall() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store(
                "user_pref",
                "Core preference: Rust for reliability",
                MemoryCategory::Core,
                None,
            )
            .await
            .unwrap();
        memory
            .store("daily_note", "Daily note mentions tests", MemoryCategory::Daily, None)
            .await
            .unwrap();

        let tool = test_tool(&tmp, false);
        let result = tool
            .execute(json!({"query": "rust", "maxResults": 10, "minScore": 0.1}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("key: user_pref"));
        assert!(result.output.contains("snippet:"));
    }

    #[tokio::test]
    async fn search_respects_min_score_and_limit() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("k1", "alpha beta gamma", MemoryCategory::Core, None)
            .await
            .unwrap();
        memory
            .store("k2", "alpha only", MemoryCategory::Core, None)
            .await
            .unwrap();

        let tool = test_tool(&tmp, false);
        let result = tool
            .execute(json!({"query": "alpha beta", "maxResults": 1, "minScore": 1.0}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("Found 1 matches"));
        assert!(result.output.contains("key: k1"));
        assert!(!result.output.contains("key: k2"));
    }

    #[tokio::test]
    async fn search_accepts_snake_case_max_results_alias() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("k1", "alpha beta gamma", MemoryCategory::Core, None)
            .await
            .unwrap();
        memory
            .store("k2", "alpha beta delta", MemoryCategory::Core, None)
            .await
            .unwrap();

        let tool = test_tool(&tmp, false);
        let result = tool
            .execute(json!({"query": "alpha beta", "max_results": 1, "minScore": 0.1}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("Found 1 matches"));
    }

    #[tokio::test]
    async fn search_requires_query() {
        let tmp = TempDir::new().unwrap();
        let tool = test_tool(&tmp, true);
        let result = tool.execute(json!({})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn acl_mode_disables_file_fallback() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("MEMORY.md"), "alpha fallback line\n").unwrap();

        let tool = test_tool(&tmp, true);
        let result = tool.execute(json!({"query": "alpha"})).await.unwrap();

        assert!(result.success);
        assert!(result.output.contains("No matches found for query"));
    }

    #[tokio::test]
    async fn observe_mode_returns_results_while_recording_would_deny() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("open", "topic summary", MemoryCategory::Core, None)
            .await
            .unwrap();

        let conn = Connection::open(tmp.path().join("memory").join("brain.db")).unwrap();
        conn.execute(
            "INSERT INTO identity_bindings (id, user_id, channel, channel_account, bound_at, bound_by)
             VALUES ('b1', 'member_a', 'telegram', 'sender-a', '2026-02-23T00:00:00Z', 'system')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO user_policies (user_id, role, projects, visibility_ceiling, blocked_patterns, updated_at)
             VALUES ('member_a', 'member', '[]', 'private', '[\"summary\"]', '2026-02-23T00:00:00Z')",
            [],
        )
        .unwrap();

        let tool = test_tool(&tmp, false);
        let result = tool
            .execute(json!({
                "query": "summary",
                "_prx_scope_vouched": true,
                "_prx_scope": {
                    "channel": "telegram",
                    "chat_type": "dm",
                    "chat_id": "chat-1",
                    "sender": "sender-a"
                }
            }))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("key: open"));

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM access_audit_log WHERE result = 'would_deny'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn acl_deny_anonymous_only_sees_public() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("public_k", "acl probe", MemoryCategory::Core, None)
            .await
            .unwrap();
        memory
            .store("private_k", "acl probe", MemoryCategory::Core, None)
            .await
            .unwrap();

        let conn = open_conn(&tmp);
        conn.execute(
            "UPDATE memories SET visibility = 'public', sensitivity = 'normal' WHERE key = 'public_k'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE memories SET visibility = 'private', sensitivity = 'normal' WHERE key = 'private_k'",
            [],
        )
        .unwrap();

        let tool = test_tool(&tmp, true);
        let result = tool
            .execute(json!({
                "query": "acl probe",
                "_prx_scope_vouched": true,
                "_prx_scope": {
                    "channel": "telegram",
                    "chat_type": "dm",
                    "chat_id": "chat-1",
                    "sender": "unknown-sender"
                }
            }))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("key: public_k"));
        assert!(!result.output.contains("key: private_k"));
    }

    #[tokio::test]
    async fn acl_deny_member_respects_visibility_ceiling() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("pub_k", "ceiling probe", MemoryCategory::Core, None)
            .await
            .unwrap();
        memory
            .store("user_k", "ceiling probe", MemoryCategory::Core, None)
            .await
            .unwrap();

        let conn = open_conn(&tmp);
        conn.execute(
            "INSERT INTO identity_bindings (id, user_id, channel, channel_account, bound_at, bound_by)
             VALUES ('b1', 'member_a', 'telegram', 'sender-a', ?1, 'system')",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO user_policies (user_id, role, projects, visibility_ceiling, blocked_patterns, updated_at)
             VALUES ('member_a', 'member', '[]', 'private', '[]', ?1)",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "UPDATE memories SET visibility = 'public', sensitivity = 'normal' WHERE key = 'pub_k'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE memories SET visibility = 'user', sender_id = 'member_a', sensitivity = 'normal' WHERE key = 'user_k'",
            [],
        )
        .unwrap();

        let tool = test_tool(&tmp, true);
        let result = tool
            .execute(json!({
                "query": "ceiling probe",
                "_prx_scope_vouched": true,
                "_prx_scope": {
                    "channel": "telegram",
                    "chat_type": "dm",
                    "chat_id": "chat-1",
                    "sender": "sender-a"
                }
            }))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("key: pub_k"));
        assert!(!result.output.contains("key: user_k"));
    }

    #[tokio::test]
    async fn acl_owner_sees_all() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("owner_k", "owner probe", MemoryCategory::Core, None)
            .await
            .unwrap();

        let conn = open_conn(&tmp);
        conn.execute(
            "INSERT INTO identity_bindings (id, user_id, channel, channel_account, bound_at, bound_by)
             VALUES ('b1', 'owner_a', 'telegram', 'sender-owner', ?1, 'system')",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO user_policies (user_id, role, projects, visibility_ceiling, blocked_patterns, updated_at)
             VALUES ('owner_a', 'owner', '[]', 'public', '[]', ?1)",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "UPDATE memories SET visibility = 'private', sensitivity = 'normal' WHERE key = 'owner_k'",
            [],
        )
        .unwrap();

        let tool = test_tool(&tmp, true);
        let result = tool
            .execute(json!({
                "query": "owner probe",
                "_prx_scope_vouched": true,
                "_prx_scope": {
                    "channel": "telegram",
                    "chat_type": "dm",
                    "chat_id": "chat-1",
                    "sender": "sender-owner"
                }
            }))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("key: owner_k"));
    }

    #[tokio::test]
    async fn untrusted_scope_payload_defaults_to_anonymous() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("private_k", "owner probe", MemoryCategory::Core, None)
            .await
            .unwrap();

        let conn = open_conn(&tmp);
        conn.execute(
            "INSERT INTO identity_bindings (id, user_id, channel, channel_account, bound_at, bound_by)
             VALUES ('b1', 'owner_a', 'telegram', 'sender-owner', ?1, 'system')",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO user_policies (user_id, role, projects, visibility_ceiling, blocked_patterns, updated_at)
             VALUES ('owner_a', 'owner', '[]', 'public', '[]', ?1)",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "UPDATE memories SET visibility = 'private', sensitivity = 'normal' WHERE key = 'private_k'",
            [],
        )
        .unwrap();

        let tool = test_tool(&tmp, true);
        let result = tool
            .execute(json!({
                "query": "owner probe",
                "_prx_scope": {
                    "channel": "telegram",
                    "chat_type": "dm",
                    "chat_id": "chat-1",
                    "sender": "sender-owner"
                }
            }))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("No matches found for query"));
    }

    #[tokio::test]
    async fn acl_deny_blocked_patterns() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("safe_k", "entry safe", MemoryCategory::Core, None)
            .await
            .unwrap();
        memory
            .store("blocked_k", "entry secret token", MemoryCategory::Core, None)
            .await
            .unwrap();

        let conn = open_conn(&tmp);
        conn.execute(
            "INSERT INTO identity_bindings (id, user_id, channel, channel_account, bound_at, bound_by)
             VALUES ('b1', 'member_a', 'telegram', 'sender-a', ?1, 'system')",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO user_policies (user_id, role, projects, visibility_ceiling, blocked_patterns, updated_at)
             VALUES ('member_a', 'member', '[]', 'public', '[\"secret\"]', ?1)",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "UPDATE memories SET visibility = 'public', sensitivity = 'normal' WHERE key IN ('safe_k','blocked_k')",
            [],
        )
        .unwrap();

        let tool = test_tool(&tmp, true);
        let result = tool
            .execute(json!({
                "query": "entry",
                "_prx_scope_vouched": true,
                "_prx_scope": {
                    "channel": "telegram",
                    "chat_type": "dm",
                    "chat_id": "chat-1",
                    "sender": "sender-a"
                }
            }))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("key: safe_k"));
        assert!(!result.output.contains("key: blocked_k"));
    }

    #[tokio::test]
    async fn topic_hit_loads_related_memories() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store(
                "topic_related_k",
                "cross channel checkpoint",
                MemoryCategory::Core,
                None,
            )
            .await
            .unwrap();

        let conn = open_conn(&tmp);
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO topics (id, title, project, status, created_at, updated_at)
             VALUES ('topic-1', 'openpr migration phase', 'openpr', 'open', ?1, ?1)",
            params![&now],
        )
        .unwrap();
        conn.execute(
            "UPDATE memories SET topic_id = 'topic-1', visibility = 'public', sensitivity = 'normal'
             WHERE key = 'topic_related_k'",
            [],
        )
        .unwrap();

        let tool = test_tool(&tmp, true);
        let result = tool
            .execute(json!({"query": "openpr migration phase", "maxResults": 5}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("key: topic_related_k"));
    }

    #[test]
    fn schema_exposes_openclaw_parameters() {
        let tmp = TempDir::new().unwrap();
        let tool = test_tool(&tmp, true);
        let schema = tool.parameters_schema();

        assert_eq!(tool.name(), "memory_search");
        assert!(schema["properties"]["query"].is_object());
        assert!(schema["properties"]["maxResults"].is_object());
        assert!(schema["properties"]["max_results"].is_object());
        assert!(schema["properties"]["minScore"].is_object());
        assert_eq!(schema["properties"]["maxResults"]["minimum"], 1);
        assert_eq!(schema["properties"]["maxResults"]["maximum"], MAX_RESULTS_LIMIT);
        assert_eq!(schema["properties"]["minScore"]["minimum"], 0.0);
        assert_eq!(schema["properties"]["minScore"]["maximum"], 1.0);
    }

    /// V02-R5 anti-over-correction lock: an in-process turn carries a trusted
    /// scope **without** `owner_isolated`, so with the ACL flag off it keeps
    /// Observe mode and still returns the would-deny row. Isolation is a
    /// property of the origin, not of the trust flag.
    #[tokio::test]
    async fn in_process_turn_without_the_isolation_marker_keeps_observe_mode() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("open", "topic summary", MemoryCategory::Core, None)
            .await
            .unwrap();

        let conn = open_conn(&tmp);
        conn.execute(
            "INSERT INTO identity_bindings (id, user_id, channel, channel_account, bound_at, bound_by)
             VALUES ('b1', 'member_a', 'telegram', 'sender-a', '2026-02-23T00:00:00Z', 'system')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO user_policies (user_id, role, projects, visibility_ceiling, blocked_patterns, updated_at)
             VALUES ('member_a', 'member', '[]', 'private', '[\"summary\"]', '2026-02-23T00:00:00Z')",
            [],
        )
        .unwrap();

        let tool = test_tool(&tmp, false);
        let result = tool
            .execute(json!({
                "query": "summary",
                "_prx_scope_vouched": true,
                "_prx_scope": {
                    "channel": "telegram",
                    "chat_type": "dm",
                    "chat_id": "chat-1",
                    "sender": "sender-a",
                    "owner_id": "owner:ws:telegram:sender-a"
                }
            }))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("key: open"), "{}", result.output);
    }

    /// The same turn *with* the service-authored isolation marker is enforced,
    /// with the ACL flag still off.
    ///
    /// MUTATION GUARD: drop `|| isolated` from the mode selection and this goes
    /// red while the test above stays green.
    #[tokio::test]
    async fn an_owner_isolated_turn_is_enforced_with_the_acl_flag_off() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("open", "topic summary", MemoryCategory::Core, None)
            .await
            .unwrap();

        let tool = test_tool(&tmp, false);
        let result = tool
            .execute(json!({
                "query": "summary",
                "_prx_scope_vouched": true,
                "_prx_scope": {
                    "channel": "mcp",
                    "chat_type": "gateway",
                    "chat_id": "mcp:shared-subject",
                    "sender": "shared-subject",
                    "owner_id": "owner:ws:agent:issuer-a.example:shared-subject",
                    "owner_isolated": true
                }
            }))
            .await
            .unwrap();

        assert!(result.success);
        assert!(
            result.output.contains("No matches found for query"),
            "an unattributed row must not reach an owner-isolated caller: {}",
            result.output
        );
    }

    #[test]
    fn production_search_does_not_open_sqlite_or_scan_files() {
        let production = include_str!("memory_search.rs")
            .rsplit_once("\n#[cfg(test)]\nmod tests {")
            .unwrap()
            .0;
        assert!(production.contains("recall_with_context_mode"));
        assert!(!production.contains("Connection::open"));
        assert!(!production.contains("brain.db"));
        assert!(!production.contains("read_to_string"));
    }

    #[tokio::test]
    async fn base_search_skips_ramflux_scoped_rows() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("lang", "User prefers Rust", MemoryCategory::Core, None)
            .await
            .unwrap();
        memory
            .store(
                "rf:ab12:cd34",
                "{\"scope\":\"c1\",\"text\":\"Rust conversation\"}",
                MemoryCategory::Core,
                None,
            )
            .await
            .unwrap();

        let tool = test_tool(&tmp, false);
        let result = tool.execute(json!({"query": "Rust"})).await.unwrap();
        assert!(result.output.contains("key: lang"), "{}", result.output);
        assert!(!result.output.contains("rf:"), "{}", result.output);
    }

    #[tokio::test]
    async fn view_search_keeps_its_own_rows() {
        let tmp = TempDir::new().unwrap();
        let view_dir = TempDir::new().unwrap();
        let view: Arc<dyn Memory> = Arc::new(SqliteMemory::new(view_dir.path()).unwrap());
        view.store("rf:ab12:cd34", "Rust conversation", MemoryCategory::Core, None)
            .await
            .unwrap();

        let tool = test_tool(&tmp, false);
        let result = crate::memory::active_view::scope(view, tool.execute(json!({"query": "Rust"})))
            .await
            .unwrap();
        assert!(result.output.contains("rf:ab12:cd34"), "{}", result.output);
    }
}
