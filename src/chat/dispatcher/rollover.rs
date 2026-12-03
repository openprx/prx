//! Supervised approval override, context rollover and compaction feedback for the Redux driver, and the
//! tool-execution context and service builders.

use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{ApprovalRouter, ChatRefusalNotice, ChatToolExecutionPreparation, ChatTuiApprovalStrategy};
use crate::chat::action::Action;
use crate::memory::Memory;
use crate::providers::Provider;
use crate::tools::{SecurityEffectPolicy, ToolExecutionContext, ToolExecutionService, TracingToolExecutionAudit};

// ─── S5 P0-3: supervised approval override ────────────────────────────────────

/// Parse the `OPENPRX_APPROVAL_OVERRIDE` env var to decide the approval result in supervised mode.
///
/// S5 P0-3 (BREAKING): TUI card rendering + Y/N keyboard wiring (full T5-1) is left to Task #11;
/// silently auto-approving before the UI is connected is a security hole (Codex: "never silently auto-approve").
///
/// - `Some("allow" | "y" | "yes" | "1")` → `true` (explicit allow)
/// - `Some("deny" | "n" | "no" | "0")` → `false` (explicit deny)
/// - `None` or any other value → `false` (fail-safe deny, BREAKING — the old behaviour was true)
///
/// Case-insensitive; surrounding whitespace is ignored.
#[must_use]
pub(crate) fn resolve_supervised_approval_override(raw: Option<&str>) -> bool {
    let Some(value) = raw else {
        return false;
    };
    matches!(value.trim().to_ascii_lowercase().as_str(), "allow" | "y" | "yes" | "1")
}

// ─── StartTurn streaming driver (Step 5a-2) ────────────────────────────────────

/// The reducer patch of a detached rollover. The driver's guard source holds
/// the pending request, which the reducer does not add until the ordered
/// commit, so the patch guards the reducer form of the pre-rollover source
/// (the reducer's own history) and replaces it with the reducer form of the
/// compacted source: the same rule ([`CanonicalHistory::reducer_form`]) every
/// sink applies, so the pending request and this turn's tool rounds are left
/// out by provenance and every acknowledged turn is kept. Ordered commit then
/// appends the request without shifting patch indices or weakening stale-state
/// detection.
///
/// [`CanonicalHistory::reducer_form`]: crate::agent::turn_history::CanonicalHistory::reducer_form
pub(super) fn compaction_patch_for_reducer(
    source_history: &crate::agent::turn_history::CanonicalHistory,
    compacted_history: &crate::agent::turn_history::CanonicalHistory,
) -> Option<crate::agent::turn_contracts::CompactionPatch> {
    let guard = source_history.reducer_form().guard()?;
    Some(crate::agent::turn_contracts::CompactionPatch {
        replacement: compacted_history.reducer_form().messages().to_vec(),
        append_after: Vec::new(),
        guard,
    })
}

/// What a redux rollover attempt left behind for its caller.
///
/// `replacement_len` keeps the previous return value: `Some` when a compaction
/// patch was applied, `None` when the caller still owes the history its own
/// token-aware trim. `degraded` is the part that used to be invisible — the
/// rollover could not stay lossless, so whatever the caller trims next is
/// context nobody can get back. `degraded_reason` is the reason recorded on the
/// degradation row, which decides whether the caller's trim becomes a lossy
/// fold ([`crate::context::reduce::lossy_fold::folds_on`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct ContextRolloverOutcome {
    pub(super) replacement_len: Option<usize>,
    pub(super) degraded: bool,
    pub(super) degraded_reason: Option<&'static str>,
}

/// Tell the user, once per turn, that context was dropped for good.
pub(super) async fn send_context_degraded_notice(
    action_tx: &mpsc::Sender<Action>,
    reason: crate::chat::action::CompactReason,
    dropped_messages: usize,
) -> Result<(), ()> {
    if let Err(error) = action_tx
        .send(Action::HistoryCompactionDegraded {
            reason,
            dropped_messages,
        })
        .await
    {
        let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
        tracing::debug!(
            error_len,
            error_sha256,
            "StartTurn: action_tx closed on compaction-degraded notice"
        );
        return Err(());
    }
    Ok(())
}

