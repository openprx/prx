//! The terminal text branch of a turn round: retries, guards and the accepted reply.

use crate::providers::ChatMessage;
use anyhow::Result;
use std::borrow::Cow;
use tokio_util::sync::CancellationToken;

use crate::agent::response_guard::{
    UNEXECUTED_TOOL_CLAIM_NOTICE, contains_assistant_fabricated_tool_marker, is_empty_assistant_response,
    is_tool_summary_only_response, strip_assistant_fabricated_tool_markers,
};
use crate::agent::sanitize::{known_tool_names, sanitize_stream_chunk};
use crate::agent::stream_buffer::StreamBoundaryBuffer;
use crate::agent::tool_evidence::{claims_tool_evidence, strip_model_written_tool_evidence};
use crate::agent::turn_contracts::{ToolLoopCancelled, ToolLoopEvent, emit_tool_loop_event};

use super::state::{TextReply, TurnInputs, TurnState};

/// Maximum number of autonomous continuation / verification-evidence nudges per turn.
const MAX_PLAN_CONTINUATION_NUDGES: u8 = 2;

/// Return `(step_id, verify_cmd)` pairs for `Done` steps in `plan` whose
/// non-empty `verify_cmd` has not yet succeeded via `shell` in this turn.
fn missing_done_verify_commands(
    plan: &crate::tools::task_plan::ActiveTaskPlan,
    executed_shell_commands: &[(String, bool)],
) -> Vec<(String, String)> {
    if plan
        .steps
        .iter()
        .any(|step| step.status == crate::tools::task_plan::PlanStepStatus::Blocked)
    {
        return Vec::new();
    }
    plan.steps
        .iter()
        .filter(|step| step.status == crate::tools::task_plan::PlanStepStatus::Done)
        .filter_map(|step| {
            let cmd = step.verify_cmd.as_deref().map(str::trim).filter(|c| !c.is_empty())?;
            let matched = executed_shell_commands
                .iter()
                .any(|(executed, ok)| *ok && (executed == cmd || executed.contains(cmd)));
            (!matched).then(|| (step.id.clone(), cmd.to_owned()))
        })
        .collect()
}

