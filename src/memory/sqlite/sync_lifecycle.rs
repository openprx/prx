//! Child lifecycle sources and restart cancellation headers.
use super::sync_journal::{Header, append, event_header};
use crate::memory::MemoryEvent;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub(super) fn memory_written(conn: &Connection, event: &MemoryEvent) -> anyhow::Result<()> {
    if !matches!(
        event.event_type.as_str(),
        "task.spawned" | "task.completed" | "task.failed" | "task.cancelled"
    ) {
        return Ok(());
    }
    let Some(run) = &event.run_id else {
        return Ok(());
    };
    let source:Option<String>=conn.query_row("SELECT event_id FROM message_events WHERE workspace_id=?1 AND owner_id=?2 AND run_id=?3 AND parent_run_id IS NOT NULL ORDER BY id LIMIT 1",params![event.workspace_id,event.owner_id,run],|r|r.get(0)).optional()?;
    let Some(source) = source else {
        return Ok(());
    };
    let Some(mut h) = event_header(conn, &source, "child_session.upsert")? else {
        return Ok(());
    };
    if event.event_type == "task.spawned" {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_journal WHERE owner_id=?1 AND run_id=?2 AND kind='child_session.upsert')",
            params![h.owner, run],
            |r| r.get(0),
        )?;
        if exists {
            return Ok(());
        }
    }
    h.source_ref = format!("memory:{}", event.event_id);
    h.event_id = format!("child:{}", event.event_id);
    h.timestamp = event.created_at.clone();
    if matches!(event.event_type.as_str(), "task.cancelled" | "task.failed") {
        let kind = if event.event_type == "task.cancelled" {
            "turn.cancelled"
        } else {
            "turn.failed"
        };
        close_open_turns(conn, event, &source, kind)?;
    }
    // A child run ends once for clients: a terminal already projected from the
    // run's own turn terminal keeps the slot.
    if event.event_type == "task.spawned" || !terminal_upsert_exists(conn, &h.owner, run)? {
        append(conn, &h)?;
    }
    if event.event_type == "task.spawned" {
        h.kind = "turn.started".into();
        h.event_id = format!("child-turn:{}", event.event_id);
        append(conn, &h)?;
    }
    Ok(())
}

/// The journal id of the terminal written for a turn that its own writer never
/// finished. A turn terminal projected later from the real marker is dropped
/// when this one exists.
pub(super) fn open_terminal_id(run: &str) -> String {
    format!("terminal:open:{run}")
}

/// A child whose run ended as cancelled or failed may leave its own turn and
/// its segment turns without a terminal: the worker that would have written
/// it was killed or died. The parent has settled the run, so each such turn
/// ends here, once, with the settlement's kind. A turn that already has its
/// marker keeps it, and the id is fixed per run so a replay adds nothing.
fn close_open_turns(conn: &Connection, event: &MemoryEvent, source: &str, kind: &str) -> anyhow::Result<()> {
    let mut firsts = vec![source.to_owned()];
    let mut query = conn.prepare(
        "SELECT e.event_id FROM message_events e
         WHERE e.workspace_id=?1 AND e.owner_id=?2
           AND e.session_key=(SELECT s.session_key FROM message_events s WHERE s.event_id=?3)
           AND (e.run_id LIKE 'child-segment:%' OR e.run_id LIKE 'operator-worker-segment:%')
           AND e.id=(SELECT MIN(x.id) FROM message_events x WHERE x.workspace_id=e.workspace_id AND x.owner_id=e.owner_id AND x.run_id=e.run_id)
         ORDER BY e.id",
    )?;
    for row in query.query_map(params![event.workspace_id, event.owner_id, source], |r| {
        r.get::<_, String>(0)
    })? {
        firsts.push(row?);
    }
    for first in firsts {
        let Some(mut h) = event_header(conn, &first, kind)? else {
            continue;
        };
        let Some(run) = h.run_id.clone() else {
            continue;
        };
        let finished: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM message_events WHERE workspace_id=?1 AND owner_id=?2 AND run_id=?3
                AND event_type IN ('turn.finalized','turn.admission.failed'))",
            params![event.workspace_id, h.owner, run],
            |r| r.get(0),
        )?;
        if finished {
            continue;
        }
        h.event_id = open_terminal_id(&run);
        h.timestamp = event.created_at.clone();
        append(conn, &h)?;
    }
    Ok(())
}

/// Turn-level segment runs of a child (`child-segment:` for ordinary children,
/// `operator-worker-segment:` for operator ones). Their terminal is a fact about
/// one turn, never the end of the child session.
pub(super) fn is_segment_run(run: &str) -> bool {
    run.starts_with("child-segment:") || run.starts_with("operator-worker-segment:")
}