/// The budget the caller's lossy token-aware trim leaves behind, measured on a
/// copy so the degradation record carries real before and after counts even
/// though the caller owns the actual trim.
fn lossy_trim_budget(
    history: &[crate::providers::traits::ChatMessage],
    compaction_guard_history: &crate::agent::turn_history::CanonicalHistory,
    config: &crate::config::AgentCompactionConfig,
) -> crate::agent::context_budget::ContextBudgetSnapshot {
    let mut trimmed_view = history.to_vec();
    let mut projection_guard = compaction_guard_history.messages().to_vec();
    trim_projection_after_rollover(&mut trimmed_view, &mut projection_guard, config, None);
    crate::agent::context_budget::plan_context_budget(
        &trimmed_view,
        config,
        crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
    )
}

pub(super) async fn apply_redux_context_rollover(
    provider: &dyn Provider,
    history: &mut Vec<crate::providers::traits::ChatMessage>,
    compaction_guard_history: &mut crate::agent::turn_history::CanonicalHistory,
    model: &str,
    config: &crate::config::AgentCompactionConfig,
    audit: Option<&crate::agent::document_ingest::DocumentIngestRuntime>,
    action_tx: &mpsc::Sender<Action>,
    reason: crate::chat::action::CompactReason,
    trigger: &'static str,
) -> Result<ContextRolloverOutcome, ()> {
    if matches!(config.mode, crate::config::AgentCompactionMode::Off) {
        return Ok(ContextRolloverOutcome::default());
    }

    let current_request = crate::agent::context_preflight::capture_current_turn_request_with_source(
        history,
        compaction_guard_history.messages(),
    );
    let guard_request =
        crate::agent::context_preflight::capture_current_turn_request(compaction_guard_history.messages());
    let patch = match crate::agent::compaction::build_configurable_compaction_patch_with_source_history(
        history,
        compaction_guard_history,
        provider,
        model,
        config,
        audit,
        trigger,
    )
    .await
    {
        Ok(crate::agent::compaction::CompactionBuild::Patch(patch)) => patch,
        // A `switch` rollover that cannot produce an exact handoff must not end
        // the turn. Failing the draft here left every session containing tool
        // calls answering each user message with the same non-retryable error
        // while history never shrank. Returning `Ok(None)` hands the caller its
        // ordinary token-aware trim fallback.
        // A `switch` rollover that could not resolve exact provenance produced
        // no patch at all: the caller's trim is the whole remediation, and it is
        // lossy. Summary mode returns `None` when there is simply nothing to
        // compact, which is not a degradation.
        Ok(crate::agent::compaction::CompactionBuild::NotNeeded(not_built)) => {
            let degraded = matches!(config.mode, crate::config::AgentCompactionMode::Switch);
            if degraded {
                tracing::warn!(
                    trigger,
                    "context switch could not create an exact transcript handoff; continuing on a lossy trim"
                );
                let budget = crate::agent::context_budget::plan_context_budget(
                    history,
                    config,
                    crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
                );
                let after_trim = lossy_trim_budget(history, compaction_guard_history, config);
                crate::agent::compaction::persist_context_switch_degradation(
                    audit,
                    trigger,
                    not_built.degraded_reason(),
                    budget.used_tokens,
                    after_trim.used_tokens,
                    budget.available_input_tokens,
                )
                .await;
            }
            return Ok(ContextRolloverOutcome {
                replacement_len: None,
                degraded,
                degraded_reason: degraded.then(|| not_built.degraded_reason()),
            });
        }
        // An automatic switch this turn already spent: nothing new to record;
        // the caller's trim is the remediation.
        Ok(crate::agent::compaction::CompactionBuild::Suppressed) => {
            return Ok(ContextRolloverOutcome::default());
        }
        Err(error) => {
            let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
            tracing::warn!(
                error_len,
                error_sha256,
                trigger,
                "redux driver context rollover failed; falling back to trim"
            );
            let budget = crate::agent::context_budget::plan_context_budget(
                history,
                config,
                crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
            );
            let after_trim = lossy_trim_budget(history, compaction_guard_history, config);
            crate::agent::compaction::persist_context_switch_degradation(
                audit,
                trigger,
                "handoff_failed",
                budget.used_tokens,
                after_trim.used_tokens,
                budget.available_input_tokens,
            )
            .await;
            return Ok(ContextRolloverOutcome {
                replacement_len: None,
                degraded: true,
                degraded_reason: Some("handoff_failed"),
            });
        }
    };

    let replacement_len = patch.replacement.len();
    // The patch's guard describes the source (`compaction_guard_history`), never
    // the provider view. Validate against the source before any mutation or send.
    let mut compacted_source = compaction_guard_history.clone();
    let refresh_notes = match compacted_source.apply_patch(&patch) {
        Ok(refresh_notes) => refresh_notes,
        Err(error) => {
            let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
            let source_len: usize = compaction_guard_history.len();
            tracing::warn!(
                error_len,
                error_sha256,
                trigger,
                guard_history_len = patch.guard.history_len,
                source_len,
                provider_view_len = history.len(),
                "context switch patch does not describe its source; nothing was changed"
            );
            let budget = crate::agent::context_budget::plan_context_budget(
                history,
                config,
                crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
            );
            let after_trim = lossy_trim_budget(history, compaction_guard_history, config);
            crate::agent::compaction::persist_context_switch_degradation(
                audit,
                trigger,
                "handoff_failed",
                budget.used_tokens,
                after_trim.used_tokens,
                budget.available_input_tokens,
            )
            .await;
            return Ok(ContextRolloverOutcome {
                replacement_len: None,
                degraded: true,
                degraded_reason: Some("handoff_failed"),
            });
        }
    };
    let reducer_source_history = std::mem::replace(compaction_guard_history, compacted_source);
    compaction_guard_history.restore_request_at_tail(guard_request.clone(), trigger);
    // The one conversion: the compacted canonical source projected with the
    // enriched request in place of the plain one (exactly once) and the
    // summary's refresh aside after its replacement.
    let mut projection = crate::agent::turn_history::ProjectionInputs::default().with_enriched_request(
        guard_request.map(crate::agent::context_preflight::CapturedTurnRequest::into_message),
        current_request.map(crate::agent::context_preflight::CapturedTurnRequest::into_message),
    );
    projection.set_refresh_notes(refresh_notes);
    *history = crate::agent::turn_history::project(compaction_guard_history, &projection).into_messages();
    let budget = crate::agent::context_budget::plan_context_budget(
        history,
        config,
        crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
    );
    let mut degraded_dropped = 0usize;
    if budget.over_hard_limit {
        if matches!(config.mode, crate::config::AgentCompactionMode::Switch) {
            tracing::warn!(
                trigger,
                used_tokens = budget.used_tokens,
                hard_limit = budget.available_input_tokens,
                "context switch remained above the hard limit; degraded to a lossy trim"
            );
        }
        // A projection of this request only: the guard view keeps the
        // untrimmed compacted source, which is what the session adopts below.
        let before_trim = history.len();
        let mut projection_guard = compaction_guard_history.messages().to_vec();
        let trimmed: bool = trim_redux_driver_context_budget_after_rollover(
            history,
            &mut projection_guard,
            config,
            Some(replacement_len),
        );
        degraded_dropped = before_trim.saturating_sub(history.len());
        tracing::warn!(
            used_tokens = budget.used_tokens,
            hard_limit = budget.available_input_tokens,
            trimmed,
            "redux driver context rollover applied preserving trim"
        );
        if degraded_dropped > 0 {
            let after = crate::agent::context_budget::plan_context_budget(
                history,
                config,
                crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
            );
            crate::agent::compaction::persist_context_switch_degradation(
                audit,
                trigger,
                "over_hard_limit_after_handoff",
                budget.used_tokens,
                after.used_tokens,
                budget.available_input_tokens,
            )
            .await;
        }
    }
    let Some(reducer_patch) = compaction_patch_for_reducer(&reducer_source_history, compaction_guard_history) else {
        return Err(());
    };
    if let Err(error) = action_tx
        .send(Action::HistoryCompactionPatchApplied {
            reason,
            patch: reducer_patch,
            compaction_config: config.clone(),
        })
        .await
    {
        let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
        tracing::debug!(
            error_len,
            error_sha256,
            "StartTurn: action_tx closed on summary-compaction-patch"
        );
        return Err(());
    }
    // The patch itself is lossless; only the extra trim above is not, so the
    // notice is sent here with the exact count that trim removed rather than
    // left to the caller, which cannot tell the two apart.
    if degraded_dropped > 0 {
        send_context_degraded_notice(action_tx, reason, degraded_dropped).await?;
    }
    Ok(ContextRolloverOutcome {
        replacement_len: Some(replacement_len),
        degraded: false,
        degraded_reason: None,
    })
}

