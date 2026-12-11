#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use std::collections::HashMap;
use std::fs;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::ProjectCoordTool;
use crate::agent::context_recall::{RecallScope, scoped_recall};
use crate::config::project_identity::{ResolveMode, resolve_for_config};
use crate::config::{Config, new_shared};
use crate::memory::embeddings::EmbeddingProvider;
use crate::memory::project_scope::{MemoryWriteLineage, ProjectScopeMode};
use crate::memory::traits::{
    DocumentIngestInput, LifecycleState, Memory, MemoryCategory, MemoryPrincipal, MemoryVisibility, MessageEventInput,
    SharedContextQuery, VerificationStatus,
};
use crate::memory::{SqliteMemory, topic};
use crate::runtime::envelope::RuntimeEnvelope;
use crate::security::{AutonomyLevel, SecurityPolicy};
use crate::tools::{FileEditTool, FileWriteTool, MemoryRecallTool, MemorySearchTool, MemoryStoreTool, Tool};
use crate::xin::store::{due_tasks, list_tasks};

fn full_security(workspace_dir: &std::path::Path) -> Arc<SecurityPolicy> {
    Arc::new(SecurityPolicy {
        autonomy: AutonomyLevel::Full,
        workspace_dir: workspace_dir.to_path_buf(),
        ..SecurityPolicy::default()
    })
}

fn config_for_project(workspace_dir: &std::path::Path, workdir: &std::path::Path) -> Config {
    let mut cfg = Config::default();
    cfg.workspace_dir = workspace_dir.to_path_buf();
    cfg.config_path = workspace_dir.join("config.toml");
    cfg.runtime.workdir = Some(workdir.to_path_buf());
    cfg.active_project_id = resolve_for_config(&cfg, ResolveMode::Write)
        .unwrap()
        .map(|p| p.project_id);
    cfg
}

fn trusted_scope_args(mut base: Value, workspace_id: &str, project_id: Option<&str>, session_key: &str) -> Value {
    base["_prx_scope_vouched"] = json!(true);
    base["_prx_scope"] = json!({
        "workspace_id": workspace_id,
        "owner_id": "owner-local",
        "channel": "console",
        "chat_type": "direct",
        "chat_id": session_key,
        "sender": "local-user",
        "session_key": session_key,
        "project_id": project_id,
    });
    base
}

/// Synthetic embedding provider mapping text markers to deterministic unit vectors
/// so vector cosine-similarity floors (`0.35` / `0.45`) and low-similarity noise (`0.10`)
/// are tested deterministically without external API calls.
struct SyntheticVectorEmbedder;

#[async_trait]
impl EmbeddingProvider for SyntheticVectorEmbedder {
    fn name(&self) -> &str {
        "synthetic"
    }

    fn dimensions(&self) -> usize {
        3
    }

    fn model(&self) -> &str {
        "synthetic-v1"
    }

    async fn embed(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|text| {
                if text.contains("QUERY_STATUS") || text.contains("HIGH_SIM_DOC") {
                    vec![1.0, 0.0, 0.0]
                } else if text.contains("LOW_NOISE_SHELL") {
                    // Cosine similarity with [1, 0, 0] is ~0.10 (< 0.35 and < 0.45)
                    vec![0.10, 0.995, 0.0]
                } else if text.contains("BORDERLINE_SHELL") {
                    // Cosine similarity with [1, 0, 0] is 0.40 (>= 0.35 doc floor, < 0.45 tool_output floor!)
                    vec![0.40, 0.9165, 0.0]
                } else {
                    vec![0.0, 0.0, 1.0]
                }
            })
            .collect())
    }
}

