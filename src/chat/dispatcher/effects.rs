//! Real-mode and shadow-mode effect execution: the dependency bundles and [`EffectExecutor`].

use std::sync::Arc;

use parking_lot::Mutex as ParkingMutex;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    ApprovalRouter, ModelSlot, ProviderSlot, ProviderTurnLifecycleEvent, RuntimeDualWriteGuard, TurnOutcomeKind,
    chat_tool_execution_context, chat_tool_execution_service, drive_start_turn_stream,
    next_provider_turn_execution_lease_id,
};
use crate::channels::Channel;
use crate::chat::action::Action;
use crate::chat::state::Effect;
use crate::hooks::HookManager;
use crate::memory::{Memory, MemoryEventRecording, MemoryFabric};
use crate::observability::Observer;
use crate::providers::Provider;
use crate::tools::ApprovalDenialCause;

// ─── EffectDeps ────────────────────────────────────────────────────────────────

/// Dependencies required for real business execution in EffectExecutor.
///
/// Collected by `chat::run` at startup; cloning costs only an Arc bump, so it is safely passed to spawned
/// subtasks. Missing any field equals shadow mode (construction forces `new_with_deps` to take every field).
#[derive(Clone)]
pub struct EffectDeps {
    /// Current provider (LLM calls) — in Step 5a-1 only StartTurn uses it, later effects reuse it
    pub provider: Arc<dyn Provider>,
    /// Session persistence: memory backend, action feedback sender and the
    /// dual-write guard (SaveSession / PublishSession / PersistToMemory).
    pub persistence: PersistenceDeps,
    /// Message-event policy shared with the chat ingress. Request-context
    /// provenance must obey the same persistence switch as the transcript.
    pub memory_event_recording: MemoryEventRecording,
    /// current channel (EmitChannelMessage / SendDraftFinalize / CancelDraft)
    pub channel: Arc<dyn Channel>,
    /// hook manager (NotifyHook)
    pub hooks: Arc<HookManager>,
    /// observability observer (structured events)
    pub observer: Arc<dyn Observer>,
    /// Provider task lifecycle event bridge back to chat::run. This is separate
    /// from action_tx because it is orchestration metadata, not reducer state.
    ///
    /// Bounded at [`crate::chat::provider_turns::PROVIDER_TURN_LIFECYCLE_CHANNEL_CAPACITY`]; a
    /// full queue parks the emitting turn rather than growing without bound.
    pub provider_turn_lifecycle_tx: Option<mpsc::Sender<ProviderTurnLifecycleEvent>>,
    /// render redraw channel (RequestRedraw wakes the main loop)
    /// mpsc::Sender<()> rather than broadcast, because we only need to nudge the main loop
    pub redraw_tx: Option<mpsc::Sender<()>>,
    /// TUI mirror used only to surface foreground approval prompts on the
    /// interactive terminal path. The ApprovalRouter remains the execution gate.
    #[cfg(feature = "terminal-tui")]
    pub tui_mirror: Option<Arc<ParkingMutex<crate::chat::tui::TuiState>>>,
    /// shutdown signal (triggered by Effect::Quit)
    pub shutdown: CancellationToken,
    /// Step 5a-4 (Codex P1): current LLM model name, used by drive_start_turn_stream to call
    /// `provider.stream_chat_with_history(_, model, _, _)`. It used to be hard-coded to an empty
    /// string, which real providers (OpenAI/Anthropic) reject; mock provider tests hid the problem.
    pub model: ModelSlot,
    /// current temperature (injected from CLI args by default; passed to the stream API together with model).
    pub temperature: f64,
    /// **5a-6**: tool registry — the driver looks up a tool by name and calls it when executing a tool_call.
    /// `None` means tool calls are not allowed this turn (the driver emits StreamFailed on a tool_call).
    /// `Arc<Vec<Box<dyn Tool>>>` rather than a slice: shares ownership across spawn, clone is just an Arc bump.
    pub tools_registry: Option<Arc<Vec<Box<dyn crate::tools::Tool>>>>,
    /// **S3 T3-1**: approval request/response router (driver↔dispatcher oneshot bridge).
    ///
    /// The driver registers a oneshot tx before running a tool that needs approval; after the reducer has
    /// handled `Action::ToolApprovalReceived`, dispatcher_task calls `resolve()` to send the decision back.
    /// `Arc` shares ownership across the spawn boundary.
    pub approval_router: Arc<ApprovalRouter>,
    /// Authoritative tool authorization policy used by ToolExecutionService.
    /// The TUI router above is only the human confirmation adapter; it cannot
    /// widen ACL or autonomy decisions.
    pub tool_security_policy: Arc<crate::security::SecurityPolicy>,
    /// Capability-routing policy for this chat session's turns.
    ///
    /// Every other entry point (channels, gateway, console, worker, spawn,
    /// delegate) hands `[tool_tiering]` to the shared tool loop; the redux chat
    /// driver used to pass `None`, which disables intent routing entirely and
    /// republished the whole registry to the provider on every single turn.
    /// Carrying it here puts terminal chat back on the same boundary.
    pub tool_tiering: crate::config::ToolTieringConfig,
    /// The session's last request tool-surface reserve. The turn engine
    /// records it; the driver's preflight and footer budget with it.
    pub tool_surface_reserve: crate::agent::context_budget::ToolSurfaceReserve,
}

