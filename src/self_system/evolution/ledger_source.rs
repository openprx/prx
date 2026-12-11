//! Bridges PRX's durable `message_events` ledger, `project_defects` store, and
//! `SkillLifecycleStore` experience receipts into [`AnalyzerDataSource`].

use crate::config::Config;
use crate::memory::project_scope::ProjectDefectStore;
use crate::memory::{self, Memory, MemoryPrincipal, MessageEvent, SqliteMemory};
use crate::self_system::evolution::analyzer::AnalyzerDataSource;
use crate::self_system::evolution::record::{
    Actor, AnnotationSource, DecisionLog, DecisionType, MemoryAccessLog, MemoryAction, Outcome, TaskType,
};
use crate::self_system::evolution::storage::AsyncJsonlWriter;
use crate::skills::lifecycle::{ExperienceOutcome, OwnerScope, SkillLifecycleStore};
use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

const MAX_LEDGER_SCAN: usize = 50_000;
const MAX_DEFECT_SCAN: usize = 500;

/// Production [`AnalyzerDataSource`] backed by `brain.db` (`message_events` +
/// `project_defects`), `SkillLifecycleStore` experiences, and JSONL logs.
pub struct LedgerAnalyzerDataSource {
    memory: Arc<dyn Memory>,
    sqlite_defects: Option<Arc<SqliteMemory>>,
    writer: Arc<AsyncJsonlWriter>,
    workspace_dir: PathBuf,
    workspace_id: String,
    worker_workspace_root: String,
    lifecycle_owner: Option<OwnerScope>,
}

