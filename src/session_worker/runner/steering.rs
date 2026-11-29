use crate::providers::ChatMessage;
use crate::session_worker::protocol::WorkerControlFrame;
use crate::tools::sessions_spawn::steering_instruction;
use anyhow::Result;
use std::future::Future;
use std::io::BufRead;
use tokio_util::sync::CancellationToken;

/// Start the stdin control-frame reader for a running worker.
///
/// Line 1 of stdin was already consumed as the manifest; everything after it is
/// a [`WorkerControlFrame`]. The reader runs on a **detached OS thread**, not on
/// the tokio blocking pool and not on `tokio::io::stdin`, for three reasons:
///
/// * A `tokio::io::stdin` read that is pending when the worker finishes parks a
///   blocking-pool thread that nothing can wake: the parent deliberately keeps
///   the write end of the pipe open for the whole run, and a blocking read
///   observes no `CancellationToken`. Runtime drop joins blocking threads, so
///   that read is on the critical path of exit. It does **not** hang the
///   process — `main` shuts the runtime down with `RUNTIME_SHUTDOWN_TIMEOUT`
///   (2 s, `src/main.rs`), which caps the join — but the cap is the only thing
///   that ends it, so every process-mode worker would spend those 2 seconds
///   waiting after its `WorkerResult` line was already written and its answer
///   was already in the parent's hands. A detached OS thread is torn down at
///   process exit instead, so the single-line stdout protocol still ends the
///   process the moment the result is flushed.
///
///   (This bullet, and the commit message that introduced it, originally said
///   the process would "never exit". That was wrong in exactly the way that
///   matters for a future reader deciding whether the thread is still needed:
///   the shutdown cap was already in place, so the real cost is a fixed 2 s
///   tax on every worker exit, not a wedged process. The design decision is
///   unchanged — a 2 s tax per sub-agent is reason enough — only the stated
///   reason is corrected.)
/// * It leaves the configured blocking pool (`[runtime] max_blocking_threads`,
///   the process's last implicit concurrency gate) untouched.
/// * It reads the same global buffered `std::io::Stdin` handle the manifest was
///   read from, so bytes the manifest read buffered past its newline — a steer
///   frame that arrived in the same write — are not lost.
///
/// Back-pressure, not loss: a steer `blocking_send` parks this thread while the
/// steer queue is full, which stops draining the pipe, which parks the parent's
/// writer, which fills the parent's bounded queue and finally slows the steering
/// caller down. There is deliberately no wall-clock deadline anywhere on that
/// chain: a worker too busy to accept a frame is the idle detector's business,
/// not a timeout's. Mailbox frames never park this thread (their inbox is
/// unbounded; the parent's delivery window bounds what is in flight), and a
/// line has no length cap: its only writer is the authenticated spawning parent.
pub(super) fn spawn_stdin_control_reader(
    steer_tx: tokio::sync::mpsc::Sender<String>,
    mut mailbox: Option<super::super::mailbox::WorkerMailboxSender>,
    auth: Option<crate::session_worker::frame_auth::FrameAuth>,
) {
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut reader = stdin.lock();
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                // Parent closed the pipe: no further steering is possible.
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            // A malformed frame must never end the run: skip it and keep reading.
            let decoded = serde_json::from_str::<serde_json::Value>(line)
                .and_then(|value| {
                    if value.get("kind").and_then(|v| v.as_str()) == Some("authenticated_mailbox") {
                        auth.as_ref()
                            .ok_or_else(|| {
                                serde_json::Error::io(std::io::Error::other("unexpected authenticated frame"))
                            })
                            .and_then(|auth| {
                                auth.verify(value)
                                    .map_err(|e| serde_json::Error::io(std::io::Error::other(e)))
                            })
                    } else if (matches!(
                        value.get("kind").and_then(|v| v.as_str()),
                        Some("message" | "message_result")
                    ) && auth.is_some())
                        || value
                            .get("kind")
                            .and_then(|v| v.as_str())
                            .is_some_and(crate::session_worker::approval::is_approval_kind)
                    {
                        Err(serde_json::Error::io(std::io::Error::other("unsigned mailbox frame")))
                    } else {
                        Ok(value)
                    }
                })
                .and_then(serde_json::from_value::<WorkerControlFrame>);
            let Ok(frame) = decoded else {
                tracing::warn!("session-worker discarded an unparseable stdin control frame");
                continue;
            };
            match frame {
                WorkerControlFrame::MessageResult { message_id, result } => {
                    crate::messaging::worker::resolve_publication(message_id, result);
                }
                WorkerControlFrame::Steer { message } => {
                    if steer_tx.blocking_send(message).is_err() {
                        break;
                    }
                }
                WorkerControlFrame::Message { envelope } => {
                    let result = mailbox
                        .as_mut()
                        .ok_or_else(|| {
                            crate::messaging::mailbox::unauthorized(
                                crate::messaging::mailbox::UnauthorizedReason::WorkerSenderUnavailable,
                            )
                        })
                        .and_then(|inbox| inbox.enqueue(*envelope));
                    match result {
                        Ok(ack) => {
                            if super::super::stdout::frame(&ack).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            tracing::warn!(error = %crate::agent::diagnostics::error_class(&error),"session-worker refused mailbox control frame")
                        }
                    }
                }
                WorkerControlFrame::BrokerResult { .. } | WorkerControlFrame::BrokerCancelAck { .. } => {
                    tracing::warn!("session-worker discarded an unregistered broker control frame");
                }
                WorkerControlFrame::ApprovalDecision(decision) => {
                    // The frame is authenticated, but it is accepted only for
                    // an outstanding request and the digest of that request.
                    if let Err(rejected) = crate::session_worker::approval::waiters::resolve(
                        decision.request_id,
                        &decision.input_sha256,
                        decision.outcome,
                    ) {
                        let rejected: crate::session_worker::approval::waiters::Rejected = rejected;
                        tracing::warn!(?rejected, "session-worker dropped an approval decision");
                    }
                }
            }
        }
        // Stdin ended (parent gone or pipe closed): nobody can answer an
        // outstanding approval or publication any more.
        crate::session_worker::approval::waiters::close_all();
        crate::messaging::worker::close_publications();
    });
}

