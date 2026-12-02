//! The two-press exit on an idle, empty input: the first `Ctrl+C` only arms a
//! two-second window (the status line says `Press Ctrl+C again to exit`), a
//! second `Ctrl+C` inside it exits, and any other key disarms it.

use std::sync::atomic::{AtomicI64, Ordering};

/// How long the first press waits for the second.
const EXIT_CONFIRM_WINDOW_MS: i64 = 2_000;

/// End of the armed window in Unix milliseconds; `0` when not armed. One chat
/// screen per process, read by the key table and the status line alike.
static EXIT_ARMED_UNTIL_MS: AtomicI64 = AtomicI64::new(0);

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Start the window.
pub(super) fn arm() {
    EXIT_ARMED_UNTIL_MS.store(now_ms().saturating_add(EXIT_CONFIRM_WINDOW_MS), Ordering::Release);
}

/// End the window.
pub(super) fn disarm() {
    EXIT_ARMED_UNTIL_MS.store(0, Ordering::Release);
}

/// Whether a second `Ctrl+C` now exits.
pub(super) fn armed() -> bool {
    now_ms() < EXIT_ARMED_UNTIL_MS.load(Ordering::Acquire)
}