/// The dependencies of the persistence effects (`SaveSession`,
/// `PublishSession`) and of awaited acknowledgements. Both builds run them for
/// real: the TUI executor embeds them in [`EffectDeps`]; the non-TUI build uses
/// a persistence-only executor.
#[derive(Clone)]
pub struct PersistenceDeps {
    pub memory: Arc<dyn Memory>,
    /// Action feedback channel sender (also the StartTurn subtask's callbacks)
    pub action_tx: mpsc::Sender<Action>,
    /// dual-write suppression guard (set before persistence effects)
    pub dual_write_guard: RuntimeDualWriteGuard,
}

// ─── EffectExecutor (5a-1: real-mode + shadow-mode) ───────────────────────────

/// `Effect` executor. Two construction shapes:
/// - shadow construction (`new_shadow`): every business Effect except `LogTrace` is a no-op;
///   used by isolated reducer tests
/// - real mode (`new_with_deps`): holds [`EffectDeps`] and really executes business Effects; long-running
///   operations spawn a subtask that feeds Actions back (Codex P0-1)
///
/// P0-2 fix: `redraw_tx` is injected later through a shared `Arc<parking_lot::Mutex<Option<mpsc::Sender<()>>>>`.
/// `chat::run` constructs the EffectExecutor first (redraw_tx does not exist yet), and after spawning the
/// dispatcher task injects `redraw_tx` through the Arc returned by `redraw_handle()`, solving the ordering problem.
pub struct EffectExecutor {
    cleanup_owner: Option<Arc<crate::runtime::turn_cleanup::CleanupTracker>>,
    /// Persistence dependencies. `None` only for the test shadow executor.
    persistence: Option<PersistenceDeps>,
    /// Real business dependencies. `None` for the persistence-only (non-TUI)
    /// and the test shadow executor: every non-persistence effect is a no-op.
    deps: Option<EffectDeps>,
    /// Acknowledged-session watch the persistence effects publish to.
    publisher: Option<crate::chat::acked_session::SessionPublisher>,
    /// The commit published while executing the current action's effects.
    publication: Arc<ParkingMutex<Option<crate::chat::acked_session::AckedSession>>>,
    /// P0-2: late-injectable redraw_tx handle. Filled in with the real sender by chat::run after spawn.
    /// In real mode both sides share the same Arc, allowing injection while the dispatcher task runs.
    redraw_slot: Arc<ParkingMutex<Option<mpsc::Sender<()>>>>,
    /// Bug #3: provider hot-swap slot in real mode (initial value = `deps.provider`).
    /// `chat::run` takes it via `provider_handle()` and calls `set()` with the new handle on
    /// `/provider <name>`, so later turns' `drive_start_turn_stream` reads the new provider.
    /// `None` in shadow mode.
    provider_slot: Option<ProviderSlot>,
    /// Error from the most recently executed SaveSession effect. The
    /// dispatcher consumes this immediately after reducing one Action so a
    /// terminal notification cannot claim success when durable persistence
    /// failed.
    pub(super) persistence_error: Arc<ParkingMutex<Option<String>>>,
    /// `false` for an unsaved `prx chat --message` turn: `SaveSession` writes
    /// no chat session row (the turn's memory events, terminal and cost
    /// records are written as for any turn).
    persist_sessions: bool,
}

impl EffectExecutor {
    /// Construct a shadow executor for isolated reducer tests: every
    /// business and persistence Effect except `LogTrace` is a no-op.
    #[cfg(test)]
    #[must_use]
    pub fn new_shadow() -> Self {
        Self {
            cleanup_owner: None,
            persistence: None,
            deps: None,
            publisher: None,
            publication: Arc::new(ParkingMutex::new(None)),
            redraw_slot: Arc::new(parking_lot::Mutex::new(None)),
            provider_slot: None,
            persistence_error: Arc::new(ParkingMutex::new(None)),
            persist_sessions: true,
        }
    }

    /// Construct the non-TUI executor: the persistence effects run for real
    /// (save, publish, acknowledge); every other effect is a no-op, because
    /// the non-TUI tool loop itself performs provider turns, hooks and channel
    /// output.
    #[must_use]
    pub fn new_persistence_only(persistence: PersistenceDeps) -> Self {
        Self {
            cleanup_owner: None,
            persistence: Some(persistence),
            deps: None,
            publisher: None,
            publication: Arc::new(ParkingMutex::new(None)),
            redraw_slot: Arc::new(parking_lot::Mutex::new(None)),
            provider_slot: None,
            persistence_error: Arc::new(ParkingMutex::new(None)),
            persist_sessions: true,
        }
    }

    /// Construct the business executor with its actual runtime dependencies.
    #[must_use]
    pub fn new_with_deps(deps: EffectDeps) -> Self {
        let provider_slot = Some(ProviderSlot::new(Arc::clone(&deps.provider)));
        Self {
            cleanup_owner: None,
            persistence: Some(deps.persistence.clone()),
            deps: Some(deps),
            publisher: None,
            publication: Arc::new(ParkingMutex::new(None)),
            redraw_slot: Arc::new(parking_lot::Mutex::new(None)),
            provider_slot,
            persistence_error: Arc::new(ParkingMutex::new(None)),
            persist_sessions: true,
        }
    }