/// Output of one cancellable agent-loop segment: the history it advanced plus
/// its result.
pub(super) type SteeredSegment = (
    Vec<ChatMessage>,
    Result<(String, crate::agent::turn_contracts::ToolLoopTrace)>,
);

/// Run an agent-loop segment, restarting it with an injected operator turn each
/// time a steer frame arrives.
///
/// This is the worker-process twin of the task-mode steering race in
/// `sessions_spawn::run_sub_agent_task`, and injects the identical
/// [`steering_instruction`] wording so both modes read the same in history.
/// A steer cancels the in-flight segment, waits for it to unwind (so the
/// history it already advanced is preserved), appends the operator turn and
/// re-enters the loop. A closed channel means no more steering, so the current
/// segment is simply awaited to its natural end.
#[cfg(test)]
pub(super) async fn run_segments_with_steering<F, Fut>(
    history: Vec<ChatMessage>,
    steer_rx: &mut Option<tokio::sync::mpsc::Receiver<String>>,
    run_segment: F,
) -> SteeredSegment
where
    F: FnMut(Vec<ChatMessage>, CancellationToken, Option<String>) -> Fut,
    Fut: Future<Output = SteeredSegment>,
{
    run_segments_with_controls(history, steer_rx, &mut None, run_segment).await
}

/// Data adoption advances the session's ordinary history. Receiver dispatch is
/// A2A-4: no Data is passed to the current turn's source/approval machinery.
pub(super) async fn run_segments_with_controls<F, Fut>(
    mut history: Vec<ChatMessage>,
    steer_rx: &mut Option<tokio::sync::mpsc::Receiver<String>>,
    mailbox: &mut Option<super::super::mailbox::WorkerMailboxInbox>,
    mut run_segment: F,
) -> SteeredSegment
where
    F: FnMut(Vec<ChatMessage>, CancellationToken, Option<String>) -> Fut,
    Fut: Future<Output = SteeredSegment>,
{
    let mut raw_steer = None;
    loop {
        let cancel = CancellationToken::new();
        let segment = run_segment(history, cancel.clone(), raw_steer.take());
        tokio::pin!(segment);
        let finished = tokio::select! {
            finished=&mut segment=>finished,
            steer=next_steer(steer_rx)=> {
                if let Some(message)=steer {
                    cancel.cancel();
                    let (mut advanced,cancelled)=segment.await;
                    if cancelled.as_ref().err().is_some_and(|error|error.is::<crate::runtime::turn_cleanup::CleanupIncomplete>()) {return (advanced,cancelled);}
                    advanced.push(crate::agent::turn_contracts::inbound_user_message_owned(steering_instruction(&message)));
                    raw_steer=Some(message);history=advanced;continue;
                }
                segment.await
            }
        };
        let (advanced, result) = finished;
        if result.is_err() {
            return (advanced, result);
        }
        while let Some(message) = mailbox.as_mut().and_then(|inbox| inbox.try_next()) {
            let _text = match super::super::mailbox::user_text(&message) {
                Ok(text) => text,
                Err(error) => return (advanced, Err(error.into())),
            };

            let ack = mailbox
                .as_ref()
                .ok_or(crate::messaging::mailbox::MailboxError::CorruptState)
                .and_then(|inbox| inbox.consumed(&message));
            match ack {
                Ok(ack) => {
                    if let Err(error) = super::super::stdout::frame(&ack) {
                        return (advanced, Err(error));
                    }
                }
                Err(error) => return (advanced, Err(error.into())),
            }
        }
        return (advanced, result);
    }
}

/// Await the next steer message, or never resolve when the run has no steer
/// channel at all (in-process callers and tests).
async fn next_steer(steer_rx: &mut Option<tokio::sync::mpsc::Receiver<String>>) -> Option<String> {
    match steer_rx.as_mut() {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}
