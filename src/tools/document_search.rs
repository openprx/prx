use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::memory::{DocumentSearchResult, Memory, MemoryPrincipal, RetrievalTraceInput, RetrievedContextItem};
use async_trait::async_trait;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

// Behavior-limits Phase 1: DEFAULT 5 -> 10, MAX 50 -> 200 (fuller recall).
const DEFAULT_LIMIT: usize = 10;
const MAX_LIMIT: usize = 200;

pub struct DocumentSearchTool {
    workspace_dir: PathBuf,
    workspace_id: Option<String>,
    memory: Arc<dyn Memory>,
}

impl DocumentSearchTool {
    pub fn new(workspace_dir: PathBuf, memory: Arc<dyn Memory>) -> Self {
        Self {
            workspace_dir,
            workspace_id: None,
            memory,
        }
    }

    #[must_use]
    pub fn with_workspace_id(mut self, workspace_id: impl Into<String>) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self
    }

    fn workspace_id(&self) -> String {
        self.workspace_id
            .clone()
            .unwrap_or_else(|| self.workspace_dir.to_string_lossy().to_string())
    }
}

pub(crate) fn owner_id_for_document_principal(principal: &MemoryPrincipal) -> Option<String> {
    if principal
        .owner_id
        .as_deref()
        .is_some_and(|owner| !owner.trim().is_empty())
    {
        return principal.owner_id.clone();
    }
    let channel = principal.channel.as_deref()?.trim();
    let sender = principal.sender.as_deref()?.trim();
    if channel.is_empty() || sender.is_empty() {
        return None;
    }
    Some(
        crate::memory::principal::OwnerPrincipal::new(
            principal.workspace_id.clone(),
            channel,
            sender,
            principal.session_key.clone().unwrap_or_default(),
            vec![crate::memory::principal::Role::Anonymous],
        )
        .owner_id,
    )
}

pub(crate) fn parse_scope_principal(args: &serde_json::Value, workspace_id: String) -> MemoryPrincipal {
    let trusted = args
        .get("_prx_scope_vouched")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let scope = args.get("_prx_scope").and_then(serde_json::Value::as_object);

    let read_scope = |key: &str| {
        if !trusted {
            return None;
        }
        scope?
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };

    MemoryPrincipal {
        workspace_id,
        agent_id: None,
        persona_id: None,
        // MA-01b3: the resolver stamps from `_prx_scope.session_key`. Console
        // still authors `chat_id` as the turn session (V02-R6), so that remains
        // the fallback when the session field is absent.
        session_key: read_scope("session_key").or_else(|| read_scope("chat_id")),
        channel: read_scope("channel"),
        sender: read_scope("sender"),
        owner_id: read_scope("owner_id"),
        // C03 / V02-R4: an owner-isolated origin resolves its document owner
        // from the authenticated owner id instead of the channel/sender pair,
        // which for MCP is the caller-chosen subject alone.
        require_owner_match: crate::tools::execution::scope_requires_owner_match(args),
        legacy_session_key: None,
        agent_partition: crate::tools::execution::trusted_scope_agent_partition(args),
    }
}

pub(crate) fn document_result_to_context_item(result: &DocumentSearchResult) -> RetrievedContextItem {
    let chunk = &result.chunk;
    RetrievedContextItem {
        source: "document_chunk".to_string(),
        document_id: Some(chunk.document_id.clone()),
        chunk_id: Some(chunk.chunk_id.clone()),
        source_anchor: Some(chunk.source_anchor.clone()),
        score: Some(result.score),
        token_estimate: Some(chunk.token_estimate),
        payload_json: Some(
            json!({
                "workspace_id": chunk.workspace_id,
                "owner_id": chunk.owner_id,
                "topic_id": chunk.topic_id,
                "task_id": chunk.task_id,
                "chunk_index": chunk.chunk_index,
            })
            .to_string(),
        ),
    }
}

