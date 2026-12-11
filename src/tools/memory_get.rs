use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::memory::principal::MemoryWriteContext;
use crate::memory::{Memory, MemoryReadMode};
use async_trait::async_trait;
#[cfg(test)]
use rusqlite::Connection;
use serde_json::json;
use std::fmt::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

// Behavior-limits Phase 1: MAX 2000 -> 10000 (read more memory lines per key).
const DEFAULT_LINE_COUNT: usize = 50;
const MAX_LINE_COUNT: usize = 10_000;

fn requested_session_id(args: &serde_json::Value) -> Option<&str> {
    args.get("session_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn validate_reserved_router_access(key: &str, session_id: Option<&str>) -> anyhow::Result<()> {
    if key.starts_with("router/") && session_id != Some(crate::self_system::SELF_SYSTEM_SESSION_ID) {
        anyhow::bail!("router/ memory requires session_id=\"self_system\"");
    }
    Ok(())
}

/// Read selected lines from memory by key (ACL-aware), with file fallback.
pub struct MemoryGetTool {
    workspace_dir: PathBuf,
    memory: Arc<dyn Memory>,
    acl_enabled: bool,
}

impl MemoryGetTool {
    pub fn new(workspace_dir: PathBuf, memory: Arc<dyn Memory>, acl_enabled: bool) -> Self {
        Self {
            workspace_dir,
            memory,
            acl_enabled,
        }
    }

    fn validate_memory_path(path: &str) -> anyhow::Result<()> {
        if path.is_empty() {
            anyhow::bail!("Path cannot be empty");
        }

        let parsed = Path::new(path);
        if parsed.is_absolute() {
            anyhow::bail!("Path must be relative to workspace");
        }

        for component in parsed.components() {
            match component {
                Component::Normal(_) => {}
                _ => anyhow::bail!("Path contains invalid component: {path}"),
            }
        }

        if path == "MEMORY.md" {
            return Ok(());
        }

        let mut components = parsed.components();
        let first = components.next();
        let second = components.next();
        let third = components.next();

        let is_memory_md = match (first, second, third) {
            (Some(Component::Normal(root)), Some(Component::Normal(file)), None) => {
                root == "memory"
                    && Path::new(file)
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .map(|ext| ext.eq_ignore_ascii_case("md"))
                        .unwrap_or(false)
            }
            _ => false,
        };

        if !is_memory_md {
            anyhow::bail!("Only MEMORY.md or memory/*.md paths are allowed");
        }

        Ok(())
    }

    fn resolve_allowed_path(&self, relative_path: &str) -> anyhow::Result<PathBuf> {
        Self::validate_memory_path(relative_path)?;

        let workspace = std::fs::canonicalize(&self.workspace_dir)
            .map_err(|e| anyhow::anyhow!("Failed to resolve workspace path: {e}"))?;

        let full_path = workspace.join(relative_path);
        let resolved = std::fs::canonicalize(&full_path)
            .map_err(|e| anyhow::anyhow!("Failed to resolve memory path '{relative_path}': {e}"))?;

        if !resolved.starts_with(&workspace) {
            anyhow::bail!("Resolved path escapes workspace");
        }

        Ok(resolved)
    }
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

impl MemoryGetTool {
    fn execution_schema(&self) -> &'static std::sync::Arc<serde_json::Value> {
        static SCHEMA: std::sync::LazyLock<std::sync::Arc<serde_json::Value>> = std::sync::LazyLock::new(|| {
            std::sync::Arc::new({
                crate::tools::schema::with_required_alternatives(
                    json!({
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "path": {
                                "type": "string",
                                "description": "Memory key (preferred) or fallback memory file path"
                            },
                            "key": {
                                "type": "string",
                                "description": "Alias of path; memory key or fallback file path"
                            },
                            "from": {
                                "type": "integer",
                                "minimum": 1,
                                "description": "1-based starting line number (default: 1)"
                            },
                            "lines": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": MAX_LINE_COUNT,
                                "description": "Number of lines to return (default: 50, max: 2000)"
                            },
                            "session_id": {
                                "type": "string",
                                "description": "Optional session scope; required as self_system for reserved router/ keys"
                            }
                        }
                    }),
                    &[&["path"], &["key"]],
                )
            })
        });
        &SCHEMA
    }
}