impl LedgerAnalyzerDataSource {
    /// Construct a ledger-backed analyzer data source from the pinned runtime [`Config`].
    pub fn from_config(config: &Config, writer: Arc<AsyncJsonlWriter>) -> Option<Arc<dyn AnalyzerDataSource>> {
        let memory = memory::create_memory_with_storage_and_routes(
            &config.memory,
            &config.embedding_routes_with_references(),
            Some(&config.storage.provider.config),
            &config.workspace_dir,
            memory::EmbeddingRootCredential::from_config(config),
        )
        .ok()?;

        let sqlite_defects = SqliteMemory::new(&config.workspace_dir).ok().map(Arc::new);
        let workspace_id = config.workspace_id().into_owned();
        let worker_workspace_root = config
            .sessions_spawn
            .worker_workspace_root
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    config.workspace_dir.join(path)
                }
            })
            .unwrap_or_else(|| config.workspace_dir.join("workers"))
            .to_string_lossy()
            .to_string();

        let lifecycle_owner = config.skills_lifecycle.owner().ok().flatten();

        Some(Arc::new(Self {
            memory: Arc::from(memory),
            sqlite_defects,
            writer,
            workspace_dir: config.workspace_dir.clone(),
            workspace_id,
            worker_workspace_root,
            lifecycle_owner,
        }))
    }

    async fn load_events_since(&self, since: DateTime<Utc>) -> Vec<MessageEvent> {
        let principal = MemoryPrincipal {
            workspace_id: self.workspace_id.clone(),
            agent_id: Some("self_system".to_string()),
            ..MemoryPrincipal::default()
        };
        let end = Utc::now() + Duration::minutes(5);
        let Ok(events) = self
            .memory
            .list_message_events_time_range(
                &principal,
                Some(&self.worker_workspace_root),
                &since.to_rfc3339(),
                &end.to_rfc3339(),
                MAX_LEDGER_SCAN,
            )
            .await
        else {
            return Vec::new();
        };

        events
            .into_iter()
            .filter(|event| {
                let event_ws = event.workspace_id.as_str();
                let matches_main = event_ws == self.workspace_id.as_str();
                let matches_worker = event_ws == self.worker_workspace_root.as_str()
                    || std::path::Path::new(event_ws).starts_with(&self.worker_workspace_root);
                matches_main || matches_worker
            })
            .collect()
    }

    async fn append_defect_decisions(
        &self,
        since: DateTime<Utc>,
        seen: &mut HashSet<String>,
        out: &mut Vec<DecisionLog>,
    ) {
        let Some(sqlite) = self.sqlite_defects.as_ref() else {
            return;
        };
        let Ok(refs) = sqlite
            .list_cross_project_defect_refs(&self.workspace_id, None, MAX_DEFECT_SCAN)
            .await
        else {
            return;
        };

        for defect in refs {
            let Some(updated_at) = parse_rfc3339(&defect.updated_at) else {
                continue;
            };
            if updated_at < since {
                continue;
            }
            let trace_id = format!("defect:{}", defect.defect_id);
            if !seen.insert(trace_id.clone()) {
                continue;
            }
            let status_lower = defect.status.to_ascii_lowercase();
            let outcome = if matches!(status_lower.as_str(), "resolved" | "verified" | "closed") {
                Outcome::Success
            } else {
                Outcome::Failure
            };
            let correction = (outcome == Outcome::Failure).then(|| {
                format!(
                    "qa_defect:{}:{}",
                    defect.severity.to_ascii_lowercase(),
                    defect.defect_id.trim()
                )
            });
            out.push(DecisionLog::new(
                defect.updated_at,
                format!("coord:{}", defect.project_id),
                trace_id,
                DecisionType::RuntimePolicy,
                TaskType::Evaluation,
                severity_to_risk(&defect.severity),
                Actor::System,
                format!("{}:{}", defect.project_id, defect.defect_id),
                format!("project_defect:{status_lower}"),
                outcome,
                0,
                0,
                correction,
                "coord_qa_gate".to_string(),
            ));
        }
    }

    fn read_skill_hydration_memory_logs(
        &self,
        since: DateTime<Utc>,
        seen: &mut HashSet<String>,
        out: &mut Vec<MemoryAccessLog>,
    ) {
        let Some(owner) = self.lifecycle_owner.clone() else {
            return;
        };
        let Ok(Some(store)) = SkillLifecycleStore::open_existing(&self.workspace_dir, owner) else {
            return;
        };
        let Ok(experiences) = store.list_learning_experiences() else {
            return;
        };
        for exp in experiences {
            let Some(terminal) = exp.terminal.as_ref() else {
                continue;
            };
            if terminal.joined_at < since {
                continue;
            }
            let was_useful = match terminal.outcome {
                ExperienceOutcome::Success => Some(true),
                ExperienceOutcome::Failure => Some(false),
                _ => None,
            };
            for receipt in &exp.hydration_receipts {
                let trace_id = format!("skill_hydration:{}:{}", exp.record_id, receipt.skill_id);
                if !seen.insert(trace_id.clone()) {
                    continue;
                }
                out.push(MemoryAccessLog {
                    timestamp: terminal.joined_at.to_rfc3339(),
                    experiment_id: exp.task_id.clone(),
                    trace_id,
                    action: MemoryAction::Read,
                    memory_id: format!("skill:{}@{}", receipt.skill_id, receipt.revision_id),
                    task_context: receipt.resource_path.clone(),
                    task_type: TaskType::ToolCall,
                    actor: Actor::Agent,
                    was_useful,
                    useful_annotation_source: was_useful.map(|_| AnnotationSource::AutoEvaluator),
                    annotation_confidence: was_useful.map(|_| 0.90),
                    tokens_consumed: u32::try_from(receipt.bytes / 4).unwrap_or(u32::MAX),
                });
            }
        }
    }
}

#[async_trait]
impl AnalyzerDataSource for LedgerAnalyzerDataSource {
    async fn read_decisions_since(&self, since: DateTime<Utc>) -> Result<Vec<DecisionLog>> {
        let mut out = self.writer.read_decisions_since(since).await.unwrap_or_default();
        let mut seen: HashSet<String> = out.iter().map(|item| item.trace_id.clone()).collect();

        for event in self.load_events_since(since).await {
            if let Some(decision) = map_event_to_decision(&event)
                && seen.insert(decision.trace_id.clone())
            {
                out.push(decision);
            }
        }

        self.append_defect_decisions(since, &mut seen, &mut out).await;
        Ok(out)
    }