pub(super) fn chat_history_turn_count(history: &[crate::providers::traits::ChatMessage]) -> usize {
    history
        .len()
        .saturating_sub(usize::from(history.first().is_some_and(|msg| msg.role == "system")))
}

pub(super) async fn send_redux_compaction_feedback(
    action_tx: &mpsc::Sender<Action>,
    turns_before: usize,
    tokens_before: usize,
    history: &[crate::providers::traits::ChatMessage],
    config: &crate::config::AgentCompactionConfig,
    context: &'static str,
    last_feedback: &mut Option<String>,
) -> Result<bool, ()> {
    let turns_after = chat_history_turn_count(history);
    let tokens_after = crate::chat::estimate_chat_history_tokens(history);
    let text = crate::chat::format_compact_feedback(
        turns_before,
        turns_after,
        tokens_before,
        tokens_after,
        config.max_context_tokens,
    );
    if last_feedback.as_deref() == Some(text.as_str()) {
        return Ok(false);
    }
    if let Err(error) = action_tx.send(Action::SystemMessageAdded { text: text.clone() }).await {
        let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
        tracing::debug!(
            error_len,
            error_sha256,
            context,
            "StartTurn: action_tx closed on compaction feedback"
        );
        return Err(());
    }
    *last_feedback = Some(text);
    Ok(true)
}

