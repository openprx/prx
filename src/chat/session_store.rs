//! Saved chat session persistence, message-event projection and branch/rewind helpers.

use super::chat_events::chat_runtime_envelope;
use super::{sanitize, session};
use crate::config::Config;
use crate::llm::route_decision::ProviderExecutionOutcome;
use crate::memory::Memory;
use crate::memory::MemoryCategory;
use crate::providers::ChatMessage;
use crate::util::truncate_with_ellipsis;
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::io::Read as _;
use std::path::{Path, PathBuf};

// ── Session persistence helpers ──────────────────────────────────────────

/// Save a session to the Memory backend.
pub(super) async fn save_session(mem: &dyn Memory, session: &session::ChatSession) -> Result<()> {
    let sanitized = sanitize::sanitize_session_content(session);
    let json = sanitized.to_json().map_err(|e| anyhow::anyhow!("serialize: {e}"))?;
    mem.store_session_snapshot(&session.memory_key(), &json, None)
        .await
        .map_err(|e| anyhow::anyhow!("store: {e}"))?;
    Ok(())
}

/// Load a session by ID (exact key lookup, not similarity search).
///
/// Returns `Ok(None)` only when there is genuinely no entry under the key.
/// A storage error (D10/C1) or a corrupt stored blob (D10/C2) is propagated as
/// `Err` rather than collapsed into "not found", so callers can fail fast
/// instead of silently starting a fresh session that buries the real context.
pub(super) async fn load_session_by_id(mem: &dyn Memory, id: &str) -> Result<Option<session::ChatSession>> {
    let key = format!("{}:{}", session::SESSION_MEMORY_PREFIX, id);
    // C1: propagate storage Err; Ok(None) is the only genuine "no such session".
    let Some(entry) = mem
        .get(&key)
        .await
        .map_err(|e| anyhow::anyhow!("failed to load session '{id}': {e}"))?
    else {
        return Ok(None);
    };
    // C2: a corrupt stored blob is data corruption, not absence — surface it.
    let session = session::ChatSession::from_json(&entry.content)
        .map_err(|e| anyhow::anyhow!("session '{id}' stored entry is corrupt: {e}"))?;
    // C3 (id consistency): the embedded id must match the requested id.  If
    // they differ the stored blob was written under the wrong key (or the key
    // was tampered with).  Resuming it would silently continue with the wrong
    // session and subsequent saves would land under the embedded id, burying
    // the entry that was stored under `id`.
    if session.id != id {
        return Err(anyhow::anyhow!(
            "session '{}' stored entry is corrupt: embedded id '{}' disagrees with requested id; \
             refusing to start a fresh session that would bury it",
            id,
            session.id
        ));
    }
    if session.child_session.is_some() {
        return Ok(None);
    }
    Ok(Some(session))
}

const CHAT_MESSAGE_EVENT_REPLAY_WINDOW: usize = 500;

#[derive(Debug)]
pub(super) struct ChatMessageEventProjection {
    pub(super) session: session::ChatSession,
    pub(super) turns_from_events: bool,
    pub(super) usage_from_events: bool,
    /// Index for index with `session.turns`: the event id of each turn that
    /// was paired with a stored `message.created` event. All `None` unless
    /// `turns_from_events`.
    pub(super) turn_event_ids: Vec<Option<String>>,
    /// Answered turns the record missed and the load appended from the event
    /// log ([`super::session_reconcile`]).
    pub(super) recovered_turns: usize,
}

/// Read the backend's session-key-filtered replay window. The query hard-filters
/// canonical + legacy keys before applying its bound, so unrelated workspace
/// traffic cannot evict this chat's events. A longer/incomplete replay simply
/// fails the exact parity test and retains the blob compatibility snapshot.
async fn load_chat_session_message_event_window(
    mem: &dyn Memory,
    workspace_id: &str,
    session_id: &str,
) -> Result<Vec<crate::memory::MessageEvent>> {
    let legacy_session_key = format!("chat:{session_id}");
    let principal = chat_runtime_envelope(workspace_id, &legacy_session_key).memory_principal();
    let mut events = mem
        .load_recent_session_context(crate::memory::SessionContextQuery {
            principal,
            since_event_id: None,
            limit: CHAT_MESSAGE_EVENT_REPLAY_WINDOW,
            include_roles: Vec::new(),
        })
        .await
        .map_err(|error| anyhow::anyhow!("failed to read MessageEvent replay window: {error}"))?;
    events.sort_by_key(|event| event.id);
    Ok(events)
}

