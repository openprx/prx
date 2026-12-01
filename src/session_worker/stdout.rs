//! One stdout owner for terminal results and live output frames.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::io::Write as _;

fn write(value: &impl Serialize, terminal: bool) -> Result<()> {
    static TERMINAL: parking_lot::Mutex<bool> = parking_lot::Mutex::new(false);
    let mut finished = TERMINAL.lock();
    ensure!(!*finished, "worker stdout terminal result already emitted");
    let json = if !terminal && let Some(auth) = FRAME_AUTH.get() {
        serde_json::to_vec(&auth.sign(value)?)?
    } else {
        serde_json::to_vec(value).context("serialize worker stdout line")?
    };
    if terminal {
        *finished = true;
    }
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&json).context("write worker stdout line")?;
    stdout.write_all(b"\n").context("write worker stdout newline")?;
    stdout.flush().context("flush worker stdout")
}
pub(crate) fn terminal(result: &impl Serialize) -> Result<()> {
    write(result, true)
}
static FRAME_AUTH: std::sync::OnceLock<super::frame_auth::FrameAuth> = std::sync::OnceLock::new();
pub(crate) fn authenticate(auth: super::frame_auth::FrameAuth) -> Result<()> {
    FRAME_AUTH
        .set(auth)
        .map_err(|_| anyhow::anyhow!("worker frame authentication already initialized"))
}
pub fn frame(frame: &super::protocol::WorkerOutputFrame) -> Result<()> {
    write(frame, false)
}
/// True once the parent's frame authentication is installed for this worker.
pub(crate) fn is_authenticated() -> bool {
    FRAME_AUTH.get().is_some()
}

/// Set once this process runs as a session worker whose stdout is the frame
/// pipe its parent reads.
static REPORT_PROCESS_GROUPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Report every managed shell process group to the parent from now on.
pub(crate) fn enable_process_group_reports() {
    REPORT_PROCESS_GROUPS.store(true, std::sync::atomic::Ordering::Relaxed);
}
/// Tell the parent that a managed shell command now leads process group
/// `pgid`. A no-op outside a session worker. A report that cannot be written
/// (the terminal result already went out, or stdout closed) is logged and
/// dropped: the parent's process-tree walk still covers a live command.
pub(crate) fn process_group_started(pgid: i32) {
    if !REPORT_PROCESS_GROUPS.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if let Err(error) = frame(&super::protocol::WorkerOutputFrame::ProcessGroupStarted { pgid }) {
        tracing::debug!(
            error = %crate::agent::diagnostics::error_class(&error),
            "process group report not sent to the parent"
        );
    }
}
