//! Thin chat-side handle over the shared sessions registries.
//!
//! [`ChatSessionsHandle`] is **not** a supervisor and does **not** own a second
//! registry. It is the chat-facing child TUI registry projection: one display
//! sequence space over agents, shells, and PTYs. It wraps the single-source
//! `Arc<RwLock<Vec<SubAgentRun>>>` that the chat main loop builds once and
//! shares with the four sessions tools
//! (`sessions_spawn`/`sessions_list`/`session_status`/`sessions_send`), plus
//! chat-owned shell / PTY registries. The chat `/sessions` and `/kill` commands
//! read/act through these same registries.
//!
//! The short display alias `#N` lives only here, in the chat main loop's
//! single-threaded state (`seq_map`); it is never shared across a lock.

use super::id::SessionId;
use super::model::{
    ManagedKind, ManagedSessionView, ManagedStatus, project_persisted_summary, project_run, project_shell,
    project_shell_status, project_shell_with_parent, project_status,
};
use super::shell::ShellSession;
use crate::tools::sessions_spawn::{
    OwnerLossReason, ProcessFinalization, ProcessTerminationRequestResult, SubAgentRun, SubAgentStatus,
    TaskFinalization,
};
use anyhow::{Result, anyhow};
use chrono::{DateTime, Duration, Utc};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::RwLock;

/// Shared, single-source registry of background shell sessions (v2).
///
/// `parking_lot::Mutex` (synchronous, never held across `.await`): shell
/// entries are short clonable handles, added/removed/scanned without any await
/// while the lock is held.
pub type ShellRegistry = Arc<Mutex<Vec<ShellSession>>>;

/// Shared, single-source registry of interactive PTY shell sessions (v3a).
///
/// Same rationale as [`ShellRegistry`]: clonable handles, short `parking_lot`
/// critical sections, never held across `.await`.
#[cfg(feature = "terminal-tui")]
pub type PtyRegistry = Arc<Mutex<Vec<super::pty::PtyShellSession>>>;

/// One line of a session's recent output, projected for `/attach` display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailLine {
    /// History entry role (e.g. `user` / `assistant` / `tool`).
    pub role: String,
    /// Entry content (already owned; the registry lock is released before
    /// returning these so we never hold a lock across the print `.await`).
    pub content: String,
}

/// A child session that has just reached a terminal state, surfaced once
/// to the chat main loop for the v1b summary reflow.
#[derive(Debug, Clone, PartialEq)]
pub struct FinishedSession {
    /// Display sequence `#N`.
    pub seq: u64,
    /// Underlying session id (run UUID for agents, shell id for shells); used by
    /// the caller to dedup "already reported".
    pub run_id: String,
    /// What kind of session finished (agent vs shell), for the reflow label.
    pub kind: ManagedKind,
    /// Who initiated the session (v5): operator (`/bg`/`/shell`/`/pty`) vs the
    /// model (a mid-turn `sessions_spawn`). Carried so the persisted summary
    /// fallback (when the live view is already gone) still records the correct
    /// provenance.
    pub origin: super::model::SessionOrigin,
    /// Terminal status (`Completed` / `Failed` / `Cancelled`).
    pub status: ManagedStatus,
    /// Result / failure text recorded by the run (the `Completed`/`Failed`
    /// payload), used as the reflow summary body.
    pub summary: String,
    /// When the child session started.
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// When the child session reached its terminal state.
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub token_usage_records: Vec<crate::chat::session::SessionTokenUsageRecord>,
    /// True when this run was restored into `active_runs` by restart recovery
    /// rather than spawned live inside the current `prx chat` process.
    pub recovered_from_restart: bool,
}

impl FinishedSession {
    /// Whether this finished session should emit a parent-transcript notice.
    /// `announce=false` suppresses only the transcript notice while preserving
    /// full active/history TUI lifecycle visibility.
    #[must_use]
    pub fn announce_result(&self) -> bool {
        match self.kind {
            ManagedKind::Agent => crate::tools::sessions_spawn::run_announce_result(&self.run_id),
            _ => true,
        }
    }
}

/// Retention and archive limits for chat-side session cleanup.
#[derive(Debug, Clone)]
pub struct ReapPolicy {
    /// How long terminal sessions remain in the live strip after finishing.
    pub terminal_ttl: Duration,
    /// Always keep at least this many newest terminal sessions visible.
    pub keep_last_terminal: usize,
    /// Keep full archived logs for this many newest reaped sessions.
    pub archive_keep_last: usize,
    /// Keep full archived logs for this long after reaping.
    pub archive_ttl: Duration,
    /// Maximum log lines stored for one archived session.
    pub archive_max_lines: usize,
    /// Maximum UTF-8 bytes stored for one archived session log.
    pub archive_max_bytes: usize,
    /// Warn about detached shell/PTY entries after this much idle time.
    pub idle_warn_after: Duration,
}

impl Default for ReapPolicy {
    fn default() -> Self {
        Self {
            terminal_ttl: Duration::minutes(10),
            keep_last_terminal: 5,
            archive_keep_last: 5,
            archive_ttl: Duration::minutes(10),
            archive_max_lines: 200,
            archive_max_bytes: 64 * 1024,
            idle_warn_after: Duration::minutes(10),
        }
    }
}

/// Compact metadata for a session removed from the live registries.
#[derive(Debug, Clone, PartialEq)]
pub struct ReapedSession {
    pub id: SessionId,
    pub seq: u64,
    pub kind: ManagedKind,
    pub summary: super::model::PersistedSessionSummary,
    pub terminal_at: DateTime<Utc>,
    pub reaped_at: DateTime<Utc>,
}

/// Result of one cleanup pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReapOutcome {
    pub reaped: Vec<ReapedSession>,
}

/// Result of shutting down every child owned by the chat session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShutdownReport {
    pub summaries: Vec<super::model::PersistedSessionSummary>,
    pub ignored_ids: Vec<SessionId>,
    pub aborted_agents: usize,
    pub killed_shells: usize,
    #[cfg(feature = "terminal-tui")]
    pub killed_ptys: usize,
}

#[derive(Debug, Clone)]
struct ReapCandidate {
    id: SessionId,
    seq: u64,
    kind: ManagedKind,
    view: ManagedSessionView,
    summary_text: String,
    terminal_at: DateTime<Utc>,
}