    /// Publish acknowledged commits to `publisher` (the dispatcher's watch).
    #[must_use]
    pub fn with_session_publisher(mut self, publisher: crate::chat::acked_session::SessionPublisher) -> Self {
        self.publisher = Some(publisher);
        self
    }

    /// Run without chat session rows (an unsaved one-shot turn). `SaveSession`
    /// then succeeds without storing, so the turn completes normally but is
    /// neither listed nor resumable.
    #[must_use]
    pub(crate) const fn without_session_rows(mut self) -> Self {
        self.persist_sessions = false;
        self
    }

    #[cfg(feature = "terminal-tui")]
    pub(crate) fn with_cleanup_owner(mut self, owner: Arc<crate::runtime::turn_cleanup::CleanupTracker>) -> Self {
        self.cleanup_owner = Some(owner);
        self
    }

    /// The value currently published (for an `Unchanged` acknowledgement).
    pub(super) fn acknowledged(&self) -> crate::chat::acked_session::AckedSession {
        self.publisher
            .as_ref()
            .map_or_else(crate::chat::acked_session::AckedSession::unseeded, |publisher| {
                publisher.current()
            })
    }

    /// Take the persistence error and the publication of the action whose
    /// effects just ran.
    pub(super) fn take_action_results(&self) -> (Option<String>, Option<crate::chat::acked_session::AckedSession>) {
        (self.persistence_error.lock().take(), self.publication.lock().take())
    }

    pub(super) fn outcome_after_effects(
        &self,
        outcome: Option<TurnOutcomeKind>,
        requires_persistence: bool,
        save_requested: bool,
        persistence_error: Option<String>,
    ) -> Option<TurnOutcomeKind> {
        if requires_persistence && (!save_requested || self.persistence.is_none()) {
            return Some(TurnOutcomeKind::Failed {
                err: "session completion did not execute persistence".to_owned(),
                retryable: false,
            });
        }
        match (outcome, persistence_error) {
            (Some(TurnOutcomeKind::Completed { .. }), Some(err)) => Some(TurnOutcomeKind::Failed {
                err: format!("session persistence failed: {err}"),
                retryable: true,
            }),
            (outcome, _) => outcome,
        }
    }

    /// `Effect::SaveSession`: store the sanitized persistence copy, then
    /// publish the unsanitized commit as the acknowledged session.
    async fn execute_save_session(
        &self,
        commit: crate::chat::acked_session::SessionCommit,
        persistence: &PersistenceDeps,
    ) {
        if !self.persist_sessions {
            tracing::debug!(session_id = %crate::agent::diagnostics::text_class(&commit.session.id), "SaveSession effect: unsaved one-shot session, no row");
            self.publish(&commit);
            return;
        }
        // Only the persisted copy is sanitized; the acknowledged
        // runtime form stays the reducer's unsanitized snapshot.
        let session = crate::chat::sanitize::sanitize_session_content(&commit.session);
        // T3-3-fixB D1: inline await instead of tokio::spawn, so the serialization of the main loop's
        // executor.execute(effect).await carries all the way through, closing the inconsistency window
        // where RequestRedraw had already refreshed the screen while SaveSession was still writing to disk.
        // The RAII scope shares the lifetime of the inline await: once the await completes, _scope drops
        // and releases the guard, so the legacy path can single-write again (serial effects never overlap).
        let _scope = persistence.dual_write_guard.enter_scope();
        let memory = Arc::clone(&persistence.memory);
        let action_tx = persistence.action_tx.clone();
        let session_id = session.id.clone();
        let json = match session.to_json() {
            Ok(j) => j,
            Err(e) => {
                let error = e.to_string();
                let (error_len, error_sha256) = crate::agent::diagnostics::tool_parse_log_digest(&error);
                tracing::warn!(error_len, error_sha256, "SaveSession effect: serialize failed");
                *self.persistence_error.lock() = Some(error);
                return;
            }
        };
        let mut store_result = memory
            .store_session_snapshot(&session.memory_key(), &json, Some(&session.id))
            .await;
        // The SQLite memory backend may briefly report BUSY/LOCKED
        // while the same completed turn is committing its message
        // events. Yield and retry a small bounded number of times;
        // this is contention recovery, not a timing delay. Every
        // other error remains fail-fast and is propagated through the
        // terminal acknowledgement below.
        for _ in 0..3 {
            let retryable = store_result.as_ref().is_err_and(|error| {
                let message = error.to_string().to_ascii_lowercase();
                message.contains("database is locked")
                    || message.contains("database is busy")
                    || message.contains("sqlite_busy")
                    || message.contains("sqlite_locked")
            });
            if !retryable {
                break;
            }
            tokio::task::yield_now().await;
            store_result = memory
                .store_session_snapshot(&session.memory_key(), &json, Some(&session.id))
                .await;
        }
        match store_result {
            Ok(()) => {
                self.publish(&commit);
                let _ = action_tx.try_send(Action::SessionSaved { id: session_id });
            }
            Err(e) => {
                // A store error can quote stored content (a safety rejection's
                // detail): the log carries its length and digest only.
                let error = e.to_string();
                let (error_len, error_sha256) = crate::agent::diagnostics::tool_parse_log_digest(&error);
                tracing::warn!(error_len, error_sha256, "SaveSession effect: store failed");
                *self.persistence_error.lock() = Some(error);
            }
        }
    }

