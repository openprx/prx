use crate::agent::execution_policy::{is_write_tool, preview_tool_arguments};
use crate::agent::tool_call_parser::{ParsedToolCall, unparseable_native_arguments};
use crate::agent::tool_evidence::ToolCallOutcome;
use crate::agent::tool_result_recording::{ObservedToolResult, ToolResultRecorder};
use crate::agent::turn_contracts::{
    ChatMode, ToolLoopCancelled, ToolLoopEvent, ToolLoopRuntimeAdapter, emit_tool_loop_event,
};
use crate::observability::{Observer, ObserverEvent};
use crate::providers::ToolCall;
use crate::tools::ToolExecutionStatus;
use anyhow::Result;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber as _;
use uuid::Uuid;

/// Conservative scheduler policy:
/// - only known read-only tools can run concurrently;
/// - all stateful tools of one model reply execute strictly serially;
/// - read-only batches use a bounded concurrency window.
///
/// The ordering is per reply only. No lock is shared across sessions or the
/// process: a call starts as soon as the scheduler reaches it, and a tool of
/// another session never makes it wait.
///
/// Tool execution is never time-bounded. A long-running tool is normal agent
/// business, so both the parallel read-only lane and the serial lane run tools
/// without any deadline. Runaway work is surfaced and stopped through the
/// runtime registry (`prx tasks list|kill`) and the cancellation token, never
/// by silently killing a call that is still making progress.
#[derive(Debug, Clone)]
pub(super) struct ReadOnlyToolScheduleConfig {
    pub(super) concurrency_window: usize,
    pub(super) priority_enabled: bool,
    pub(super) low_priority_tool_names: std::collections::HashSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolSchedulingClass {
    ReadOnly,
    Stateful,
}

fn classify_tool_call(name: &str) -> ToolSchedulingClass {
    if is_read_only_tool_name(name) {
        ToolSchedulingClass::ReadOnly
    } else {
        ToolSchedulingClass::Stateful
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolPriority {
    High,
    Low,
}

fn classify_tool_priority(name: &str, schedule: &ReadOnlyToolScheduleConfig) -> ToolPriority {
    if schedule.priority_enabled && schedule.low_priority_tool_names.contains(name) {
        ToolPriority::Low
    } else {
        ToolPriority::High
    }
}

/// Read-only classification for the parallel scheduler.
///
/// Permission-model Phase 1: this delegates to the single source of truth
/// [`crate::security::policy::is_read_only_tool`] so the scheduler's read-only
/// fast path and [`SecurityPolicy::decide`] can never disagree about which
/// tools have no side effects.
fn is_read_only_tool_name(name: &str) -> bool {
    crate::security::policy::is_read_only_tool(name)
}

/// Execute one tool call.
///
/// There is deliberately no deadline parameter. A tool runs until it returns,
/// is cancelled, or the turn's stall detector (`crate::agent::idle`) ends the
/// whole turn; reintroducing a per-call clock here would put back exactly the
/// ceiling the unbounded-runtime work removed.
async fn execute_one_with_service(
    index: usize,
    call: &ParsedToolCall,
    native_tool_calls: &[ToolCall],
    call_ids: &[String],
    adapter: &ToolLoopRuntimeAdapter,
    cancellation: Option<&CancellationToken>,
    chat_mode: ChatMode,
    recorder: &ToolResultRecorder,
    observer: &dyn Observer,
) -> Result<ObservedToolResult> {
    let result = match execute_one_unrecorded(
        index,
        call,
        native_tool_calls,
        call_ids,
        adapter,
        cancellation,
        chat_mode,
        observer,
    )
    .await
    {
        Ok(result) => result,
        Err(error) => {
            if let Some(pending) = error.downcast_ref::<super::turn_contracts::ToolLoopAwaitingApproval>() {
                recorder.record(index, &pending.reply);
            }
            return Err(error);
        }
    };
    // Recorded before returning, so a caller dropped between here and the end
    // of the batch still leaves evidence that this call ran. A recorder that
    // holds results for tool-result hooks keeps a placeholder here instead.
    recorder.record_observed(index, &result.content);
    if result.status == ToolExecutionStatus::Cancelled {
        return Err(ToolLoopCancelled.into());
    }
    Ok(result)
}

async fn execute_one_unrecorded(
    index: usize,
    call: &ParsedToolCall,
    native_tool_calls: &[ToolCall],
    call_ids: &[String],
    adapter: &ToolLoopRuntimeAdapter,
    cancellation: Option<&CancellationToken>,
    chat_mode: ChatMode,
    observer: &dyn Observer,
) -> Result<ObservedToolResult> {
    if cancellation.is_some_and(CancellationToken::is_cancelled) {
        return Err(ToolLoopCancelled.into());
    }
    let tool_call_id = call_ids
        .get(index)
        .filter(|id| !id.is_empty())
        .cloned()
        .or_else(|| {
            native_tool_calls
                .get(index)
                .map(|native| native.id.clone())
                .filter(|id| !id.is_empty())
        })
        .unwrap_or_else(|| Uuid::now_v7().to_string());

    if let Some(result) = native_tool_calls.get(index).and_then(unparseable_native_arguments) {
        tracing::warn!(tool = %crate::agent::diagnostics::text_class(&call.name), "native tool call refused: arguments are not a complete JSON object");
        emit_tool_outcome(
            adapter,
            observer,
            call,
            ToolLoopEvent::ToolFinished {
                tool_call_id,
                name: call.name.clone(),
                success: false,
                duration_ms: 0,
                result: result.clone(),
                outcome: ToolCallOutcome::Refused,
                refusal_cause: Some(crate::tools::execution::ToolCallRefusalReason::InvalidArguments),
            },
        )
        .await?;
        return Ok(ObservedToolResult::not_executed(
            result,
            ToolExecutionStatus::InvalidArguments,
        ));
    }

    let command = crate::tools::ToolExecutionCommand::new(&call.name, call.arguments.clone())
        .with_operation_id(tool_call_id.clone())
        .with_idempotency_key(tool_call_id.clone());
    let Some(service) = adapter.tool_execution_service.as_ref() else {
        let result = "Error: ToolExecutionService is unavailable; tool rejected for safety".to_string();
        emit_tool_outcome(
            adapter,
            observer,
            call,
            ToolLoopEvent::ToolFinished {
                tool_call_id,
                name: call.name.clone(),
                success: false,
                duration_ms: 0,
                result: result.clone(),
                outcome: ToolCallOutcome::Refused,
                refusal_cause: Some(crate::tools::execution::ToolCallRefusalReason::ServiceUnavailable),
            },
        )
        .await?;
        return Ok(ObservedToolResult::not_executed(
            result,
            ToolExecutionStatus::Indeterminate,
        ));
    };

    if adapter
        .allowed_tool_names
        .as_ref()
        .is_some_and(|allowed| !allowed.contains(&call.name))
        && service.supports_public_name(&call.name)
    {
        if let Some(trace) = adapter.tool_execution_context.execution_trace.as_ref() {
            trace
                .begin(&tool_call_id, None, false)
                .finish(crate::tools::ToolExecutionStatus::Denied);
        }
        let result = service
            .unexposed_policy_denial(&call.name, &adapter.tool_execution_context)
            .map_or_else(
                || {
                    format!(
                        "Error: tool '{}' was not exposed for this turn and was not executed",
                        call.name
                    )
                },
                |denial| format!("Error: {denial}"),
            );
        emit_tool_outcome(
            adapter,
            observer,
            call,
            ToolLoopEvent::ToolFinished {
                tool_call_id,
                name: call.name.clone(),
                success: false,
                duration_ms: 0,
                result: result.clone(),
                outcome: ToolCallOutcome::Refused,
                refusal_cause: Some(crate::tools::execution::ToolCallRefusalReason::ToolNotExposed),
            },
        )
        .await?;
        return Ok(ObservedToolResult::not_executed(result, ToolExecutionStatus::Denied));
    }

    if chat_mode.intercepts_writes() && is_write_tool(&call.name) {
        let preview = preview_tool_arguments(&call.arguments);
        emit_tool_outcome(
            adapter,
            observer,
            call,
            ToolLoopEvent::ToolStarted {
                tool_call_id: tool_call_id.clone(),
                name: call.name.clone(),
                args: call.arguments.to_string(),
            },
        )
        .await?;
        let result = format!("[plan mode] would call {} with {preview}", call.name);
        emit_tool_outcome(
            adapter,
            observer,
            call,
            ToolLoopEvent::ToolFinished {
                tool_call_id,
                name: call.name.clone(),
                success: true,
                duration_ms: 0,
                result: result.clone(),
                outcome: ToolCallOutcome::PlanOnly,
                refusal_cause: Some(crate::tools::execution::ToolCallRefusalReason::PlanOnly),
            },
        )
        .await?;
        return Ok(ObservedToolResult::not_executed(result, ToolExecutionStatus::Succeeded));
    }

    if adapter.tool_execution_context.live_turn.is_none()
        && let Some(live) = adapter.live_frames.as_ref()
    {
        live.emit(&ToolLoopEvent::ToolStarted {
            tool_call_id: tool_call_id.clone(),
            name: call.name.clone(),
            args: call.arguments.to_string(),
        });
    }

    let execution_context = adapter.tool_execution_context.clone();
    let cancellation = cancellation.cloned();
    // Every memory or document write of this call is attributed to the
    // turn's run narrowed to this call's operation id; a delegation task is
    // spawned inside the scope so it captures that narrowed provenance.
    let service = Arc::clone(service);
    let execute: ScopedToolExecution = if matches!(call.name.as_str(), "delegate" | "sessions_spawn") {
        Box::pin(async move {
            spawn_delegation_tool(service, command, execution_context, cancellation)
                .join()
                .await
        })
    } else {
        Box::pin(async move { Ok(service.execute(command, execution_context, cancellation).await) })
    };
    let outcome = crate::memory::write_provenance::scope_operation(&tool_call_id, execute).await?;
    let awaiting_approval = outcome.status == crate::tools::ToolExecutionStatus::AwaitingApproval;
    let success = outcome.succeeded();
    // Legacy failures can be backend refusals. Only process facts establish
    // that an unsuccessful shell command actually started.
    let executed = outcome.result.is_some() && outcome.process.as_ref().map_or(success, |process| process.started);
    let status = outcome.status;
    let approval_denial_cause = outcome.approval_denial_cause;
    let refusal_cause = outcome.refusal_cause.or(match status {
        ToolExecutionStatus::Failed => Some(crate::tools::execution::ToolCallRefusalReason::Failed),
        ToolExecutionStatus::Indeterminate => Some(crate::tools::execution::ToolCallRefusalReason::Indeterminate),
        ToolExecutionStatus::PreparationDenied => {
            Some(crate::tools::execution::ToolCallRefusalReason::PreparationDenied)
        }
        ToolExecutionStatus::IdempotencyConflict => {
            Some(crate::tools::execution::ToolCallRefusalReason::IdempotencyConflict)
        }
        _ => None,
    });
    let skill_load = crate::context::transcript::skill_load_of(
        outcome
            .descriptor
            .as_ref()
            .map(|descriptor| descriptor.backend_name.as_str()),
        &call.arguments,
        status,
        outcome.result.as_ref().map(|result| result.output.as_str()),
    );
    let result = outcome.model_content;
    emit_tool_outcome(
        adapter,
        observer,
        call,
        ToolLoopEvent::ToolFinished {
            tool_call_id: tool_call_id.clone(),
            name: call.name.clone(),
            success,
            duration_ms: outcome.duration_ms,
            result: result.clone(),
            outcome: ToolCallOutcome::from_status(status, approval_denial_cause),
            refusal_cause,
        },
    )
    .await?;
    if awaiting_approval {
        return Err(super::turn_contracts::ToolLoopAwaitingApproval { reply: result }.into());
    }
    Ok(ObservedToolResult {
        content: result,
        status,
        executed,
        skill_load,
        operation_id: tool_call_id,
    })
}

/// The rf wire's durability boundary also covers scheduler-only refusals.
/// The ordinary event and its model/UI text are forwarded unchanged.
async fn emit_tool_outcome(
    adapter: &ToolLoopRuntimeAdapter,
    observer: &dyn Observer,
    call: &ParsedToolCall,
    mut event: ToolLoopEvent,
) -> Result<()> {
    // One generic observer event per finished call (names and durations only),
    // so the log, OTel and Prometheus sinks count real calls. The event is
    // recorded once here because every finish of a call passes this function
    // exactly once; a call dropped before it finishes emits nothing.
    if let ToolLoopEvent::ToolFinished {
        name,
        success,
        duration_ms,
        ..
    } = &event
    {
        observer.record_event(&ObserverEvent::ToolCall {
            tool: name.clone(),
            duration: std::time::Duration::from_millis(*duration_ms),
            success: *success,
        });
    }
    // A worker returns only sealed observations. Commit the same refusal before
    // its observation can reach the parent.
    let context = &adapter.tool_execution_context;
    let worker = context.envelope.source == crate::runtime::envelope::RuntimeSource::SessionWorker;
    if (context.live_turn.is_some() || worker)
        && let ToolLoopEvent::ToolFinished {
            tool_call_id,
            name,
            outcome,
            refusal_cause,
            ..
        } = &mut event
    {
        use crate::security::approval_ledger::run_call::RfDenialCause;
        let cause = match outcome {
            ToolCallOutcome::Denied { cause: Some(cause) } => Some(RfDenialCause::Approval(*cause)),
            ToolCallOutcome::Denied { cause: None } | ToolCallOutcome::Refused => Some(RfDenialCause::Refusal(
                refusal_cause.unwrap_or(crate::tools::execution::ToolCallRefusalReason::PolicyDenied),
            )),
            ToolCallOutcome::Error | ToolCallOutcome::Unknown => Some(RfDenialCause::Refusal(
                refusal_cause.unwrap_or(crate::tools::execution::ToolCallRefusalReason::Failed),
            )),
            ToolCallOutcome::PlanOnly => Some(RfDenialCause::Refusal(
                crate::tools::execution::ToolCallRefusalReason::PlanOnly,
            )),
            _ => None,
        };
        if let Some(cause) = cause {
            if let RfDenialCause::Refusal(reason) = cause {
                *refusal_cause = Some(reason);
            }
            let command = crate::tools::ToolExecutionCommand::new(name.as_str(), call.arguments.clone())
                .with_operation_id(tool_call_id.clone());
            crate::tools::execution::record_rf_call_refusal(
                adapter.tool_execution_service.as_deref(),
                &command,
                &adapter.tool_execution_context,
                cause,
            )
            .await?;
        }
    }
    emit_tool_loop_event(adapter, event).await
}

type ToolExecutionFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = crate::tools::ToolExecutionOutcome> + Send>>;

/// One call's execution, boxed so only a pointer moves through the write
/// provenance scope's frames.
type ScopedToolExecution =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<crate::tools::ToolExecutionOutcome>> + Send>>;

/// Delegation backends contain another complete agent loop. Start their fixed
/// execution pipeline in a separate task so the backend gets a fresh worker
/// stack instead of extending the caller's already-deep turn stack. The
/// service-owned pipeline still installs the child grant and call receipt; the
/// explicit scopes below carry the parent turn's cleanup, lineage and liveness.
fn spawn_delegation_tool(
    service: Arc<crate::tools::ToolExecutionService>,
    command: crate::tools::ToolExecutionCommand,
    context: crate::tools::ToolExecutionContext,
    cancellation: Option<CancellationToken>,
) -> DelegationExecutionTask {
    let experiment_stage = crate::runtime::experiment_stage::current();
    let cleanup = crate::runtime::turn_cleanup::current_tracker();
    let parent_work = crate::runtime::registry::current_work_id();
    let progress = crate::agent::idle::current_beat();
    let approval = crate::agent::channel_approval::current_installed();
    let memory = crate::memory::active_view::current();
    let provenance = crate::memory::write_provenance::installed();
    let hook_identity = crate::hooks::current_identity();
    let spawn_context = crate::tools::sessions_spawn::SPAWN_EXECUTION_CONTEXT
        .try_with(Clone::clone)
        .ok();
    let work: std::pin::Pin<Box<dyn std::future::Future<Output = crate::tools::ToolExecutionOutcome> + Send>> =
        Box::pin(async move {
            let execute: ToolExecutionFuture =
                Box::pin(async move { service.execute(command, context, cancellation).await });
            let execute: ToolExecutionFuture = Box::pin(async move {
                if let Some(approval) = approval {
                    crate::agent::channel_approval::scope_installed(approval, execute).await
                } else {
                    execute.await
                }
            });
            let execute: ToolExecutionFuture = Box::pin(async move {
                if let Some(memory) = memory {
                    crate::memory::active_view::scope(memory, execute).await
                } else {
                    execute.await
                }
            });
            let execute: ToolExecutionFuture =
                Box::pin(crate::memory::write_provenance::scope_turn(provenance, execute));
            // Each scope below is boxed like the four above: an unboxed
            // `async move` that captures `execute` and then awaits a scope
            // holding it stores it twice, so every layer doubled the task's
            // future and its poll frames (about 330 KiB of a debug stack).
            let execute: ToolExecutionFuture = Box::pin(async move {
                match spawn_context {
                    Some(spawn_context) => {
                        crate::tools::sessions_spawn::SPAWN_EXECUTION_CONTEXT
                            .scope(spawn_context, execute)
                            .await
                    }
                    None => execute.await,
                }
            });
            // The child's lifecycle events are the parent turn's events: the
            // spawned task carries the parent's hook identity.
            let execute: ToolExecutionFuture = Box::pin(async move {
                match hook_identity {
                    Some(identity) => crate::hooks::identity_scope(identity, execute).await,
                    None => execute.await,
                }
            });
            let execute: ToolExecutionFuture = Box::pin(async move {
                match cleanup {
                    Some(cleanup) => cleanup.scope(execute).await,
                    None => execute.await,
                }
            });
            let execute: ToolExecutionFuture = Box::pin(async move {
                match parent_work {
                    Some(parent_work) => crate::runtime::registry::scope_current(parent_work, execute).await,
                    None => execute.await,
                }
            });
            crate::runtime::experiment_stage::retain(
                experiment_stage,
                crate::agent::idle::scope_beat(progress, execute),
            )
            .await
        });
    DelegationExecutionTask::spawn(work)
}

/// Aborts delegated execution if its parent turn is dropped or cancelled.
struct DelegationExecutionTask(Option<tokio::task::JoinHandle<crate::tools::ToolExecutionOutcome>>);

impl DelegationExecutionTask {
    fn spawn(
        work: std::pin::Pin<Box<dyn std::future::Future<Output = crate::tools::ToolExecutionOutcome> + Send>>,
    ) -> Self {
        #[cfg(test)]
        let work = crate::runtime::logical_clock::inherit(work);
        Self(Some(tokio::spawn(work.with_current_subscriber())))
    }

    async fn join(mut self) -> Result<crate::tools::ToolExecutionOutcome> {
        let Some(task) = self.0.take() else {
            anyhow::bail!("delegation execution task is missing");
        };
        task.await.map_err(anyhow::Error::new)
    }
}

impl Drop for DelegationExecutionTask {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
pub(super) async fn execute_tools_with_service(
    tool_calls: &[ParsedToolCall],
    native_tool_calls: &[ToolCall],
    adapter: &ToolLoopRuntimeAdapter,
    schedule: ReadOnlyToolScheduleConfig,
    cancellation: Option<&CancellationToken>,
    chat_mode: ChatMode,
    observer: &dyn Observer,
    recorder: &ToolResultRecorder,
) -> Result<Vec<ObservedToolResult>> {
    let call_ids = crate::context::transcript::resolve_call_ids(tool_calls.len(), native_tool_calls);
    execute_tools_with_order(
        tool_calls,
        native_tool_calls,
        &call_ids,
        adapter,
        schedule,
        cancellation,
        chat_mode,
        observer,
        recorder,
    )
    .await
    .map(|(results, _)| results)
}

/// [`execute_tools_with_service`] that also returns, for each call index, the
/// position in which the scheduler ran it (its priority order; the call index
/// itself when priority scheduling is off). A stateful call runs after every
/// call that precedes it in this order and before every call that follows it.
pub(super) async fn execute_tools_with_order(
    tool_calls: &[ParsedToolCall],
    native_tool_calls: &[ToolCall],
    call_ids: &[String],
    adapter: &ToolLoopRuntimeAdapter,
    schedule: ReadOnlyToolScheduleConfig,
    cancellation: Option<&CancellationToken>,
    chat_mode: ChatMode,
    observer: &dyn Observer,
    recorder: &ToolResultRecorder,
) -> Result<(Vec<ObservedToolResult>, Vec<usize>)> {
    use futures::stream::{self, StreamExt};

    let mut ordered_indices = (0..tool_calls.len()).collect::<Vec<_>>();
    if schedule.priority_enabled {
        ordered_indices.sort_by_key(|index| {
            match tool_calls
                .get(*index)
                .map(|call| classify_tool_priority(&call.name, &schedule))
            {
                Some(ToolPriority::High) => 0_u8,
                Some(ToolPriority::Low) | None => 1_u8,
            }
        });
    }
    let mut results =
        vec![ObservedToolResult::not_executed(String::new(), ToolExecutionStatus::Indeterminate); tool_calls.len()];
    let mut cursor = 0;
    while let Some(&index) = ordered_indices.get(cursor) {
        if cancellation.is_some_and(CancellationToken::is_cancelled) {
            return Err(ToolLoopCancelled.into());
        }
        let call = tool_calls.get(index).ok_or_else(|| tool_index_out_of_range(index))?;
        // Read-only calls always take the parallel lane; there is no switch that
        // can force them back to serial. Neither lane can carry a deadline —
        // `execute_one_with_service` takes none — so a tool behaves identically
        // whichever lane it runs in.
        if classify_tool_call(&call.name) == ToolSchedulingClass::ReadOnly {
            let start = cursor;
            let mut end = cursor + 1;
            while ordered_indices
                .get(end)
                .and_then(|next| tool_calls.get(*next))
                .is_some_and(|next| classify_tool_call(&next.name) == ToolSchedulingClass::ReadOnly)
            {
                end += 1;
            }
            let batch_indices = ordered_indices
                .get(start..end)
                .ok_or_else(|| tool_index_out_of_range(end))?;
            let mut pending = stream::iter(batch_indices.iter().copied())
                .map(|batch_index| async move {
                    let batch_call = tool_calls
                        .get(batch_index)
                        .ok_or_else(|| tool_index_out_of_range(batch_index))?;
                    let result = execute_one_with_service(
                        batch_index,
                        batch_call,
                        native_tool_calls,
                        call_ids,
                        adapter,
                        cancellation,
                        chat_mode,
                        recorder,
                        observer,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>((batch_index, result))
                })
                .buffer_unordered(schedule.concurrency_window.max(1));
            let mut completed = Vec::with_capacity(end - start);
            while let Some(result) = pending.next().await {
                if result.as_ref().is_err_and(|error| {
                    error
                        .downcast_ref::<super::turn_contracts::ToolLoopAwaitingApproval>()
                        .is_some()
                }) {
                    // Do not poll the stream again: that would admit another
                    // queued call. Dropping in-flight futures preserves their
                    // cancellation observations; completed results were already
                    // recorded by execute_one_with_service.
                    drop(pending);
                    return result.map(|_| (Vec::new(), Vec::new()));
                }
                // Other errors retain the existing drain-before-return
                // behavior, including records from sibling calls.
                completed.push(result);
            }
            let batch = completed.into_iter().collect::<Result<Vec<_>>>()?;
            observer.record_event(&ObserverEvent::ToolBatch {
                batch_size: batch.len(),
                concurrency_window: schedule.concurrency_window,
            });
            for (batch_index, result) in batch {
                *results
                    .get_mut(batch_index)
                    .ok_or_else(|| tool_index_out_of_range(batch_index))? = result;
            }
            cursor = end;
            continue;
        }
        let result = execute_one_with_service(
            index,
            call,
            native_tool_calls,
            call_ids,
            adapter,
            cancellation,
            chat_mode,
            recorder,
            observer,
        )
        .await?;
        *results.get_mut(index).ok_or_else(|| tool_index_out_of_range(index))? = result;
        cursor += 1;
    }
    let mut order = vec![0; tool_calls.len()];
    for (position, index) in ordered_indices.iter().enumerate() {
        if let Some(slot) = order.get_mut(*index) {
            *slot = position;
        }
    }
    Ok((results, order))
}

fn tool_index_out_of_range(index: usize) -> anyhow::Error {
    anyhow::anyhow!("tool call index {index} is outside the scheduled batch")
}

pub(super) fn shared_unrecoverable_tool_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "permission denied",
        "not permitted",
        "not allowed",
        "blocked by policy",
        "approval denied",
        "preparation denied",
        "unknown tool",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[path = "turn_tests/tool_scheduler.rs"]
mod tests;