/// Chat-side handle over the shared agent + shell registries.
///
/// Unifies two single-source registries into **one display seq space** so
/// `/sessions`, the Ctrl+G switcher, the status line, `/attach`, `/kill`, and
/// `/logs` treat background agents and background shells uniformly (plan §v2
/// "unified session list"):
///
/// - **agents**: `runs` is the same `Arc<RwLock<Vec<SubAgentRun>>>` injected into
///   the four sessions tools via `SessionsSpawnTool::new_with_registry`.
/// - **shells**: `shells` is the chat-side shell registry (v2); shell sessions
///   are added here by `/shell` and reaped lazily (they keep their terminal
///   status for `/sessions` history until chat exit).
pub struct ChatSessionsHandle {
    /// The single-source `active_runs` agent registry.
    runs: Arc<RwLock<Vec<SubAgentRun>>>,
    /// The single-source shell-session registry (v2).
    shells: ShellRegistry,
    /// The single-source interactive PTY-session registry (v3a).
    #[cfg(feature = "terminal-tui")]
    ptys: PtyRegistry,
    /// `#N` -> session id, assigned in first-seen order across **both** kinds.
    /// Owned by the main loop (single-threaded), so a plain `Vec` with no lock is
    /// correct.
    seq_map: Vec<(u64, SessionId)>,
    /// Next sequence number to hand out.
    next_seq: u64,
    session_runs: HashMap<String, SessionId>,
    /// First time this handle observed a PTY as exited. PTY sessions do not
    /// carry `finished_at`, so cleanup ages them from this observation point.
    pty_terminal_seen_at: HashMap<SessionId, DateTime<Utc>>,
    /// Compact metadata for sessions reaped from live registries. This lets
    /// `/logs #N` distinguish "was reaped" from "never existed" after the full
    /// bounded archive ages out.
    reaped_sessions: Vec<ReapedSession>,
    /// Daemon-scoped requests this chat has handed to a task and is still
    /// waiting on. They are not child sessions — nothing local is running — but
    /// they are in-flight work of this process, so `/sessions` lists them and
    /// `/kill --daemon d<N>` ends them.
    daemon_requests: super::daemon::InFlightRegistry,
    /// Optional active chat-session filter for `SubAgentRun` projections.
    /// `None` (unit-test default) leaves all runs visible; `Some` restricts any
    /// run carrying `parent_session_key` (both live and recovered) to the active
    /// interactive chat session, and hides unattributed recovered runs.
    parent_session_keys: Option<HashSet<String>>,
    /// Canonical `chat_session_key` of the currently active chat session, if bound.
    canonical_parent_session_key: Option<String>,
    /// Durable terminal child summaries loaded from the active `ChatSession`
    /// (`--continue` / `/resume`), projected in `snapshot()` whenever not
    /// already present in `runs` / `shells` / `ptys`.
    persisted_history: Vec<super::model::PersistedSessionSummary>,
    /// Observed terminal timestamps keyed by logical session ID so rehydrated
    /// or finished rows retain exact completion timestamps.
    terminal_timestamps: HashMap<String, DateTime<Utc>>,
    /// Logical IDs belonging to recovered or persisted historical rows that
    /// must never emit live `observed` spawn announcements in the transcript.
    non_live_history_ids: HashSet<String>,
}

impl ChatSessionsHandle {
    fn is_run_visible(&self, run: &SubAgentRun) -> bool {
        let Some(keys) = self.parent_session_keys.as_ref() else {
            return true;
        };
        run.parent_session_key
            .as_deref()
            .map_or(!run.recovered_from_restart, |pk| keys.contains(pk))
    }

    /// Scope `SubAgentRun` visibility (both live and recovered) to the active
    /// interactive chat session (`session_id` / `chat_session_key`).
    pub fn set_parent_session_scope(&mut self, session_id: &str, chat_session_key: &str) {
        self.canonical_parent_session_key = Some(chat_session_key.to_string());
        self.parent_session_keys = Some(HashSet::from([
            chat_session_key.to_string(),
            crate::runtime::envelope::RuntimeEnvelope::chat_canonical_session_key(session_id),
            format!("chat:{session_id}"),
            session_id.to_string(),
        ]));
    }

    #[must_use]
    pub fn canonical_parent_session_key(&self) -> Option<&str> {
        self.canonical_parent_session_key.as_deref()
    }

    /// Replace rehydrated persisted summaries for the active chat session.
    pub fn set_persisted_history(&mut self, summaries: Vec<super::model::PersistedSessionSummary>) {
        self.persisted_history.clear();
        for summary in summaries {
            self.non_live_history_ids.insert(summary.id.clone());
            if let Some(existing) = self.persisted_history.iter_mut().find(|item| item.id == summary.id) {
                *existing = summary;
            } else {
                self.persisted_history.push(summary);
            }
        }
    }

    /// Record an observed terminal timestamp for a child session ID.
    pub fn record_terminal_timestamp(&mut self, id: &str, updated_at: DateTime<Utc>) {
        self.terminal_timestamps.insert(id.to_string(), updated_at);
    }

    /// Look up a persisted or reaped summary in the active chat scope by logical ID.
    #[must_use]
    pub fn persisted_summary(&self, target: &str) -> Option<super::model::PersistedSessionSummary> {
        self.persisted_history
            .iter()
            .rev()
            .find(|summary| summary.id == target)
            .cloned()
            .or_else(|| {
                self.reaped_sessions
                    .iter()
                    .rev()
                    .find(|reaped| reaped.summary.id == target)
                    .map(|reaped| reaped.summary.clone())
            })
    }

    /// True if `id` comes from restart recovery or rehydrated persisted history
    /// rather than a fresh live spawn in the current chat session.
    #[must_use]
    pub fn is_non_live_history_id(&self, id: &str) -> bool {
        self.non_live_history_ids.contains(id)
    }

    pub(crate) async fn child_run(&self, target: &str) -> Option<SubAgentRun> {
        self.runs
            .read()
            .await
            .iter()
            .filter(|run| self.is_run_visible(run) && (run.id == target || run.session_scope_key == target))
            .max_by_key(|run| run.started_at)
            .cloned()
    }