pub(crate) async fn append_document_tool_retrieval_trace(
    memory: &dyn Memory,
    principal: &MemoryPrincipal,
    source: &str,
    query: &str,
    candidate_count: usize,
    selected: &[RetrievedContextItem],
    dropped: &[RetrievedContextItem],
    payload: serde_json::Value,
) -> Option<String> {
    let selected_json = serde_json::to_string(selected).ok();
    let dropped_json = serde_json::to_string(dropped).ok();
    let workspace_id = principal
        .agent_partition
        .as_ref()
        .map(|partition| partition.workspace_id.clone())
        .unwrap_or_else(|| principal.workspace_id.clone());
    let owner_id = principal
        .agent_partition
        .as_ref()
        .map(|partition| partition.owner_id.clone())
        .or_else(|| owner_id_for_document_principal(principal));
    match memory
        .append_retrieval_trace(RetrievalTraceInput {
            agent_partition: principal.agent_partition.clone(),
            trace_id: None,
            workspace_id,
            owner_id,
            session_key: principal.session_key.clone(),
            agent_id: principal.agent_id.clone(),
            persona_id: principal.persona_id.clone(),
            source: source.to_string(),
            query: query.to_string(),
            candidate_count,
            selected_count: selected.len(),
            dropped_count: dropped.len(),
            budget_tokens: None,
            selected_json,
            dropped_json,
            payload_json: Some(payload.to_string()),
        })
        .await
    {
        Ok(trace) => Some(trace.trace_id),
        Err(error) => {
            tracing::debug!(source, error = %error, "failed to append document tool retrieval trace");
            None
        }
    }
}

fn parse_limit(args: &serde_json::Value) -> usize {
    #[allow(clippy::cast_possible_truncation)]
    args.get("limit")
        .or_else(|| args.get("max_results"))
        .or_else(|| args.get("maxResults"))
        .and_then(serde_json::Value::as_u64)
        .map_or(DEFAULT_LIMIT, |value| value as usize)
        .clamp(1, MAX_LIMIT)
}

#[async_trait]
impl Tool for DocumentSearchTool {
    fn name(&self) -> &str {
        "document_search"
    }

