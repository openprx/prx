//! Spawn-session persistence shares the source event transaction and scope.
use super::SqliteMemory;
use crate::agent::compaction::{ValidatedContextHandoff, validated_context_handoff};
use crate::memory::branch_copy::CONTEXT_SWITCH_EVENT_TYPE;
use crate::memory::child_sessions::{ChildSessionError, ChildSessionRecord, ChildTurn};
use crate::memory::{AgentPartition, MessageEvent, PartitionKey};
use rusqlite::{OptionalExtension, params};

pub(super) fn source_written(conn: &rusqlite::Transaction<'_>, event: &MessageEvent) -> anyhow::Result<()> {
    if !matches!(
        event.source,
        crate::memory::MessageEventSource::SessionsSpawn | crate::memory::MessageEventSource::SessionWorker
    ) {
        return Ok(());
    }
    let Some(raw) = event.raw_payload_json.as_deref() else {
        return Ok(());
    };
    // Ordinary source events can retain opaque provider payloads. Only the
    // structured launch/terminal metadata participates in child persistence.
    let value: serde_json::Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(error)
            if matches!(
                event.event_type.as_str(),
                "task.spawned" | "turn.finalized" | "turn.admission.failed"
            ) =>
        {
            return Err(error.into());
        }
        Err(_) => return Ok(()),
    };
    // task.spawned mirrors this metadata for observation; only the admitted
    // user input creates/advances the durable logical child.
    if event.role == "user"
        && event.event_type == "message.created"
        && let Some(value) = value.get("child_session_record")
    {
        let mut record: ChildSessionRecord = serde_json::from_value(value.clone())?;
        let run = event.run_id.as_deref().ok_or(ChildSessionError::InvalidRecord)?;
        anyhow::ensure!(
            event.role == "user"
                && event.source == crate::memory::MessageEventSource::SessionsSpawn
                && record.workspace == event.workspace_id
                && Some(record.owner.as_str()) == event.owner_id.as_deref()
                && Some(record.session_key.as_str()) == event.session_key.as_deref()
                && Some(record.parent_run.as_str()) == event.parent_run_id.as_deref()
                && Some(record.parent_session.as_str()) == event.parent_session_key.as_deref()
                && record.runs.last().is_some_and(|last| last == run)
                && record.session_key.starts_with("spawn:"),
            ChildSessionError::IdentityMismatch
        );
        let existing: Option<String> = conn
            .query_row(
                "SELECT record FROM child_sessions WHERE key=?1 AND workspace_id=?2 AND owner_id=?3",
                params![record.session_key, record.workspace, record.owner],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(existing) = existing {
            let previous: ChildSessionRecord = serde_json::from_str(&existing)?;
            anyhow::ensure!(
                previous.parent_session == record.parent_session && previous.agent == record.agent,
                ChildSessionError::IdentityMismatch
            );
            anyhow::ensure!(
                record.runs.len() == previous.runs.len() + 1 && record.runs.starts_with(&previous.runs),
                ChildSessionError::InvalidRecord
            );
            record.created_at = previous.created_at;
            record.context_after = previous.context_after;
            record.context = previous.context;
        }
        // Stored rows are not kept in the record: event ids are cleared on every turn.
        for turn in &mut record.context {
            turn.event_id = None;
        }
        let scope: Option<String> = conn.query_row(
            "SELECT ma_scope_id FROM message_events WHERE event_id=?1",
            [&event.event_id],
            |r| r.get(0),
        )?;
        let scope = match scope {
            Some(scope) => scope,
            None => super::agent_migration::resolve_write_scope(
                conn,
                &AgentPartition {
                    workspace_id: record.workspace.clone(),
                    owner_id: record.owner.clone(),
                    key: PartitionKey::Main,
                },
                Some(&record.session_key),
            )?,
        };
        conn.execute(
            "UPDATE message_events SET ma_scope_id=?2 WHERE event_id=?1 AND ma_scope_id IS NULL",
            params![event.event_id, scope],
        )?;
        conn.execute("UPDATE memory_events SET ma_scope_id=?2 WHERE subject_table='message_events' AND subject_id=?1 AND ma_scope_id IS NULL",params![event.event_id,scope])?;
        conn.execute("INSERT INTO child_sessions(key,record,workspace_id,owner_id,instance_id,session_id,agent_key,ma_scope_id,incarnation,generation)
            SELECT ?1,?2,?3,?4,'local',?1,agent_key,scope_id,incarnation,generation FROM agent_scopes WHERE scope_id=?5
            ON CONFLICT(key) DO UPDATE SET record=excluded.record WHERE child_sessions.workspace_id=excluded.workspace_id AND child_sessions.owner_id=excluded.owner_id AND child_sessions.ma_scope_id=excluded.ma_scope_id",
            params![record.session_key,serde_json::to_string(&record)?,record.workspace,record.owner,scope])?;
    }
    if matches!(event.event_type.as_str(), "turn.finalized" | "turn.admission.failed") {
        let status = value
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("failed");
        conn.execute(
            "UPDATE child_sessions SET record=json_set(record,'$.status',?4,'$.ended_at',?5)
            WHERE workspace_id=?1 AND owner_id=?2 AND session_id=?3 AND json_extract(record,'$.runs[#-1]')=?6",
            params![
                event.workspace_id,
                event.owner_id,
                event.session_key,
                status,
                event.created_at,
                event.run_id
            ],
        )?;
    } else if event.event_type == "worker.result.created" {
        // Fallback terminal transition for runs that ended before writing a
        // `turn.finalized` / `turn.admission.failed` row (e.g., process worker
        // startup refusal or unverified exit). Only fills rows that are still
        // non-terminal (`ended_at IS NULL`) so an authoritative `turn.finalized`
        // row is never overwritten.
        let status = if value.get("success").and_then(serde_json::Value::as_bool) == Some(true) {
            "completed"
        } else if value.get("cancelled").and_then(serde_json::Value::as_bool) == Some(true) {
            "cancelled"
        } else {
            "failed"
        };
        conn.execute(
            "UPDATE child_sessions SET record=json_set(record,'$.status',?4,'$.ended_at',?5)
            WHERE workspace_id=?1 AND owner_id=?2 AND session_id=?3 AND json_extract(record,'$.runs[#-1]')=?6
              AND json_extract(record,'$.ended_at') IS NULL",
            params![
                event.workspace_id,
                event.owner_id,
                event.session_key,
                status,
                event.created_at,
                event.run_id
            ],
        )?;
    }
    Ok(())
}