    pub(crate) async fn restore_child(&self, run: SubAgentRun) {
        let mut runs = self.runs.write().await;
        if runs.iter().any(|old| {
            old.session_scope_key == run.session_scope_key
                && (old.started_at >= run.started_at
                    || matches!(
                        old.status,
                        SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. }
                    ))
        }) {
            return;
        }
        runs.retain(|old| old.session_scope_key != run.session_scope_key);
        runs.push(run);
    }

    /// Build a handle over the supplied single-source agent registry Arc, with a
    /// fresh empty shell registry.
    #[must_use]
    pub fn new(runs: Arc<RwLock<Vec<SubAgentRun>>>) -> Self {
        Self {
            session_runs: HashMap::new(),
            runs,
            shells: Arc::new(Mutex::new(Vec::new())),
            #[cfg(feature = "terminal-tui")]
            ptys: Arc::new(Mutex::new(Vec::new())),
            seq_map: Vec::new(),
            next_seq: 1,
            pty_terminal_seen_at: HashMap::new(),
            reaped_sessions: Vec::new(),
            daemon_requests: super::daemon::new_in_flight_registry(),
            parent_session_keys: None,
            canonical_parent_session_key: None,
            persisted_history: Vec::new(),
            terminal_timestamps: HashMap::new(),
            non_live_history_ids: HashSet::new(),
        }
    }

    /// The in-flight daemon-request registry, so the chat loop can publish a
    /// request before spawning it and end one by address afterwards. Cheap
    /// `Arc` clone, which is what lets the spawned task hold its own handle
    /// while the loop keeps `&mut Self`.
    #[must_use]
    pub fn daemon_requests(&self) -> super::daemon::InFlightRegistry {
        Arc::clone(&self.daemon_requests)
    }

    /// The PTY registry Arc, so the chat exit path can `kill` all interactive
    /// PTY sessions (and tests can assert on its contents). Cheap `Arc` clone.
    #[cfg(feature = "terminal-tui")]
    #[must_use]
    pub fn pty_registry(&self) -> PtyRegistry {
        Arc::clone(&self.ptys)
    }

    /// Register a freshly spawned interactive PTY session and return its display
    /// seq `#N`. Pure main-loop state mutation plus a short `parking_lot` lock.
    #[cfg(feature = "terminal-tui")]
    pub fn add_pty(&mut self, session: super::pty::PtyShellSession) -> u64 {
        let id = session.id.clone();
        self.ptys.lock().push(session);
        self.seq_for(&id)
    }

    /// Find a PTY session by its display seq `#N`, cloning the (cheap) handle out
    /// of the registry. Returns `None` if the seq does not map to a PTY session.
    #[cfg(feature = "terminal-tui")]
    fn pty_for_seq(&self, seq: u64) -> Option<super::pty::PtyShellSession> {
        let id = self.id_for_seq(seq)?.clone();
        self.ptys.lock().iter().find(|s| s.id == id).cloned()
    }

    /// Public accessor for [`Self::pty_for_seq`], so the chat loop's `/attach`
    /// branch can fetch a live PTY handle to re-attach to it (v3b). The seq map is
    /// assumed already refreshed by a preceding `kind_for_seq`/`snapshot` in the
    /// same command handling; callers that need a guaranteed-fresh map should
    /// `snapshot()` first. Returns `None` if the seq is unknown or not a PTY.
    #[cfg(feature = "terminal-tui")]
    #[must_use]
    pub fn pty_for_seq_public(&self, seq: u64) -> Option<super::pty::PtyShellSession> {
        self.pty_for_seq(seq)
    }

    /// Count *live* (not-yet-exited) PTY sessions, for the v3b spawn cap. Reaps
    /// any sessions whose child has exited first (so the count reflects only
    /// re-attachable sessions and dead drain threads do not linger).
    #[cfg(feature = "terminal-tui")]
    #[must_use]
    pub fn live_pty_count(&self) -> usize {
        self.reap_dead_ptys();
        self.ptys.lock().iter().filter(|s| !s.has_exited()).count()
    }

    /// Reap PTY sessions whose child has exited: tear down their persistent drain
    /// reader (stop + bounded join) so no drain thread outlives the child. Dead
    /// sessions are KEPT in the registry (their `#N` stays visible as `exited` in
    /// `/sessions`) but their thread/fd resources are released. Idempotent.
    #[cfg(feature = "terminal-tui")]
    pub fn reap_dead_ptys(&self) {
        let dead: Vec<super::pty::PtyShellSession> =
            self.ptys.lock().iter().filter(|s| s.has_exited()).cloned().collect();
        for pty in &dead {
            pty.reap_reader();
        }
    }

    /// Kill the interactive PTY session at display seq `#N` (terminating its
    /// whole process group). Refreshes the seq map first so a just-`/pty`-ed
    /// session is addressable. Returns an error (never panics) if the seq is
    /// unknown or is not a PTY session.
    #[cfg(feature = "terminal-tui")]
    pub async fn kill_pty(&mut self, seq: u64) -> Result<()> {
        self.refresh_seqs().await;
        let pty = self.pty_for_seq(seq).ok_or_else(|| anyhow!("no PTY session #{seq}"))?;
        pty.kill().await
    }

    /// The shell registry Arc, so the chat exit path can `kill` all shells (and
    /// tests can assert on its contents). Cheap `Arc` clone.
    #[must_use]
    pub fn shell_registry(&self) -> ShellRegistry {
        Arc::clone(&self.shells)
    }

    /// Register a freshly spawned shell session and return its display seq `#N`.
    /// Pure main-loop state mutation plus a short `parking_lot` lock (no await).
    pub fn add_shell(&mut self, session: ShellSession) -> u64 {
        let id = session.id.clone();
        self.shells.lock().push(session);
        self.seq_for(&id)
    }

    /// Assign a stable `#N` to a run UUID if it has not been seen before,
    /// returning the sequence number. Pure main-loop state mutation, no lock.
    fn seq_for(&mut self, id: &SessionId) -> u64 {
        if let Some((seq, _)) = self.seq_map.iter().find(|(_, mapped)| mapped == id) {
            return *seq;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.seq_map.push((seq, id.clone()));
        seq
    }

    /// Resolve a display sequence `#N` to the underlying run UUID.
    fn id_for_seq(&self, seq: u64) -> Option<&SessionId> {
        self.seq_map.iter().find(|(mapped, _)| *mapped == seq).map(|(_, id)| id)
    }

    /// Resolve a [`SessionId`] to its display sequence `#N`, refreshing the seq
    /// map first so a freshly spawned (or freshly suspended) session always has a
    /// number. Returns `None` only if the id is not in either live registry.
    ///
    /// Used by the NeedsInput main-loop branch to label the `/approve <N>` hint.
    pub async fn seq_for_id(&mut self, id: &SessionId) -> Option<u64> {
        self.refresh_seqs().await;
        self.seq_map
            .iter()
            .find(|(_, mapped)| mapped == id)
            .map(|(seq, _)| *seq)
    }

    /// Refresh the `#N` -> session-id mapping from **both** live registries,
    /// assigning a new sequence to any session not seen before. Agents are
    /// enumerated first, then shells, in first-seen order, so display numbers stay
    /// stable across calls. Takes only a read lock on agents and a short
    /// `parking_lot` lock on shells.
    ///
    /// This is the single place seqs are minted: `snapshot` (for `/sessions`),
    /// `resolve_run_id` (for `/kill`/`/steer`), and `kind_for_seq` (for the
    /// kind-dependent dispatch) all call it, so a freshly spawned agent or shell
    /// gets a `#N` even when addressed before the next `/sessions`.
    ///
    /// Returns the agent run snapshot (shells are read separately via the registry
    /// when needed) so existing agent-only callers keep their shape.
    async fn refresh_seqs(&mut self) -> Vec<SubAgentRun> {
        let runs: Vec<SubAgentRun> = self
            .runs
            .read()
            .await
            .iter()
            .filter(|run| self.is_run_visible(run))
            .cloned()
            .collect();
        for run in &runs {
            if run.recovered_from_restart {
                self.non_live_history_ids.insert(run.id.clone());
            }
            if let Some(finished_at) = run.finished_at {
                self.terminal_timestamps.entry(run.id.clone()).or_insert(finished_at);
            }
            let id = SessionId::from_run_id(&run.id);
            if !run.session_scope_key.is_empty() {
                if let Some(previous) = self.session_runs.insert(run.session_scope_key.clone(), id.clone()) {
                    if previous != id {
                        if let Some((_, mapped)) = self.seq_map.iter_mut().find(|(_, mapped)| *mapped == previous) {
                            *mapped = id.clone();
                        }
                    }
                }
            }
            let _ = self.seq_for(&id);
        }
        // Shells come after agents in seq order. Clone the ids out under the lock,
        // then assign (no await while the lock is held).
        let shell_ids: Vec<SessionId> = self.shells.lock().iter().map(|s| s.id.clone()).collect();
        for id in &shell_ids {
            let _ = self.seq_for(id);
        }
        // PTY sessions come after shells in seq order (v3a). Same lock discipline.
        #[cfg(feature = "terminal-tui")]
        let pty_ids: Vec<SessionId> = {
            let pty_ids: Vec<SessionId> = self.ptys.lock().iter().map(|s| s.id.clone()).collect();
            for id in &pty_ids {
                let _ = self.seq_for(id);
            }
            pty_ids
        };
        // Rehydrated persisted summaries not present in live registries get stable seqs too.
        let persisted_ids: Vec<String> = self.persisted_history.iter().map(|s| s.id.clone()).collect();
        for summary_id in persisted_ids {
            self.non_live_history_ids.insert(summary_id.clone());
            let already_live =
                runs.iter().any(|r| r.id == summary_id) || shell_ids.iter().any(|id| id.as_str() == summary_id);
            #[cfg(feature = "terminal-tui")]
            let already_live = already_live || pty_ids.iter().any(|id| id.as_str() == summary_id);
            if !already_live {
                let _ = self.seq_for(&SessionId::from_run_id(&summary_id));
            }
        }
        runs
    }

    /// Compact metadata for a previously reaped session, by display sequence.
    #[must_use]
    pub fn reaped_session(&self, seq: u64) -> Option<&ReapedSession> {
        self.reaped_sessions.iter().rev().find(|session| session.seq == seq)
    }

    /// Reap terminal sessions that are older than the retention window, while
    /// always keeping the newest terminal sessions visible.
    pub async fn reap(&mut self, policy: &ReapPolicy, now: DateTime<Utc>) -> ReapOutcome {
        let runs = self.refresh_seqs().await;
        let mut candidates = Vec::new();

        for run in &runs {
            let status = project_status(&run.status);
            if !matches!(
                status,
                ManagedStatus::Completed | ManagedStatus::Failed | ManagedStatus::Cancelled
            ) {
                continue;
            }
            let seq = self.seq_for(&SessionId::from_run_id(&run.id));
            let view = project_run(run, seq);
            let summary_text = match &run.status {
                SubAgentStatus::Completed(text) | SubAgentStatus::Failed(text) | SubAgentStatus::Cancelled(text) => {
                    compact_reaped_summary(text)
                }
                SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. } => String::new(),
            };
            candidates.push(ReapCandidate {
                id: SessionId::from_run_id(&run.id),
                seq,
                kind: ManagedKind::Agent,
                view,
                summary_text,
                terminal_at: run.finished_at.unwrap_or(run.started_at),
            });
        }

        let shells = self.shells.lock().clone();
        for shell in &shells {
            let status = project_shell_status(&shell.status());
            if !matches!(
                status,
                ManagedStatus::Completed | ManagedStatus::Failed | ManagedStatus::Cancelled
            ) {
                continue;
            }
            let seq = self.seq_for(&shell.id);
            let view = project_shell(shell, seq);
            let summary_text = match shell.status() {
                super::shell::ShellStatus::Failed(reason) => compact_reaped_summary(&reason),
                super::shell::ShellStatus::Running
                | super::shell::ShellStatus::Completed
                | super::shell::ShellStatus::Cancelled => String::new(),
            };
            candidates.push(ReapCandidate {
                id: shell.id.clone(),
                seq,
                kind: ManagedKind::Shell,
                view,
                summary_text,
                terminal_at: shell.finished_at().unwrap_or(now),
            });
        }

        #[cfg(feature = "terminal-tui")]
        {
            let ptys = self.ptys.lock().clone();
            for pty in &ptys {
                if !pty.has_exited() {
                    self.pty_terminal_seen_at.remove(&pty.id);
                    continue;
                }
                let terminal_at = *self.pty_terminal_seen_at.entry(pty.id.clone()).or_insert(now);
                let seq = self.seq_for(&pty.id);
                candidates.push(ReapCandidate {
                    id: pty.id.clone(),
                    seq,
                    kind: ManagedKind::Pty,
                    view: super::model::project_pty(pty, seq),
                    summary_text: String::new(),
                    terminal_at,
                });
            }
        }

        candidates.sort_by(|a, b| b.terminal_at.cmp(&a.terminal_at).then_with(|| b.seq.cmp(&a.seq)));
        let keep_ids = candidates
            .iter()
            .enumerate()
            .filter_map(|(idx, candidate)| {
                let within_ttl = now.signed_duration_since(candidate.terminal_at) <= policy.terminal_ttl;
                (idx < policy.keep_last_terminal || within_ttl).then(|| candidate.id.clone())
            })
            .collect::<HashSet<_>>();

        let reaped = candidates
            .into_iter()
            .filter(|candidate| !keep_ids.contains(&candidate.id))
            .map(|candidate| ReapedSession {
                id: candidate.id,
                seq: candidate.seq,
                kind: candidate.kind,
                summary: super::model::PersistedSessionSummary::from_view(&candidate.view, candidate.summary_text),
                terminal_at: candidate.terminal_at,
                reaped_at: now,
            })
            .collect::<Vec<_>>();

        if reaped.is_empty() {
            return ReapOutcome { reaped };
        }

        let reap_ids = reaped.iter().map(|session| session.id.clone()).collect::<HashSet<_>>();
        {
            let mut runs = self.runs.write().await;
            runs.retain(|run| !reap_ids.contains(&SessionId::from_run_id(&run.id)));
        }
        self.shells.lock().retain(|shell| !reap_ids.contains(&shell.id));
        #[cfg(feature = "terminal-tui")]
        {
            let removed_ptys = self
                .ptys
                .lock()
                .iter()
                .filter(|pty| reap_ids.contains(&pty.id))
                .cloned()
                .collect::<Vec<_>>();
            for pty in &removed_ptys {
                pty.reap_reader();
                self.pty_terminal_seen_at.remove(&pty.id);
            }
            self.ptys.lock().retain(|pty| !reap_ids.contains(&pty.id));
        }
        self.seq_map.retain(|(_, id)| !reap_ids.contains(id));
        self.reaped_sessions.extend(reaped.clone());

        ReapOutcome { reaped }
    }

    /// Display sequences for detached shell/PTY sessions that should carry an
    /// idle warning in the strip. This is warning-only: it never kills sessions.
    pub async fn idle_warning_seqs(
        &mut self,
        policy: &ReapPolicy,
        now: DateTime<Utc>,
        session_rings: &HashMap<SessionId, super::event::SessionRing>,
    ) -> HashSet<u64> {
        let runs = self.refresh_seqs().await;
        let mut warned = HashSet::new();
        for run in &runs {
            if !matches!(
                &run.status,
                SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. }
            ) {
                continue;
            }
            let id = SessionId::from_run_id(&run.id);
            let last_activity = session_rings
                .get(&id)
                .and_then(super::event::SessionRing::last_pushed_at)
                .unwrap_or(run.started_at);
            if now.signed_duration_since(last_activity) >= policy.idle_warn_after {
                warned.insert(self.seq_for(&id));
            }
        }
        let shells = self.shells.lock().clone();
        for shell in &shells {
            if shell.is_terminal() {
                continue;
            }
            let last_activity = session_rings
                .get(&shell.id)
                .and_then(super::event::SessionRing::last_pushed_at)
                .unwrap_or(shell.started_at);
            if now.signed_duration_since(last_activity) >= policy.idle_warn_after {
                warned.insert(self.seq_for(&shell.id));
            }
        }
        #[cfg(feature = "terminal-tui")]
        {
            let ptys = self.ptys.lock().clone();
            for pty in &ptys {
                if pty.has_exited() {
                    continue;
                }
                let last_activity = pty.last_output_at().unwrap_or(pty.started_at);
                if now.signed_duration_since(last_activity) >= policy.idle_warn_after {
                    warned.insert(self.seq_for(&pty.id));
                }
            }
        }
        warned
    }

    /// Find a shell session by its display seq `#N`, cloning the (cheap) handle
    /// out of the registry. Returns `None` if the seq does not map to a shell.
    fn shell_for_seq(&self, seq: u64) -> Option<ShellSession> {
        let id = self.id_for_seq(seq)?.clone();
        self.shells.lock().iter().find(|s| s.id == id).cloned()
    }

    /// Snapshot all child TUI sessions (agents + shells + PTYs) as chat-side views in a
    /// single seq space, assigning/refreshing display sequence numbers.
    pub async fn snapshot(&mut self) -> Vec<ManagedSessionView> {
        let runs = self.refresh_seqs().await;
        let parent_key = self.canonical_parent_session_key.clone();
        let mut live_ids = HashSet::with_capacity(runs.len());
        let mut views = Vec::with_capacity(runs.len().saturating_add(self.persisted_history.len()));
        for run in &runs {
            live_ids.insert(run.id.clone());
            // `refresh_seqs` already assigned a seq for every present run, so the
            // lookup below cannot fail; `seq_for` is idempotent regardless.
            let seq = self.seq_for(&SessionId::from_run_id(&run.id));
            views.push(project_run(run, seq));
        }
        // Shells, projected with their already-assigned seqs (after agents).
        let shells = self.shells.lock().clone();
        for shell in &shells {
            live_ids.insert(shell.id.as_str().to_string());
            let seq = self.seq_for(&shell.id);
            views.push(project_shell_with_parent(shell, seq, parent_key.as_deref()));
        }
        // Interactive PTY sessions, after shells (v3a).
        #[cfg(feature = "terminal-tui")]
        {
            let ptys = self.ptys.lock().clone();
            for pty in &ptys {
                live_ids.insert(pty.id.as_str().to_string());
                let seq = self.seq_for(&pty.id);
                views.push(super::model::project_pty_with_parent(pty, seq, parent_key.as_deref()));
            }
        }
        let persisted_snapshot = self.persisted_history.clone();
        for summary in &persisted_snapshot {
            if live_ids.contains(&summary.id) {
                continue;
            }
            let seq = self.seq_for(&SessionId::from_run_id(&summary.id));
            let updated_at = self.terminal_timestamps.get(&summary.id).copied();
            views.push(project_persisted_summary(
                summary,
                seq,
                parent_key.as_deref(),
                updated_at,
            ));
        }
        views.sort_by_key(|v| v.seq);
        views
    }

    /// Detach all live child-session registries before switching the owning
    /// chat session. Returns display-only persisted summaries plus ids that may
    /// still emit late events, so the caller can ignore stale event-bridge
    /// messages from the old chat session.
    ///
    /// This never revives or migrates child processes into the new chat session.
    /// Agent tasks are aborted best-effort; shell/PTY processes are killed
    /// best-effort and their registries are cleared from the chat projection.
    pub async fn detach_for_chat_session_switch(
        &mut self,
    ) -> (Vec<super::model::PersistedSessionSummary>, Vec<SessionId>) {
        let report = self.shutdown_all("chat-session-switch").await;
        (report.summaries, report.ignored_ids)
    }

    /// Terminate every live child and clear finalized live registry entries.
    /// Process runs whose owner has not confirmed reap remain registered.
    pub async fn shutdown_all(&mut self, reason: &str) -> ShutdownReport {
        self.shutdown_all_with_process_reason(reason, reason).await
    }

    /// Chat exit: the owner is leaving, so its process-mode runs stop with the
    /// closed owner-exit reason and leave a durable terminal row. Task runs
    /// keep `reason`.
    pub async fn shutdown_for_owner_exit(&mut self, reason: &str) -> ShutdownReport {
        self.shutdown_all_with_process_reason(reason, OwnerLossReason::OwnerExited.code())
            .await
    }

    /// Snapshot all active-scope child sessions as [`PersistedSessionSummary`]
    /// rows, preserving terminal completion/error payloads from `runs` or
    /// previously loaded `persisted_history`.
    pub async fn persisted_summaries_snapshot(&mut self) -> Vec<super::model::PersistedSessionSummary> {
        let views = self.snapshot().await;
        let runs_guard = self.runs.read().await;
        views
            .iter()
            .map(|view| {
                let id_str = view.id.as_str();
                let body = runs_guard
                    .iter()
                    .find(|run| run.id == id_str)
                    .and_then(|run| match &run.status {
                        SubAgentStatus::Completed(s) | SubAgentStatus::Failed(s) | SubAgentStatus::Cancelled(s) => {
                            Some(compact_reaped_summary(s))
                        }
                        SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. } => None,
                    })
                    .or_else(|| {
                        self.persisted_history
                            .iter()
                            .find(|item| item.id == id_str && !item.summary.is_empty())
                            .map(|item| item.summary.clone())
                    })
                    .unwrap_or_default();
                if matches!(
                    view.status,
                    ManagedStatus::Completed | ManagedStatus::Failed | ManagedStatus::Cancelled
                ) {
                    self.terminal_timestamps
                        .entry(id_str.to_string())
                        .or_insert(view.updated_at);
                }
                super::model::PersistedSessionSummary::from_view(view, body)
            })
            .collect()
    }

    async fn shutdown_all_with_process_reason(&mut self, reason: &str, process_reason: &str) -> ShutdownReport {
        let summaries = self.persisted_summaries_snapshot().await;
        let views = self.snapshot().await;
        let ignored_ids = views.iter().map(|view| view.id.clone()).collect::<Vec<_>>();
        let snapshot_run_ids = views
            .iter()
            .filter(|view| view.kind == ManagedKind::Agent)
            .map(|view| view.id.as_str().to_string())
            .collect::<HashSet<_>>();
        let snapshot_shell_ids = views
            .iter()
            .filter(|view| view.kind == ManagedKind::Shell)
            .map(|view| view.id.clone())
            .collect::<HashSet<_>>();
        #[cfg(feature = "terminal-tui")]
        let snapshot_pty_ids = views
            .iter()
            .filter(|view| view.kind == ManagedKind::Pty)
            .map(|view| view.id.clone())
            .collect::<HashSet<_>>();
        let mut aborted_agents = 0usize;
        let mut process_controls = Vec::new();
        let mut task_controls = Vec::new();
        {
            let runs = self.runs.write().await;
            for run in runs.iter().filter(|run| snapshot_run_ids.contains(&run.id)) {
                if !matches!(
                    run.status,
                    SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. }
                ) {
                    continue;
                }
                if let Some(control) = run.process_control.clone() {
                    process_controls.push(control);
                } else if let Some(control) = run.task_control.clone() {
                    task_controls.push(control);
                } else if let Some(handle) = run.abort_handle.as_ref() {
                    handle.abort();
                    tracing::warn!(run_id = %crate::agent::diagnostics::text_class(&run.id), "Task termination has no cleanup acknowledgement owner");
                }
            }
        }
        // Request every task promptly; one pending observer must not defer
        // sending cancellation to its peers for another full deadline.
        let task_results =
            futures_util::future::join_all(task_controls.iter().map(|control| control.request_termination(reason)))
                .await;
        for result in task_results {
            if result == Some(TaskFinalization::Terminated) {
                aborted_agents = aborted_agents.saturating_add(1);
            }
        }
        for control in process_controls {
            if control.request_termination(process_reason).await
                == ProcessTerminationRequestResult::Finalized(ProcessFinalization::Terminated)
            {
                aborted_agents = aborted_agents.saturating_add(1);
            }
        }
        {
            let mut runs = self.runs.write().await;
            runs.retain(|run| {
                !snapshot_run_ids.contains(&run.id)
                    || run.process_control.as_ref().is_some_and(|control| {
                        !matches!(
                            control.finalization(),
                            Some(ProcessFinalization::Natural | ProcessFinalization::Terminated)
                        )
                    })
                    || run.task_control.as_ref().is_some_and(|control| {
                        !matches!(
                            control.finalization(),
                            Some(TaskFinalization::Natural | TaskFinalization::Terminated)
                        )
                    })
                    || (run.process_control.is_none()
                        && run.task_control.is_none()
                        && matches!(
                            run.status,
                            SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. }
                        ))
            });
        }
        let shells = self
            .shells
            .lock()
            .iter()
            .filter(|shell| snapshot_shell_ids.contains(&shell.id))
            .cloned()
            .collect::<Vec<_>>();
        let mut killed_shells = 0usize;
        for shell in &shells {
            if !shell.is_terminal() {
                match shell.kill().await {
                    Ok(()) => killed_shells = killed_shells.saturating_add(1),
                    Err(e) => {
                        tracing::warn!(error = %crate::agent::diagnostics::error_class(&e), reason = %crate::agent::diagnostics::text_class(reason), "failed to terminate shell during chat shutdown")
                    }
                }
            }
        }
        self.shells
            .lock()
            .retain(|shell| !snapshot_shell_ids.contains(&shell.id));
        #[cfg(feature = "terminal-tui")]
        let mut killed_ptys = 0usize;
        #[cfg(feature = "terminal-tui")]
        {
            let ptys = self
                .ptys
                .lock()
                .iter()
                .filter(|pty| snapshot_pty_ids.contains(&pty.id))
                .cloned()
                .collect::<Vec<_>>();
            for pty in &ptys {
                if !pty.has_exited() {
                    match pty.kill().await {
                        Ok(()) => killed_ptys = killed_ptys.saturating_add(1),
                        Err(e) => {
                            tracing::warn!(error = %crate::agent::diagnostics::error_class(&e), reason = %crate::agent::diagnostics::text_class(reason), "failed to terminate PTY during chat shutdown")
                        }
                    }
                }
            }
            self.ptys.lock().retain(|pty| !snapshot_pty_ids.contains(&pty.id));
        }
        self.seq_map.clear();
        self.session_runs.clear();
        self.persisted_history.clear();
        self.reaped_sessions.clear();
        self.non_live_history_ids.clear();
        // Keep the allocator monotonic: outstanding decision aliases and
        // previously displayed child numbers must never acquire a new target.
        self.pty_terminal_seen_at.clear();

        ShutdownReport {
            summaries,
            ignored_ids,
            aborted_agents,
            killed_shells,
            #[cfg(feature = "terminal-tui")]
            killed_ptys,
        }
    }

    /// Poll the registry for sessions that have reached a terminal state and
    /// have not yet been reported, for the v1b summary reflow.
    ///
    /// `reported` is the caller-owned set of run UUIDs already surfaced; this
    /// method appends newly-finished run ids to it and returns one
    /// [`FinishedSession`] per newly-finished run. It is a **read-only poll**
    /// (no event bus — that is v1.1): the chat main loop calls it on a timer.
    /// Running sessions are skipped; only `Completed` / `Failed` / `Cancelled`
    /// are reported, and each run is reported exactly once.
    pub async fn poll_finished(&mut self, reported: &mut std::collections::HashSet<String>) -> Vec<FinishedSession> {
        let runs = self.refresh_seqs().await;
        let mut finished = Vec::new();
        for run in &runs {
            let status = project_status(&run.status);
            let is_terminal = matches!(
                status,
                ManagedStatus::Completed | ManagedStatus::Failed | ManagedStatus::Cancelled
            );
            if !is_terminal {
                continue;
            }
            if reported.contains(&run.id) {
                continue;
            }
            reported.insert(run.id.clone());
            let seq = self.seq_for(&SessionId::from_run_id(&run.id));
            let summary = match &run.status {
                SubAgentStatus::Completed(s) | SubAgentStatus::Failed(s) | SubAgentStatus::Cancelled(s) => s.clone(),
                // Non-terminal states are filtered out above; reached only
                // defensively, so they carry no completion summary.
                SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. } => String::new(),
            };
            let updated_at = run.finished_at.unwrap_or_else(chrono::Utc::now);
            finished.push(FinishedSession {
                seq,
                run_id: run.id.clone(),
                kind: ManagedKind::Agent,
                origin: super::model::SessionOrigin::from_parent_run_id(run.parent_run_id.as_ref()),
                status,
                summary,
                created_at: run.started_at,
                updated_at,
                token_usage_records: run.token_usage_records.clone(),
                recovered_from_restart: run.recovered_from_restart,
            });
        }
        // Shells: same once-only terminal reporting, keyed by shell id.
        let shells = self.shells.lock().clone();
        for shell in &shells {
            let shell_status = shell.status();
            let status = project_shell_status(&shell_status);
            let is_terminal = matches!(
                status,
                ManagedStatus::Completed | ManagedStatus::Failed | ManagedStatus::Cancelled
            );
            if !is_terminal {
                continue;
            }
            let key = shell.id.as_str().to_string();
            if reported.contains(&key) {
                continue;
            }
            reported.insert(key.clone());
            let seq = self.seq_for(&shell.id);
            let summary = match &shell_status {
                super::shell::ShellStatus::Failed(reason) => reason.clone(),
                _ => String::new(),
            };
            finished.push(FinishedSession {
                seq,
                run_id: key,
                kind: ManagedKind::Shell,
                origin: match shell.origin {
                    super::shell::ShellOrigin::User => super::model::SessionOrigin::User,
                    super::shell::ShellOrigin::Model => super::model::SessionOrigin::Model,
                },
                status,
                summary,
                created_at: shell.started_at,
                updated_at: shell.finished_at().unwrap_or_else(chrono::Utc::now),
                token_usage_records: Vec::new(),
                recovered_from_restart: false,
            });
        }
        finished
    }

    /// Resolve a display seq `#N` to the kind of session it addresses (agent vs
    /// shell), refreshing the seq map first. Returns an error (never panics) if
    /// the seq is unknown. Lets the chat loop dispatch `/kill` / `/logs` to the
    /// right backend.
    pub async fn kind_for_seq(&mut self, seq: u64) -> Result<ManagedKind> {
        self.refresh_seqs().await;
        let id = self
            .id_for_seq(seq)
            .cloned()
            .ok_or_else(|| anyhow!("no session #{seq}"))?;
        if self.shells.lock().iter().any(|s| s.id == id) {
            return Ok(ManagedKind::Shell);
        }
        #[cfg(feature = "terminal-tui")]
        if self.ptys.lock().iter().any(|s| s.id == id) {
            return Ok(ManagedKind::Pty);
        }
        if let Some(summary) = self.persisted_history.iter().find(|s| s.id == id.as_str()) {
            return Ok(match summary.kind.as_str() {
                "shell" => ManagedKind::Shell,
                "pty" => ManagedKind::Pty,
                _ => ManagedKind::Agent,
            });
        }
        Ok(ManagedKind::Agent)
    }

    /// Kill the shell session at display seq `#N` (terminating its whole process
    /// group). Refreshes the seq map first so a just-`/shell`-ed session is
    /// addressable. Returns an error (never panics) if the seq is unknown or is
    /// not a shell.
    pub async fn kill_shell(&mut self, seq: u64) -> Result<()> {
        self.refresh_seqs().await;
        let shell = self
            .shell_for_seq(seq)
            .ok_or_else(|| anyhow!("no shell session #{seq}"))?;
        shell.kill().await
    }

    /// Resolve a display sequence `#N` to the underlying run UUID, refreshing the
    /// seq map from the live registry first so newly spawned (e.g. just-`/bg`-ed)
    /// runs are addressable without a prior `/sessions`.
    ///
    /// This does **not** perform the kill itself: the chat loop delegates the
    /// actual termination to the `sessions_spawn` tool's `kill` action so the
    /// shared kill semantics (side-effect gate authorization, completed/failed
    /// status check, `task.killed` event, `steer_tx` cleanup, channel
    /// announcement) apply uniformly. Returns an error (never panics) if the
    /// sequence is unknown after refresh.
    pub async fn resolve_run_id(&mut self, seq: u64) -> Result<String> {
        self.refresh_seqs().await;
        self.id_for_seq(seq)
            .map(|id| id.as_str().to_string())
            .ok_or_else(|| anyhow!("no session #{seq}"))
    }

    /// Whether the session at display sequence `#N` has reached a terminal state
    /// (`Completed` / `Failed` / `Cancelled`). Refreshes the seq map first so a
    /// just-spawned run is addressable. Returns an error (never panics) if the
    /// sequence is unknown.
    ///
    /// Used by `/attach` to decide its replay strategy: a terminal session's
    /// final answer already lives in the registry history (printed as the tail),
    /// and the same content was also captured in the live ring via `on_delta`, so
    /// replaying the ring would duplicate it. Running sessions keep ring replay +
    /// live follow so new incremental output is still visible.
    pub async fn is_terminal_for_seq(&mut self, seq: u64) -> Result<bool> {
        let runs = self.refresh_seqs().await;
        let target_id = self
            .id_for_seq(seq)
            .map(|id| id.as_str().to_string())
            .ok_or_else(|| anyhow!("no session #{seq}"))?;
        // Shell first (its id never appears in the agent registry).
        if let Some(shell) = self.shells.lock().iter().find(|s| s.id.as_str() == target_id) {
            return Ok(shell.is_terminal());
        }
        // PTY sessions: terminal once the child has exited (v3a).
        #[cfg(feature = "terminal-tui")]
        if let Some(pty) = self.ptys.lock().iter().find(|s| s.id.as_str() == target_id) {
            return Ok(pty.has_exited());
        }
        if let Some(run) = runs.iter().find(|r| r.id == target_id) {
            return Ok(matches!(
                project_status(&run.status),
                ManagedStatus::Completed | ManagedStatus::Failed | ManagedStatus::Cancelled
            ));
        }
        if self.persisted_history.iter().any(|s| s.id == target_id) {
            return Ok(true);
        }
        Err(anyhow!("no session #{seq}"))
    }

    /// Read a read-only tail of a child session's accumulated history.
    ///
    /// v1b `/attach` is a **read-only snapshot** (plan §v1b): it polls the run's
    /// `history` once and returns at most `last_n` most-recent entries. It does
    /// not subscribe to a live stream and never routes input into the session
    /// (that is v1.1). Returns an error (never panics) if the sequence is
    /// unknown.
    ///
    /// The registry read lock and the per-run history read lock are both
    /// released before this returns (the entries are cloned into owned
    /// [`TailLine`]s), so the caller can `.await` on printing without holding any
    /// lock across the await point (iron law).
    pub async fn tail(&mut self, seq: u64, last_n: usize) -> Result<Vec<TailLine>> {
        let runs = self.refresh_seqs().await;
        let target_id = self
            .id_for_seq(seq)
            .map(|id| id.as_str().to_string())
            .ok_or_else(|| anyhow!("no session #{seq}"))?;
        // Shells have no registry history; their stdout/stderr lives only in the
        // chat-side ring (replayed by `/attach` and dumped by `/logs`). Return an
        // empty tail (not an error) so `/attach <shell>` falls straight through to
        // ring replay.
        if self.shells.lock().iter().any(|s| s.id.as_str() == target_id) {
            return Ok(Vec::new());
        }
        // PTY sessions are full terminal handoffs with no captured history; an
        // empty tail (not an error) keeps `/attach`/`/logs` graceful (v3a).
        #[cfg(feature = "terminal-tui")]
        if self.ptys.lock().iter().any(|s| s.id.as_str() == target_id) {
            return Ok(Vec::new());
        }
        let Some(run) = runs.iter().find(|r| r.id == target_id) else {
            if let Some(summary) = self.persisted_history.iter().find(|s| s.id == target_id) {
                if summary.summary.trim().is_empty() {
                    return Ok(Vec::new());
                }
                return Ok(vec![TailLine {
                    role: "assistant".to_string(),
                    content: summary.summary.clone(),
                }]);
            }
            return Err(anyhow!("no session #{seq}"));
        };
        let history = Arc::clone(&run.history);
        let entries = history.read().await;
        let start = entries.len().saturating_sub(last_n);
        let lines = entries
            .iter()
            .skip(start)
            .map(|e| TailLine {
                role: e.role.clone(),
                content: e.content.clone(),
            })
            .collect();
        Ok(lines)
    }
}

