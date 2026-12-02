//! Text that arrives as a burst of key events: a paste on a terminal (or a
//! path) without bracketed paste, which delivers the pasted text as keys.
//!
//! The burst is collected from events that are already queued and then
//! inserted as one paste, through the same classification as a bracketed
//! paste. A line break inside the burst becomes a newline, so a pasted text
//! never submits itself; a person typing `ok` and Enter still submits, after
//! at most [`BURST_ENTER_HOLD`].

use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Longest burst collected into one paste, in bytes: the draft cap.
const MAX_BURST_BYTES: usize = super::sanitize::MAX_USER_MESSAGE_BYTES;

/// How long an Enter that ends a burst of two or more characters waits for
/// the next key: a key within it means the Enter was a pasted line break.
const BURST_ENTER_HOLD: Duration = Duration::from_millis(20);

/// A key that types text in a burst: a printable character, plain or shifted
/// (terminals report an upper-case letter with Shift), pressed or repeated.
fn burst_text_char(key: &KeyEvent) -> Option<char> {
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return None;
    }
    if key.modifiers != KeyModifiers::NONE && key.modifiers != KeyModifiers::SHIFT {
        return None;
    }
    match key.code {
        KeyCode::Char(ch) if !ch.is_control() => Some(ch),
        _ => None,
    }
}

/// An unmodified press of `code`.
fn is_plain_press(key: &KeyEvent, code: KeyCode) -> bool {
    key.code == code
        && key.modifiers == KeyModifiers::NONE
        && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

/// Whether `event` continues a burst: a text key, or an unmodified Enter or Tab.
fn continues_burst(event: &Event) -> bool {
    match event {
        Event::Key(key) => {
            burst_text_char(key).is_some() || is_plain_press(key, KeyCode::Enter) || is_plain_press(key, KeyCode::Tab)
        }
        _ => false,
    }
}

/// The next event that arrives within `wait`, skipping key releases (the
/// input loop ignores them, and with keyboard enhancement every key sends
/// one). `None` when nothing else arrives in time.
fn next_event_within(wait: Duration) -> Result<Option<Event>> {
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if !crossterm::event::poll(left)? {
            return Ok(None);
        }
        let event = crossterm::event::read()?;
        if let Event::Key(key) = &event
            && key.kind == KeyEventKind::Release
        {
            continue;
        }
        return Ok(Some(event));
    }
}

/// Collect the rest of a key burst into `text` (which holds its first
/// character), from events already queued.
///
/// - A text key is appended.
/// - An unmodified Enter or Tab followed by more queued burst input is
///   appended as `\n` or `\t`, and the burst continues.
/// - An Enter that ends a burst which already holds a line break is appended
///   as a trailing `\n`: a multi-line paste never submits itself.
/// - An Enter that ends a single-line burst of two or more characters is held
///   for [`BURST_ENTER_HOLD`]: a key within it makes the Enter a newline and
///   the burst continues; otherwise the Enter is queued after the burst and
///   submits as usual.
/// - Any other event ends the burst and is queued in `pending_events`, in
///   arrival order.
pub(super) fn drain_key_burst(text: &mut String, pending_events: &mut VecDeque<Event>) -> Result<()> {
    let mut carried: Option<Event> = None;
    while text.len() < MAX_BURST_BYTES {
        let event = match carried.take() {
            Some(event) => event,
            None => match next_event_within(Duration::ZERO)? {
                Some(event) => event,
                None => break,
            },
        };
        let Event::Key(key) = &event else {
            pending_events.push_back(event);
            break;
        };
        if let Some(ch) = burst_text_char(key) {
            text.push(ch);
            continue;
        }
        let separator = if is_plain_press(key, KeyCode::Enter) {
            '\n'
        } else if is_plain_press(key, KeyCode::Tab) {
            '\t'
        } else {
            pending_events.push_back(event);
            break;
        };
        match next_event_within(Duration::ZERO)? {
            Some(next) if continues_burst(&next) => {
                text.push(separator);
                carried = Some(next);
                continue;
            }
            Some(next) => {
                pending_events.push_back(event);
                pending_events.push_back(next);
                break;
            }
            None => {}
        }
        if separator == '\n' {
            if text.contains('\n') {
                text.push('\n');
                break;
            }
            if text.chars().nth(1).is_some() {
                match next_event_within(BURST_ENTER_HOLD)? {
                    Some(next) if continues_burst(&next) => {
                        text.push('\n');
                        carried = Some(next);
                        continue;
                    }
                    Some(next) => {
                        pending_events.push_back(event);
                        pending_events.push_back(next);
                        break;
                    }
                    None => {}
                }
            }
        }
        pending_events.push_back(event);
        break;
    }
    if let Some(event) = carried {
        pending_events.push_back(event);
    }
    Ok(())
}