fn apply_chat_message_event_projection(
    mut snapshot: session::ChatSession,
    events: &[crate::memory::MessageEvent],
    cost_config: &crate::config::schema::CostConfig,
) -> ChatMessageEventProjection {
    let message_events = events
        .iter()
        .filter(|event| {
            event.source == "chat"
                && event.event_type == "message.created"
                && matches!(event.role.as_str(), "user" | "assistant")
        })
        .collect::<Vec<_>>();
    let snapshot_turn_indices = snapshot
        .turns
        .iter()
        .enumerate()
        .filter_map(|(index, turn)| matches!(turn.role.as_str(), "user" | "assistant").then_some(index))
        .collect::<Vec<_>>();
    let turns_from_events = !message_events.is_empty()
        && message_events.len() == snapshot_turn_indices.len()
        && message_events.iter().zip(&snapshot_turn_indices).all(|(event, index)| {
            snapshot
                .turns
                .get(*index)
                .is_some_and(|turn| event.role == turn.role && event.content == turn.content)
        });
    let mut turn_event_ids = vec![None; snapshot.turns.len()];
    if turns_from_events {
        for (event, index) in message_events.iter().zip(snapshot_turn_indices) {
            // MessageEvent owns replay role/content. Blob-only timestamp and
            // tool-call summaries remain compatibility metadata until the event
            // contract can reproduce them as well.
            if let Some(turn) = snapshot.turns.get_mut(index) {
                turn.role.clone_from(&event.role);
                turn.content.clone_from(&event.content);
            }
            if let Some(slot) = turn_event_ids.get_mut(index) {
                *slot = Some(event.event_id.clone());
            }
        }
    }

    let final_outcome_events = events
        .iter()
        .filter(|event| event.source == "chat" && event.event_type == "provider.final_outcome")
        .collect::<Vec<_>>();
    let mut malformed_outcome = false;
    let mut projected_usage = Vec::new();
    for event in &final_outcome_events {
        let Some(payload) = event.raw_payload_json.as_deref() else {
            malformed_outcome = true;
            break;
        };
        let outcome = match serde_json::from_str::<ProviderExecutionOutcome>(payload) {
            Ok(outcome) => outcome,
            Err(_) => {
                malformed_outcome = true;
                break;
            }
        };
        if let Some(record) =
            crate::llm::route_decision::MeteredTokenUsageRecord::from_provider_outcome(&outcome, cost_config)
        {
            projected_usage.push(record);
        }
    }
    let usage_from_events = !final_outcome_events.is_empty()
        && !malformed_outcome
        && projected_usage.len() == snapshot.token_usage_records.len()
        && projected_usage
            .iter()
            .zip(&snapshot.token_usage_records)
            .all(|(projected, persisted)| {
                projected.provider == persisted.provider
                    && projected.model == persisted.model
                    && projected.prompt_tokens == persisted.prompt_tokens
                    && projected.completion_tokens == persisted.completion_tokens
                    && projected.total_tokens == persisted.total_tokens
                    && projected.cache_creation_input_tokens == persisted.cache_creation_input_tokens
                    && projected.cache_read_input_tokens == persisted.cache_read_input_tokens
                    && projected.source == persisted.source
                    && projected.cost_usd == persisted.cost_usd
            });
    if usage_from_events {
        for (projected, persisted) in projected_usage.iter_mut().zip(&snapshot.token_usage_records) {
            projected.settlement_id.clone_from(&persisted.settlement_id);
            // The class came from the verified terminal settlement when the
            // turn was recorded; provider outcomes do not carry it (CF-R8).
            projected.settlement_class = persisted.settlement_class;
        }
        snapshot.token_usage_records = projected_usage;
    }

    ChatMessageEventProjection {
        session: snapshot,
        turns_from_events,
        usage_from_events,
        turn_event_ids,
        recovered_turns: 0,
    }
}

/// Project resume/export/cost state from MessageEvent only after exact parity
/// with the persisted blob. Event read failures and partial/mismatched replay
/// retain the blob as the compatibility snapshot.
pub(super) async fn project_chat_session_from_message_events(
    mem: &dyn Memory,
    workspace_id: &str,
    snapshot: session::ChatSession,
    cost_config: &crate::config::schema::CostConfig,
) -> ChatMessageEventProjection {
    let session_id = snapshot.id.clone();
    let events = match load_chat_session_message_event_window(mem, workspace_id, &session_id).await {
        Ok(events) => events,
        Err(error) => {
            tracing::warn!(
                session_id = %crate::agent::diagnostics::text_class(&session_id),
                error = %crate::agent::diagnostics::error_class(&error),
                "MessageEvent projection unavailable; retaining chat blob compatibility snapshot"
            );
            return ChatMessageEventProjection {
                session: snapshot,
                turns_from_events: false,
                usage_from_events: false,
                turn_event_ids: Vec::new(),
                recovered_turns: 0,
            };
        }
    };
    // Answered turns of the log after the record's newest known event, decided
    // on the record as loaded and the window already read.
    let reconciliation = super::session_reconcile::reconcile(&snapshot.turns, &events);
    let mut projection = apply_chat_message_event_projection(snapshot, &events, cost_config);
    let needs_replays = super::turn_replay::needs_stored_replays(&projection.session, &projection.turn_event_ids);
    if needs_replays || !reconciliation.turns.is_empty() {
        // The tool rounds of each reply are read back from the durable log,
        // once for the loaded turns and the recovered ones.
        let log = super::turn_replay::read_replay_log(mem, workspace_id, &session_id).await;
        // Invariant: the turns of the loaded record are attached exactly as
        // without reconciliation (same turns, same ids, before anything is
        // appended), so each keeps the replay and evidence it would have had.
        super::turn_replay::attach_stored_replays(&log, &mut projection.session, &projection.turn_event_ids);
        if !reconciliation.turns.is_empty() {
            let mut recovered = reconciliation.turns;
            super::turn_replay::attach_replays_by_event(&log, &mut recovered);
            let appended: usize = recovered.len();
            projection.session.turns.extend(recovered);
            projection.turn_event_ids.resize(projection.session.turns.len(), None);
            projection.recovered_turns = reconciliation.recovered;
            tracing::warn!(
                session_id = %crate::agent::diagnostics::text_class(&session_id),
                appended,
                skipped_unanswered = reconciliation.skipped_unanswered,
                skipped_ambiguous = reconciliation.skipped_ambiguous,
                "session record was behind its event log; appended answered turns"
            );
        }
    }
    tracing::debug!(
        session_id = %crate::agent::diagnostics::text_class(&session_id),
        turns_from_events = projection.turns_from_events,
        usage_from_events = projection.usage_from_events,
        "evaluated chat MessageEvent projection parity"
    );
    projection
}