    async fn read_memory_access_since(&self, since: DateTime<Utc>) -> Result<Vec<MemoryAccessLog>> {
        let mut out = self.writer.read_memory_access_since(since).await.unwrap_or_default();
        let mut seen: HashSet<String> = out.iter().map(|item| item.trace_id.clone()).collect();

        for event in self.load_events_since(since).await {
            if let Some(access) = map_event_to_memory_access(&event)
                && seen.insert(access.trace_id.clone())
            {
                out.push(access);
            }
        }

        self.read_skill_hydration_memory_logs(since, &mut seen, &mut out);
        Ok(out)
    }
}

fn map_event_to_decision(event: &MessageEvent) -> Option<DecisionLog> {
    let payload: serde_json::Value = serde_json::from_str(event.raw_payload_json.as_deref()?).ok()?;
    let config_hash = event
        .config_source_revision
        .clone()
        .filter(|rev| !rev.trim().is_empty())
        .unwrap_or_else(|| "active_config".to_string());

    match event.event_type.as_str() {
        "turn.finalized" => {
            let status = payload.pointer("/status")?.as_str()?.to_ascii_lowercase();
            let outcome = match status.as_str() {
                "completed" | "silent" => Outcome::Success,
                "failed" => Outcome::Failure,
                _ => return None,
            };
            let tokens = payload
                .pointer("/usage_settlement/total_tokens")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let latency_ms = turn_latency_ms(&payload).unwrap_or(0);
            let correction = (outcome == Outcome::Failure).then(|| {
                let err = payload
                    .pointer("/error_class")
                    .or_else(|| payload.pointer("/reason"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("turn_failed");
                format!("turn_error:{}", normalize_short(err))
            });
            Some(DecisionLog::new(
                event.created_at.clone(),
                event.run_id.clone().unwrap_or_else(|| event.event_id.clone()),
                format!("turn:{}", event.event_id),
                DecisionType::RuntimePolicy,
                TaskType::Chat,
                1,
                Actor::Agent,
                event.session_key.clone().unwrap_or_default(),
                "turn.finalized".to_string(),
                outcome,
                tokens,
                latency_ms,
                correction,
                config_hash,
            ))
        }
        "tool.execution.finalized" => {
            if payload
                .pointer("/outcome/replayed")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                return None;
            }
            let status = payload
                .pointer("/outcome/status")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let outcome = match status.as_str() {
                "succeeded" | "completed" | "ok" => Outcome::Success,
                "failed" | "indeterminate" => Outcome::Failure,
                _ => return None,
            };
            let capability = payload
                .pointer("/reservation/capability")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let correction = (outcome == Outcome::Failure).then(|| {
                let err = payload
                    .pointer("/outcome/error")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("tool_failed");
                format!("tool_error:{capability}:{}", normalize_short(err))
            });
            Some(DecisionLog::new(
                event.created_at.clone(),
                event.run_id.clone().unwrap_or_else(|| event.event_id.clone()),
                format!("tool:{}", event.event_id),
                DecisionType::ToolSelection,
                TaskType::ToolCall,
                1,
                Actor::Tool,
                event.session_key.clone().unwrap_or_default(),
                capability,
                outcome,
                0,
                0,
                correction,
                config_hash,
            ))
        }
        _ => None,
    }
}

fn map_event_to_memory_access(event: &MessageEvent) -> Option<MemoryAccessLog> {
    if event.event_type != "tool.execution.finalized" {
        return None;
    }
    let payload: serde_json::Value = serde_json::from_str(event.raw_payload_json.as_deref()?).ok()?;
    let capability = payload
        .pointer("/reservation/capability")
        .and_then(serde_json::Value::as_str)?;
    let cap_lower = capability.to_ascii_lowercase();
    if !cap_lower.contains("memory") {
        return None;
    }
    let action = if cap_lower.contains("store") || cap_lower.contains("write") {
        MemoryAction::Write
    } else if cap_lower.contains("forget") || cap_lower.contains("delete") {
        MemoryAction::Delete
    } else if cap_lower.contains("search") || cap_lower.contains("recall") {
        MemoryAction::Search
    } else {
        MemoryAction::Read
    };
    let status = payload
        .pointer("/outcome/status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let succeeded = matches!(status.as_str(), "succeeded" | "completed" | "ok");
    let input_hash = payload
        .pointer("/reservation/input_sha256")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");

    let hash_prefix: String = input_hash.chars().take(12).collect();

    Some(MemoryAccessLog {
        timestamp: event.created_at.clone(),
        experiment_id: event.run_id.clone().unwrap_or_else(|| event.event_id.clone()),
        trace_id: format!("mem_tool:{}", event.event_id),
        action,
        memory_id: format!("{cap_lower}:{hash_prefix}"),
        task_context: event.session_key.clone().unwrap_or_default(),
        task_type: TaskType::ToolCall,
        actor: Actor::Tool,
        was_useful: Some(succeeded),
        useful_annotation_source: Some(AnnotationSource::AutoEvaluator),
        annotation_confidence: Some(if succeeded { 0.80 } else { 0.90 }),
        tokens_consumed: 0,
    })
}

fn turn_latency_ms(payload: &serde_json::Value) -> Option<u64> {
    let started = DateTime::parse_from_rfc3339(payload.pointer("/telemetry/started_at")?.as_str()?).ok()?;
    let finished = DateTime::parse_from_rfc3339(payload.pointer("/telemetry/finished_at")?.as_str()?).ok()?;
    u64::try_from((finished - started).num_milliseconds().max(0)).ok()
}

fn parse_rfc3339(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

fn severity_to_risk(severity: &str) -> u8 {
    match severity.to_ascii_lowercase().as_str() {
        "critical" | "p0" => 4,
        "high" | "p1" => 3,
        "medium" | "p2" => 2,
        _ => 1,
    }
}

fn normalize_short(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .chars()
        .take(48)
        .collect::<String>()
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryVisibility, MessageEventSource};

    #[test]
    fn maps_turn_and_tool_events_into_decision_and_memory_logs() {
        let turn_event = MessageEvent {
            id: 1,
            event_id: "ev-turn-1".to_string(),
            idempotency_key: None,
            workspace_id: "/ws".to_string(),
            owner_id: None,
            source: MessageEventSource::Other("test".to_string()),
            channel: None,
            session_key: Some("sess-1".to_string()),
            parent_session_key: None,
            run_id: Some("run-1".to_string()),
            parent_run_id: None,
            agent_id: None,
            persona_id: None,
            sender: None,
            recipient: None,
            role: "system".to_string(),
            event_type: "turn.finalized".to_string(),
            subject: None,
            goal_id: None,
            causation_event_id: None,
            correlation_id: None,
            attempt_id: None,
            lease_epoch: None,
            config_generation_id: None,
            config_source_revision: Some("rev-42".to_string()),
            content: String::new(),
            content_hash: None,
            raw_payload_json: Some(
                serde_json::json!({
                    "status": "completed",
                    "usage_settlement": {"total_tokens": 420},
                    "telemetry": {
                        "started_at": "2026-12-11T08:00:00Z",
                        "finished_at": "2026-12-11T08:00:02Z"
                    }
                })
                .to_string(),
            ),
            visibility: MemoryVisibility::Workspace,
            created_at: "2026-12-11T08:00:02Z".to_string(),
            updated_at: "2026-12-11T08:00:02Z".to_string(),
        };

        let decision = map_event_to_decision(&turn_event).expect("turn mapped");
        assert_eq!(decision.outcome, Outcome::Success);
        assert_eq!(decision.tokens_used, 420);
        assert_eq!(decision.latency_ms, 2_000);
        assert_eq!(decision.config_snapshot_hash, "rev-42");

        let mem_tool_event = MessageEvent {
            event_id: "ev-tool-1".to_string(),
            event_type: "tool.execution.finalized".to_string(),
            raw_payload_json: Some(
                serde_json::json!({
                    "reservation": {"capability": "memory_search", "input_sha256": "abcdef0123456789"},
                    "outcome": {"status": "succeeded", "replayed": false}
                })
                .to_string(),
            ),
            ..turn_event
        };

        let mem_log = map_event_to_memory_access(&mem_tool_event).expect("memory tool mapped");
        assert_eq!(mem_log.action, MemoryAction::Search);
        assert_eq!(mem_log.was_useful, Some(true));
    }
}