#[tokio::test]
async fn synthetic_project_a_and_b_isolation_global_sharing_and_relocation() {
    let umbrella = TempDir::new().unwrap();
    let ws_dir = umbrella.path().join("workspace");
    let repo_a = umbrella.path().join("repo-alpha");
    let repo_b = umbrella.path().join("repo-beta");
    fs::create_dir_all(repo_a.join(".git")).unwrap();
    fs::create_dir_all(repo_b.join(".git")).unwrap();
    fs::create_dir_all(&ws_dir).unwrap();

    let cfg_a = config_for_project(&ws_dir, &repo_a);
    let cfg_b = config_for_project(&ws_dir, &repo_b);
    let pid_a = cfg_a.active_project_id().unwrap().to_string();
    let pid_b = cfg_b.active_project_id().unwrap().to_string();
    assert_ne!(pid_a, pid_b, "sibling repositories must resolve distinct project_ids");

    let ws_id = cfg_a.workspace_id().into_owned();
    let base_mem: Arc<dyn Memory> = Arc::new(SqliteMemory::new(&ws_dir).unwrap());
    let mem_a = base_mem
        .with_project_scope(ProjectScopeMode::Project(pid_a.clone()))
        .unwrap();
    let mem_b = base_mem
        .with_project_scope(ProjectScopeMode::Project(pid_b.clone()))
        .unwrap();
    let security = full_security(&ws_dir);
    let store_tool = MemoryStoreTool::new(Arc::clone(&base_mem), Arc::clone(&security));
    let recall_tool = MemoryRecallTool::new(Arc::clone(&base_mem), false);
    let search_tool = MemorySearchTool::new(ws_dir.clone(), Arc::clone(&base_mem), false);

    // 1. Store colliding logical key `build_cmd` in Project A and Project B, plus a global preference.
    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        let res_a = store_tool
            .execute(trusted_scope_args(
                json!({
                    "key": "build_cmd",
                    "content": "cargo build --workspace --locked (alpha rust service)",
                    "category": "core",
                    "verification_status": "verified",
                    "repo_sha": "1111111",
                    "worktree_path": repo_a.display().to_string(),
                    "artifact_path": "reports/alpha-build.log"
                }),
                &ws_id,
                Some(&pid_a),
                "console:alpha",
            ))
            .await
            .unwrap();
        assert!(res_a.success, "{:?}", res_a.error);

        let res_b = store_tool
            .execute(trusted_scope_args(
                json!({
                    "key": "build_cmd",
                    "content": "pnpm --filter beta-web build (beta frontend)",
                    "category": "core",
                    "verification_status": "hypothesis"
                }),
                &ws_id,
                Some(&pid_b),
                "console:beta",
            ))
            .await
            .unwrap();
        assert!(res_b.success, "{:?}", res_b.error);

        let res_global = store_tool
            .execute(trusted_scope_args(
                json!({
                    "key": "guardian_style",
                    "content": "Guardian prefers terse verifiable engineering summaries",
                    "category": "core",
                    "scope": "global",
                    "verification_status": "verified"
                }),
                &ws_id,
                Some(&pid_a),
                "console:alpha",
            ))
            .await
            .unwrap();
        assert!(res_global.success, "{:?}", res_global.error);
    })
    .await;

    // 2. Verify exact `get` and `recall` isolation + lineage metadata + global visibility.
    let got_a = mem_a.get("build_cmd").await.unwrap().expect("Project A build_cmd");
    assert_eq!(got_a.key, "build_cmd");
    assert!(got_a.content.contains("alpha rust service"));
    assert_eq!(got_a.verification_status, Some(VerificationStatus::Verified));
    assert_eq!(got_a.lifecycle_state, Some(LifecycleState::Active));

    let got_b = mem_b.get("build_cmd").await.unwrap().expect("Project B build_cmd");
    assert_eq!(got_b.key, "build_cmd");
    assert!(got_b.content.contains("beta frontend"));
    assert_eq!(got_b.verification_status, Some(VerificationStatus::Hypothesis));

    // Global preference is visible to both Project A and Project B.
    assert!(mem_a.get("guardian_style").await.unwrap().is_some());
    assert!(mem_b.get("guardian_style").await.unwrap().is_some());

    let recall_in_a = recall_tool
        .execute(trusted_scope_args(
            json!({ "query": "build", "limit": 10 }),
            &ws_id,
            Some(&pid_a),
            "console:alpha",
        ))
        .await
        .unwrap();
    assert!(recall_in_a.output.contains("alpha rust service"));
    assert!(
        !recall_in_a.output.contains("beta frontend"),
        "Project B memory must never leak into Project A default recall: {}",
        recall_in_a.output
    );

    // Cross-project search returns both with explicit `[project:...]` labels.
    let cross = search_tool
        .execute(trusted_scope_args(
            json!({ "query": "build", "cross_project": true }),
            &ws_id,
            Some(&pid_a),
            "console:alpha",
        ))
        .await
        .unwrap();
    assert!(cross.output.contains(&format!("[project:{pid_a}]")), "{}", cross.output);
    assert!(cross.output.contains(&format!("[project:{pid_b}]")), "{}", cross.output);

    // 3. `newest_core_entries` (session_prefix), `load_recent_shared_context`, and `document_search` isolation.
    let principal_a = MemoryPrincipal {
        workspace_id: ws_id.clone(),
        agent_id: None,
        persona_id: None,
        session_key: Some("console:alpha-2".to_string()),
        channel: Some("console".to_string()),
        sender: Some("local-user".to_string()),
        owner_id: Some("owner-local".to_string()),
        require_owner_match: false,
        legacy_session_key: None,
        agent_partition: None,
    };
    let newest_a = mem_a.newest_core_entries(&principal_a, 20).await.unwrap();
    assert!(newest_a.iter().any(|e| e.content.contains("alpha rust service")));
    assert!(newest_a.iter().any(|e| e.content.contains("Guardian prefers terse")));
    assert!(!newest_a.iter().any(|e| e.content.contains("beta frontend")));

    // Append live chat message events in Project A and Project B; verify strict `load_recent_shared_context` isolation.
    mem_a
        .append_message_event(MessageEventInput {
            agent_partition: None,
            event_id: None,
            idempotency_key: None,
            workspace_id: ws_id.clone(),
            owner_id: Some("owner-local".to_string()),
            source: "chat".into(),
            channel: Some("console".to_string()),
            session_key: Some("console:alpha-1".to_string()),
            parent_session_key: None,
            run_id: None,
            parent_run_id: None,
            agent_id: None,
            persona_id: None,
            sender: Some("local-user".to_string()),
            recipient: None,
            role: "user".to_string(),
            event_type: "message.created".to_string(),
            subject: None,
            goal_id: None,
            causation_event_id: None,
            correlation_id: None,
            attempt_id: None,
            lease_epoch: None,
            config_generation_id: Some(0),
            config_source_revision: None,
            content: "alpha live deployment secret port 9101".to_string(),
            raw_payload_json: None,
            visibility: MemoryVisibility::Workspace,
        })
        .await
        .unwrap();
    mem_b
        .append_message_event(MessageEventInput {
            agent_partition: None,
            event_id: None,
            idempotency_key: None,
            workspace_id: ws_id.clone(),
            owner_id: Some("owner-local".to_string()),
            source: "chat".into(),
            channel: Some("console".to_string()),
            session_key: Some("console:beta-1".to_string()),
            parent_session_key: None,
            run_id: None,
            parent_run_id: None,
            agent_id: None,
            persona_id: None,
            sender: Some("local-user".to_string()),
            recipient: None,
            role: "user".to_string(),
            event_type: "message.created".to_string(),
            subject: None,
            goal_id: None,
            causation_event_id: None,
            correlation_id: None,
            attempt_id: None,
            lease_epoch: None,
            config_generation_id: Some(0),
            config_source_revision: None,
            content: "beta live payment webhook migration".to_string(),
            raw_payload_json: None,
            visibility: MemoryVisibility::Workspace,
        })
        .await
        .unwrap();

    let shared_in_a = mem_a
        .load_recent_shared_context(SharedContextQuery {
            principal: principal_a.clone(),
            since_event_id: None,
            limit: 20,
            include_roles: vec!["user".to_string(), "assistant".to_string()],
        })
        .await
        .unwrap();
    assert!(shared_in_a.iter().any(|e| e.content.contains("alpha live deployment")));
    assert!(
        !shared_in_a.iter().any(|e| e.content.contains("beta live payment")),
        "Project B live chat events must never leak into Project A shared context"
    );

    // Document search isolation across Project A and Project B.
    mem_a
        .ingest_document(DocumentIngestInput {
            agent_partition: None,
            document_id: Some("doc-alpha-spec".to_string()),
            workspace_id: ws_id.clone(),
            owner_id: Some("owner-local".to_string()),
            topic_id: None,
            task_id: None,
            source_message_event_id: None,
            source_kind: "user_document".to_string(),
            source_uri: None,
            title: Some("Alpha Architecture".to_string()),
            content: "shared_architecture_keyword alpha consensus protocol".to_string(),
            mime_type: Some("text/markdown".to_string()),
            visibility: MemoryVisibility::Workspace,
            metadata_json: None,
            session_key: None,
            agent_id: None,
            persona_id: None,
        })
        .await
        .unwrap();
    mem_b
        .ingest_document(DocumentIngestInput {
            agent_partition: None,
            document_id: Some("doc-beta-spec".to_string()),
            workspace_id: ws_id.clone(),
            owner_id: Some("owner-local".to_string()),
            topic_id: None,
            task_id: None,
            source_message_event_id: None,
            source_kind: "user_document".to_string(),
            source_uri: None,
            title: Some("Beta Architecture".to_string()),
            content: "shared_architecture_keyword beta UI design tokens".to_string(),
            mime_type: Some("text/markdown".to_string()),
            visibility: MemoryVisibility::Workspace,
            metadata_json: None,
            session_key: None,
            agent_id: None,
            persona_id: None,
        })
        .await
        .unwrap();

    let docs_in_a = mem_a
        .search_document_chunks(&principal_a, "shared_architecture_keyword", 10)
        .await
        .unwrap();
    assert_eq!(docs_in_a.len(), 1);
    assert_eq!(docs_in_a[0].chunk.document_id, "doc-alpha-spec");

    // 4. Rename / move Project A's directory -> preserves exact same `project_id` and recalls memories!
    let repo_a_moved = umbrella.path().join("moved").join("repo-alpha-renamed");
    fs::create_dir_all(repo_a_moved.parent().unwrap()).unwrap();
    fs::rename(&repo_a, &repo_a_moved).unwrap();

    let cfg_a_moved = config_for_project(&ws_dir, &repo_a_moved);
    assert_eq!(
        cfg_a_moved.active_project_id(),
        Some(pid_a.clone()),
        "moving/renaming Project A directory must preserve its exact project_id"
    );
    let mem_a_restarted = base_mem
        .with_project_scope(ProjectScopeMode::Project(cfg_a_moved.active_project_id().unwrap()))
        .unwrap();
    let recalled_after_move = mem_a_restarted.recall("alpha rust service", 5, None).await.unwrap();
    assert_eq!(recalled_after_move.len(), 1);
    assert_eq!(recalled_after_move[0].key, "build_cmd");
}