#[cfg(test)]
pub(super) async fn load_session_by_id_with_message_events(
    mem: &dyn Memory,
    workspace_id: &str,
    id: &str,
    cost_config: &crate::config::schema::CostConfig,
) -> Result<Option<session::ChatSession>> {
    Ok(load_session_by_id_reconciled(mem, workspace_id, id, cost_config)
        .await?
        .map(|(session, _)| session))
}

/// The saved session `id`, projected from its MessageEvent rows and reconciled
/// with its event log, and the number of answered turns the load recovered.
/// `Ok(None)` when no session is stored under `id`.
pub(super) async fn load_session_by_id_reconciled(
    mem: &dyn Memory,
    workspace_id: &str,
    id: &str,
    cost_config: &crate::config::schema::CostConfig,
) -> Result<Option<(session::ChatSession, usize)>> {
    let Some(snapshot) = load_session_by_id(mem, id).await? else {
        return Ok(None);
    };
    let projection = project_chat_session_from_message_events(mem, workspace_id, snapshot, cost_config).await;
    Ok(Some((projection.session, projection.recovered_turns)))
}

/// Load the most recent session across all projects (legacy/unscoped helper).
///
/// Returns `Ok(None)` when no saved session exists. A storage error (D10/C3) or
/// a corrupt entry under an exact session key (D10) is propagated as `Err`,
/// never silently degraded to "no session".
#[cfg(test)]
pub(super) async fn load_latest_session(mem: &dyn Memory) -> Result<Option<session::ChatSession>> {
    let entries = mem
        .list(Some(&MemoryCategory::Conversation), None)
        .await
        .map_err(|e| anyhow::anyhow!("failed to list saved sessions: {e}"))?;
    let mut sessions: Vec<session::ChatSession> = collect_valid_sessions(&entries)?;
    sort_saved_sessions_newest_first(&mut sessions);
    Ok(sessions.into_iter().next())
}

/// Load the most recent saved session matching `config`'s resolved project scope.
///
/// When `config` resolves to `Some(project_key)`, only sessions attributed to
/// that exact `project_key` are eligible so `--continue` / `/resume last` never
/// hijacks another project's session in a shared `Memory` backend. When `config`
/// resolves to `None` (bare workspace without `runtime.workdir`, `.git`, or
/// `.prx-project-id`), only unattributed (`project_key.is_none()`) sessions are
/// selected.
pub(super) async fn load_latest_session_for_config(
    mem: &dyn Memory,
    config: &Config,
) -> Result<Option<session::ChatSession>> {
    let (project_key, _) = resolve_session_project_key(config);
    let entries = mem
        .list(Some(&MemoryCategory::Conversation), None)
        .await
        .map_err(|e| anyhow::anyhow!("failed to list saved sessions: {e}"))?;
    let mut sessions: Vec<session::ChatSession> = collect_valid_sessions(&entries)?;
    sort_saved_sessions_newest_first(&mut sessions);
    Ok(match project_key {
        Some(pk) => sessions
            .into_iter()
            .find(|session| session.project_key.as_deref() == Some(pk.as_str())),
        None => sessions.into_iter().find(|session| session.project_key.is_none()),
    })
}

/// The most recent saved session for `config`'s project scope, projected from
/// its `MessageEvent` rows and reconciled with its event log, and the number of
/// answered turns the load recovered. `Ok(None)` when no matching session is saved.
pub(super) async fn load_latest_session_reconciled_for_config(
    mem: &dyn Memory,
    workspace_id: &str,
    config: &Config,
) -> Result<Option<(session::ChatSession, usize)>> {
    let Some(snapshot) = load_latest_session_for_config(mem, config).await? else {
        return Ok(None);
    };
    let projection = project_chat_session_from_message_events(mem, workspace_id, snapshot, &config.cost).await;
    Ok(Some((projection.session, projection.recovered_turns)))
}

const MAX_PROJECT_MARKER_BYTES: u64 = 4_096;