    /// Publish an acknowledged commit and remember it for the awaited reply.
    fn publish(&self, commit: &crate::chat::acked_session::SessionCommit) {
        let acked = commit.acked();
        if let Some(publisher) = self.publisher.as_ref()
            && !publisher.publish(acked.clone())
        {
            tracing::debug!(
                session_id = %crate::agent::diagnostics::text_class(&acked.session_id),
                load_epoch = acked.load_epoch,
                revision = acked.revision,
                "acknowledged session not published: an equal or newer load is already published"
            );
            return;
        }
        *self.publication.lock() = Some(acked);
    }

    /// P0-2 fix: return the shared redraw_tx slot Arc for chat::run to inject into after TUI init.
    ///
    /// The caller holds this Arc and, once `redraw_tx` exists, calls `*slot.lock() = Some(tx)`.
    /// Injection still works after the dispatcher task is spawned, because the Arc crosses the spawn boundary.
    ///
    /// Injection has no effect in shadow mode (execute_shadow does not read this slot).
    #[must_use]
    pub fn redraw_handle(&self) -> Arc<ParkingMutex<Option<mpsc::Sender<()>>>> {
        Arc::clone(&self.redraw_slot)
    }

    /// BUG-07: return the model hot-swap slot from deps (real mode only).
    ///
    /// `chat::run` uses this handle to atomically replace the model name on `/model <name>`, so later turns'
    /// `drive_start_turn_stream` reads the new value. Shadow mode has no deps and returns None.
    #[must_use]
    pub fn model_handle(&self) -> Option<ModelSlot> {
        self.deps.as_ref().map(|d| d.model.clone())
    }

    /// Bug #3: return the provider hot-swap slot (real mode only).
    ///
    /// `chat::run` uses this handle to atomically replace the provider handle on `/provider <name>`, so later
    /// turns' `drive_start_turn_stream` issues requests with the new provider. Shadow mode returns None.
    #[must_use]
    pub fn provider_handle(&self) -> Option<ProviderSlot> {
        self.provider_slot.clone()
    }

    /// **S3 T3-1**: return the approval router from deps (real mode only).
    ///
    /// `spawn_dispatcher_task_with_signal` uses this handle to send the decision back to the driver's pending
    /// oneshot after `Action::ToolApprovalReceived` has entered the reducer. Shadow mode has no deps and returns None.
    #[must_use]
    pub fn approval_router(&self) -> Option<Arc<ApprovalRouter>> {
        self.deps.as_ref().map(|d| Arc::clone(&d.approval_router))
    }

    /// Test observability: whether we are in shadow mode.
    #[cfg(test)]
    #[must_use]
    pub const fn is_shadow(&self) -> bool {
        self.persistence.is_none() && self.deps.is_none()
    }

    /// Execute a single Effect.
    ///
    /// - shadow mode: only `LogTrace` really executes (structured logging is a required observability tool),
    ///   `RequestRedraw` emits a trace, and every other business Effect emits a debug log.
    /// - real mode: each business Effect takes the real path of its deps; long-running effects such as
    ///   StartTurn / SaveSession `tokio::spawn` a subtask that feeds back, so the main loop is not blocked.
    ///
    /// Dual-write suppression: when entering a business Effect with deps, the dual_write_guard is set first
    /// (so the legacy path skips its matching write). Persistence effects such as SaveSession /
    /// PersistToMemory / EmitChannelMessage are reset by the caller once done (typically at turn end).
    pub async fn execute(&self, effect: Effect) {
        // S2.5 T2.5-2: instrument every Effect entry with prx_chat_effects_total{effect_kind=...}.
        crate::observability::chat_metrics::inc_effect(effect.kind());
        // LogTrace really executes in both modes (observability)
        if let Effect::LogTrace { level, msg } = &effect {
            Self::emit_trace(*level, msg);
            return;
        }
        match (effect, self.persistence.as_ref(), self.deps.as_ref()) {
            (Effect::SaveSession(commit), Some(persistence), _) => self.execute_save_session(commit, persistence).await,
            (Effect::PublishSession(commit), Some(_), _) => {
                // An accepted non-persistent load (resume): publish, no row.
                self.publish(&commit);
            }
            (Effect::ActionRejected { .. }, _, _) => {
                // Answered by the dispatcher loop through the awaited ticket.
            }
            (effect, _, Some(deps)) => self.execute_real(effect, deps).await,
            (effect, _, None) => self.execute_shadow(&effect),
        }
    }

    /// shadow mode branch: every business Effect is a no-op plus a debug log.
    fn execute_shadow(&self, effect: &Effect) {
        match effect {
            Effect::RequestRedraw => {
                tracing::trace!("effect: RequestRedraw (shadow no-op)");
            }
            other => {
                tracing::debug!(effect_kind = other.kind(), "effect skipped (no business executor)");
            }
        }
    }