#[tokio::test]
async fn context_recall_relevance_floor_content_dedup_cjk_fts_and_provenance() {
    let tmp = TempDir::new().unwrap();
    let ws_dir = tmp.path();
    let raw_mem = SqliteMemory::with_embedder(ws_dir, Arc::new(SyntheticVectorEmbedder), 0.7, 0.3, 1_000, None)
        .unwrap()
        .with_project_id(Some("proj-recall01".to_string()));
    let mem: Arc<dyn Memory> = Arc::new(raw_mem);
    let ws_id = "ws-recall";
    let principal = MemoryPrincipal {
        workspace_id: ws_id.to_string(),
        agent_id: None,
        persona_id: None,
        session_key: Some("console:live".to_string()),
        channel: Some("console".to_string()),
        sender: Some("local-user".to_string()),
        owner_id: Some("owner-1".to_string()),
        require_owner_match: false,
        legacy_session_key: None,
        agent_partition: None,
    };

    // 1. Vector noise floor: ingest 2 irrelevant shell dumps (`score = 0.10` and `0.40 < 0.45`).
    for (doc_id, marker) in [
        ("tool-output:shell:noise-1", "LOW_NOISE_SHELL Cargo.lock dump"),
        ("tool-output:shell:noise-2", "BORDERLINE_SHELL git status dump"),
    ] {
        mem.ingest_document(DocumentIngestInput {
            agent_partition: None,
            document_id: Some(doc_id.to_string()),
            workspace_id: ws_id.to_string(),
            owner_id: Some("owner-1".to_string()),
            topic_id: None,
            task_id: None,
            source_message_event_id: None,
            source_kind: "tool_output".to_string(),
            source_uri: None,
            title: None,
            content: marker.to_string(),
            mime_type: Some("text/plain".to_string()),
            visibility: MemoryVisibility::Workspace,
            metadata_json: None,
            session_key: None,
            agent_id: None,
            persona_id: None,
        })
        .await
        .unwrap();
    }

    let noise_hits = mem.search_document_chunks(&principal, "QUERY_STATUS", 5).await.unwrap();
    assert!(
        noise_hits.is_empty(),
        "low-similarity tool_output noise (< 0.45) must return 0 false-positive hits: {noise_hits:?}"
    );

    // 2. Source-class ranking + repeated shell output dedup + distinct spec chunks preserved.
    for run in 1..=3 {
        mem.ingest_document(DocumentIngestInput {
            agent_partition: None,
            document_id: Some(format!("tool-output:shell:wt-{run}")),
            workspace_id: ws_id.to_string(),
            owner_id: Some("owner-1".to_string()),
            topic_id: None,
            task_id: None,
            source_message_event_id: None,
            source_kind: "tool_output".to_string(),
            source_uri: None,
            title: None,
            content: "handoff_checkpoint_token git worktree list   output   identical".to_string(),
            mime_type: Some("text/plain".to_string()),
            visibility: MemoryVisibility::Workspace,
            metadata_json: None,
            session_key: None,
            agent_id: None,
            persona_id: None,
        })
        .await
        .unwrap();
    }

    // Two-chunk curated spec document (`chunk 0` vs `chunk 1` have distinct content_sha256).
    let long_part_1 = format!(
        "## Section One\nhandoff_checkpoint_token curated milestone alpha. {}",
        "detail_alpha ".repeat(140)
    );
    let long_part_2 = format!(
        "## Section Two\nhandoff_checkpoint_token curated milestone beta. {}",
        "detail_beta ".repeat(140)
    );
    let spec_doc = mem
        .ingest_document(DocumentIngestInput {
            agent_partition: None,
            document_id: Some("doc-curated-spec".to_string()),
            workspace_id: ws_id.to_string(),
            owner_id: Some("owner-1".to_string()),
            topic_id: None,
            task_id: None,
            source_message_event_id: None,
            source_kind: "user_document".to_string(),
            source_uri: None,
            title: Some("Milestone Spec".to_string()),
            content: format!("{long_part_1}\n\n{long_part_2}"),
            mime_type: Some("text/markdown".to_string()),
            visibility: MemoryVisibility::Workspace,
            metadata_json: None,
            session_key: None,
            agent_id: None,
            persona_id: None,
        })
        .await
        .unwrap();
    assert!(spec_doc.chunk_count >= 2, "spec fixture must split into >= 2 chunks");

    let ranked = mem
        .search_document_chunks(&principal, "handoff_checkpoint_token", 10)
        .await
        .unwrap();
    let shell_count = ranked
        .iter()
        .filter(|r| r.chunk.document_id.starts_with("tool-output:shell:wt-"))
        .count();
    let spec_chunk_count = ranked
        .iter()
        .filter(|r| r.chunk.document_id == "doc-curated-spec")
        .count();
    assert_eq!(
        shell_count, 1,
        "3 identical tool-output:shell runs must collapse to 1 via normalized content_sha256"
    );
    assert_eq!(
        spec_chunk_count, 2,
        "distinct chunks of the same spec document must NOT be collapsed as duplicates"
    );
    assert_eq!(
        ranked[0].source_kind.as_deref(),
        Some("user_document"),
        "curated user_document must rank above raw tool_output"
    );

    // 3. Unspaced Han/East-Asian + mixed-script tokenization in `build_safe_fts_query`, memory recall, and document search.
    // Code points constructed via `[u32]` slice per repository English-source boundary (`src/decision_engine/prediction/builtin/tests.rs`).
    fn codepoints_to_string(points: &[u32]) -> String {
        points.iter().copied().filter_map(char::from_u32).collect()
    }
    let cjk_query = codepoints_to_string(&[0x672a, 0x5b8c, 0x6210, 0x4efb, 0x52a1, 0x6c47, 0x603b, 0x4ea4, 0x63a5]);
    let cjk_mem_body = format!(
        "PRX-126 {}: W3 verification",
        codepoints_to_string(&[
            0x5f53, 0x524d, 0x672a, 0x5b8c, 0x6210, 0x4efb, 0x52a1, 0x6e05, 0x5355, 0x4e0e, 0x4ea4, 0x63a5, 0x8bf4,
            0x660e,
        ])
    );
    let cjk_doc_title = codepoints_to_string(&[0x4ea4, 0x63a5, 0x5feb, 0x7167]);
    let cjk_doc_body = codepoints_to_string(&[
        0x672c, 0x8f6e, 0x672a, 0x5b8c, 0x6210, 0x4efb, 0x52a1, 0x4e0e, 0x4ea4, 0x63a5, 0x6c47, 0x603b, 0x003a, 0x0020,
        0x6743, 0x9650, 0x63a2, 0x9488, 0x6d4b, 0x8bd5,
    ]);

    let cjk_fts = topic::build_safe_fts_query(&cjk_query);
    assert!(!cjk_fts.is_empty(), "unspaced Han query must produce FTS prefix terms");
    let mut env = RuntimeEnvelope::console(ws_id, "console:live")
        .with_channel("console")
        .with_sender("local-user");
    env.owner_id = Some("owner-1".to_string());
    env.project_id = Some("proj-recall01".to_string());
    let seed_wctx = env.memory_write_context("direct");
    mem.store_with_context(
        "cjk_handoff",
        &cjk_mem_body,
        MemoryCategory::Core,
        None,
        Some(&seed_wctx),
    )
    .await
    .unwrap();
    mem.ingest_document(DocumentIngestInput {
        agent_partition: None,
        document_id: Some("doc-cjk-checkpoint".to_string()),
        workspace_id: ws_id.to_string(),
        owner_id: Some("owner-1".to_string()),
        topic_id: None,
        task_id: None,
        source_message_event_id: None,
        source_kind: "user_document".to_string(),
        source_uri: None,
        title: Some(cjk_doc_title),
        content: cjk_doc_body,
        mime_type: Some("text/markdown".to_string()),
        visibility: MemoryVisibility::Workspace,
        metadata_json: None,
        session_key: None,
        agent_id: None,
        persona_id: None,
    })
    .await
    .unwrap();

    let cjk_mem_hits = mem.recall(&cjk_query, 5, None).await.unwrap();
    assert!(
        cjk_mem_hits.iter().any(|e| e.key == "cjk_handoff"),
        "Han recall must match unspaced ideographic memory: {cjk_mem_hits:?}"
    );
    let cjk_doc_hits = mem.search_document_chunks(&principal, &cjk_query, 5).await.unwrap();
    assert!(
        cjk_doc_hits.iter().any(|d| d.chunk.document_id == "doc-cjk-checkpoint"),
        "Han document search must match ideographic checkpoint document: {cjk_doc_hits:?}"
    );

    // 4. Provenance labels & anti-hallucination framing in `scoped_recall`.
    let mut mem_cfg = crate::config::MemoryConfig::default();
    mem_cfg.min_relevance_score = 0.0;
    let scope = RecallScope::from_envelope(&env, &mem_cfg, "direct");
    let recalled = scoped_recall(mem.as_ref(), &scope, &cjk_query, 16_384).await;

    assert!(
        recalled.preamble.contains("[Memory context]\n- cjk_handoff:"),
        "unexpected preamble: {}",
        recalled.preamble
    );
    assert!(recalled.preamble.contains("source_kind="));
    assert!(recalled.preamble.contains("project=proj-recall01"));
    assert!(recalled.preamble.contains("created_at="));
    assert!(
        recalled
            .preamble
            .contains("[Document evidence]\n(Auxiliary background retrieval")
    );
}