fn read_bounded_trimmed(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    file.take(MAX_PROJECT_MARKER_BYTES).read_to_string(&mut buf).ok()?;
    let trimmed = buf.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn hash_project_identity(prefix: &str, material: &[u8]) -> String {
    let digest = Sha256::digest(material);
    let mut out = String::with_capacity(prefix.len() + 32);
    out.push_str(prefix);
    for byte in digest.iter().take(16) {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn resolve_git_common_dir(ancestor: &Path, dot_git: &Path) -> Option<PathBuf> {
    if dot_git.is_dir() {
        return Some(std::fs::canonicalize(dot_git).unwrap_or_else(|_| dot_git.to_path_buf()));
    }
    if !dot_git.is_file() {
        return None;
    }
    let content = read_bounded_trimmed(dot_git)?;
    let first_line = content.lines().next()?.trim();
    let raw_gitdir = first_line.strip_prefix("gitdir:")?.trim();
    if raw_gitdir.is_empty() {
        return None;
    }
    let gitdir_path = Path::new(raw_gitdir);
    let joined_gitdir = if gitdir_path.is_absolute() {
        gitdir_path.to_path_buf()
    } else {
        ancestor.join(gitdir_path)
    };
    let canonical_gitdir = std::fs::canonicalize(&joined_gitdir).unwrap_or(joined_gitdir);
    if let Some(commondir_rel) = read_bounded_trimmed(&canonical_gitdir.join("commondir")) {
        let commondir_line = commondir_rel.lines().next().unwrap_or(commondir_rel.as_str()).trim();
        if !commondir_line.is_empty() {
            let commondir_path = Path::new(commondir_line);
            let joined_common = if commondir_path.is_absolute() {
                commondir_path.to_path_buf()
            } else {
                canonical_gitdir.join(commondir_path)
            };
            return Some(std::fs::canonicalize(&joined_common).unwrap_or(joined_common));
        }
    }
    Some(canonical_gitdir)
}

/// Resolve `(project_key, working_dir)` for `config` using pure `std::fs` probes.
///
/// Precedence:
/// 1. Explicit `.prx-project-id` in the ancestor chain or `<git_common_dir>/prx-project-id`
///    (survives directory rename/move).
/// 2. Canonical Git `common-dir` discovered from `.git` directory or worktree `.git` file
///    (unifies subdirectories and linked worktrees of the same repository).
/// 3. Canonical `config.runtime.workdir` when `runtime.workdir` is explicitly set.
/// 4. `(None, None)` when `runtime.workdir.is_none()` and `workspace_dir` has neither
///    `.git` nor `.prx-project-id` (preserving bare-workspace/tempdir sessions).
pub(super) fn resolve_session_project_key(config: &Config) -> (Option<String>, Option<String>) {
    let effective = config.runtime.workdir.as_deref().unwrap_or(&config.workspace_dir);
    let canonical_effective = std::fs::canonicalize(effective).unwrap_or_else(|_| effective.to_path_buf());
    let temp_boundary = std::fs::canonicalize(std::env::temp_dir()).ok();

    let mut explicit_id: Option<String> = None;
    let mut git_common_dir: Option<PathBuf> = None;

    for ancestor in canonical_effective.ancestors() {
        if temp_boundary.as_deref().is_some_and(|boundary| ancestor == boundary) {
            break;
        }
        if explicit_id.is_none() {
            explicit_id = read_bounded_trimmed(&ancestor.join(".prx-project-id"));
        }
        if git_common_dir.is_none() {
            git_common_dir = resolve_git_common_dir(ancestor, &ancestor.join(".git"));
        }
        if explicit_id.is_some() && git_common_dir.is_some() {
            break;
        }
    }

    if explicit_id.is_none()
        && let Some(common_dir) = git_common_dir.as_deref()
    {
        explicit_id = read_bounded_trimmed(&common_dir.join("prx-project-id"));
    }

    let project_key = explicit_id
        .map(|id| hash_project_identity("proj:id:", id.as_bytes()))
        .or_else(|| {
            git_common_dir.map(|common_dir| hash_project_identity("proj:git:", common_dir.to_string_lossy().as_bytes()))
        })
        .or_else(|| {
            config
                .runtime
                .workdir
                .is_some()
                .then(|| hash_project_identity("proj:dir:", canonical_effective.to_string_lossy().as_bytes()))
        });

    let working_dir = project_key
        .is_some()
        .then(|| canonical_effective.to_string_lossy().into_owned());
    (project_key, working_dir)
}

/// Stamp `(project_key, working_dir)` on a newly created or switched `ChatSession`
/// without overwriting a foreign `project_key` when an explicit session ID is loaded.
pub(super) fn bind_session_project_attribution(session: &mut session::ChatSession, config: &Config) {
    let (project_key, working_dir) = resolve_session_project_key(config);
    if session.project_key.is_none() {
        session.project_key = project_key;
        if working_dir.is_some() {
            session.working_dir = working_dir;
        }
    } else if session.project_key == project_key && working_dir.is_some() {
        session.working_dir = working_dir;
    }
}

/// Parse session entries, distinguishing corruption from non-session entries.
///
/// A corrupt blob under an exact `chat_session:{id}` key is treated as data
/// corruption and returned as `Err` (rather than silently dropped, which would
/// misreport a damaged session as "no session"). Entries that are not session
/// entries at all (wrong prefix / blank id) are skipped.
fn collect_valid_sessions(entries: &[crate::memory::MemoryEntry]) -> Result<Vec<session::ChatSession>> {
    let mut sessions = Vec::new();
    for entry in entries {
        if let Some(session) = valid_session_entry(entry)? {
            sessions.push(session);
        }
    }
    Ok(sessions)
}

pub(super) fn bind_session_to_runtime_provider_model(
    session: &mut session::ChatSession,
    provider_name: &str,
    model_name: &str,
) {
    session.provider = provider_name.to_string();
    session.model = model_name.to_string();
}

/// Validate and parse a candidate session entry.
///
/// * `Ok(None)` — the entry is not a chat-session entry (wrong prefix or blank
///   id); skip it.
/// * `Ok(Some(session))` — a valid session keyed by its own id.
/// * `Err(..)` — the entry *is* keyed as a chat session (exact `chat_session:{id}`)
///   but its blob is corrupt or its embedded id disagrees with the key. This is
///   data corruption and must not be silently filtered out (D10): a damaged
///   session must surface as an error, not be misreported as "no session".
pub(super) fn valid_session_entry(entry: &crate::memory::MemoryEntry) -> Result<Option<session::ChatSession>> {
    let Some(rest) = entry.key.strip_prefix(session::SESSION_MEMORY_PREFIX) else {
        return Ok(None);
    };
    let Some(id_from_key) = rest.strip_prefix(':') else {
        return Ok(None);
    };
    if id_from_key.trim().is_empty() {
        return Ok(None);
    }
    let session = session::ChatSession::from_json(&entry.content)
        .map_err(|e| anyhow::anyhow!("saved session '{id_from_key}' stored entry is corrupt: {e}"))?;
    if session.id == id_from_key {
        Ok(session.child_session.is_none().then_some(session))
    } else {
        Err(anyhow::anyhow!(
            "saved session entry key '{}' disagrees with stored id '{}'",
            entry.key,
            session.id
        ))
    }
}

pub(super) fn session_turns_to_history(session: &session::ChatSession) -> Vec<ChatMessage> {
    session
        .turns
        .iter()
        .filter(|turn| turn.role == "user" || turn.role == "assistant")
        // A stored user turn re-enters a history here: one saved before
        // inbound text was neutralised could still open with a reserved marker.
        .map(|turn| {
            crate::agent::turn_contracts::stored_turn_message(
                turn.role.clone(),
                turn.content.clone(),
            )
        })
        .collect()
}

/// The provider view of `session`'s stored turns: [`session_turns_to_history`]
/// with every context handoff in its compact form, every user message in the
/// form a later turn replays it (text and attached tail), and every assistant
/// reply with its replayed tool rounds before it, or its tool evidence, each by
/// its one renderer, so a resumed or switched view holds the bytes the turn had
/// in-process.
pub(super) fn session_turns_to_provider_view(session: &session::ChatSession) -> Vec<ChatMessage> {
    let history = session_turns_to_history(session);
    let stored_turns = session
        .turns
        .iter()
        .filter(|turn| turn.role == "user" || turn.role == "assistant");
    let mut view = Vec::with_capacity(history.len());
    for (mut message, turn) in history.into_iter().zip(stored_turns) {
        if let std::borrow::Cow::Owned(rendered) =
            crate::agent::compaction::render_context_handoff_for_provider(&message.role, &message.content)
        {
            message.content = rendered;
        }
        let evidence = turn.tool_evidence.as_ref();
        let rendered = if message.role == "assistant" {
            crate::agent::tool_evidence::render_assistant_content(&message.content, evidence)
        } else {
            crate::agent::tool_evidence::render_user_content(&message.content, evidence)
        };
        if let std::borrow::Cow::Owned(rendered) = rendered {
            message.content = rendered;
        }
        if message.role == "assistant"
            && let Some(replay) = evidence.and_then(|evidence| evidence.replay.as_ref())
        {
            view.extend(replay.messages.iter().cloned());
        }
        view.push(message);
    }
    view
}

/// Each stored turn as the canonical history takes it: role, text and tool
/// evidence.
fn acknowledged_turns(
    session: &session::ChatSession,
) -> impl Iterator<
    Item = (
        &str,
        &str,
        Option<&crate::agent::tool_evidence::TurnToolEvidence>,
        Option<&str>,
    ),
> {
    session.turns.iter().map(|turn| {
        (
            turn.role.as_str(),
            turn.content.as_str(),
            turn.tool_evidence.as_ref(),
            turn.event_id.as_deref(),
        )
    })
}

/// The canonical history of `session`'s acknowledged turns under
/// `system_prompt`: the form the reducer holds and a guard must describe.
fn acknowledged_canonical_history(
    session: &session::ChatSession,
    system_prompt: &str,
) -> crate::agent::turn_history::CanonicalHistory {
    crate::agent::turn_history::CanonicalHistory::from_acknowledged_turns(
        Some(system_prompt),
        acknowledged_turns(session),
    )
}

/// The canonical history of the current turn: the acknowledged turns plus the
/// plain request (never its enriched form).
pub(super) fn persisted_history_for_current_turn(
    session: &session::ChatSession,
    system_prompt: &str,
    user_input: &str,
) -> crate::agent::turn_history::CanonicalHistory {
    acknowledged_canonical_history(session, system_prompt).with_raw_request(user_input)
}

/// The canonical history of the acknowledged snapshot `acked` under
/// `leading_system`. A request the snapshot holds while its admission is
/// open keeps its `Request` origin (identified by the admission's recorded
/// position, never by text), so it is never taken for an acknowledged turn.
pub(super) fn canonical_history_of_acked(
    acked: &crate::chat::acked_session::AckedSession,
    leading_system: Option<&str>,
) -> crate::agent::turn_history::CanonicalHistory {
    let turns = acknowledged_turns(&acked.session);
    match acked.open_request {
        Some(open) => crate::agent::turn_history::CanonicalHistory::from_acknowledged_turns_with_request(
            leading_system,
            turns,
            open.turn,
        ),
        None => crate::agent::turn_history::CanonicalHistory::from_acknowledged_turns(leading_system, turns),
    }
}

/// The canonical history an admitted turn starts from, read from the
/// acknowledged snapshot `acked`. When the snapshot already holds the request
/// of `admission` (a compaction adopted during the open admission, such as
/// the outer preflight, saved it), that stored turn is the request and keeps
/// its `Request` origin; otherwise the plain request is appended as the
/// pending request. Either way the history holds the request exactly once.
pub(super) fn canonical_history_for_admitted_turn(
    acked: &crate::chat::acked_session::AckedSession,
    system_prompt: &str,
    admission: Option<crate::chat::action::AdmissionId>,
    user_input: &str,
) -> crate::agent::turn_history::CanonicalHistory {
    let holds_request =
        admission.is_some_and(|admission| acked.open_request.is_some_and(|open| open.admission == admission));
    if holds_request {
        canonical_history_of_acked(acked, Some(system_prompt))
    } else {
        acknowledged_canonical_history(&acked.session, system_prompt).with_raw_request(user_input)
    }
}

pub(super) fn upsert_leading_system_prompt(history: &mut Vec<ChatMessage>, system_prompt: String) {
    let system_message = ChatMessage::system(system_prompt);
    match history.first_mut() {
        None => history.push(system_message),
        Some(first) if first.role == "system" => *first = system_message,
        // Skill-RAG sessions are rebuilt from durable user/assistant turns
        // without a leading system message. Insert in that case; replacing
        // index 0 would silently discard the oldest durable user turn and
        // shift context-switch patch indices away from their audit source.
        Some(_) => history.insert(0, system_message),
    }
}

/// The provider view of `session`: `leading_system_prompt` (if any) followed
/// by its stored turns, the same messages the reducer rebuilds on load, each
/// assistant reply with its tool evidence.
pub(super) fn provider_view_for_session(
    session: &session::ChatSession,
    leading_system_prompt: Option<&str>,
) -> Vec<ChatMessage> {
    let mut history = Vec::with_capacity(session.turns.len().saturating_add(1));
    if let Some(prompt) = leading_system_prompt {
        history.push(ChatMessage::system(prompt.to_owned()));
    }
    history.extend(session_turns_to_provider_view(session));
    history
}

pub(super) fn format_saved_chat_sessions(sessions: &[session::ChatSession]) -> String {
    if sessions.is_empty() {
        return "No saved chat sessions.".to_string();
    }

    let mut out = String::from("Saved chat sessions:\n");
    for session in sessions {
        let title = if session.title.is_empty() {
            "(untitled)"
        } else {
            session.title.as_str()
        };
        out.push_str(&format!(
            "  {} | {} | {} turns | {}\n",
            session.id,
            title,
            session.turn_count(),
            session.updated_at.format("%Y-%m-%d %H:%M")
        ));
    }
    out.push_str("\nResume with: /resume <ID> or /resume last");
    out
}

pub(super) async fn saved_chat_sessions(mem: &dyn Memory) -> Result<Vec<session::ChatSession>> {
    let entries = mem
        .list(Some(&MemoryCategory::Conversation), None)
        .await
        .map_err(|e| anyhow::anyhow!("failed to list saved chat sessions: {e}"))?;
    let mut sessions = collect_valid_sessions(&entries)?;
    sort_saved_sessions_newest_first(&mut sessions);
    Ok(sessions)
}

fn sort_saved_sessions_newest_first(sessions: &mut [session::ChatSession]) {
    sessions.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| b.id.cmp(&a.id))
    });
}