#[async_trait]
impl Tool for MemoryGetTool {
    fn name(&self) -> &str {
        "memory_get"
    }

    fn description(&self) -> &str {
        "Retrieve stored content from SQLite / configured durable memory by key (resolving the active project's key first, then global keys, with curated MEMORY.md / memory/*.md fallback for local sessions). Provide at least one of path or key; ACL observe/enforce mode applies."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        crate::tools::schema::publish_flat_schema(self.execution_schema())
    }

    fn execution_parameters_schema(&self) -> Option<std::sync::Arc<serde_json::Value>> {
        Some(std::sync::Arc::clone(self.execution_schema()))
    }

    async fn execute(&self, mut args: serde_json::Value) -> anyhow::Result<ToolResult> {
        crate::tools::schema::validate_execution_contract(self.name(), self.execution_schema(), &mut args)?;
        let path = args
            .get("path")
            .or_else(|| args.get("key"))
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Missing 'path' parameter"))?;
        let session_id = requested_session_id(&args);
        validate_reserved_router_access(path, session_id)?;

        #[allow(clippy::cast_possible_truncation)]
        let from = args
            .get("from")
            .and_then(serde_json::Value::as_u64)
            .map_or(1, |n| n as usize);

        #[allow(clippy::cast_possible_truncation)]
        let requested_lines = args
            .get("lines")
            .and_then(serde_json::Value::as_u64)
            .map_or(DEFAULT_LINE_COUNT, |n| n as usize)
            .clamp(1, MAX_LINE_COUNT);

        if from == 0 {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some("'from' must be >= 1".to_string()),
            });
        }

        // V02-R5: see `memory_search` — `memory.acl_enabled` may not disable the
        // owner boundary for an owner-isolated origin.
        let isolated = crate::tools::execution::scope_requires_owner_match(&args);
        let mut scope_ctx = parse_scope_ctx(&args).unwrap_or_default();
        scope_ctx.require_owner_match = isolated;
        // MA-01h: the keyed read stays in the caller's agent partition in both modes.
        scope_ctx.agent_partition = crate::tools::execution::trusted_scope_read_partition(&args)?;
        let mode = if self.acl_enabled || isolated {
            MemoryReadMode::Enforce
        } else {
            MemoryReadMode::Observe
        };
        // The turn's memory view (a rich channel conversation), else this tool's own handle.
        let view = crate::memory::active_view::current();
        let base_read = view.is_none();
        let base_memory = view.unwrap_or_else(|| Arc::clone(&self.memory));
        let trusted_pid = super::memory_store::trusted_scope_project_id(&args);
        let memory = crate::memory::project_scope::apply_project_id(&base_memory, trusted_pid.as_deref());
        let found = memory.get_with_context_mode(path, Some(&scope_ctx), mode).await?;
        // A base-store read of a ramflux conversation row answers as a missing key.
        let found = found.filter(|entry| !(base_read && crate::memory::is_ramflux_scoped_key(&entry.key)));
        match found {
            Some(entry) => Ok(ToolResult {
                success: true,
                output: render_range(&entry.key, &entry.content, from, requested_lines),
                error: None,
            }),
            // V02-R5 (disposition OQ-9): the workspace fallback files
            // (`MEMORY.md`, `memory/*.md`) carry no `owner_id`, so they are
            // unattributable and cannot be owner-scoped. An owner-isolated
            // caller is therefore not offered them at all — the same
            // fail-closed rule `document_get_chunk` applies to an unattributed
            // chunk. In-process turns keep the fallback exactly as before.
            None if !self.acl_enabled && !isolated => self.read_fallback_file(path, from, requested_lines),
            None => Ok(ToolResult {
                success: true,
                output: format!("No memory entry found for key: '{path}'"),
                error: None,
            }),
        }
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Memory]
    }
}