fn format_injection_overbudget_diagnostic(injected_tokens: usize) -> String {
    format!(
        "Note: your @path/memory context (~{injected_tokens} tokens) exceeded the model's context budget and was trimmed for this turn; the reply may miss some injected context."
    )
}

pub(super) fn redux_injection_overbudget_diagnostic_text(
    enriched_history: &[crate::providers::traits::ChatMessage],
    original_history: &[crate::providers::traits::ChatMessage],
    config: &crate::config::AgentCompactionConfig,
) -> Option<String> {
    let enriched_budget = crate::agent::context_budget::plan_context_budget(
        enriched_history,
        config,
        crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
    );
    if !enriched_budget.over_hard_limit {
        return None;
    }
    let original_budget = crate::agent::context_budget::plan_context_budget(
        original_history,
        config,
        crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
    );
    if original_budget.over_hard_limit {
        return None;
    }
    let injected_tokens = enriched_budget.used_tokens.saturating_sub(original_budget.used_tokens);
    if injected_tokens == 0 {
        return None;
    }
    Some(format_injection_overbudget_diagnostic(injected_tokens))
}

pub(super) async fn send_redux_injection_overbudget_diagnostic(
    action_tx: &mpsc::Sender<Action>,
    text: Option<String>,
    context: &'static str,
    last_feedback: &mut Option<String>,
) -> Result<bool, ()> {
    let Some(text) = text else {
        return Ok(false);
    };
    if last_feedback.as_deref() == Some(text.as_str()) {
        return Ok(false);
    }
    if let Err(error) = action_tx.send(Action::SystemMessageAdded { text: text.clone() }).await {
        let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
        tracing::debug!(
            error_len,
            error_sha256,
            context,
            "StartTurn: action_tx closed on injection-overbudget diagnostic"
        );
        return Err(());
    }
    *last_feedback = Some(text);
    Ok(true)
}