pub(super) fn parse_turn_boundary(raw: &str, turn_count: usize, command: &str) -> std::result::Result<usize, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("Usage: /{command} <N> where N is between 0 and {turn_count}."));
    }
    if trimmed.split_whitespace().count() != 1 {
        return Err(format!("Usage: /{command} <N> where N is between 0 and {turn_count}."));
    }
    let boundary = trimmed
        .parse::<usize>()
        .map_err(|_| format!("Invalid turn boundary '{trimmed}'. Use a number between 0 and {turn_count}."))?;
    if boundary > turn_count {
        return Err(format!(
            "Turn boundary {boundary} is out of range. This session has {turn_count} messages."
        ));
    }
    Ok(boundary)
}

fn background_summaries_for_turn_boundary(
    session: &session::ChatSession,
    keep_turns: usize,
) -> Vec<crate::chat::sessions::PersistedSessionSummary> {
    if keep_turns == session.turn_count() {
        session.background_sessions.clone()
    } else {
        Vec::new()
    }
}

pub(super) fn branched_chat_session_from(
    current: &session::ChatSession,
    keep_turns: usize,
    provider_name: &str,
    model_name: &str,
) -> session::ChatSession {
    let mut branch = session::ChatSession::new(provider_name, model_name);
    branch.id = safe_branch_session_id();
    branch.title = if current.title.is_empty() {
        format!("Branch at {keep_turns} messages")
    } else {
        format!("{} (branch at {keep_turns})", current.title)
    };
    branch.turns = current.turns.iter().take(keep_turns).cloned().collect();
    branch.project_key.clone_from(&current.project_key);
    branch.working_dir.clone_from(&current.working_dir);
    branch.background_sessions = background_summaries_for_turn_boundary(current, keep_turns);
    branch.updated_at = chrono::Utc::now();
    branch
}