const REAP_SUMMARY_MAX_CHARS: usize = 120;

fn compact_reaped_summary(text: &str) -> String {
    let Some(line) = text.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return String::new();
    };
    let mut chars = line.chars();
    let mut out = String::new();
    for _ in 0..REAP_SUMMARY_MAX_CHARS {
        match chars.next() {
            Some(ch) => out.push(ch),
            None => return out,
        }
    }
    if chars.next().is_some() && !out.is_empty() {
        out.pop();
        out.push('…');
    }
    out
}

/// Build the persistent status-line summary from a session snapshot.
///
/// Returns an empty string when there are no sessions (the chat status row is
/// then hidden). Otherwise produces a compact `running/completed/failed/
/// cancelled` count line, e.g. `sessions: 2 running · 1 completed`.
#[must_use]
pub fn status_summary(views: &[ManagedSessionView]) -> String {
    if views.is_empty() {
        return String::new();
    }
    let (mut running, mut needs_input, mut completed, mut failed, mut cancelled) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    for v in views {
        match v.status {
            ManagedStatus::Running => running += 1,
            ManagedStatus::NeedsInput => needs_input += 1,
            ManagedStatus::Completed => completed += 1,
            ManagedStatus::Failed => failed += 1,
            ManagedStatus::Cancelled => cancelled += 1,
        }
    }
    let mut parts: Vec<String> = Vec::with_capacity(5);
    if running > 0 {
        parts.push(format!("{running} running"));
    }
    if needs_input > 0 {
        parts.push(format!("{needs_input} needs-input"));
    }
    if completed > 0 {
        parts.push(format!("{completed} completed"));
    }
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    if cancelled > 0 {
        parts.push(format!("{cancelled} cancelled"));
    }
    if parts.is_empty() {
        return String::new();
    }
    format!("sessions: {}", parts.join(" \u{00B7} "))
}

#[cfg(test)]
async fn catch_fixture_unwind<F: std::future::Future<Output = ()>>(fut: F) -> std::thread::Result<()> {
    use futures_util::FutureExt as _;
    std::panic::AssertUnwindSafe(fut).catch_unwind().await
}

#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod tests;