#[tokio::test]
async fn xin_v4_to_v5_migration_and_project_coord_claims_defects_and_distill() {
    let umbrella = TempDir::new().unwrap();
    let ws_dir = umbrella.path().join("workspace");
    let repo_a = umbrella.path().join("repo-a");
    let repo_b = umbrella.path().join("repo-b");
    fs::create_dir_all(repo_a.join(".git")).unwrap();
    fs::create_dir_all(repo_b.join(".git")).unwrap();
    fs::create_dir_all(ws_dir.join("xin")).unwrap();

    let cfg_a = config_for_project(&ws_dir, &repo_a);
    let cfg_b = config_for_project(&ws_dir, &repo_b);
    let pid_a = cfg_a.active_project_id().unwrap().to_string();
    let pid_b = cfg_b.active_project_id().unwrap().to_string();
    assert_ne!(pid_a, pid_b);
    let ws_id = cfg_a.workspace_id().into_owned();

    // 1. Seed a genuine v4 `xin/tasks.db` in an uncached staging directory (all v4 tables intact,
    //    v5 columns/indexes stripped, `PRAGMA user_version = 4`), copy it into `ws_dir/xin/tasks.db`
    //    before `CHECKED_PATHS` has ever seen `ws_dir`, and verify non-destructive upgrade to v5!
    let v4_stage_ws = umbrella.path().join("v4-stage-ws");
    fs::create_dir_all(&v4_stage_ws).unwrap();
    let v4_stage_cfg = config_for_project(&v4_stage_ws, &repo_a);
    let _ = list_tasks(&v4_stage_cfg).unwrap();
    let staged_xin_db = v4_stage_ws.join("xin").join("tasks.db");
    {
        let conn = Connection::open(&staged_xin_db).unwrap();
        conn.execute_batch(
            "DROP INDEX IF EXISTS idx_xin_tasks_project;
             DROP INDEX IF EXISTS idx_xin_steps_project;
             ALTER TABLE xin_tasks DROP COLUMN project_id;
             ALTER TABLE xin_tasks DROP COLUMN assignee_session_key;
             ALTER TABLE xin_tasks DROP COLUMN manual_claim;
             ALTER TABLE xin_tasks DROP COLUMN evidence_json;
             ALTER TABLE xin_tasks DROP COLUMN handoff_json;
             ALTER TABLE xin_steps DROP COLUMN project_id;
             ALTER TABLE xin_steps DROP COLUMN assignee_session_key;
             ALTER TABLE xin_steps DROP COLUMN manual_claim;
             ALTER TABLE xin_steps DROP COLUMN evidence_json;
             ALTER TABLE xin_steps DROP COLUMN handoff_json;
             INSERT INTO xin_tasks (id, name, created_at, updated_at, next_run_at)
             VALUES ('legacy-v4-task', 'Legacy V4 Task', '2026-12-05T00:00:00Z', '2026-12-05T00:00:00Z', '2026-12-05T00:00:00Z');
             PRAGMA user_version = 4;
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
    }
    let xin_db = ws_dir.join("xin").join("tasks.db");
    fs::copy(&staged_xin_db, &xin_db).unwrap();

    // Opening via Xin store migrates v4 -> v5 without error and preserves `legacy-v4-task`!
    let migrated_tasks = list_tasks(&cfg_a).unwrap();
    assert_eq!(migrated_tasks.len(), 1);
    assert_eq!(migrated_tasks[0].id, "legacy-v4-task");

    let mem: Arc<dyn Memory> = Arc::new(SqliteMemory::new(&ws_dir).unwrap());
    let security = full_security(&ws_dir);
    let coord_a = ProjectCoordTool::new(new_shared(cfg_a.clone()), Arc::clone(&mem), Arc::clone(&security));
    let coord_b = ProjectCoordTool::new(new_shared(cfg_b.clone()), Arc::clone(&mem), Arc::clone(&security));

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        // 2. Controller 1 claims `implement-permissions`; Controller 2 racing on same task is rejected!
        let claim_1 = coord_a
            .execute(trusted_scope_args(
                json!({
                    "action": "task_claim",
                    "task_id": "implement-permissions",
                    "title": "Implement macOS permission probes",
                    "controller_id": "controller-console",
                    "assignee_session_key": "console:session-1",
                    "lease_ttl_secs": 600
                }),
                &ws_id,
                Some(&pid_a),
                "console:session-1",
            ))
            .await
            .unwrap();
        assert!(claim_1.success, "{:?}", claim_1.error);
        let claim_1_json: Value = serde_json::from_str(&claim_1.output).unwrap();
        assert_eq!(claim_1_json["task"]["lease_epoch"], 1);

        // `due_tasks` must NOT pick up `manual_claim = 1` tasks!
        let due = due_tasks(&cfg_a, Utc::now() + Duration::hours(1)).unwrap();
        assert!(
            due.iter().all(|t| t.id != "implement-permissions"),
            "manual_claim=1 task must be excluded from background due_tasks"
        );

        let claim_2_conflict = coord_a
            .execute(trusted_scope_args(
                json!({
                    "action": "task_claim",
                    "task_id": "implement-permissions",
                    "controller_id": "controller-cli",
                    "assignee_session_key": "cli:session-2"
                }),
                &ws_id,
                Some(&pid_a),
                "cli:session-2",
            ))
            .await
            .unwrap();
        assert!(
            !claim_2_conflict.success,
            "second controller must be rejected while lease is active"
        );
        assert!(
            claim_2_conflict
                .error
                .unwrap_or_default()
                .contains("task_claim_conflict")
        );

        // Stale lease_epoch complete fails with `lease_epoch_conflict`.
        let bad_epoch = coord_a
            .execute(trusted_scope_args(
                json!({
                    "action": "task_complete",
                    "task_id": "implement-permissions",
                    "lease_epoch": 99,
                    "summary": "wrong epoch"
                }),
                &ws_id,
                Some(&pid_a),
                "console:session-1",
            ))
            .await
            .unwrap();
        assert!(!bad_epoch.success);
        assert!(bad_epoch.error.unwrap_or_default().contains("lease_epoch_conflict"));

        // Handoff from Controller 1 -> Controller 2 can now claim with incremented epoch!
        let handoff = coord_a
            .execute(trusted_scope_args(
                json!({
                    "action": "task_handoff",
                    "task_id": "implement-permissions",
                    "lease_epoch": 1,
                    "assignee_session_key": "cli:session-2",
                    "handoff_json": { "next": "run macOS doctor checks" }
                }),
                &ws_id,
                Some(&pid_a),
                "console:session-1",
            ))
            .await
            .unwrap();
        assert!(handoff.success, "{:?}", handoff.error);

        let claim_2_ok = coord_a
            .execute(trusted_scope_args(
                json!({
                    "action": "task_claim",
                    "task_id": "implement-permissions",
                    "controller_id": "controller-cli",
                    "assignee_session_key": "cli:session-2"
                }),
                &ws_id,
                Some(&pid_a),
                "cli:session-2",
            ))
            .await
            .unwrap();
        assert!(claim_2_ok.success, "{:?}", claim_2_ok.error);
        let claim_2_json: Value = serde_json::from_str(&claim_2_ok.output).unwrap();
        let epoch_2 = claim_2_json["task"]["lease_epoch"].as_i64().unwrap();
        assert_eq!(epoch_2, 3);

        let completed = coord_a
            .execute(trusted_scope_args(
                json!({
                    "action": "task_complete",
                    "task_id": "implement-permissions",
                    "lease_epoch": epoch_2,
                    "summary": "Landed and verified",
                    "evidence_json": { "commit": "abc1234" }
                }),
                &ws_id,
                Some(&pid_a),
                "cli:session-2",
            ))
            .await
            .unwrap();
        assert!(completed.success, "{:?}", completed.error);

        // 3. Project defects deduplication + cross_project compact refs (no raw unrelated summary leak!).
        let d1 = coord_a
            .execute(json!({
                "action": "defect_upsert",
                "title": "Vector noise in document recall",
                "summary": "Confidential alpha root cause details",
                "severity": "high",
                "repo_sha": "deadbeef"
            }))
            .await
            .unwrap();
        assert!(d1.success);
        let d1_json: Value = serde_json::from_str(&d1.output).unwrap();
        assert_eq!(d1_json["created"], true);
        let defect_id = d1_json["defect"]["defect_id"].as_str().unwrap().to_string();

        let d1_dup = coord_a
            .execute(json!({
                "action": "defect_upsert",
                "title": "  vector   noise in document recall ",
                "summary": "Updated alpha root cause details",
                "severity": "critical"
            }))
            .await
            .unwrap();
        let d1_dup_json: Value = serde_json::from_str(&d1_dup.output).unwrap();
        assert_eq!(d1_dup_json["deduplicated"], true);
        assert_eq!(d1_dup_json["defect"]["defect_id"], defect_id);

        let _d_b = coord_b
            .execute(json!({
                "action": "defect_upsert",
                "title": "Beta CSS RTL alignment glitch",
                "summary": "Secret beta layout details",
                "severity": "low"
            }))
            .await
            .unwrap();

        let list_a = coord_a.execute(json!({ "action": "defect_list" })).await.unwrap();
        assert!(list_a.output.contains("Updated alpha root cause details"));
        assert!(!list_a.output.contains("Secret beta layout details"));

        let list_cross = coord_a
            .execute(json!({ "action": "defect_list", "cross_project": true }))
            .await
            .unwrap();
        assert!(list_cross.output.contains(&defect_id));
        assert!(
            !list_cross.output.contains("Updated alpha root cause details")
                && !list_cross.output.contains("Secret beta layout details"),
            "cross_project defect_list must return compact reference IDs only without raw summaries: {}",
            list_cross.output
        );

        let verified_def = coord_a
            .execute(json!({
                "action": "defect_verify",
                "defect_id": defect_id,
                "status": "verified",
                "fix_commit_sha": "cafebabe",
                "test_result": "12/12 unit tests green"
            }))
            .await
            .unwrap();
        assert!(verified_def.success);

        // 4. `distill_to_md`: promotes ONLY `verification_status = 'verified'` project memories!
        let mem_a_verified = mem
            .with_project_scope(ProjectScopeMode::Project(pid_a.clone()))
            .unwrap()
            .with_write_lineage(MemoryWriteLineage {
                verification_status: Some(VerificationStatus::Verified),
                lifecycle_state: Some(LifecycleState::Active),
                source_confidence: Some(0.95),
                repo_sha: Some("cafebabe".to_string()),
                worktree_path: None,
                artifact_path: Some("reports/proof.md".to_string()),
                superseded_by: None,
            })
            .unwrap();
        let mem_a_hypothesis = mem
            .with_project_scope(ProjectScopeMode::Project(pid_a.clone()))
            .unwrap()
            .with_write_lineage(MemoryWriteLineage {
                verification_status: Some(VerificationStatus::Hypothesis),
                lifecycle_state: Some(LifecycleState::Active),
                ..MemoryWriteLineage::default()
            })
            .unwrap();
        mem_a_verified
            .store(
                "arch_rule_1",
                "Enforce cosine >= 0.35 on vector chunk recall",
                MemoryCategory::Core,
                None,
            )
            .await
            .unwrap();
        mem_a_hypothesis
            .store(
                "unverified_guess",
                "Maybe network jitter caused timeout",
                MemoryCategory::Core,
                None,
            )
            .await
            .unwrap();

        let distill = coord_a.execute(json!({ "action": "distill_to_md" })).await.unwrap();
        assert!(distill.success, "{:?}", distill.error);
        let distilled_path = ws_dir.join("projects").join(&pid_a).join("MEMORY.md");
        let distilled_md = fs::read_to_string(&distilled_path).unwrap();
        assert!(distilled_md.contains("arch_rule_1"));
        assert!(distilled_md.contains("repo_sha=cafebabe"));
        assert!(
            !distilled_md.contains("unverified_guess"),
            "unverified hypotheses must NOT be promoted into curated MEMORY.md"
        );
    })
    .await;
}