impl MemoryGetTool {
    fn read_fallback_file(&self, path: &str, from: usize, requested_lines: usize) -> anyhow::Result<ToolResult> {
        let resolved = match self.resolve_allowed_path(path) {
            Ok(p) => p,
            Err(e) => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(e.to_string()),
                });
            }
        };

        let contents = match std::fs::read_to_string(&resolved) {
            Ok(text) => text,
            Err(e) => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("Failed to read memory file: {e}")),
                });
            }
        };

        Ok(ToolResult {
            success: true,
            output: render_range(path, &contents, from, requested_lines),
            error: None,
        })
    }
}

fn render_range(label: &str, content: &str, from: usize, requested_lines: usize) -> String {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return format!("{label} is empty.");
    }

    let start_idx = from.saturating_sub(1).min(lines.len());
    let end_idx = start_idx.saturating_add(requested_lines).min(lines.len());

    if start_idx >= lines.len() {
        return format!(
            "No content: requested line {from} is beyond end of entry ({})",
            lines.len()
        );
    }

    let mut output = format!("{label} lines {}-{}:\n", start_idx + 1, end_idx);
    for (line_no, line_text) in lines.get(start_idx..end_idx).unwrap_or_default().iter().enumerate() {
        let _ = writeln!(output, "{:>6}: {}", start_idx + line_no + 1, line_text);
    }
    output
}