fn safe_branch_session_id() -> String {
    let uuid = uuid::Uuid::new_v4();
    let mut id = String::with_capacity("branch-".len() + 32);
    id.push_str("branch-");
    for byte in uuid.as_bytes() {
        id.push(char::from(b'a' + (byte >> 4)));
        id.push(char::from(b'a' + (byte & 0x0f)));
    }
    id
}

pub(super) fn rewound_chat_session_from(current: &session::ChatSession, keep_turns: usize) -> session::ChatSession {
    let mut rewound = current.clone();
    rewound.turns.truncate(keep_turns);
    rewound.background_sessions = background_summaries_for_turn_boundary(current, keep_turns);
    rewound.updated_at = chrono::Utc::now();
    rewound
}

pub(super) fn format_turn_boundaries(session: &session::ChatSession) -> String {
    let mut out = format!(
        "Turn boundaries for session {} ({} messages):\n",
        session.id,
        session.turn_count()
    );
    out.push_str("  0 | empty branch\n");
    for (idx, turn) in session.turns.iter().enumerate() {
        let boundary = idx.saturating_add(1);
        let preview = truncate_with_ellipsis(&turn.content.replace('\n', " "), 72);
        out.push_str(&format!("  {boundary} | {} | {}\n", turn.role, preview.trim()));
    }
    out.push_str("\nUse /branch <N> to fork, or /rewind <N> to trim this session.");
    out
}