#[tokio::test]
async fn atomic_cas_tools_group_prompt_isolation_snapshot_and_hygiene() {
    let tmp = TempDir::new().unwrap();
    let ws_dir = tmp.path();
    let security = full_security(ws_dir);
    let writer = FileWriteTool::new(Arc::clone(&security));
    let editor = FileEditTool::new(Arc::clone(&security));

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        // 1. `file_write` + `file_edit` return `sha256=...`, reject stale `expected_sha256`, and archive `.md`!
        let w1 = writer
            .execute(json!({
                "path": "DESIGN.md",
                "content": "# Design\nStatus: draft\n"
            }))
            .await
            .unwrap();
        assert!(w1.success);
        assert!(w1.output.contains("sha256="), "output: {}", w1.output);
        let sha1 = crate::tools::atomic_file_cas::sha256_hex(b"# Design\nStatus: draft\n");
        assert!(w1.output.contains(&sha1));

        let stale_edit = editor
            .execute(json!({
                "path": "DESIGN.md",
                "old_string": "draft",
                "new_string": "clobbered",
                "expected_sha256": "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
            }))
            .await
            .unwrap();
        assert!(!stale_edit.success);
        assert!(stale_edit.error.unwrap_or_default().contains("revision_conflict"));
        assert_eq!(
            fs::read_to_string(ws_dir.join("DESIGN.md")).unwrap(),
            "# Design\nStatus: draft\n"
        );

        let ok_edit = editor
            .execute(json!({
                "path": "DESIGN.md",
                "old_string": "draft",
                "new_string": "verified",
                "expected_sha256": sha1
            }))
            .await
            .unwrap();
        assert!(ok_edit.success, "{:?}", ok_edit.error);
        assert_eq!(
            fs::read_to_string(ws_dir.join("DESIGN.md")).unwrap(),
            "# Design\nStatus: verified\n"
        );
        let history_files: Vec<_> = fs::read_dir(ws_dir.join("state").join("md-history"))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(history_files.len(), 1);
        assert_eq!(
            fs::read_to_string(history_files[0].path()).unwrap(),
            "# Design\nStatus: draft\n"
        );
    })
    .await;

    // 2. Unmodified `MEMORY.md` template is skipped; populated `MEMORY.md` is injected in DM but NEVER in group chat!
    crate::identity::scaffold::scaffold_workspace(ws_dir, &Default::default()).unwrap();
    let dm_unmodified =
        crate::channels::build_system_prompt(ws_dir, "test-model", &[], None, None, AutonomyLevel::Full);
    assert!(
        !dm_unmodified.contains("### MEMORY.md"),
        "unmodified scaffold MEMORY.md boilerplate must not waste prompt tokens"
    );

    fs::write(
        ws_dir.join("MEMORY.md"),
        "# MEMORY.md\n- Private guardian architecture secret\n",
    )
    .unwrap();
    let dm_populated = crate::channels::build_system_prompt(ws_dir, "test-model", &[], None, None, AutonomyLevel::Full);
    assert!(dm_populated.contains("Private guardian architecture secret"));

    let group_prompt_ctx = crate::agent::prompt::PromptContext {
        workspace_dir: ws_dir,
        model_name: "test-model",
        skills: &[],
        identity_config: None,
        bootstrap_max_chars: None,
        native_tools: true,
        autonomy: AutonomyLevel::Full,
    };
    let group_prompt = crate::agent::prompt::SystemPromptBuilder::with_defaults()
        .without_memory_md()
        .build(&group_prompt_ctx)
        .unwrap();
    assert!(
        !group_prompt.contains("Private guardian architecture secret"),
        "MEMORY.md must NEVER be injected in shared/group channel prompts"
    );
    let _ = HashMap::<String, String>::new();
}