/// Whether the child run already has a terminal `child_session.upsert` in the
/// journal: one projected from its turn terminal (`child-end:`), or one from
/// its terminal `task.*` event (`child:`). The first one written is the
/// authoritative end of the run; later writers add nothing.
pub(super) fn terminal_upsert_exists(conn: &Connection, owner: &str, run: &str) -> anyhow::Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_journal j WHERE j.owner_id=?1 AND j.run_id=?2 AND j.kind='child_session.upsert'
            AND (j.event_id LIKE 'child-end:%' OR j.source_ref IN (SELECT 'memory:'||m.event_id FROM memory_events m
                WHERE m.owner_id=?1 AND m.run_id=?2 AND m.event_type IN ('task.completed','task.failed','task.cancelled'))))",
        params![owner, run],
        |r| r.get(0),
    )?)
}

/// The first `task.spawned` memory event of an owner's run, in any workspace.
/// The header names no workspace, so `w` lists every workspace of the table
/// (one `idx_memory_events_workspace_id` seek each) and the lookup is a
/// `(workspace_id, run_id)` search per workspace instead of a table scan; the
/// rows are the same as without a workspace term. The mode is read from the
/// chosen row only, as the former scan in row order did. The unary `+` keeps
/// the owner and type indexes from being chosen.
const CHILD_START_MEMORY: &str = "WITH RECURSIVE w(ws) AS (
         SELECT MIN(workspace_id) FROM memory_events
         UNION ALL
         SELECT (SELECT MIN(workspace_id) FROM memory_events WHERE workspace_id > w.ws) FROM w WHERE w.ws IS NOT NULL)
     SELECT created_at, json_extract(payload_json, '$.mode') FROM memory_events
     WHERE id = (SELECT id FROM memory_events
         WHERE workspace_id IN (SELECT ws FROM w) AND +owner_id = ?1 AND run_id = ?2
           AND +event_type = 'task.spawned'
         ORDER BY id LIMIT 1)";

/// The first message event of an owner's run, in any workspace; the same
/// shape as [`CHILD_START_MEMORY`] over `idx_message_events_workspace_id` and
/// `idx_message_events_retention_run`.
const CHILD_START_MESSAGE: &str = "WITH RECURSIVE w(ws) AS (
         SELECT MIN(workspace_id) FROM message_events
         UNION ALL
         SELECT (SELECT MIN(workspace_id) FROM message_events WHERE workspace_id > w.ws) FROM w WHERE w.ws IS NOT NULL)
     SELECT created_at, json_extract(raw_payload_json, '$.mode') FROM message_events
     WHERE id = (SELECT id FROM message_events
         WHERE workspace_id IN (SELECT ws FROM w) AND +owner_id = ?1 AND run_id = ?2
         ORDER BY id LIMIT 1)";