pub(super) fn sessions(memory: &SqliteMemory, workspace: &str, owner: &str) -> anyhow::Result<Vec<ChildSessionRecord>> {
    let reader = memory.pool.read()?;
    let conn = reader.connection()?;
    let mut query = conn.prepare("SELECT record FROM child_sessions c JOIN agent_scopes s ON s.scope_id=c.ma_scope_id
        WHERE c.workspace_id=?1 AND c.owner_id=?2 AND c.key LIKE 'spawn:%'
        AND EXISTS(SELECT 1 FROM agent_incarnations i WHERE i.workspace_id=s.workspace_id AND i.owner_id=s.owner_id AND i.agent_key=s.agent_key AND i.incarnation=s.incarnation AND i.state='active')
        AND NOT EXISTS(SELECT 1 FROM agent_erase_fences f WHERE f.scope_id=s.scope_id) ORDER BY c.rowid")?;
    let mut records = Vec::new();
    for row in query.query_map(params![workspace, owner], |r| r.get::<_, String>(0))? {
        records.push(serde_json::from_str(&row?)?);
    }
    Ok(records)
}

/// Switch rows read per history lookup, newest first. A row that does not
/// validate as a handoff is passed over.
const HANDOFF_CANDIDATE_ROWS: i64 = 8;

/// The switch rows of the child, after its last context reset, that validate as
/// handoffs, newest first: the turn a history starts with, and its validated
/// values (the rows it covers). The rest are the newest's possible ancestors.
fn valid_handoffs(
    conn: &rusqlite::Connection,
    record: &ChildSessionRecord,
) -> anyhow::Result<Vec<(ChildTurn, ValidatedContextHandoff)>> {
    let mut query = conn.prepare("SELECT e.content,e.created_at,e.event_id FROM message_events e
        JOIN child_sessions c ON c.key=e.session_key AND c.ma_scope_id=e.ma_scope_id
        JOIN agent_scopes s ON s.scope_id=c.ma_scope_id
        WHERE c.key=?1 AND c.workspace_id=?2 AND c.owner_id=?3 AND e.workspace_id=?2 AND e.owner_id=?3
        AND EXISTS(SELECT 1 FROM agent_incarnations i WHERE i.workspace_id=s.workspace_id AND i.owner_id=s.owner_id AND i.agent_key=s.agent_key AND i.incarnation=s.incarnation AND i.state='active')
        AND NOT EXISTS(SELECT 1 FROM agent_erase_fences f WHERE f.scope_id=s.scope_id)
        AND e.id>?4 AND e.event_type=?5
        ORDER BY e.id DESC LIMIT ?6")?;
    let rows = query
        .query_map(
            params![
                record.session_key,
                record.workspace,
                record.owner,
                record.context_after,
                CONTEXT_SWITCH_EVENT_TYPE,
                HANDOFF_CANDIDATE_ROWS
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut chain = Vec::new();
    for (content, created_at, event_id) in rows {
        let Some(handoff) = validated_context_handoff(&content) else {
            continue;
        };
        let timestamp = chrono::DateTime::parse_from_rfc3339(&created_at)?.with_timezone(&chrono::Utc);
        let turn = ChildTurn {
            role: "assistant".to_owned(),
            content,
            timestamp,
            event_id: Some(event_id),
        };
        chain.push((turn, handoff));
    }
    Ok(chain)
}

/// The event ids the newest handoff of `chain` lists, followed by those of its
/// ancestors reached through `parent_handoff_event_id` among the rows read. The
/// maximum over them is the boundary: a fold takes a prefix of the window, so
/// the newest note's rows lie above its ancestors', and a note that folded only
/// its parent handoff lists no message of its own.
fn chain_event_ids(chain: &[(ChildTurn, ValidatedContextHandoff)]) -> Vec<&str> {
    let mut ids = Vec::new();
    let mut current = chain.first();
    for _ in 0..chain.len() {
        let Some((_, handoff)) = current else {
            break;
        };
        ids.extend(handoff.event_ids.iter().map(String::as_str));
        current = handoff
            .parent_handoff_event_id
            .as_deref()
            .and_then(|parent| chain.iter().find(|(turn, _)| turn.event_id.as_deref() == Some(parent)));
    }
    ids
}

/// The highest row id among the child's `message.created` rows whose event ids
/// are in `ids` (same scope joins as the history read); `None` when none of
/// them is left. Rows after it that the newest note does not list were kept by
/// the parent handoff and stay in the history.
fn folded_through(
    conn: &rusqlite::Connection,
    record: &ChildSessionRecord,
    ids: &[&str],
) -> anyhow::Result<Option<i64>> {
    let ids = serde_json::to_string(ids)?;
    let newest = conn.query_row(
        "SELECT MAX(e.id) FROM message_events e
        JOIN child_sessions c ON c.key=e.session_key AND c.ma_scope_id=e.ma_scope_id
        JOIN agent_scopes s ON s.scope_id=c.ma_scope_id
        WHERE c.key=?1 AND c.workspace_id=?2 AND c.owner_id=?3 AND e.workspace_id=?2 AND e.owner_id=?3
        AND NOT EXISTS(SELECT 1 FROM agent_erase_fences f WHERE f.scope_id=s.scope_id)
        AND e.role IN('user','assistant','tool') AND e.event_type='message.created'
        AND e.event_id IN(SELECT value FROM json_each(?4))",
        params![record.session_key, record.workspace, record.owner, ids],
        |r| r.get::<_, Option<i64>>(0),
    )?;
    Ok(newest)
}

/// The partition of the child's own rows, read from the agent scope its
/// logical session is bound to: `agent_key` `m` is Main, `n:<name>` is the
/// named agent with the incarnation the scope pins. A child without a bound
/// scope reads as Main.
pub(super) fn partition(memory: &SqliteMemory, record: &ChildSessionRecord) -> anyhow::Result<AgentPartition> {
    let reader = memory.pool.read()?;
    let conn = reader.connection()?;
    let scope: Option<(String, String)> = conn
        .query_row(
            "SELECT s.agent_key, s.incarnation FROM child_sessions c JOIN agent_scopes s ON s.scope_id=c.ma_scope_id
             WHERE c.key=?1 AND c.workspace_id=?2 AND c.owner_id=?3",
            params![record.session_key, record.workspace, record.owner],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let key = match scope {
        Some((agent_key, incarnation)) => match agent_key.strip_prefix("n:") {
            Some(name) => PartitionKey::Named {
                name: crate::config::agent_name::AgentName::parse(name)?,
                incarnation: uuid::Uuid::parse_str(&incarnation)?,
            },
            None => PartitionKey::Main,
        },
        None => PartitionKey::Main,
    };
    Ok(AgentPartition {
        workspace_id: record.workspace.clone(),
        owner_id: record.owner.clone(),
        key,
    })
}

pub(super) fn history(memory: &SqliteMemory, record: &ChildSessionRecord) -> anyhow::Result<Vec<ChildTurn>> {
    let reader = memory.pool.read()?;
    let conn = reader.connection()?;
    let live:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM child_sessions c JOIN agent_scopes s ON c.ma_scope_id=s.scope_id WHERE c.key=?1 AND c.workspace_id=?2 AND c.owner_id=?3 AND NOT EXISTS(SELECT 1 FROM agent_erase_fences f WHERE f.scope_id=s.scope_id))",
        params![record.session_key,record.workspace,record.owner],|r|r.get(0))?;
    anyhow::ensure!(live, ChildSessionError::ScopeRefused);
    // A handoff newer than the last context reset starts the history; rows the
    // handoff covers are not loaded again. Without one, the history is exactly
    // the stored context plus the rows after it.
    let chain = valid_handoffs(conn, record)?;
    let newest_last_row = chain.first().map(|(_, handoff)| handoff.last_row_id);
    let covered = match newest_last_row {
        Some(last_row_id) => Some(folded_through(conn, record, &chain_event_ids(&chain))?.unwrap_or(last_row_id)),
        None => None,
    };
    let (mut result, after, folded) = match (chain.into_iter().next(), covered) {
        (Some((turn, handoff)), Some(after)) => (vec![turn], record.context_after.max(after), handoff.event_ids),
        _ => (record.context.clone(), record.context_after, Vec::new()),
    };
    let mut query = conn.prepare("SELECT e.role,e.content,e.created_at,e.event_id FROM message_events e
        JOIN child_sessions c ON c.key=e.session_key AND c.ma_scope_id=e.ma_scope_id
        JOIN agent_scopes s ON s.scope_id=c.ma_scope_id
        WHERE c.key=?1 AND c.workspace_id=?2 AND c.owner_id=?3 AND e.workspace_id=?2 AND e.owner_id=?3
        AND EXISTS(SELECT 1 FROM agent_incarnations i WHERE i.workspace_id=s.workspace_id AND i.owner_id=s.owner_id AND i.agent_key=s.agent_key AND i.incarnation=s.incarnation AND i.state='active')
        AND NOT EXISTS(SELECT 1 FROM agent_erase_fences f WHERE f.scope_id=s.scope_id)
        AND e.id>?4 AND e.role IN('user','assistant','tool') AND e.event_type='message.created'
        AND NOT EXISTS(SELECT 1 FROM message_events p WHERE p.event_id=e.causation_event_id AND p.workspace_id=e.workspace_id AND p.owner_id=e.owner_id AND p.session_key=e.session_key AND p.source='prx_mailbox' AND e.role='user')
        AND NOT EXISTS(SELECT 1 FROM message_events p WHERE p.workspace_id=e.workspace_id AND p.owner_id=e.owner_id
          AND p.id<e.id AND p.session_key=e.session_key AND p.role=e.role AND p.content_hash=e.content_hash
          AND (CASE WHEN json_valid(e.raw_payload_json) THEN json_extract(e.raw_payload_json,'$.task_run_id') END)=p.run_id)
        ORDER BY e.id")?;
    let turns: anyhow::Result<Vec<ChildTurn>> = query
        .query_map(
            params![record.session_key, record.workspace, record.owner, after],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )?
        .filter(|row| {
            row.as_ref()
                .map_or(true, |(_, _, _, event_id)| !folded.contains(event_id))
        })
        .map(|row| {
            let (role, content, timestamp, event_id) = row?;
            Ok(ChildTurn {
                role,
                content,
                timestamp: chrono::DateTime::parse_from_rfc3339(&timestamp)?.with_timezone(&chrono::Utc),
                event_id: Some(event_id),
            })
        })
        .collect();
    result.extend(turns?);
    Ok(result)
}

pub(super) fn replace_context(
    memory: &SqliteMemory,
    record: &ChildSessionRecord,
    turns: &[ChildTurn],
) -> anyhow::Result<()> {
    let writer = memory.pool.write();
    let tx = rusqlite::Transaction::new_unchecked(&writer, rusqlite::TransactionBehavior::Immediate)?;
    let mut value = record.clone();
    value.context_after = tx.query_row(
        "SELECT COALESCE(MAX(id),0) FROM message_events WHERE workspace_id=?1 AND owner_id=?2 AND session_key=?3",
        params![record.workspace, record.owner, record.session_key],
        |r| r.get(0),
    )?;
    // Stored rows are not kept in the record: event ids are cleared on every turn.
    value.context = turns
        .iter()
        .cloned()
        .map(|mut turn| {
            turn.event_id = None;
            turn
        })
        .collect();
    let written=tx.execute("UPDATE child_sessions SET record=?4 WHERE key=?1 AND workspace_id=?2 AND owner_id=?3 AND NOT EXISTS(SELECT 1 FROM agent_erase_fences f WHERE f.scope_id=child_sessions.ma_scope_id)",
        params![record.session_key,record.workspace,record.owner,serde_json::to_string(&value)?])?;
    anyhow::ensure!(written == 1, ChildSessionError::ScopeRefused);
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{Memory, MemoryEventRecording, MemoryFabric, MessageEventScope, MessageEventSource};
    use crate::security::AutonomyLevel;
    use serde_json::json;
    use std::sync::Arc;

    async fn seed_running_child(
        memory: &Arc<SqliteMemory>,
        workspace: &str,
        owner: &str,
        run_id: &str,
    ) -> anyhow::Result<MessageEventScope> {
        let fabric = MemoryFabric::new(Arc::clone(memory) as Arc<dyn Memory>, workspace)
            .with_event_recording(MemoryEventRecording::default());
        let session_key = format!("spawn:{run_id}");
        let mut scope = MessageEventScope::new(
            MessageEventSource::SessionsSpawn,
            crate::memory::MemoryVisibility::Workspace,
        );
        scope.session_key = Some(session_key.clone());
        scope.parent_session_key = Some("chat:terminal:local-user:parent-1".to_owned());
        scope.run_id = Some(run_id.to_owned());
        scope.parent_run_id = Some("parent-run-1".to_owned());
        scope.owner_id = Some(owner.to_owned());
        scope.channel = Some("terminal".to_owned());
        scope.sender = Some("local-user".to_owned());
        scope.recipient = Some("terminal:user".to_owned());
        scope.agent_partition = Some(AgentPartition {
            workspace_id: workspace.to_owned(),
            owner_id: owner.to_owned(),
            key: PartitionKey::Main,
        });
        let record = ChildSessionRecord {
            workspace: workspace.to_owned(),
            owner: owner.to_owned(),
            session_key: session_key.clone(),
            parent_session: "chat:terminal:local-user:parent-1".to_owned(),
            parent_run: "parent-run-1".to_owned(),
            parent_operation_id: None,
            agent: "main".to_owned(),
            mode: "process".to_owned(),
            provider: "ollama".to_owned(),
            model: "test-model".to_owned(),
            level: AutonomyLevel::Full,
            created_at: chrono::Utc::now(),
            ended_at: None,
            status: "running".to_owned(),
            runs: vec![run_id.to_owned()],
            context_after: 0,
            context: Vec::new(),
            workflow: None,
        };
        let payload = json!({ "child_session_record": record }).to_string();
        fabric
            .record_inbound_user_message(scope.clone(), "do child task", None, Some(payload))
            .await?;
        Ok(scope)
    }

    #[tokio::test]
    async fn worker_result_marks_startup_failed_child_session_terminal() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let memory = Arc::new(SqliteMemory::new(dir.path())?);
        let workspace = dir.path().to_string_lossy().into_owned();
        let owner = "owner-1";
        let run_id = "run-startup-fail";
        let scope = seed_running_child(&memory, &workspace, owner, run_id).await?;

        let before = sessions(&memory, &workspace, owner)?;
        assert_eq!(before.len(), 1);
        let before_row = before.first().expect("test: running child session");
        assert_eq!(before_row.status, "running");
        assert!(before_row.ended_at.is_none());

        let fabric = MemoryFabric::new(Arc::clone(&memory) as Arc<dyn Memory>, &workspace)
            .with_event_recording(MemoryEventRecording::default());
        fabric
            .record_worker_result_idempotent(
                scope,
                "Sub-agent error: worker_unverified_failure: config_changed",
                Some(json!({ "success": false, "error": "config_changed" }).to_string()),
                format!("worker:{run_id}:result"),
            )
            .await?;

        let after = sessions(&memory, &workspace, owner)?;
        assert_eq!(after.len(), 1);
        let after_row = after.first().expect("test: failed child session");
        assert_eq!(after_row.status, "failed");
        assert!(after_row.ended_at.is_some(), "ended_at must be set on startup failure");
        Ok(())
    }

    #[tokio::test]
    async fn worker_result_marks_cancelled_child_session_terminal() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let memory = Arc::new(SqliteMemory::new(dir.path())?);
        let workspace = dir.path().to_string_lossy().into_owned();
        let owner = "owner-1";
        let run_id = "run-cancelled";
        let scope = seed_running_child(&memory, &workspace, owner, run_id).await?;

        let fabric = MemoryFabric::new(Arc::clone(&memory) as Arc<dyn Memory>, &workspace)
            .with_event_recording(MemoryEventRecording::default());
        fabric
            .record_worker_result_idempotent(
                scope,
                "Sub-agent process terminated: killed_by_user",
                Some(json!({ "success": false, "cancelled": true, "error": "killed_by_user" }).to_string()),
                format!("worker:{run_id}:result"),
            )
            .await?;

        let after = sessions(&memory, &workspace, owner)?;
        assert_eq!(after.len(), 1);
        let after_row = after.first().expect("test: cancelled child session");
        assert_eq!(after_row.status, "cancelled");
        assert!(after_row.ended_at.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn worker_result_does_not_overwrite_authoritative_turn_finalized() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let memory = Arc::new(SqliteMemory::new(dir.path())?);
        let workspace = dir.path().to_string_lossy().into_owned();
        let owner = "owner-1";
        let run_id = "run-finalized";
        let scope = seed_running_child(&memory, &workspace, owner, run_id).await?;

        let fabric = MemoryFabric::new(Arc::clone(&memory) as Arc<dyn Memory>, &workspace)
            .with_event_recording(MemoryEventRecording::default());
        fabric
            .record_runtime_event(
                scope.clone(),
                "turn.finalized",
                "done",
                Some(json!({ "status": "completed" }).to_string()),
            )
            .await?;
        let finalized = sessions(&memory, &workspace, owner)?;
        let finalized_row = finalized.first().expect("test: finalized child session");
        assert_eq!(finalized_row.status, "completed");
        let finalized_ended_at = finalized_row.ended_at.expect("turn.finalized sets ended_at");

        // A later worker.result.created must not clobber turn.finalized's status or ended_at.
        fabric
            .record_worker_result_idempotent(
                scope,
                "late monitor row",
                Some(json!({ "success": false, "error": "late" }).to_string()),
                format!("worker:{run_id}:result"),
            )
            .await?;
        let after = sessions(&memory, &workspace, owner)?;
        let after_row = after.first().expect("test: child session after late worker result");
        assert_eq!(after_row.status, "completed");
        assert_eq!(after_row.ended_at, Some(finalized_ended_at));
        Ok(())
    }
}