/// List all saved sessions.
pub(super) async fn list_saved_sessions(mem: &dyn Memory) -> Result<()> {
    let entries = mem
        .list(Some(&MemoryCategory::Conversation), None)
        .await
        .map_err(|e| anyhow::anyhow!("failed to list saved sessions: {e}"))?;
    // C4: surface storage Err instead of unwrap_or_default printing a misleading
    // "No saved sessions"; corrupt exact entries propagate as Err (D10).
    let mut sessions: Vec<session::ChatSession> = collect_valid_sessions(&entries)?;
    sort_saved_sessions_newest_first(&mut sessions);

    if sessions.is_empty() {
        println!("No saved sessions.");
        return Ok(());
    }

    println!("Saved sessions:\n");
    for s in &sessions {
        let title = if s.title.is_empty() { "(untitled)" } else { &s.title };
        // B2 (v4 review): print the FULL session id. The previous 8-char
        // truncation could not be passed back to `--session`, which requires
        // the complete UUID — copy/pasting a listed id now resumes correctly.
        println!(
            "  {} | {} | {} turns | {}",
            s.id,
            title,
            s.turn_count(),
            s.updated_at.format("%Y-%m-%d %H:%M")
        );
    }
    println!("\nResume with: prx chat --session <ID>");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::run::startup::resume_session_with_recovery;
    use crate::memory::{MemoryFabric, SqliteMemory};
    use std::sync::Arc;
    use tempfile::TempDir;

    fn test_config(workspace_dir: &Path, workdir: Option<PathBuf>) -> Config {
        let mut config = Config::default();
        config.workspace_dir = workspace_dir.to_path_buf();
        config.config_path = workspace_dir.join("config.toml");
        config.runtime.workdir = workdir;
        config
    }

    #[tokio::test]
    async fn continue_isolates_two_projects_sharing_one_memory_backend() {
        let root = TempDir::new().expect("test: root tempdir");
        let workspace = root.path().join("workspace");
        let project_a = root.path().join("project-a");
        let project_b = root.path().join("project-b");
        std::fs::create_dir_all(&workspace).expect("test: workspace dir");
        std::fs::create_dir_all(project_a.join(".git")).expect("test: project-a .git");
        std::fs::create_dir_all(project_b.join(".git")).expect("test: project-b .git");

        let mem: Arc<dyn Memory> = Arc::new(SqliteMemory::new(&workspace).expect("test: sqlite memory"));
        let config_a = test_config(&workspace, Some(project_a.clone()));
        let config_b = test_config(&workspace, Some(project_b.clone()));
        let fabric_b = MemoryFabric::new(Arc::clone(&mem), config_b.workspace_id());

        // Project B creates and saves an active session.
        let (mut session_b, _) =
            resume_session_with_recovery(None, false, &mem, &fabric_b, &config_b, "openrouter", "model-b")
                .await
                .expect("test: create project-b session");
        session_b.add_user_turn("project B confidential roadmap");
        save_session(mem.as_ref(), &session_b)
            .await
            .expect("test: save project-b session");
        assert!(session_b.project_key.is_some(), "project-b must carry a project_key");

        // Project A runs `--continue` ("last") against the SAME shared SqliteMemory:
        // because Project A has no saved sessions yet, it MUST start a fresh session
        // for Project A rather than hijacking Project B's session.
        let fabric_a = MemoryFabric::new(Arc::clone(&mem), config_a.workspace_id());
        let (mut session_a, _) =
            resume_session_with_recovery(Some("last"), false, &mem, &fabric_a, &config_a, "openrouter", "model-a")
                .await
                .expect("test: project-a --continue must succeed with fresh session");
        assert_ne!(
            session_a.id, session_b.id,
            "project-a --continue must never hijack project-b session"
        );
        assert_eq!(session_a.turns.len(), 0);
        assert_ne!(session_a.project_key, session_b.project_key);

        session_a.add_user_turn("project A architecture");
        save_session(mem.as_ref(), &session_a)
            .await
            .expect("test: save project-a session");

        // Subsequent `--continue` from each project's subdirectory resumes its own session.
        let sub_b = project_b.join("crates/core");
        std::fs::create_dir_all(&sub_b).expect("test: create sub_b");
        let config_b_sub = test_config(&workspace, Some(sub_b));
        let (resumed_b, _) = resume_session_with_recovery(
            Some("last"),
            true,
            &mem,
            &fabric_b,
            &config_b_sub,
            "openrouter",
            "model-b",
        )
        .await
        .expect("test: resume project-b from subdirectory");
        assert_eq!(resumed_b.id, session_b.id);

        let (resumed_a, _) =
            resume_session_with_recovery(Some("last"), true, &mem, &fabric_a, &config_a, "openrouter", "model-a")
                .await
                .expect("test: resume project-a");
        assert_eq!(resumed_a.id, session_a.id);
    }

    #[tokio::test]
    async fn project_key_survives_directory_rename_and_worktree_commondir() {
        let root = TempDir::new().expect("test: root tempdir");
        let workspace = root.path().join("workspace");
        let original_dir = root.path().join("alpha-before-rename");
        std::fs::create_dir_all(&workspace).expect("test: workspace");
        std::fs::create_dir_all(original_dir.join(".git")).expect("test: .git");
        std::fs::write(original_dir.join(".prx-project-id"), "alpha-stable-uuid-01\n")
            .expect("test: write .prx-project-id");

        let mem: Arc<dyn Memory> = Arc::new(SqliteMemory::new(&workspace).expect("test: sqlite memory"));
        let config_before = test_config(&workspace, Some(original_dir.clone()));
        let fabric = MemoryFabric::new(Arc::clone(&mem), config_before.workspace_id());

        let (mut created, _) =
            resume_session_with_recovery(None, false, &mem, &fabric, &config_before, "openrouter", "model")
                .await
                .expect("test: create session before rename");
        created.add_user_turn("before directory move");
        save_session(mem.as_ref(), &created)
            .await
            .expect("test: save before rename");

        let renamed_dir = root.path().join("alpha-after-rename");
        std::fs::rename(&original_dir, &renamed_dir).expect("test: rename project directory");

        let config_after = test_config(&workspace, Some(renamed_dir.clone()));
        let (resumed, _) =
            resume_session_with_recovery(Some("last"), true, &mem, &fabric, &config_after, "openrouter", "model")
                .await
                .expect("test: resume after rename via .prx-project-id");
        assert_eq!(
            resumed.id, created.id,
            "renamed project with .prx-project-id must resume same session"
        );
        assert_eq!(resumed.project_key, created.project_key);

        // Linked git worktree with `.git` gitdir file + `commondir` resolves to the main repo's common `.git`.
        let main_repo = root.path().join("repo-main");
        let worktree_git_admin = main_repo.join(".git/worktrees/lane-1");
        let linked_worktree = root.path().join("worktrees/lane-1");
        std::fs::create_dir_all(&worktree_git_admin).expect("test: worktree admin dir");
        std::fs::create_dir_all(&linked_worktree).expect("test: linked worktree dir");
        std::fs::write(worktree_git_admin.join("commondir"), "../..\n").expect("test: commondir");
        std::fs::write(
            linked_worktree.join(".git"),
            format!("gitdir: {}\n", worktree_git_admin.display()),
        )
        .expect("test: worktree .git file");

        let (main_key, _) = resolve_session_project_key(&test_config(&workspace, Some(main_repo)));
        let (wt_key, _) = resolve_session_project_key(&test_config(&workspace, Some(linked_worktree)));
        assert!(main_key.is_some());
        assert_eq!(
            main_key, wt_key,
            "linked worktree and main checkout must share git common-dir project_key"
        );

        // Bare workspace with no runtime.workdir and no .git/.prx-project-id returns (None, None).
        assert_eq!(
            resolve_session_project_key(&test_config(&workspace, None)),
            (None, None)
        );
    }
}