#[test]
fn config_schema_fixture_matches_live_schemars_output() {
    let schema = schemars::schema_for!(crate::config::Config);
    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("config-schema.json");
    if std::env::var("PRX_SYNC_CONFIG_SCHEMA").as_deref() == Ok("1") {
        let rendered = serde_json::to_string(&schema).unwrap();
        fs::write(&fixture_path, rendered).unwrap();
    }
    let actual = serde_json::to_value(&schema).unwrap();
    let expected: Value = serde_json::from_str(&fs::read_to_string(&fixture_path).unwrap()).unwrap();
    assert_eq!(
        actual, expected,
        "tests/fixtures/config-schema.json must stay synced with Config JsonSchema"
    );
}

#[tokio::test]
async fn xin_v5_to_v6_migration_preserves_legacy_coord_rows() {
    let umbrella = TempDir::new().unwrap();
    let stage_ws = umbrella.path().join("v5-stage-ws");
    let target_ws = umbrella.path().join("v5-target-ws");
    let repo = umbrella.path().join("repo-v5");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(&stage_ws).unwrap();
    fs::create_dir_all(target_ws.join("xin")).unwrap();

    let stage_cfg = config_for_project(&stage_ws, &repo);
    let target_cfg = config_for_project(&target_ws, &repo);
    let pid = target_cfg.active_project_id().unwrap().to_string();
    let _ = list_tasks(&stage_cfg).unwrap();

    let staged_db = stage_ws.join("xin").join("tasks.db");
    {
        let conn = Connection::open(&staged_db).unwrap();
        conn.execute_batch(
            "DROP TABLE IF EXISTS xin_coord_deps;
             DROP TABLE IF EXISTS xin_coord_slots;
             DROP TABLE IF EXISTS xin_coord_controls;
             DROP TABLE IF EXISTS xin_coord_receipts;
             DROP TABLE IF EXISTS xin_coord_notices;
             DROP INDEX IF EXISTS idx_xin_tasks_coord_pool;
             ALTER TABLE xin_tasks DROP COLUMN coord_status;
             ALTER TABLE xin_tasks DROP COLUMN acceptance_criteria;
             ALTER TABLE xin_tasks DROP COLUMN resource_pool;
             INSERT INTO xin_tasks (id, project_id, name, manual_claim, status, created_at, updated_at, next_run_at)
             VALUES ('legacy-v5-coord', 'proj-v5', 'Legacy V5 Coord', 1, 'pending',
                     '2026-12-08T00:00:00Z', '2026-12-08T00:00:00Z', '2026-12-08T00:00:00Z');
             PRAGMA user_version = 5;
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
    }
    fs::copy(&staged_db, target_ws.join("xin").join("tasks.db")).unwrap();

    let migrated = list_tasks(&target_cfg).unwrap();
    assert_eq!(migrated.len(), 1);
    assert_eq!(migrated[0].id, "legacy-v5-coord");

    let mem: Arc<dyn Memory> = Arc::new(SqliteMemory::new(&target_ws).unwrap());
    let coord = ProjectCoordTool::new(new_shared(target_cfg), mem, full_security(&target_ws));
    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        let reg = coord
            .execute(json!({
                "action": "task_register",
                "project_id": pid,
                "task_id": "v6-after-v5",
                "title": "Post V5->V6 Task"
            }))
            .await
            .unwrap();
        assert!(reg.success, "{:?}", reg.error);
    })
    .await;
}