#[allow(clippy::indexing_slicing)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{Memory, MemoryCategory, SqliteMemory};
    use chrono::Utc;
    use rusqlite::params;
    use tempfile::TempDir;

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn test_tool(tmp: &TempDir, acl_enabled: bool) -> MemoryGetTool {
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        MemoryGetTool::new(tmp.path().to_path_buf(), memory, acl_enabled)
    }

    fn open_conn(tmp: &TempDir) -> Connection {
        Connection::open(tmp.path().join("memory").join("brain.db")).unwrap()
    }

    #[tokio::test]
    async fn get_reads_sqlite_key_first() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("memory_key", "line1\nline2\nline3\n", MemoryCategory::Core, None)
            .await
            .unwrap();

        let tool = test_tool(&tmp, false);
        let result = tool
            .execute(json!({"path": "memory_key", "from": 2, "lines": 1}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("memory_key lines 2-2"));
        assert!(result.output.contains("2: line2"));
    }

    #[tokio::test]
    async fn get_reads_memory_md_range() {
        let tmp = TempDir::new().unwrap();
        write_file(&tmp.path().join("MEMORY.md"), "a\nb\nc\n");

        let tool = test_tool(&tmp, false);
        let result = tool
            .execute(json!({"path": "MEMORY.md", "from": 2, "lines": 2}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("MEMORY.md lines 2-3"));
        assert!(result.output.contains("2: b"));
        assert!(result.output.contains("3: c"));
    }

    #[tokio::test]
    async fn get_reads_daily_memory_file() {
        let tmp = TempDir::new().unwrap();
        write_file(&tmp.path().join("memory/2026-02-22.md"), "entry1\nentry2\nentry3\n");

        let tool = test_tool(&tmp, false);
        let result = tool
            .execute(json!({"path": "memory/2026-02-22.md", "from": 1, "lines": 1}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("memory/2026-02-22.md lines 1-1"));
        assert!(result.output.contains("1: entry1"));
    }

    #[tokio::test]
    async fn acl_mode_disables_file_fallback() {
        let tmp = TempDir::new().unwrap();
        write_file(&tmp.path().join("MEMORY.md"), "line1\nline2\n");

        let tool = test_tool(&tmp, true);
        let result = tool.execute(json!({"path": "MEMORY.md"})).await.unwrap();

        assert!(result.success);
        assert!(result.output.contains("No memory entry found for key"));
    }

    #[tokio::test]
    async fn get_blocks_non_memory_paths() {
        let tmp = TempDir::new().unwrap();
        write_file(&tmp.path().join("notes.md"), "not allowed\n");

        let tool = test_tool(&tmp, false);
        let result = tool.execute(json!({"path": "notes.md"})).await.unwrap();

        assert!(!result.success);
        assert!(
            result
                .error
                .as_deref()
                .unwrap_or("")
                .contains("Only MEMORY.md or memory/*.md")
        );
    }

    #[tokio::test]
    async fn get_requires_path() {
        let tmp = TempDir::new().unwrap();
        let tool = test_tool(&tmp, false);
        let result = tool.execute(json!({})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn get_accepts_key_alias() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("memory_key", "line1\nline2\n", MemoryCategory::Core, None)
            .await
            .unwrap();

        let tool = test_tool(&tmp, false);
        let result = tool.execute(json!({"key": "memory_key"})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("memory_key lines 1-2"));
    }

    #[tokio::test]
    async fn observe_mode_returns_entry_but_audits_would_deny() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("open", "project summary", MemoryCategory::Core, None)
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
                "path": "open",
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
        assert!(result.output.contains("open lines"));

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
    async fn acl_deny_returns_empty_for_unauthorized_key() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("private_key", "acl denied payload", MemoryCategory::Core, None)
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
            "UPDATE memories SET visibility = 'user', sender_id = 'other_user', sensitivity = 'normal' WHERE key = 'private_key'",
            [],
        )
        .unwrap();

        let tool = test_tool(&tmp, true);
        let result = tool
            .execute(json!({
                "path": "private_key",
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
        assert!(result.output.contains("No memory entry found for key"));
    }

    #[tokio::test]
    async fn untrusted_scope_payload_defaults_to_anonymous() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("private_key", "owner note", MemoryCategory::Core, None)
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
            "UPDATE memories SET visibility = 'private', sensitivity = 'normal' WHERE key = 'private_key'",
            [],
        )
        .unwrap();

        let tool = test_tool(&tmp, true);
        let result = tool
            .execute(json!({
                "path": "private_key",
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
        assert!(result.output.contains("No memory entry found for key"));
    }

    #[tokio::test]
    async fn schema_exposes_openclaw_parameters() {
        let tmp = TempDir::new().unwrap();
        let tool = test_tool(&tmp, true);
        crate::tools::schema::assert_flat_execution_contract(&tool, tool.execution_schema()).await;
        let schema = tool.execution_schema();

        assert_eq!(tool.name(), "memory_get");
        assert!(schema["properties"]["path"].is_object());
        assert!(schema["properties"]["key"].is_object());
        assert!(schema["properties"]["from"].is_object());
        assert!(schema["properties"]["lines"].is_object());
        assert!(schema["properties"]["session_id"].is_object());
        assert!(
            !crate::tools::schema::validate_tool_arguments(schema, &json!({})).is_empty(),
            "expected a non-empty value"
        );
        assert!(
            crate::tools::schema::validate_tool_arguments(schema, &json!({"path": "key"})).is_empty(),
            "expected an empty value"
        );
        assert!(
            crate::tools::schema::validate_tool_arguments(schema, &json!({"key": "key"})).is_empty(),
            "expected an empty value"
        );
    }

    /// Disposition OQ-9, at the tool level: the workspace file fallback is
    /// offered to an in-process turn with the ACL flag off, and withheld from
    /// an owner-isolated one — the files carry no `owner_id`, so they cannot be
    /// owner-scoped and must fail closed.
    ///
    /// MUTATION GUARD: restore `None if !self.acl_enabled` and the second half
    /// goes red while the first stays green.
    #[tokio::test]
    async fn the_file_fallback_is_withheld_from_an_owner_isolated_caller() {
        let tmp = TempDir::new().unwrap();
        write_file(&tmp.path().join("MEMORY.md"), "root memory file line\n");
        let tool = test_tool(&tmp, false);

        let in_process = tool
            .execute(json!({
                "path": "MEMORY.md",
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
        assert!(in_process.success);
        assert!(
            in_process.output.contains("root memory file line"),
            "the in-process fallback must be unchanged: {}",
            in_process.output
        );

        let isolated = tool
            .execute(json!({
                "path": "MEMORY.md",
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
        assert!(isolated.success);
        assert!(
            !isolated.output.contains("root memory file line"),
            "an owner-isolated caller must not be served the file: {}",
            isolated.output
        );
        assert!(
            isolated.output.contains("No memory entry found for key"),
            "{}",
            isolated.output
        );
    }

    #[test]
    fn production_key_reads_do_not_open_sqlite_directly() {
        let production = include_str!("memory_get.rs")
            .rsplit_once("\n#[cfg(test)]\nmod tests {")
            .unwrap()
            .0;
        assert!(production.contains("get_with_context_mode"));
        assert!(!production.contains("Connection::open"));
        assert!(!production.contains("brain.db"));
    }

    #[tokio::test]
    async fn reserved_router_key_requires_self_system_session() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store(
                "router/elo/test",
                "{\"dynamic_elo\":1000}",
                MemoryCategory::Custom("router".into()),
                Some(crate::self_system::SELF_SYSTEM_SESSION_ID),
            )
            .await
            .unwrap();

        let tool = test_tool(&tmp, false);
        let denied = tool.execute(json!({"path": "router/elo/test"})).await;
        assert!(denied.is_err());
        assert!(denied.unwrap_err().to_string().contains("session_id=\"self_system\""));

        let allowed = tool
            .execute(json!({
                "path": "router/elo/test",
                "session_id": crate::self_system::SELF_SYSTEM_SESSION_ID
            }))
            .await
            .unwrap();
        assert!(allowed.success);
        assert!(allowed.output.contains("router/elo/test"));
    }

    #[tokio::test]
    async fn base_get_of_ramflux_row_answers_as_missing_key() {
        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        memory
            .store("rf:ab12:cd34", "conversation text", MemoryCategory::Core, None)
            .await
            .unwrap();
        memory.store("lang", "Rust", MemoryCategory::Core, None).await.unwrap();

        for acl in [true, false] {
            let tool = test_tool(&tmp, acl);
            let scoped = tool.execute(json!({"key": "rf:ab12:cd34"})).await.unwrap();
            let missing = tool.execute(json!({"key": "rf:zz99:yy88"})).await.unwrap();
            assert_eq!(scoped.success, missing.success);
            assert_eq!(scoped.error.is_some(), missing.error.is_some());
            assert_eq!(
                scoped.output.replace("rf:ab12:cd34", "K"),
                missing.output.replace("rf:zz99:yy88", "K")
            );
            assert!(!scoped.output.contains("conversation text"));
        }
        // An ordinary key still reads. With ACL on, a caller without a
        // principal sees no unattributed row (`acl_mode_disables_file_fallback`
        // and the ACL tests above), so the control runs in observe mode.
        let ok = test_tool(&tmp, false).execute(json!({"key": "lang"})).await.unwrap();
        assert!(ok.output.contains("Rust"), "{}", ok.output);
    }

    #[tokio::test]
    async fn view_get_keeps_its_own_rows() {
        let tmp = TempDir::new().unwrap();
        let view_dir = TempDir::new().unwrap();
        let view: Arc<dyn Memory> = Arc::new(SqliteMemory::new(view_dir.path()).unwrap());
        view.store("rf:ab12:cd34", "conversation text", MemoryCategory::Core, None)
            .await
            .unwrap();

        // Observe mode: with ACL on, a caller without a principal sees no
        // unattributed row in any store; the view filter is what is tested.
        let tool = test_tool(&tmp, false);
        let result = crate::memory::active_view::scope(view, tool.execute(json!({"key": "rf:ab12:cd34"})))
            .await
            .unwrap();
        assert!(result.output.contains("conversation text"), "{}", result.output);
    }
}
