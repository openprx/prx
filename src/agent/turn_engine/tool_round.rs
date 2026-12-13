//! Tool-call screening and execution for one round of the turn engine.

use crate::hooks::context::ContextPoint;
use crate::hooks::{HookEvent, payload_error};
use crate::providers::ChatMessage;
use crate::util::truncate_with_ellipsis;
use anyhow::Result;
use std::fmt::Write;
use std::sync::Arc;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::agent::context_budget::reserve_request_tool_surface;
use crate::agent::diagnostics::{redact_sensitive_json_keys, scrub_credentials, tool_parse_log_digest};
use crate::agent::document_ingest::{persist_tool_output_document, persist_untrusted_external_copy};
use crate::agent::tool_result_recording::{
    DOCUMENT_CHUNK_READER, ExecutedToolRecords, ObservedToolResult, ToolResultRecorder,
    compact_tool_result_for_history_with_status, tool_result_inline_budget_for_history,
};
use crate::agent::tool_scheduler::{execute_tools_with_order, shared_unrecoverable_tool_error};
use crate::agent::turn_contracts::{ToolCallNotification, ToolLoopCancelled, ToolLoopOutcome};
use crate::agent::turn_history::TurnHistory;
use crate::context::api::hook_points;
use crate::context::budget::anchor::{self};
use crate::context::reduce::engine::{AfterTools, Services};
use crate::context::transcript::{RoundLog, append_hook_contributions, resolve_call_ids};
use crate::providers::ToolCall;

use super::batch_forget::{forgotten_in_batch, masked_for_forget};
use super::rederive_boxed;
use super::round_admission::round_admission_caps;
use super::state::{PreparedRound, RoundBudget, TurnInputs, TurnState};
use crate::agent::tool_call_parser::ParsedToolCall;

/// The tool calls of one round, as the provider answered them.
pub(super) struct ToolCalls {
    pub(super) tool_calls: Vec<ParsedToolCall>,
    pub(super) assistant_history_content: String,
    pub(super) native_tool_calls: Vec<ToolCall>,
}