/// The terminal text branch of one round: the corrective retries and the
/// guards that may send the round back, then the accepted reply, which is
/// stored in the history. The outbound middleware pass runs on it once.
pub(super) async fn finish_text_reply(
    turn: &TurnInputs<'_>,
    state: &mut TurnState,
    history: &mut Vec<ChatMessage>,
    response_text: &str,
    mut display_text: String,
    guarded_delivery: bool,
) -> Result<TextReply> {
    let TurnInputs {
        channel_name,
        provider_name,
        model,
        hooks,
        ref tools_registry,
        ref runtime_adapter,
        ref on_delta,
        ref cancellation_token,
        ..
    } = *turn;
    // No tool calls — this is the final response.
    if is_tool_summary_only_response(&response_text) {
        if state.tool_summary_retry_attempted {
            anyhow::bail!("model returned a tool-summary-only response after one corrective retry");
        }
        tracing::warn!(
            provider = %crate::security::redaction::redact_provider_text(provider_name),
            model = %crate::security::redaction::redact_provider_text(model),
            "model returned a tool-summary-only response; retrying once with a corrective instruction"
        );
        state.tool_summary_retry_attempted = true;
        state.inject_tool_summary_retry_instruction = true;
        return Ok(TextReply::Retry);
    }
    if is_empty_assistant_response(&response_text, false) {
        if state.empty_response_retry_attempted {
            anyhow::bail!("model returned an empty response after one corrective retry");
        }
        tracing::warn!(
            provider = %crate::security::redaction::redact_provider_text(provider_name),
            model = %crate::security::redaction::redact_provider_text(model),
            "model returned empty assistant response; retrying once with a corrective instruction"
        );
        state.empty_response_retry_attempted = true;
        state.inject_empty_response_retry_instruction = true;
        return Ok(TextReply::Retry);
    }
    // Fabricated tool-use marker guard. A `[Used tools: ...]` line the
    // model wrote while this turn never dispatched a tool is a claim
    // about work that did not happen; spend the one corrective retry on
    // it (the same budget the summary-only path uses, so a response that
    // is nothing but a marker still costs at most one retry).
    // A model-written tool-evidence line that names tools is the same
    // kind of claim.
    let fabricated_marker = contains_assistant_fabricated_tool_marker(&response_text)
        || contains_assistant_fabricated_tool_marker(&display_text)
        || claims_tool_evidence(&response_text)
        || claims_tool_evidence(&display_text);
    if fabricated_marker && !state.executed_any_tool_call && !state.tool_summary_retry_attempted {
        tracing::warn!(
            provider = %crate::security::redaction::redact_provider_text(provider_name),
            model = %crate::security::redaction::redact_provider_text(model),
            "model claimed tool use without executing any tool; retrying once with a corrective instruction"
        );
        state.tool_summary_retry_attempted = true;
        state.inject_tool_summary_retry_instruction = true;
        return Ok(TextReply::Retry);
    }
    if fabricated_marker {
        if state.executed_any_tool_call {
            // A tool really ran: keep whatever the model actually
            // answered and drop only the marker lines, so the
            // fabrication never reaches the user, the history, or the
            // next turn's prompt where it would be imitated again.
            if let Cow::Owned(cleaned) = strip_assistant_fabricated_tool_markers(&display_text) {
                display_text = cleaned;
            }
            if display_text.trim().is_empty() {
                anyhow::bail!("model returned a tool-summary-only response after one corrective retry");
            }
        } else {
            // Retry spent and no tool ran: the rest of the reply is
            // built on a claim that did not happen, so it is replaced
            // whole by a fixed notice. `display_text` is what is
            // streamed, pushed to history and returned, so all three
            // carry the notice and none the fabricated text.
            display_text = UNEXECUTED_TOOL_CLAIM_NOTICE.to_owned();
        }
    }
    // Tool evidence is written by the runtime only: every evidence
    // line the model wrote is dropped before delivery and history,
    // a `none` line included.
    if let Cow::Owned(cleaned) = strip_model_written_tool_evidence(&display_text) {
        display_text = cleaned;
        if display_text.trim().is_empty() {
            anyhow::bail!("model returned a tool-summary-only response after one corrective retry");
        }
    }
    // Anti-premature-stop & verification-evidence continuation guard for
    // long-running autonomous plans: shares `MAX_PLAN_CONTINUATION_NUDGES` (2)
    // per turn so it can never loop indefinitely.
    if state.used_task_plan_tool
        && state.plan_continuation_nudges < MAX_PLAN_CONTINUATION_NUDGES
        && !turn.chat_mode.intercepts_writes()
    {
        let ws = &turn.service.security().workspace_dir;
        if let Some(summary) = crate::tools::task_plan::active_plan_unfinished_summary(ws) {
            if !summary.has_blocked {
                state.plan_continuation_nudges = state.plan_continuation_nudges.saturating_add(1);
                let checkpoint = crate::tools::task_plan::render_active_plan_checkpoint(ws, 1600)
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                state.inject_plan_continuation_instruction = Some(format!(
                    "Autonomous continuation checkpoint: your active `task_plan` still has {} unfinished step(s) \
                     ({}/{} done; next: `{}` — {}). Do not stop partway; continue executing the next step with tools \
                     until every step is verified `done` (or explicitly marked `blocked` with root cause).\n\n{}",
                    summary.remaining_count,
                    summary.done_count,
                    summary.total_count,
                    summary.next_step_id,
                    summary.next_step_title,
                    checkpoint
                ));
                return Ok(TextReply::Retry);
            }
        } else if let Ok(Some(plan)) = crate::tools::task_plan::load_active_plan(ws) {
            let missing = missing_done_verify_commands(&plan, &state.executed_shell_commands);
            if !missing.is_empty() {
                state.plan_continuation_nudges = state.plan_continuation_nudges.saturating_add(1);
                let missing_lines = missing
                    .iter()
                    .map(|(id, cmd)| format!("- `{id}`: `{cmd}`"))
                    .collect::<Vec<_>>()
                    .join("\n");
                state.inject_plan_continuation_instruction = Some(format!(
                    "Verification evidence checkpoint: your active `task_plan` marks step(s) `done`, \
                     but the following `verify_cmd` command(s) have not succeeded via `shell` in this turn:\n\
                     {missing_lines}\n\n\
                     Run each missing verification command via `shell` and confirm it succeeds before concluding."
                ));
                return Ok(TextReply::Retry);
            }
        }
    }
    // One outbound middleware pass per accepted, delivered turn. Every
    // retry, repair and marker guard above has accepted this response,
    // and nothing below can replace it: the next statements stream it,
    // store it and return it. Running the stage earlier — once per loop
    // iteration, as it used to — executed the plugin again for every
    // tool round and every corrective retry, so a plugin holding a
    // counter, an audit log, a rate budget or any other side effect saw
    // one delivered turn as several. A tool-call iteration keeps the
    // pre-outbound `assistant_history_content` it always had.
    //
    // `has_tool_calls` is necessarily `false` here; it is kept in the
    // envelope so existing plugins that read the field still parse it.
    #[cfg(feature = "wasm-plugins")]
    super::apply_outbound_middleware(hooks, channel_name, &mut display_text).await;
    // If a streaming sender is provided, relay the text in small chunks
    // so the channel can progressively update the draft message.
    if runtime_adapter.stream_provider && guarded_delivery {
        emit_tool_loop_event(&runtime_adapter, ToolLoopEvent::TextDelta(display_text.clone())).await?;
    }
    if let Some(tx) = on_delta {
        // Semantic-boundary chunking: only flush after closed XML tags
        // (`<...>`) or closed JSON objects/arrays. See
        // `stream_buffer::StreamBoundaryBuffer` for the state machine.
        let mut sbuf = StreamBoundaryBuffer::new();
        let mut receiver_alive = true;
        // Precompute the known-tool-name set once. The scrubber needs
        // it to decide whether an isolated `{"name":...}` JSON object
        // really is a tool call. Reused for every flushed chunk on
        // the hot path; rebuilding it per word would be wasteful.
        let tool_names = known_tool_names(tools_registry.as_ref());
        // Feed deltas roughly word-sized so progressive flushes still happen
        // inside long plain-text runs.
        for word in display_text.split_inclusive(char::is_whitespace) {
            if cancellation_token.as_ref().is_some_and(CancellationToken::is_cancelled) {
                return Err(ToolLoopCancelled.into());
            }
            if let Some(chunk) = sbuf.push(word) {
                // Sanitize the chunk *before* it enters the channel
                // mpsc::Sender so any tool-call XML/JSON artifact is
                // removed at the source instead of being painted on
                // screen and replaced after the response completes
                // (which would flicker — see P0-3 in the chat-mode
                // fix plan, 2026-05-12).
                let cleaned = sanitize_stream_chunk(&chunk, &tool_names);
                if cleaned.is_empty() {
                    continue;
                }
                if tx.send(cleaned.into_owned()).await.is_err() {
                    receiver_alive = false;
                    break; // receiver dropped
                }
            }
        }
        if receiver_alive && let Some(tail) = sbuf.flush_all() {
            let cleaned = sanitize_stream_chunk(&tail, &tool_names);
            if !cleaned.is_empty() {
                let _ = tx.send(cleaned.into_owned()).await;
            }
        }
    }
    history.push(ChatMessage::assistant(display_text.clone()));
    let fallback_user_message = history
        .iter()
        .rev()
        .find(|message| {
            message.role == "user"
                && !message
                    .content
                    .starts_with(crate::agent::turn_contracts::TOOL_RESULTS_PREFIX)
                && !message
                    .content
                    .starts_with(crate::agent::response_guard::CORRECTIVE_ASIDE_PREFIX)
        })
        .map_or("", |message| message.content.as_str());
    let user_message = turn
        .canonical_user_message
        .as_deref()
        .filter(|msg| !msg.trim().is_empty())
        .unwrap_or(fallback_user_message);
    let _ = super::auto_distill_hook::maybe_distill_turn_from_history(
        &turn.service.security().workspace_dir,
        user_message,
        state,
        history,
    );
    Ok(TextReply::Deliver(display_text))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::missing_done_verify_commands;
    use crate::tools::task_plan::{ActiveTaskPlan, PlanStep, PlanStepStatus};
    use chrono::Utc;

    fn plan_with_steps(steps: Vec<PlanStep>) -> ActiveTaskPlan {
        ActiveTaskPlan {
            schema_version: 1,
            goal: "ship stage a".to_owned(),
            steps,
            touched_files: Vec::new(),
            open_risks: Vec::new(),
            last_verification: None,
            updated_at: Utc::now(),
            xin_goal_id: None,
            xin_step_map: std::collections::BTreeMap::new(),
        }
    }

    fn done_step(id: &str, verify_cmd: Option<&str>) -> PlanStep {
        PlanStep {
            id: id.to_owned(),
            title: format!("step {id}"),
            status: PlanStepStatus::Done,
            depends_on: Vec::new(),
            verification: None,
            verify_cmd: verify_cmd.map(str::to_owned),
            notes: None,
        }
    }

    #[test]
    fn missing_done_verify_commands_matches_exact_and_substring_successes_only() {
        let plan = plan_with_steps(vec![
            done_step("s1", Some("cargo fmt --check")),
            done_step("s2", Some("cargo test --lib foo")),
            done_step("s3", Some("cargo clippy")),
            done_step("s4", None),
        ]);
        let executed = vec![
            ("cargo fmt --check".to_owned(), true),
            (
                "RUSTUP_TOOLCHAIN=stable cargo test --lib foo -- --nocapture".to_owned(),
                true,
            ),
            ("cargo clippy".to_owned(), false),
        ];
        let missing = missing_done_verify_commands(&plan, &executed);
        assert_eq!(missing, vec![("s3".to_owned(), "cargo clippy".to_owned())]);
    }
}