/// Hand the turn its source-bound ingest scope, so the in-turn `switch`
/// preflight can persist a context-switch handoff instead of degrading.
pub(super) fn with_compaction_scope(
    memory: crate::agent::turn_request::ToolLoopMemory,
    compaction_audit: Option<crate::agent::document_ingest::DocumentIngestRuntime>,
) -> crate::agent::turn_request::ToolLoopMemory {
    match compaction_audit {
        Some(ingest) => memory.with_ingest(ingest),
        None => memory,
    }
}

pub(super) async fn send_redux_context_window_update(
    action_tx: &mpsc::Sender<Action>,
    history: &[crate::providers::traits::ChatMessage],
    config: &crate::config::AgentCompactionConfig,
    tool_surface_reserve: &crate::agent::context_budget::ToolSurfaceReserve,
    context: &'static str,
) -> Result<(), ()> {
    let budget = crate::agent::context_budget::plan_context_budget(
        history,
        config,
        crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
    );
    if let Err(error) = action_tx
        .send(Action::ContextWindowUpdated {
            used_context_tokens: Some(tool_surface_reserve.request_used_tokens(budget.used_tokens)),
            max_context_tokens: Some(budget.max_context_tokens),
        })
        .await
    {
        let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
        tracing::debug!(
            error_len,
            error_sha256,
            context,
            "StartTurn: action_tx closed on context-window update"
        );
        return Err(());
    }
    Ok(())
}

/// The terminal chat's lossy trim of one request's projection after a
/// rollover, or in place of one: the shared projection trim that keeps the
/// current turn's newest tool round ([`crate::context::reduce::keep_progress`]),
/// then the tool-call protocol repair. The view adopted is logged as counts.
/// Returns whether a message was removed or a tool result shortened.
pub(super) fn trim_redux_driver_context_budget_after_rollover(
    history: &mut Vec<crate::providers::traits::ChatMessage>,
    compaction_guard_history: &mut Vec<crate::providers::traits::ChatMessage>,
    config: &crate::config::AgentCompactionConfig,
    replacement_len: Option<usize>,
) -> bool {
    let trim = trim_projection_after_rollover(history, compaction_guard_history, config, replacement_len);
    let after = crate::agent::context_budget::plan_context_budget(
        history,
        config,
        crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
    );
    crate::context::reduce::keep_progress::log_adopted_view(
        REDUX_PREFLIGHT_TRIGGER,
        history,
        Some(after.used_tokens),
        Some(after.available_input_tokens),
        trim,
    );
    trim.applied
}

/// The trigger the terminal chat's preflight trim records on a restored
/// request and a protocol repair.
const REDUX_PREFLIGHT_TRIGGER: &str = "redux_preflight";

/// [`trim_redux_driver_context_budget_after_rollover`] without the log, for a
/// measurement on a copy as well.
fn trim_projection_after_rollover(
    history: &mut Vec<crate::providers::traits::ChatMessage>,
    compaction_guard_history: &mut Vec<crate::providers::traits::ChatMessage>,
    config: &crate::config::AgentCompactionConfig,
    replacement_len: Option<usize>,
) -> crate::context::reduce::keep_progress::ProgressTrim {
    let current_request =
        crate::agent::context_preflight::capture_current_turn_request_with_source(history, compaction_guard_history);
    let histories_matched_before_trim = history.len() == compaction_guard_history.len()
        && history
            .iter()
            .zip(compaction_guard_history.iter())
            .all(|(left, right)| left.role == right.role && left.content == right.content);
    let restore_position = if replacement_len.is_some() {
        crate::agent::context_preflight::RestoredRequestPosition::Tail
    } else {
        crate::agent::context_preflight::RestoredRequestPosition::AboveEverythingLeftStanding
    };
    let trim = crate::context::reduce::keep_progress::trim_projection_keeping_progress(
        history,
        config,
        replacement_len,
        current_request,
        REDUX_PREFLIGHT_TRIGGER,
        restore_position,
    );
    crate::context::reduce::normalize::repair_messages(history, REDUX_PREFLIGHT_TRIGGER);
    if histories_matched_before_trim {
        *compaction_guard_history = history.clone();
    }
    trim
}

