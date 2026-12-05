//! The two-press exit on an idle, empty input: the first `Ctrl+C` only arms a
//! two-second window (the status line says `Press Ctrl+C again to exit`), a
//! second `Ctrl+C` inside it exits, and any other key disarms it.

#[cfg(not(test))]
use std::sync::atomic::{AtomicI64, Ordering};

/// How long the first press waits for the second.
const EXIT_CONFIRM_WINDOW_MS: i64 = 2_000;

/// End of the armed window in Unix milliseconds; `0` when not armed. One chat
/// screen per process, read by the key table and the status line alike.
#[cfg(not(test))]
static EXIT_ARMED_UNTIL_MS: AtomicI64 = AtomicI64::new(0);

// Each unit test owns an independent chat screen. Keep its exit window
// isolated from other tests dispatching keys or rendering concurrently.
#[cfg(test)]
thread_local! {
    static EXIT_ARMED_UNTIL_MS: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Start the window.
pub(super) fn arm() {
    let until = now_ms().saturating_add(EXIT_CONFIRM_WINDOW_MS);
    #[cfg(not(test))]
    EXIT_ARMED_UNTIL_MS.store(until, Ordering::Release);
    #[cfg(test)]
    EXIT_ARMED_UNTIL_MS.set(until);
}

/// End the window.
pub(super) fn disarm() {
    #[cfg(not(test))]
    EXIT_ARMED_UNTIL_MS.store(0, Ordering::Release);
    #[cfg(test)]
    EXIT_ARMED_UNTIL_MS.set(0);
}

/// Whether a second `Ctrl+C` now exits.
pub(super) fn armed() -> bool {
    #[cfg(not(test))]
    let until = EXIT_ARMED_UNTIL_MS.load(Ordering::Acquire);
    #[cfg(test)]
    let until = EXIT_ARMED_UNTIL_MS.get();
    now_ms() < until
}