    /// real mode branch: dispatch by Effect type to the real business execution.
    pub(super) async fn execute_real(&self, effect: Effect, deps: &EffectDeps) {
        match effect {
            Effect::RequestRedraw => {
                // P0-2 fix: prefer redraw_slot (late-injected), fall back to deps.redraw_tx (injected at construction).
                // redraw_slot is filled in with the real sender by chat::run once TUI init completes,
                // ensuring RequestRedraw really triggers a redraw instead of being a no-op.
                let slot_guard = self.redraw_slot.lock();
                let tx = slot_guard.as_ref().or(deps.redraw_tx.as_ref());
                if let Some(tx) = tx {
                    let _ = tx.try_send(());
                } else {
                    tracing::trace!("RequestRedraw: redraw_tx not yet injected (P0-2)");
                }
            }
            Effect::SurfaceNotice { text } => {
                // With a renderer attached the reducer already holds the line in
                // its transcript ledger, so a redraw is all that is owed. With
                // no renderer (`--plain`, piped, non-TUI build) the ledger is
                // never drawn, and printing is the only way the notice is seen.
                let tx = {
                    let slot_guard = self.redraw_slot.lock();
                    slot_guard.as_ref().or(deps.redraw_tx.as_ref()).cloned()
                };
                match tx {
                    Some(tx) => {
                        let _ = tx.try_send(());
                    }
                    None => crate::chat::print_fallback_chat_output(&text),
                }
            }
            Effect::StartTurn {
                provider_turn_task_id,
                draft_id,
                history,
                compaction_guard_history,
                compaction_config,
                cancel,
                chat_mode,
                turn_spawn_ctx,
                turn_message_send_ctx,
                routing_input: _,
                turn_binding,
            } => {
                // Step 5a-2 — long-running: spawn a subtask that really calls provider.stream_chat_with_history
                // and feeds chunk / completed / failed / cancelled events back to the reducer via deps.persistence.action_tx,
                // replacing the old `delta_tx → draft_updater → coalescer` chain.
                //
                // Design notes (consistent with plan Step 5a-2):
                //   1. `tokio::pin!` pins the stream, `tokio::select!` watches cancel + chunk at the same time
                //   2. version strictly increases from a local counter (matching the reducer's strict-monotonic rule)
                //   3. Reasoning is not mixed into the main text stream (matching production chat::run behaviour)
                //   4. The RAII `DualWriteGuardScope` covers the whole turn; subtask exit resets it automatically
                //   5. Errors on any branch use `action_tx.send().await` (no chunk loss, natural backpressure)
                //
                // Note: StartTurn is currently **not** triggered automatically by the reducer — this path only
                // applies when the caller explicitly spawns `Effect::StartTurn { ... }` (e.g. unit tests, or the
                // ratatui path after 5a-3 wiring). The chat::run main loop's legacy tool-loop path still calls `run_turn`
                // (legacy path); `dual_write_guard` already guards the reducer persistence effects.
                // Bug #3: prefer the hot-swappable provider slot (updated by
                // `/provider <name>`); fall back to the construction-time provider
                // when no slot is present (e.g. shadow construction edge cases).
                let provider = turn_binding.as_ref().map_or_else(
                    || {
                        self.provider_slot
                            .as_ref()
                            .map(ProviderSlot::current)
                            .unwrap_or_else(|| Arc::clone(&deps.provider))
                    },
                    |binding| binding.provider(),
                );
                let action_tx = deps.persistence.action_tx.clone();
                let guard_scope = deps.persistence.dual_write_guard.enter_scope();
                // Codex P1 fix: take the real model + temperature from deps and pass them to the stream API.
                // BUG-07: read the current ModelSlot value at the start of every turn, so after /model <name>
                // later turns automatically use the new model (same provider, different model).
                let model = turn_binding.as_ref().map_or_else(
                    || deps.model.current().to_string(),
                    |binding| binding.model().to_owned(),
                );
                let temperature = deps.temperature;
                // 5a-6: pass the tool registry through (None → the driver degrades to a plain text stream).
                let tools_registry = deps.tools_registry.as_ref().map(Arc::clone);
                let tool_security_policy = Arc::clone(&deps.tool_security_policy);
                // Validation enforces the document this provider actually put
                // on the wire; see `ToolExecutionContext::schema_dialect`.
                let tool_execution_context = turn_binding
                    .as_ref()
                    .map_or_else(
                        || {
                            chat_tool_execution_context(
                                tool_security_policy.as_ref(),
                                turn_spawn_ctx.as_ref(),
                                provider_turn_task_id,
                                &draft_id,
                            )
                        },
                        |binding| {
                            crate::chat::approval_context::tui(binding.envelope().clone())
                                .with_approval_ledger(binding.h2_approval_ledger())
                        },
                    )
                    .with_schema_dialect(provider.tool_schema_dialect_for(&model));
                let request_event_fabric = MemoryFabric::new(
                    Arc::clone(&deps.persistence.memory),
                    tool_execution_context.envelope.workspace_id.clone(),
                )
                .with_event_recording(deps.memory_event_recording);
                let compaction_audit = Some(crate::agent::document_ingest::DocumentIngestRuntime::from_envelope(
                    Arc::clone(&deps.persistence.memory),
                    &tool_execution_context.envelope,
                ));
                let tool_execution_service = tools_registry.as_ref().map(|registry| {
                    Arc::new(chat_tool_execution_service(
                        Arc::clone(registry),
                        Some(Arc::clone(&deps.persistence.memory)),
                        Arc::clone(&tool_security_policy),
                        Arc::clone(&deps.approval_router),
                        action_tx.clone(),
                        cancel.clone(),
                        provider_turn_task_id,
                    ))
                });
                let trace_provider_turn_task_id: Option<u64> = provider_turn_task_id.map(|id| id.get());
                let provider_turn_lifecycle_tx = deps.provider_turn_lifecycle_tx.clone();
                let provider_turn_handle_tx = deps.provider_turn_lifecycle_tx.clone();
                let observer = Arc::clone(&deps.observer);
                let hooks = Arc::clone(&deps.hooks);
                let tool_surface_reserve = deps.tool_surface_reserve.clone();
                let provider_turn_execution_lease_id: Option<u64> =
                    provider_turn_task_id.map(|_| next_provider_turn_execution_lease_id());
                // Task locals do not cross spawn; carry the chat owner's tracker.
                let cleanup_owner = self.cleanup_owner.clone();
                let supervised_draft_id = draft_id.clone();
                let supervisor_action_tx = action_tx.clone();
                let provider_task_handle = tokio::spawn(async move {
                    // Task-local wrappers otherwise carry copies of the large
                    // driver future through nested debug poll frames. Keep both
                    // ownership scopes on the heap without detaching their work.
                    let work = Box::pin(async move {
                        if let (Some(task_id), Some(lease_id), Some(tx)) = (
                            provider_turn_task_id,
                            provider_turn_execution_lease_id,
                            provider_turn_lifecycle_tx.as_ref(),
                        ) {
                            // Backpressure point: awaiting here slows turn startup
                            // when chat::run is behind on lifecycle bookkeeping,
                            // which is exactly the desired coupling — the registry
                            // must not fall arbitrarily far behind reality.
                            let _ = tx.send(ProviderTurnLifecycleEvent::Started { task_id, lease_id }).await;
                        }
                        tracing::debug!(
                            provider_turn_task_id = trace_provider_turn_task_id,
                            provider_turn_execution_lease_id,
                            draft_id = %crate::agent::diagnostics::text_class(&draft_id),
                            "provider turn worker task started"
                        );
                        // RAII scope: automatically resets dual_write_guard when the subtask exits (including on panic).
                        let _scope = guard_scope;
                        if cancel.is_cancelled() {
                            // already cancelled before start: send StreamCancelled directly, do not issue an LLM request.
                            if let Err(e) = action_tx.send(Action::StreamCancelled { draft_id }).await {
                                let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&e);
                                tracing::debug!(error_len, error_sha256, "StartTurn: action_tx closed on pre-cancel");
                            }
                            return;
                        }
                        // The reducer always supplies the canonical guard source;
                        // a direct effect caller without one owns its history.
                        let compaction_guard_history = compaction_guard_history.unwrap_or_else(|| {
                            crate::agent::turn_history::CanonicalHistory::of_caller_without_session(&history)
                        });
                        let driver = Box::pin(drive_start_turn_stream(
                            turn_binding.clone(),
                            provider_turn_task_id,
                            provider,
                            history,
                            compaction_guard_history,
                            model,
                            temperature,
                            compaction_config,
                            cancel.clone(),
                            draft_id.clone(),
                            action_tx.clone(),
                            tools_registry,
                            tool_execution_service,
                            tool_execution_context,
                            request_event_fabric,
                            compaction_audit,
                            tool_surface_reserve,
                            chat_mode,
                            observer,
                            hooks,
                        ));
                        // D8-4 (redux path real fix): mirror the scope wrapper around
                        // the legacy tool-loop path's `run_turn` call in `chat::run` — seed the
                        // turn-root spawn execution context so any `sessions_spawn`
                        // tool call executed inside this turn's tool loop reads
                        // `SPAWN_EXECUTION_CONTEXT.try_with(..)` = Ok → `parent_run_id =
                        // turn run_id` → origin = Model. The legacy path scoped this at
                        // `chat::run`, but the redux driver `continue`s before reaching
                        // it, so the scope must be applied here (the redux turn's actual
                        // tool-execution site). When `turn_spawn_ctx` is `None` (e.g.
                        // non-turn callers / tests / the `/bg` slash command which never
                        // dispatches `StartLLMTurn`), the driver runs unscoped and
                        // spawned sub-agents fall back to user origin — the correct
                        // behavior for those paths.
                        let scoped_spawn_driver = async move {
                            match turn_spawn_ctx {
                                Some(ctx) => {
                                    crate::tools::sessions_spawn::SPAWN_EXECUTION_CONTEXT
                                        .scope(ctx, driver)
                                        .await;
                                }
                                None => driver.await,
                            }
                        };
                        let scoped_driver = async move {
                            match turn_message_send_ctx {
                                Some(ctx) => {
                                    crate::tools::message_send::MESSAGE_SEND_EXECUTION_CONTEXT
                                        .scope(ctx, scoped_spawn_driver)
                                        .await;
                                }
                                None => scoped_spawn_driver.await,
                            }
                        };
                        // No wall clock: a provider turn ends when it finishes, when
                        // `cancel` fires, or when the stall detector in
                        // `crate::agent::idle` finds it has stopped making progress.
                        scoped_driver.await;
                        tracing::debug!(
                            provider_turn_task_id = trace_provider_turn_task_id,
                            provider_turn_execution_lease_id,
                            "provider turn worker task exited"
                        );
                    });
                    if let Some(owner) = cleanup_owner {
                        owner.scope(work).await;
                    } else {
                        work.await;
                    }
                });
                let lease = match (
                    provider_turn_task_id,
                    provider_turn_execution_lease_id,
                    provider_turn_handle_tx,
                ) {
                    (Some(task_id), Some(lease_id), Some(lifecycle_tx)) => {
                        let _ = lifecycle_tx
                            .send(ProviderTurnLifecycleEvent::HandleAttached {
                                task_id,
                                lease_id,
                                abort_handle: provider_task_handle.abort_handle(),
                            })
                            .await;
                        Some(crate::chat::turn_supervisor::WorkerLease {
                            task_id,
                            lease_id,
                            lifecycle_tx,
                        })
                    }
                    _ => None,
                };
                // R4: the supervisor owns the worker's exit; it is spawned after
                // `HandleAttached` so the registry sees attach before exit.
                tokio::spawn(crate::chat::turn_supervisor::supervise_provider_turn_worker(
                    provider_task_handle,
                    crate::chat::turn_supervisor::WorkerSupervision {
                        lease,
                        draft_id: supervised_draft_id,
                        action_tx: supervisor_action_tx,
                    },
                ));
            }
            Effect::SaveSession(_) | Effect::PublishSession(_) | Effect::ActionRejected { .. } => {
                // Persistence effects run in `execute` through `PersistenceDeps`.
                tracing::debug!(
                    effect_kind = effect.kind(),
                    "persistence effect reached the business executor"
                );
            }
            Effect::SendDraftFinalize { draft_id, text } => {
                // dual-write suppression RAII scope: automatically reset when the subtask exits.
                let guard_scope = deps.persistence.dual_write_guard.enter_scope();
                let channel = Arc::clone(&deps.channel);
                tokio::spawn(async move {
                    let _scope = guard_scope;
                    let recipient = "user";
                    tracing::debug!(
                        draft_id = %crate::agent::diagnostics::text_class(&draft_id),
                        text_len = str::len(&text),
                        channel = %crate::agent::diagnostics::text_class(channel.name()),
                        "SendDraftFinalize effect: calling channel.finalize_draft"
                    );
                    if let Err(e) = channel.finalize_draft(recipient, &draft_id, &text).await {
                        let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&e);
                        tracing::warn!(
                            error_len, error_sha256,
                            draft_id = %crate::agent::diagnostics::text_class(&draft_id),
                            "SendDraftFinalize effect: finalize_draft failed"
                        );
                    }
                });
            }
            Effect::CancelDraft(draft_id) => {
                // call channel.cancel_draft directly (short synchronous path, no spawn needed)
                let channel = Arc::clone(&deps.channel);
                let recipient = "user".to_string();
                if let Err(e) = channel.cancel_draft(&recipient, &draft_id).await {
                    let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&e);
                    tracing::debug!(error_len, error_sha256, draft_id = %crate::agent::diagnostics::text_class(&draft_id), "CancelDraft effect: channel returned err");
                }
            }
            Effect::CancelToken(token) => {
                // S2-B Step 2: really trigger the underlying CancellationToken — so the LLM stream / tool loop
                // immediately receives the cancel signal and returns a cancelled error. No spawn needed (cancel
                // itself does not block) and no dual_write_guard needed (cancel is idempotent, repeats are safe).
                tracing::info!("effect: CancelToken -> token.cancel()");
                token.cancel();
            }
            Effect::EmitChannelMessage(send_msg) => {
                let guard_scope = deps.persistence.dual_write_guard.enter_scope();
                let channel = Arc::clone(&deps.channel);
                tokio::spawn(async move {
                    let _scope = guard_scope;
                    if let Err(e) = channel.send(&send_msg).await {
                        let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&e);
                        tracing::warn!(error_len, error_sha256, "EmitChannelMessage effect: send failed");
                    }
                });
            }
            Effect::PersistToMemory { key, value, category } => {
                let guard_scope = deps.persistence.dual_write_guard.enter_scope();
                let memory = Arc::clone(&deps.persistence.memory);
                tokio::spawn(async move {
                    let _scope = guard_scope;
                    if let Err(e) = memory.store(&key, &value, category, None).await {
                        let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&e);
                        tracing::warn!(error_len, error_sha256, key = %crate::agent::diagnostics::text_class(&key), "PersistToMemory effect: store failed");
                    }
                });
            }
            Effect::NotifyHook { event, payload } => {
                let guard_scope = deps.persistence.dual_write_guard.enter_scope();
                let hooks = Arc::clone(&deps.hooks);
                tokio::spawn(async move {
                    let _scope = guard_scope;
                    hooks.emit(event, payload).await;
                });
            }
            Effect::DisplayMedia { kind, path } => {
                // Media display is a user-visible short synchronous path; record it with tracing (the observer has
                // no generic trace variant, and in stage 5a-1 the legacy path still does the real media display).
                tracing::debug!(kind = %crate::agent::diagnostics::text_class(&kind), path = %crate::agent::diagnostics::text_class(&path), "DisplayMedia effect");
                let _ = deps.observer.name(); // placeholder so the deps.observer field is not warned about
            }
            Effect::AutoTitleSession(title) => {
                tracing::debug!(title_len = title.chars().count(), "AutoTitleSession effect");
            }
            Effect::RequestApproval {
                task_id,
                tool_id,
                name,
                args,
            } => {
                #[cfg(not(feature = "terminal-tui"))]
                let _ = task_id;
                #[cfg(feature = "terminal-tui")]
                {
                    let interactive_tui = self.redraw_slot.lock().is_some() || deps.redraw_tx.is_some();
                    if interactive_tui {
                        if let Some(mirror) = deps.tui_mirror.as_ref() {
                            {
                                let mut state = mirror.lock();
                                state.pending_tool_approval = Some(crate::chat::sessions::PendingToolApprovalView {
                                    task_id,
                                    tool_id,
                                    name,
                                    args,
                                    selected_approval: false,
                                });
                                state.focus = crate::chat::sessions::FocusTarget::Approval;
                                state.switcher = None;
                            }
                            let tx = {
                                let slot_guard = self.redraw_slot.lock();
                                slot_guard.as_ref().or(deps.redraw_tx.as_ref()).cloned()
                            };
                            if let Some(tx) = tx {
                                let _ = tx.try_send(());
                            }
                            tracing::info!("RequestApproval effect: foreground approval TUI surfaced");
                            return;
                        }
                        tracing::warn!(
                            tool_id = %crate::agent::diagnostics::text_class(&tool_id),
                            name = %crate::agent::diagnostics::text_class(&name),
                            args_len = str::len(&args),
                            "RequestApproval effect: TUI active but no approval surface, failing closed"
                        );
                        let action_tx = deps.persistence.action_tx.clone();
                        tokio::spawn(async move {
                            if let Err(e) = action_tx
                                .send(Action::ToolApprovalUnanswered {
                                    tool_id,
                                    cause: ApprovalDenialCause::NoApprovalSurface,
                                })
                                .await
                            {
                                let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&e);
                                tracing::debug!(
                                    error_len,
                                    error_sha256,
                                    "RequestApproval fail-closed: action_tx closed"
                                );
                            }
                        });
                        return;
                    }
                }
                // Line mode (`--plain`): ask on the controlling terminal; without
                // one only OPENPRX_APPROVAL_OVERRIDE can allow (CR-2).
                let router = Arc::clone(&deps.approval_router);
                let action_tx = deps.persistence.action_tx.clone();
                tokio::spawn(async move {
                    let decision =
                        crate::chat::terminal_approval::prompt(&name, &args, || router.is_pending(&tool_id)).await;
                    // An operator answer resolves as a decision; a denial no
                    // operator gave keeps its own cause.
                    let action = match decision {
                        crate::chat::terminal_approval::TerminalApproval::Deny(cause)
                            if cause != ApprovalDenialCause::UserRejected =>
                        {
                            Action::ToolApprovalUnanswered { tool_id, cause }
                        }
                        answered => {
                            let (approved, always) = answered.flags();
                            Action::ToolApprovalReceived {
                                tool_id,
                                approved,
                                always,
                            }
                        }
                    };
                    if let Err(e) = action_tx.send(action).await {
                        let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&e);
                        tracing::debug!(
                            error_len,
                            error_sha256,
                            "RequestApproval terminal prompt: action_tx closed"
                        );
                    }
                });
            }
            Effect::ResolveApproval {
                tool_id,
                approved,
                always,
            } => {
                deps.approval_router.resolve_decision(&tool_id, approved, always);
            }
            Effect::AnnounceToolDenied { name, reason } => {
                // The TUI already shows the reducer's notice line; line mode
                // (`--plain`, `--message`) prints it on stderr.
                #[cfg(feature = "terminal-tui")]
                let interactive_tui = self.redraw_slot.lock().is_some() || deps.redraw_tx.is_some();
                #[cfg(not(feature = "terminal-tui"))]
                let interactive_tui = false;
                if !interactive_tui {
                    crate::chat::terminal_approval::announce_denied(&name, &reason);
                }
            }
            Effect::AnnounceToolRefused { name, reason } => {
                // Same surface rule as `AnnounceToolDenied`.
                #[cfg(feature = "terminal-tui")]
                let interactive_tui = self.redraw_slot.lock().is_some() || deps.redraw_tx.is_some();
                #[cfg(not(feature = "terminal-tui"))]
                let interactive_tui = false;
                if !interactive_tui {
                    crate::chat::terminal_approval::announce_refused(&name, &reason);
                }
            }
            Effect::Quit => {
                // shutdown signal: the real cancel + drop implicit protocol is finished off by chat::run
                tracing::info!("effect: Quit -> shutdown.cancel()");
                deps.shutdown.cancel();
            }
            Effect::LogTrace { .. } => {
                // already handled by the branch at the top of execute()
            }
        }
    }

    /// Dispatch a [`tracing::Level`] to the matching macro (avoiding dyn dispatch).
    pub(super) fn emit_trace(level: tracing::Level, msg: &str) {
        if level == tracing::Level::ERROR {
            tracing::error!("{}", msg);
        } else if level == tracing::Level::WARN {
            tracing::warn!("{}", msg);
        } else if level == tracing::Level::INFO {
            tracing::info!("{}", msg);
        } else if level == tracing::Level::DEBUG {
            tracing::debug!("{}", msg);
        } else {
            tracing::trace!("{}", msg);
        }
    }
}
