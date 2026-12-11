//! Project-scoped memory routing, evidence lineage metadata, and defect registry contract.

use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::traits::{LifecycleState, Memory, VerificationStatus};

/// Effective project routing mode applied to a [`Memory`] handle view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectScopeMode {
    /// Isolate writes and reads to `project_id` (reads admit `project_id = ?` or global `NULL`).
    Project(String),
    /// Global scope (`scope = "global"`): writes store `project_id = NULL` without key prefixing.
    Global,
    /// Intentional cross-project read (`cross_project = true`): includes rows from other projects
    /// labeled with `[project:<id>]`.
    CrossProject { active_project_id: Option<String> },
}

/// Evidence lineage and epistemic verification metadata attached to a memory write.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemoryWriteLineage {
    pub verification_status: Option<VerificationStatus>,
    pub lifecycle_state: Option<LifecycleState>,
    pub source_confidence: Option<f64>,
    pub repo_sha: Option<String>,
    pub worktree_path: Option<String>,
    pub artifact_path: Option<String>,
    pub superseded_by: Option<String>,
}

/// Persisted row in `project_defects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDefectRecord {
    pub defect_id: String,
    pub workspace_id: String,
    pub project_id: String,
    pub dedup_fingerprint: String,
    pub severity: String,
    pub status: String,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qa_actor: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Compact cross-project defect reference (avoids leaking raw unrelated summaries).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDefectRef {
    pub defect_id: String,
    pub project_id: String,
    pub severity: String,
    pub status: String,
    pub updated_at: String,
}

/// Input for `defect_upsert`.
#[derive(Debug, Clone)]
pub struct ProjectDefectUpsert {
    pub workspace_id: String,
    pub project_id: String,
    pub defect_id: Option<String>,
    pub dedup_fingerprint: Option<String>,
    pub severity: String,
    pub status: Option<String>,
    pub title: String,
    pub summary: String,
    pub session_key: Option<String>,
    pub repo_sha: Option<String>,
    pub worktree_path: Option<String>,
    pub artifact_path: Option<String>,
    pub test_result: Option<String>,
    pub fix_commit_sha: Option<String>,
    pub blocker_class: Option<String>,
    pub verification_mode: Option<String>,
    pub qa_actor: Option<String>,
}

/// Input for `defect_verify`.
#[derive(Debug, Clone)]
pub struct ProjectDefectVerify {
    pub workspace_id: String,
    pub project_id: String,
    pub defect_id: String,
    pub status: String,
    pub test_result: Option<String>,
    pub fix_commit_sha: Option<String>,
    pub artifact_path: Option<String>,
    pub verification_mode: Option<String>,
    pub qa_actor: Option<String>,
}

/// Verified memory candidate returned for `distill_to_md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedProjectMemory {
    pub id: String,
    pub key: String,
    pub content: String,
    pub category: String,
    pub updated_at: String,
    pub repo_sha: Option<String>,
    pub worktree_path: Option<String>,
    pub artifact_path: Option<String>,
    pub source_event_id: Option<String>,
}

/// Repository capability implemented by `SqliteMemory` for `project_defects` and distillation.
#[async_trait]
pub trait ProjectDefectStore: Send + Sync {
    async fn upsert_defect(&self, input: ProjectDefectUpsert) -> anyhow::Result<(ProjectDefectRecord, bool)>;

    async fn verify_defect(&self, input: ProjectDefectVerify) -> anyhow::Result<Option<ProjectDefectRecord>>;

    async fn list_project_defects(
        &self,
        workspace_id: &str,
        project_id: &str,
        status_filter: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<ProjectDefectRecord>>;

    async fn list_cross_project_defect_refs(
        &self,
        workspace_id: &str,
        status_filter: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<ProjectDefectRef>>;

    async fn list_verified_project_memories(
        &self,
        workspace_id: &str,
        project_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<VerifiedProjectMemory>>;

    async fn has_registered_session(&self, session_key: &str) -> anyhow::Result<bool>;
}

tokio::task_local! {
    static INSTALLED_PROJECT_ID: Option<String>;
}

/// Run `future` with `project_id` installed as the ambient turn project scope.
pub async fn scope_turn<F: Future>(project_id: Option<String>, future: F) -> F::Output {
    let cleaned = project_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    INSTALLED_PROJECT_ID.scope(cleaned, future).await
}

/// Return the ambient turn `project_id`, if installed.
#[must_use]
pub fn current_project_id() -> Option<String> {
    INSTALLED_PROJECT_ID.try_with(Clone::clone).ok().flatten()
}

/// Decorate `memory` with the ambient project scope when `memory` has no explicit scope yet.
#[must_use]
pub fn apply(memory: &Arc<dyn Memory>) -> Arc<dyn Memory> {
    if memory.active_project_id().is_some() {
        return Arc::clone(memory);
    }
    if let Some(pid) = current_project_id()
        && let Some(scoped) = memory.with_project_scope(ProjectScopeMode::Project(pid))
    {
        return scoped;
    }
    Arc::clone(memory)
}

/// Decorate `memory` with `project_id` when `Some`.
#[must_use]
pub fn apply_project_id(memory: &Arc<dyn Memory>, project_id: Option<&str>) -> Arc<dyn Memory> {
    if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(scoped) = memory.with_project_scope(ProjectScopeMode::Project(pid.to_string()))
    {
        return scoped;
    }
    apply(memory)
}