pub(crate) fn chat_tool_execution_context(
    policy: &crate::security::SecurityPolicy,
    turn_spawn_ctx: Option<&crate::tools::sessions_spawn::SpawnExecutionContext>,
    task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
    draft_id: &str,
) -> ToolExecutionContext {
    let workspace_id = policy.workspace_dir.to_string_lossy().to_string();
    let session_key = turn_spawn_ctx.map_or_else(
        || format!("chat:redux:{draft_id}"),
        |context| context.session_scope_key.clone(),
    );
    // Message events are written under the recipient-aware canonical chat key.
    // Build the Redux tool/compaction envelope from the same constructor so
    // exact transcript provenance can see those events after a session resume;
    // `chat_canonical` also carries `chat:{id}` for pre-migration read-merge.
    let chat_session_id = crate::chat::chat_session_id_from_key(&session_key);
    let mut envelope = crate::runtime::envelope::RuntimeEnvelope::chat_canonical(
        workspace_id,
        chat_session_id,
        crate::memory::MemoryVisibility::Workspace,
    )
    .with_sender("user")
    .with_channel("terminal");
    if let Some(context) = turn_spawn_ctx {
        envelope = envelope.with_run_id(context.run_id.clone());
        if let Some(owner_id) = &context.owner_id {
            envelope = envelope.with_owner_id(owner_id.clone());
        }
        if let Some(topic_id) = &context.topic_id {
            envelope = envelope.with_topic_id(topic_id.clone());
        }
        if let Some(event_id) = &context.source_message_event_id {
            envelope = envelope.with_source_message_event_id(event_id.clone());
        }
    }
    if let Some(task_id) = task_id {
        envelope = envelope.with_task_id(task_id.get().to_string());
    }
    ToolExecutionContext::new(envelope, "private")
        .with_chat_id("terminal:user")
        .with_dispatch_origin(crate::tools::DispatchOrigin::Operator)
}

pub(super) fn chat_tool_execution_service(
    registry: Arc<Vec<Box<dyn crate::tools::Tool>>>,
    idempotency_memory: Option<Arc<dyn Memory>>,
    policy: Arc<crate::security::SecurityPolicy>,
    approval_router: Arc<ApprovalRouter>,
    action_tx: mpsc::Sender<Action>,
    cancellation: CancellationToken,
    task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
) -> ToolExecutionService {
    let workspace_dir = policy.workspace_dir.clone();
    let service = ToolExecutionService::from_shared_boxed_registry(
        registry,
        Arc::new(SecurityEffectPolicy::new(Arc::clone(&policy))),
        Arc::new(ChatTuiApprovalStrategy {
            task_id,
            router: approval_router,
            action_tx: action_tx.clone(),
            cancellation,
            policy,
        }),
        Arc::new(ChatToolExecutionPreparation {
            task_id,
            action_tx: action_tx.clone(),
        }),
        Arc::new(TracingToolExecutionAudit),
    )
    .with_refusal_notice(Arc::new(ChatRefusalNotice { task_id, action_tx }));
    // The chat memory backend is whatever the operator configured; the ledger is
    // resolved from it so a non-ledger backend still gets a durable ledger
    // instead of refusing every side-effecting tool.
    match idempotency_memory.and_then(|memory| crate::memory::tool_execution_ledger(&memory, &workspace_dir)) {
        Some(memory) => service.with_idempotency_memory(memory),
        None => service,
    }
}