/// Screens the round's tool calls before any of them runs: the refusal of a
/// streaming ingress without a registry, the terminal `stay_silent` decision
/// and the admission of discovered tools. Returns the outcome when the turn
/// ends here.
pub(super) fn screen_calls(
    turn: &TurnInputs<'_>,
    round: &mut PreparedRound,
    tool_calls: &mut [ParsedToolCall],
) -> Result<Option<ToolLoopOutcome>> {
    let TurnInputs {
        expose_stay_silent,
        service,
        context,
        proof,
        ref tools_registry,
        ref runtime_adapter,
        ref cancellation_token,
        ref inherited_exclusions,
        ref safety_surface,
        ..
    } = *turn;
    // A streaming ingress cannot execute a structured provider tool call
    // unless it supplied a registry. Fail at the ownership boundary rather
    // than manufacturing repeated unknown-tool results until the iteration
    // cap is exhausted. This preserves the Redux driver's permanent,
    // immediate no-registry rejection contract.
    if runtime_adapter.stream_provider && tools_registry.is_empty() {
        return Err(anyhow::anyhow!(
            "provider returned tool_calls but no tools_registry is configured"
        ));
    }

    // Smart group-reply: a `stay_silent` call is a *terminal* decision for the
    // turn. Detect it BEFORE executing any tool and BEFORE pushing the
    // assistant/tool turn into history, so a silent turn leaves zero trace in
    // the conversation history and produces no channel output. Only honored
    // when the caller advertised the tool (`expose_stay_silent`), which is
    // restricted to smart group turns; this keeps DMs / non-smart turns from
    // ever short-circuiting to Silent even if a model hallucinates the name.
    if expose_stay_silent && round.compiled_tool_context.allows(crate::tools::STAY_SILENT_TOOL_NAME) {
        if let Some(silent_call) = tool_calls
            .iter()
            .find(|call| call.name == crate::tools::STAY_SILENT_TOOL_NAME)
        {
            let reason = crate::tools::stay_silent::extract_reason(&silent_call.arguments);
            let (reason_len, reason_sha256) = tool_parse_log_digest(&reason);
            tracing::info!(reason_len, reason_sha256, "tool loop: model chose to stay silent");
            if cancellation_token.as_ref().is_some_and(CancellationToken::is_cancelled) {
                return Err(ToolLoopCancelled.into());
            }
            service.record_agent_silence(proof, context, &round.compiled_tool_context)?;
            return Ok(Some(ToolLoopOutcome::Silent { reason }));
        }
    }

    // A model may call a previously returned hit by public name or exact
    // capability ID. Admit that specific offer before widening this batch's
    // dispatch snapshot; the provider snapshot above remains immutable.
    let mut discovery_dispatch_specs: Option<Vec<crate::tools::ToolSpec>> = None;
    for call in &mut *tool_calls {
        if round.compiled_tool_context.allows(&call.name) {
            continue;
        }
        let Some(proposal) = service.prepare_discovered_tool(proof, context, &call.name)? else {
            continue;
        };
        if inherited_exclusions
            .iter()
            .any(|excluded| excluded == &proposal.spec.name || excluded == &proposal.root)
        {
            continue;
        }
        let Some(proposal) = service.admit_discovered_tool(proof, context, &call.name)? else {
            continue;
        };
        if proposal.admission.is_blocked() {
            continue;
        }
        if !safety_surface.contains(&proposal.spec.name) {
            continue;
        }
        call.name.clone_from(&proposal.spec.name);
        let specs = discovery_dispatch_specs.get_or_insert_with(|| round.compiled_tool_context.tool_specs().to_vec());
        if !specs.iter().any(|spec| spec.name == proposal.spec.name) {
            specs.push(proposal.spec);
        }
    }
    if let Some(specs) = discovery_dispatch_specs {
        let (execution, bound_context) = service.bind_agent_execution_with_runtime(
            proof,
            context,
            &round.execution_adapter.tool_execution_context,
            &specs,
            round.execution_adapter.tool_execution_service.clone(),
        )?;
        round.execution_adapter.allowed_tool_names = Some(std::sync::Arc::new(
            specs.iter().map(|spec| spec.name.clone()).collect(),
        ));
        round.execution_adapter.tool_execution_service = Some(execution);
        round.execution_adapter.tool_execution_context = bound_context;
        round.execution_adapter.tool_execution_context.call_budget = Some(
            crate::agent::send_admission::call_token_budget(service, context, proof)?,
        );
        round.execution_adapter.tool_execution_context.dispatch_origin = crate::tools::DispatchOrigin::ModelTurn;
        round.execution_adapter.tool_execution_context.turn_surface =
            Some(Arc::new(safety_surface.for_publication(&specs)));
    }

    Ok(None)
}