pub(super) fn child_payload(conn: &Connection, h: &Header) -> anyhow::Result<Value> {
    let deleted:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM rf_message_attempts a WHERE a.owner_id=?1 AND a.run_id=?2 AND (a.deleted_at IS NOT NULL OR a.reply_deleted_at IS NOT NULL OR EXISTS(SELECT 1 FROM agent_erase_fences f WHERE f.scope_id=a.ma_scope_id)))",params![h.owner,h.root_run_id.as_ref().or(h.run_id.as_ref())],|r|r.get(0))?;
    if deleted {
        return Ok(json!({"deleted":true,"session_key":h.session}));
    }
    let start: Option<(String, Option<String>)> = conn
        .query_row(CHILD_START_MEMORY, params![h.owner, h.run_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let start = if start.is_some() {
        start
    } else {
        conn.query_row(CHILD_START_MESSAGE, params![h.owner, h.run_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?
    };
    let (started, mode) = start.unwrap_or_else(|| (h.timestamp.clone(), None));
    // The child session's own record states its mode; a header whose run is a
    // turn-level segment run has no `task.spawned` of its own to read it from.
    let recorded_mode: Option<String> = conn
        .query_row(
            "SELECT json_extract(record,'$.mode') FROM child_sessions WHERE key=?1 AND owner_id=?2",
            params![h.session, h.owner],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let mode = recorded_mode.or(mode);
    let (status, ended) = if let Some(id) = h.source_ref.strip_prefix("memory:") {
        let kind: Option<String> = conn
            .query_row(
                "SELECT event_type FROM memory_events WHERE event_id=?1 AND owner_id=?2",
                params![id, h.owner],
                |r| r.get(0),
            )
            .optional()?;
        match kind.as_deref() {
            Some("task.spawned") => ("running", false),
            Some("task.completed") => ("succeeded", true),
            Some("task.cancelled") => ("cancelled", true),
            Some("task.failed") => ("failed", true),
            _ => return Ok(json!({"deleted":true,"session_key":h.session})),
        }
    } else {
        let id = h
            .source_ref
            .strip_prefix("event:")
            .ok_or_else(|| crate::memory::sync::SyncError::InvalidSource)?;
        let row:Option<(String,Option<String>,Option<String>)>=conn.query_row("SELECT event_type,json_extract(raw_payload_json,'$.status'),json_extract(raw_payload_json,'$.mode') FROM message_events WHERE event_id=?1 AND owner_id=?2",params![id,h.owner],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        let Some((kind, status, source_mode)) = row else {
            return Ok(json!({"deleted":true,"session_key":h.session}));
        };
        if !matches!(kind.as_str(), "turn.finalized" | "turn.admission.failed") {
            return Ok(
                json!({"status":"running","mode":source_mode.or(mode).unwrap_or_else(||"task".into()),"started_at":started}),
            );
        }
        (
            match status.as_deref() {
                Some("completed" | "succeeded" | "silent") => "succeeded",
                Some("cancelled") => "cancelled",
                _ => "failed",
            },
            true,
        )
    };
    let mut p = json!({"status":status,"mode":mode.unwrap_or_else(||"task".into()),"started_at":started});
    if ended {
        p.as_object_mut()
            .ok_or_else(|| crate::memory::sync::SyncError::InvalidSource)?
            .insert("ended_at".into(), json!(h.timestamp));
    }
    Ok(p)
}

pub(super) fn cancel_approvals(
    conn: &Connection,
    root: &Header,
    workspace: &str,
    run: &str,
    descendants: bool,
) -> anyhow::Result<()> {
    use crate::security::approval_ledger::keys::{ApprovalAuthority, RunCallAuthority};
    let mut q=conn.prepare("SELECT CASE WHEN length(CAST(raw_payload_json AS BLOB))<=65536 THEN raw_payload_json ELSE NULL END FROM message_events WHERE workspace_id=?1 AND owner_id=?2 AND (run_id=?3 OR (?4 AND json_extract(raw_payload_json,'$.record.rf.root_run_id')=?3)) AND event_type='approval.call.pending'")?;
    for raw in q.query_map(params![workspace, root.owner, run, descendants], |r| {
        r.get::<_, Option<String>>(0)
    })? {
        let raw = raw?.ok_or_else(|| crate::memory::sync::SyncError::InvalidSource)?;
        let value: Value = serde_json::from_str(&raw)?;
        let authority: RunCallAuthority = serde_json::from_value(
            value
                .get("record")
                .and_then(|r| r.get("authority"))
                .cloned()
                .ok_or_else(|| crate::memory::sync::SyncError::InvalidSource)?,
        )?;
        let id = authority.call_id();
        if value.pointer("/record/rf").is_some_and(|v| !v.is_null()) {
            let key = format!("rf-decision:{id}");
            let payload = json!({"approval_id":id,"run_id":authority.run_id,"decision":"cancelled","cause":null});
            let event = uuid::Uuid::new_v4().to_string();
            let content = "call approval lifecycle";
            let written = conn.execute("INSERT OR IGNORE INTO message_events (
                event_id,idempotency_key,workspace_id,owner_id,source,channel,session_key,parent_session_key,run_id,parent_run_id,agent_id,persona_id,
                sender,recipient,role,event_type,source_ref_json,subject_ref_json,goal_id,causation_event_id,correlation_id,attempt_id,lease_epoch,config_generation_id,config_source_revision,
                content,content_hash,raw_payload_json,visibility,created_at,updated_at,ma_scope_id)
                SELECT ?4,?5,workspace_id,owner_id,source,channel,session_key,parent_session_key,run_id,parent_run_id,agent_id,persona_id,
                sender,recipient,role,'tool.approval.resolved',source_ref_json,subject_ref_json,goal_id,causation_event_id,correlation_id,attempt_id,lease_epoch,config_generation_id,config_source_revision,
                ?6,?7,?8,visibility,?9,?9,ma_scope_id FROM message_events WHERE workspace_id=?1 AND owner_id=?2 AND idempotency_key=?3", params![workspace,root.owner,authority.pending_key(),event,key,content,super::SqliteMemory::content_hash(content),serde_json::to_string(&payload)?,chrono::Utc::now().to_rfc3339()])?;
            if written > 0 {
                if let Some(mut h) = event_header(conn, &event, "approval.decided")? {
                    h.event_id = format!("approval-decided:{id}");
                    append(conn, &h)?;
                }
            }
            continue;
        }
        let closed:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM message_events WHERE workspace_id=?1 AND owner_id=?2 AND idempotency_key IN(?3,?4))",params![workspace,root.owner,authority.issued_key(),authority.resolution_key()],|r|r.get(0))?;
        if closed {
            continue;
        }
        let id = authority.call_id();
        let mut h = root.clone();
        h.kind = "approval.decided".into();
        h.source_ref = format!("approval-cancel:{id}");
        h.event_id = format!("approval-decided:{id}");
        append(conn, &h)?;
    }
    Ok(())
}