    fn description(&self) -> &str {
        "Search durable source document chunks visible to the current owner/workspace scope."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keyword query to search source document chunks"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum chunks to return (default: 5, max: 50)"
                },
                "max_results": {
                    "type": "integer",
                    "description": "Alias of limit"
                },
                "maxResults": {
                    "type": "integer",
                    "description": "Alias of limit"
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let memory_view = crate::memory::active_view::select(&self.memory);
        let query = args
            .get("query")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Missing non-empty 'query' parameter"))?;
        // MA-01h: an unreadable partition is refused, never searched unpartitioned.
        crate::tools::execution::trusted_scope_read_partition(&args)?;
        let principal = parse_scope_principal(&args, self.workspace_id());
        let results = memory_view
            .search_document_chunks(&principal, query, parse_limit(&args))
            .await?;
        let selected = results.iter().map(document_result_to_context_item).collect::<Vec<_>>();
        let trace_id = append_document_tool_retrieval_trace(
            memory_view.as_ref(),
            &principal,
            "tool.document_search",
            query,
            results.len(),
            &selected,
            &[],
            json!({
                "tool": self.name(),
                "limit": parse_limit(&args),
                "scope_trusted": args.get("_prx_scope_vouched").and_then(serde_json::Value::as_bool).unwrap_or(false),
            }),
        )
        .await;

        if results.is_empty() {
            return Ok(ToolResult {
                success: true,
                output: serde_json::to_string_pretty(&json!({
                    "query": query,
                    "trace_id": trace_id,
                    "matches": [],
                }))?,
                error: None,
            });
        }

        let records = results
            .into_iter()
            .map(|result| {
                let chunk = result.chunk;
                json!({
                    "document_id": chunk.document_id,
                    "chunk_id": chunk.chunk_id,
                    "topic_id": chunk.topic_id,
                    "task_id": chunk.task_id,
                    "chunk_index": chunk.chunk_index,
                    "source_anchor": chunk.source_anchor,
                    "score": result.score,
                    "heading": chunk.heading,
                    "snippet": snippet(&chunk.content),
                })
            })
            .collect::<Vec<_>>();

        Ok(ToolResult {
            success: true,
            output: serde_json::to_string_pretty(&json!({
                "query": query,
                "trace_id": trace_id,
                "matches": records,
            }))?,
            error: None,
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Memory]
    }
}

fn snippet(content: &str) -> String {
    const MAX_CHARS: usize = 320;
    let flattened = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.chars().count() <= MAX_CHARS {
        return flattened;
    }
    format!("{}...", flattened.chars().take(MAX_CHARS).collect::<String>())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::memory::{DocumentIngestInput, Memory, MemoryVisibility, SqliteMemory};
    use tempfile::TempDir;

    #[tokio::test]
    async fn document_search_returns_scoped_source_anchors() {
        let tmp = TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        memory
            .ingest_document(DocumentIngestInput {
                agent_partition: None,
                document_id: Some("doc-search-1".into()),
                workspace_id: tmp.path().to_string_lossy().to_string(),
                owner_id: None,
                topic_id: Some("topic-a".into()),
                task_id: Some("task-a".into()),
                source_message_event_id: Some("msg-a".into()),
                source_kind: "test".into(),
                source_uri: Some("test://doc-search-1".into()),
                title: Some("Search Fixture".into()),
                content: "alpha beta source evidence for document retrieval".into(),
                mime_type: Some("text/plain".into()),
                visibility: MemoryVisibility::Workspace,
                metadata_json: None,
                session_key: None,
                agent_id: None,
                persona_id: None,
            })
            .await
            .unwrap();

        let tool = DocumentSearchTool::new(tmp.path().to_path_buf(), memory);
        let result = tool.execute(json!({"query": "source evidence"})).await.unwrap();

        assert!(result.success);
        assert!(result.output.contains("\"document_id\": \"doc-search-1\""));
        assert!(result.output.contains("\"source_anchor\": \"doc-search-1#chunk-0\""));
        assert!(result.output.contains("\"trace_id\":"));
    }

    #[tokio::test]
    async fn named_document_search_stamps_the_retrieval_trace() {
        use crate::config::agent_name::AgentName;
        use crate::memory::{AgentPartition, PartitionKey};
        use rusqlite::{Connection, params};

        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().to_string_lossy().to_string();
        let owner = "prx_owner";
        let session = "prx-session";
        const REV: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        const UX: &str = "00000000-0000-4000-8000-0000000000a1";
        const SX: &str = "00000000-0000-4000-8000-0000000000c1";
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        let conn = Connection::open(tmp.path().join("memory/brain.db")).unwrap();
        conn.execute(
            "INSERT INTO agent_incarnations VALUES (?1, ?2, 'n:x', ?3, 'active', ?4)",
            params![&workspace, owner, UX, REV],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_scopes VALUES (?1, ?2, ?3, ?4, 'n:x', ?5, 1)",
            params![SX, &workspace, owner, session, UX],
        )
        .unwrap();
        let partition = AgentPartition {
            workspace_id: workspace.clone(),
            owner_id: owner.to_owned(),
            key: PartitionKey::Named {
                name: AgentName::parse("x").unwrap(),
                incarnation: UX.parse().unwrap(),
            },
        };
        memory
            .ingest_document(DocumentIngestInput {
                agent_partition: Some(partition.clone()),
                document_id: Some("doc-search-named".into()),
                workspace_id: workspace.clone(),
                owner_id: Some(owner.to_owned()),
                topic_id: None,
                task_id: None,
                source_message_event_id: None,
                source_kind: "test".into(),
                source_uri: None,
                title: Some("Named Search".into()),
                content: "alpha beta source evidence for document retrieval".into(),
                mime_type: Some("text/plain".into()),
                visibility: MemoryVisibility::Workspace,
                metadata_json: None,
                session_key: Some(session.to_owned()),
                agent_id: None,
                persona_id: None,
            })
            .await
            .unwrap();

        let tool = DocumentSearchTool::new(tmp.path().to_path_buf(), Arc::new(memory));
        let args = json!({
            "query": "source evidence",
            "_prx_scope_vouched": true,
            "_prx_scope": {
                "session_key": session,
                "owner_id": owner,
                "agent_partition": partition
            }
        });
        let parsed = parse_scope_principal(&args, workspace.clone());
        assert_eq!(parsed.agent_partition.as_ref(), Some(&partition));
        let result = tool.execute(args).await.unwrap();
        assert!(result.success);
        let stamp: Option<String> = conn
            .query_row(
                "SELECT ma_scope_id FROM retrieval_traces ORDER BY created_at DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            stamp.as_deref(),
            Some(SX),
            "W12 retrieval trace carries the Named scope"
        );
    }
}