/// Runs the round's tool calls: start notifications, execution through the
/// scheduler, the approval exit, result recording and the mid-turn trim.
/// Returns the outcome when the turn ends on an approval, `None` to continue.
pub(super) async fn run_tools(
    turn: &TurnInputs<'_>,
    state: &mut TurnState,
    turn_history: &mut TurnHistory,
    history: &mut Vec<ChatMessage>,
    round: &PreparedRound,
    budget: &RoundBudget,
    calls: ToolCalls,
) -> Result<Option<ToolLoopOutcome>> {
    let ToolCalls {
        tool_calls,
        assistant_history_content,
        native_tool_calls,
    } = calls;
    let TurnInputs {
        channel_name,
        chat_mode,
        compaction_config,
        provider,
        provider_name,
        model,
        observer,
        hooks,
        ref runtime_adapter,
        ref document_ingest,
        ref event_fabric,
        ref request_event_scope,
        ref cancellation_token,
        ref on_tool_call,
        ref usage_anchors,
        ref read_only_schedule,
        ref safety_surface,
        ..
    } = *turn;
    // Execute tool calls and build results. `individual_results` tracks per-call output so
    // native-mode history can emit one role=tool message per tool call with the correct ID.
    //
    // Conservative scheduler:
    // - run read-only tools in small bounded batches;
    // - keep all stateful tools strictly serial.
    // Resolve each call's operation/call id once per round so live events,
    // transcript rows, skill-load rows, execution ledger, and MCP/skill logs
    // share the exact same id even when the provider omits `tool_call_id`.
    let call_ids = resolve_call_ids(tool_calls.len(), &native_tool_calls);
    let mut tool_results = String::new();
    for (index, call) in tool_calls.iter().enumerate() {
        hooks
            .emit(
                HookEvent::ToolCallStart,
                serde_json::json!({
                    "tool": call.name,
                    "arguments": redact_sensitive_json_keys(&call.arguments),
                }),
            )
            .await;
        if let Some(tx) = on_tool_call {
            let args_str = scrub_credentials(&call.arguments.to_string());
            let args_summary = truncate_with_ellipsis(&args_str, 80);
            let id = call_ids
                .get(index)
                .cloned()
                .unwrap_or_else(|| format!("{}#{index}", call.name));
            let _ = tx
                .send(ToolCallNotification::Started {
                    id,
                    name: call.name.clone(),
                    args_summary,
                })
                .await;
        }
    }

    let tools_started_at = Instant::now();
    // K-H3: decided once per round. When a tool-result context hook may replace
    // what the calls return, the recorder holds a placeholder for each call from
    // the moment it returns until the hooks answered below, so no interruption
    // in between can persist the raw output. Without such an action the
    // recorder keeps the raw output exactly as before.
    let hold_tool_results = hooks.has_context_actions(ContextPoint::ToolResult);
    let recorder = ToolResultRecorder::with_hold(tool_calls.len(), hold_tool_results);
    // The assistant message that *requested* these calls goes into history
    // before any of them runs. Written after the batch, as it used to be, an
    // interruption partway through the batch left the calls that had already
    // run — and already had side effects — with nothing in history to attach
    // to, so a replay repeated every one of them.
    history.push(ChatMessage::assistant(assistant_history_content));
    let tool_event_scope = request_event_scope
        .clone()
        .unwrap_or_else(|| round.execution_adapter.tool_execution_context.envelope.message_scope());
    let round_log = RoundLog::new(event_fabric.as_ref(), &tool_event_scope, state.iteration);
    if let Some(log) = round_log.as_ref() {
        log.append_calls(&tool_calls, &call_ids).await;
    }
    let executed = ExecutedToolRecords::new(history, &recorder, &tool_calls, &native_tool_calls);

    let (individual_results, execution_order) = match execute_tools_with_order(
        &tool_calls,
        &native_tool_calls,
        &call_ids,
        &round.execution_adapter,
        read_only_schedule.clone(),
        cancellation_token.as_ref(),
        chat_mode,
        observer,
        &recorder,
    )
    .await
    {
        Ok(results) => results,
        Err(error) => {
            if let Some(pending) = error.downcast_ref::<crate::agent::turn_contracts::ToolLoopAwaitingApproval>() {
                // Dropping the recorder guard retains completed calls and
                // explicit cancellation placeholders for unexecuted siblings.
                drop(executed);
                return Ok(Some(ToolLoopOutcome::AwaitingApproval {
                    reply: pending.reply.clone(),
                }));
            }
            return Err(error);
        }
    };
    let tools_elapsed_ms = tools_started_at.elapsed().as_millis() as u64;

    // Only a batch that actually produced a result counts as real tool use.
    // Dispatching is not enough: a batch whose every call was denied by the
    // permission layer or the idempotency ledger did no work, so a later
    // `[Used tools: ...]` line is still provably fabricated and still worth
    // the one corrective retry.
    if individual_results.iter().any(|result| result.executed) {
        state.executed_any_tool_call = true;
    }
    if tool_calls
        .iter()
        .zip(individual_results.iter())
        .any(|(call, result)| call.name == "task_plan" && result.executed && result.succeeded())
    {
        state.used_task_plan_tool = true;
    }

    // K-H3: the tool-result context hooks may replace the text the model reads
    // back or add a note. The notify event and the failure counters keep the raw
    // output; every model-reachable copy below uses the effective text. With no
    // such action configured nothing is built and every text stays as it was.
    let (effective_texts, contributions) = if hold_tool_results {
        // Every call of the batch returned, so every slot already holds the
        // placeholder recorded by the scheduler; it stays there while the hooks
        // run under the await below.
        let raw_calls: Vec<(&str, String, bool, &str)> = tool_calls
            .iter()
            .zip(individual_results.iter())
            .enumerate()
            .map(|(index, (call, outcome))| {
                (
                    call.name.as_str(),
                    call_ids
                        .get(index)
                        .cloned()
                        .unwrap_or_else(|| outcome.operation_id.clone()),
                    outcome.succeeded(),
                    outcome.content.as_str(),
                )
            })
            .collect();
        let (texts, contributions) = hook_points::tool_result_texts(hooks, &raw_calls).await;
        for (index, outcome) in individual_results.iter().enumerate() {
            let effective = texts
                .get(index)
                .and_then(Option::as_ref)
                .map_or(outcome.content.as_str(), String::as_str);
            recorder.record(index, effective);
            // The ledger row keeps the raw output; a retry of this operation
            // must replay what the model read, so a replaced text is written
            // into the row (masked for secrets).
            if effective != outcome.content
                && !outcome.operation_id.is_empty()
                && let Some(service) = round.execution_adapter.tool_execution_service.as_ref()
            {
                service
                    .rewrite_ledger_effective_output(
                        &round.execution_adapter.tool_execution_context,
                        &outcome.operation_id,
                        effective,
                    )
                    .await;
            }
        }
        (texts, contributions)
    } else {
        (Vec::new(), Vec::new())
    };
    if let Some(fabric) = event_fabric.as_ref() {
        append_hook_contributions(fabric, &tool_event_scope, &contributions).await;
    }

    // FIX-P2-02: persistence (untrusted external copy + oversized tool_output
    // document) happens exactly once per tool result, in this loop, for every
    // mode. The native-history branch below reuses the document status captured
    // here instead of persisting a second time.
    let mut document_statuses: Vec<&'static str> = Vec::with_capacity(individual_results.len());
    let mut repeated_hints: Vec<String> = Vec::with_capacity(individual_results.len());
    // A memory read of this batch that printed a key a later call of the batch
    // forgot is stored without that text; the rows are written below, after
    // the forget's sweep ran, so the sweep never saw them.
    let forgotten = forgotten_in_batch(&tool_calls, &individual_results, &execution_order);
    let mut repeated_unrecoverable: Option<String> = None;
    // Everything below that plans against the window plans against the
    // reserved one, the same window the preflight used: this turn's schemas
    // and the prompt sections compiled from them occupy it before a single
    // tool result does. Built once per tool round and shared by the inline
    // caps and the mid-turn trim.
    let reserved_config = compaction_config.map(|config| reserve_request_tool_surface(config, round.tool_surface));
    // The planning the after-tools check runs under, probed once here so the
    // round's admission and that check measure the same estimate (the probe
    // reads only the system message, which the results do not change).
    let planning = compaction_config.map(|_| {
        usage_anchors
            .probe(executed.history(), budget.tool_hash, provider_name, model)
            .planning(round.tool_surface)
    });
    let chunk_reader = safety_surface.contains(DOCUMENT_CHUNK_READER);
    let admitted_texts: Vec<&str> = individual_results
        .iter()
        .enumerate()
        .map(|(index, outcome)| {
            effective_texts
                .get(index)
                .and_then(Option::as_ref)
                .map_or(outcome.content.as_str(), String::as_str)
        })
        .collect();
    let inline_caps = round_admission_caps(
        executed.history(),
        &tool_calls,
        &native_tool_calls,
        &admitted_texts,
        reserved_config.as_ref(),
        planning.unwrap_or(anchor::Planning::NONE),
        chunk_reader,
    );
    for (index, (call, outcome)) in tool_calls.iter().zip(individual_results.iter()).enumerate() {
        let success = outcome.succeeded();
        if call.name == "shell"
            && outcome.executed
            && let Some(cmd) = call.arguments.get("command").and_then(serde_json::Value::as_str)
        {
            state.record_shell_command(cmd, success);
        }
        if outcome.executed {
            state.record_tool_outcome(&call.name, success, &outcome.content);
        }
        let result = &outcome.content;
        let replaced = effective_texts
            .get(index)
            .and_then(Option::as_ref)
            .map(|text| ObservedToolResult {
                content: text.clone(),
                ..outcome.clone()
            });
        let observed = replaced.as_ref().unwrap_or(outcome);
        hooks
            .emit(
                HookEvent::ToolCall,
                serde_json::json!({
                    "tool": call.name,
                    "success": success,
                    "output": result,
                }),
            )
            .await;
        if let Some(tx) = on_tool_call {
            let id = call_ids
                .get(index)
                .cloned()
                .unwrap_or_else(|| outcome.operation_id.clone());
            let surface_json =
                (success && call.name == crate::tools::a2ui::RENDER_UI_TOOL_NAME).then(|| result.clone());
            let _ = tx
                .send(ToolCallNotification::Finished {
                    id,
                    name: call.name.clone(),
                    success,
                    duration_ms: tools_elapsed_ms,
                    surface_json,
                })
                .await;
        }
        if !success {
            hooks.emit(HookEvent::Error, payload_error("tool", result)).await;
            if shared_unrecoverable_tool_error(result) {
                let signature = format!("{}:{}", call.name, result.to_ascii_lowercase());
                let count = state.unrecoverable_failures.entry(signature).or_insert(0);
                *count = count.saturating_add(1);
                if *count >= 2 {
                    repeated_unrecoverable = Some(call.name.clone());
                }
            }
        }

        // Track consecutive failures per tool and identical-call thrashing so both
        // XML/prompt and native tool-calling modes break unproductive loops early.
        let mut repeated_hint = if success {
            state.consecutive_failures.remove(&call.name);
            String::new()
        } else {
            let count = state.consecutive_failures.entry(call.name.clone()).or_insert(0);
            *count += 1;
            if *count >= 2 {
                format!(
                    "\n[System: tool '{}' has failed {} times consecutively. Stop retrying the same failing call; inspect the root cause, update task_plan if needed, and try a different approach or tool.]",
                    call.name, count
                )
            } else {
                String::new()
            }
        };
        let call_signature = format!(
            "{}:{}",
            call.name,
            serde_json::to_string(&call.arguments).unwrap_or_default()
        );
        if state.last_call_signature.as_deref() == Some(call_signature.as_str()) {
            state.consecutive_identical_calls = state.consecutive_identical_calls.saturating_add(1);
        } else {
            state.last_call_signature = Some(call_signature);
            state.consecutive_identical_calls = 1;
        }
        if state.consecutive_identical_calls >= 3 {
            let _ = write!(
                repeated_hint,
                "\n[System: you called '{}' with identical arguments {} times consecutively without changing strategy. Stop repeating this call; synthesize what you already observed, update task_plan, and take a different next step.]",
                call.name, state.consecutive_identical_calls
            );
        }
        repeated_hints.push(repeated_hint.clone());

        // FIX-P2-02: keep a verbatim, read-only, untrusted copy of successful
        // external content fetches (web_fetch / http_request / file_read).
        if success {
            persist_untrusted_external_copy(document_ingest.as_ref(), &call.name, &observed.content).await;
        }

        // P0-8: Keep history bounded and persist oversized outputs in the
        // document layer when a runtime document sink is available. The
        // storage threshold is the same budget the history cut uses, so a
        // result is stored exactly when it is cut.
        let masked = execution_order
            .get(index)
            .and_then(|position| masked_for_forget(*position, &call.name, &observed.content, &forgotten));
        let max_inline_chars = inline_caps.get(index).copied().unwrap_or_else(|| {
            tool_result_inline_budget_for_history(&call.name, executed.history(), reserved_config.as_ref())
        });
        let document_status = persist_tool_output_document(
            document_ingest.as_ref(),
            &call.name,
            &observed.content,
            max_inline_chars,
        )
        .await
        .unwrap_or("pending_document_backend");
        // FIX-P2-02: record the status so the native-history branch can reuse
        // it without persisting the same document a second time.
        document_statuses.push(document_status);
        // CE-63: the compacted text is masked, so the model reads the form the stored row keeps.
        let truncated_result = compact_tool_result_for_history_with_status(
            &call.name,
            &observed.content,
            max_inline_chars,
            document_status,
            chunk_reader,
        );
        if let Some(log) = round_log.as_ref() {
            let call_id = call_ids
                .get(index)
                .map_or(outcome.operation_id.as_str(), String::as_str);
            if let Some(marker) = masked {
                let stored = ObservedToolResult {
                    content: marker.to_owned(),
                    ..observed.clone()
                };
                if !outcome.operation_id.is_empty()
                    && let Some(service) = round.execution_adapter.tool_execution_service.as_ref()
                {
                    service
                        .rewrite_ledger_effective_output(
                            &round.execution_adapter.tool_execution_context,
                            &outcome.operation_id,
                            marker,
                        )
                        .await;
                }
                log.append_result(call_id, &call.name, &stored, marker, "pending_document_backend")
                    .await;
            } else {
                log.append_result(call_id, &call.name, observed, &truncated_result, document_status)
                    .await;
            }
        }
        // The live text still names the stored document, but the stored
        // row names none, so the document would outlive the memory it
        // quotes: delete it (a later read of it this turn finds nothing).
        if masked.is_some()
            && document_status == "persisted_document_backend"
            && let Some(runtime) = document_ingest.as_ref()
        {
            let (document_id, _) =
                crate::agent::document_ingest::tool_output_document_id(&call.name, &observed.content);
            if let Err(error) = runtime.memory.delete_tool_output_document(&document_id).await {
                let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
                tracing::warn!(
                    error_len,
                    error_sha256,
                    "Failed to delete the document of a masked tool result"
                );
            }
        }
        let _ = writeln!(
            tool_results,
            "<tool_result name=\"{}\">\n{}{}\n</tool_result>",
            call.name, truncated_result, repeated_hint
        );
    }

    // Tool results follow the assistant message already in history.
    // Native mode: use JSON-structured messages so convert_messages() can
    // reconstruct proper OpenAI-format tool_calls and tool result messages.
    // Prompt mode: use XML-based text format as before.
    let mut result_messages: Vec<ChatMessage> = Vec::with_capacity(native_tool_calls.len().max(1));
    if native_tool_calls.is_empty() {
        // Prompt/text mode marker. Shares the prefix constant with the CTE
        // snapshot parser (`build_causal_state_from_chat`) so a wording change
        // stays consistent across producer and parser.
        result_messages.push(ChatMessage::user(format!(
            "{}\n{tool_results}",
            crate::agent::turn_contracts::TOOL_RESULTS_PREFIX
        )));
    } else {
        for (index, (native_call, result)) in native_tool_calls.iter().zip(individual_results.iter()).enumerate() {
            // FIX-P2-02: persistence (untrusted external copy + oversized
            // tool_output document) already ran exactly once in the loop above,
            // which iterates the same `individual_results` in order. Reuse the
            // captured document status here instead of persisting a second time
            // (the previous duplicate write doubled I/O and storage for native
            // mode). Fall back defensively if the status vector is shorter than
            // expected (positional mismatch should not happen in practice).
            let document_status = document_statuses
                .get(index)
                .copied()
                .unwrap_or("pending_document_backend");
            let max_inline_chars = inline_caps.get(index).copied().unwrap_or_else(|| {
                tool_result_inline_budget_for_history(&native_call.name, executed.history(), reserved_config.as_ref())
            });
            let effective = effective_texts
                .get(index)
                .and_then(Option::as_ref)
                .unwrap_or(&result.content);
            let truncated_result = compact_tool_result_for_history_with_status(
                &native_call.name,
                effective,
                max_inline_chars,
                document_status,
                chunk_reader,
            );
            let native_hint = repeated_hints.get(index).map_or("", String::as_str);
            let native_content = if native_hint.is_empty() {
                truncated_result
            } else {
                format!("{truncated_result}{native_hint}")
            };
            let tool_msg = serde_json::json!({
                "tool_call_id": native_call.id,
                "content": native_content,
            });
            result_messages.push(ChatMessage::tool(tool_msg.to_string()));
        }
    }
    executed.commit(result_messages);
    let _ = super::mid_turn_aging::age_stale_tool_results(history);

    // P1-4: the reduction after the tool results, against the same reserved
    // window and the same estimate the preflight uses: the schemas and the
    // appended prompt sections of this turn occupy it too. Handoff first,
    // lossy trim after it (`MidTurnTrim`), under the same request floor the
    // preflight has.
    if let (Some(config), Some(planning)) = (compaction_config, planning) {
        let mut after_tools = AfterTools {
            history: &mut *history,
            turn_history,
            config,
            tool_surface: round.tool_surface,
            services: Services {
                provider,
                model,
                audit: document_ingest.as_ref(),
                runtime_adapter,
                hooks,
                channel_name,
                rederive: rederive_boxed,
            },
        };
        anchor::scoped(
            planning,
            Box::pin(crate::context::api::round::after_tools(&mut after_tools)),
        )
        .await?;
    }
    if let Some(tool_name) = repeated_unrecoverable {
        anyhow::bail!(
            "stopped after a repeated unrecoverable tool failure ('{tool_name}' is blocked by policy/permissions); not retrying further"
        );
    }
    Ok(None)
}
