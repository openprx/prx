//! The wait of `prx chat --message` for the Xin work its turn created.
//!
//! After the reply is printed the one-shot keeps its process (and so the
//! dispatcher it hosts) alive until every goal and one-off task the session
//! created in this run is finished: a goal completed or failed with its result
//! recorded, or cancelled, or removed; a task completed, failed, cancelled or
//! removed. Recurring tasks are never waited on. There is no deadline: Ctrl-C
//! or SIGTERM ends the wait and the remaining work is left to the next
//! process. One line per finished member goes to stderr; stdout keeps the
//! reply alone.
use super::host::hosting;
use super::worker_id;
use crate::config::Config;
use crate::xin::store::{self, OriginWork, OriginWorkKind};
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::io::Write as _;
use tokio::time::{self, Duration};

/// How often the wait reads the store. Completion is written by the
/// dispatcher of this or another process, so the wait reads rather than
/// listening to this process's wake signal (which the dispatcher consumes).
const WAIT_POLL: Duration = Duration::from_secs(1);

/// Wait for the work `session_key` created at or after `since`, when something
/// can run it: this process hosts a dispatcher, or a live daemon serves the
/// store. Returns at once when nothing was created or nothing can run it.
pub(crate) async fn wait_for_origin_work(config: &Config, session_key: &str, since: DateTime<Utc>) {
    let interrupted = exit_signal();
    tokio::pin!(interrupted);
    // Every member seen so far, by id.
    let mut members: HashMap<String, Member> = HashMap::new();
    loop {
        let work = match store::origin_work(config, session_key, since) {
            Ok(work) => work,
            Err(error) => {
                tracing::warn!(
                    target: "xin",
                    error = %crate::agent::diagnostics::error_class(&error),
                    "reading the xin work of this run failed; not waiting"
                );
                return;
            }
        };
        report_finished(&work, &mut members);
        if members.values().all(|member| member.reported) {
            return;
        }
        if !runnable(config) {
            return;
        }
        tokio::select! {
            () = &mut interrupted => return,
            () = time::sleep(WAIT_POLL) => {}
        }
    }
}

/// A member of the wait set: its kind word and name for the stderr line, and
/// whether its line was written.
struct Member {
    label: String,
    reported: bool,
}

/// Write one stderr line for each member that finished (or disappeared)
/// since the last read and record it as reported.
fn report_finished(work: &[OriginWork], members: &mut HashMap<String, Member>) {
    let mut stderr = std::io::stderr().lock();
    for item in work {
        let kind = match item.kind {
            OriginWorkKind::Goal => "goal",
            OriginWorkKind::Task => "task",
        };
        let member = members.entry(item.id.clone()).or_insert_with(|| Member {
            label: format!("xin {kind} {}", item.name),
            reported: false,
        });
        if item.finished && !member.reported {
            member.reported = true;
            let line = match item.kind {
                OriginWorkKind::Goal => format!(
                    "{} {} ({}/{} steps)",
                    member.label, item.status, item.steps_completed, item.steps_total
                ),
                OriginWorkKind::Task => format!("{} {}", member.label, item.status),
            };
            // stderr is the only place the line can go; a closed stderr loses it.
            let _ = writeln!(stderr, "{line}");
        }
    }
    for (id, member) in members.iter_mut() {
        if !member.reported && !work.iter().any(|item| &item.id == id) {
            member.reported = true;
            let _ = writeln!(stderr, "{} removed", member.label);
        }
    }
}

/// Whether anything can run the remaining work: a dispatcher hosted by this
/// process or a live daemon.
fn runnable(config: &Config) -> bool {
    if hosting(config) {
        return true;
    }
    store::live_daemon(config, &worker_id()).unwrap_or_else(|error| {
        tracing::warn!(
            target: "xin",
            error = %crate::agent::diagnostics::error_class(&error),
            "xin daemon liveness check failed"
        );
        false
    })
}

/// Resolves on Ctrl-C, and on unix also on SIGTERM. A listener that cannot be
/// installed never resolves, so the wait still ends when the work finishes.
async fn exit_signal() {
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::warn!(error = %crate::agent::diagnostics::error_class(&error), "SIGTERM listener unavailable");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            if let Err(error) = result {
                tracing::warn!(error = %crate::agent::diagnostics::error_class(&error), "Ctrl-C listener unavailable");
                std::future::pending::<()>().await;
            }
        }
        () = terminate => {}
    }
}
