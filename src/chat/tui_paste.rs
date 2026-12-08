//! Text that arrives as a burst of key events: a paste on a terminal (or a
//! path) without bracketed paste, which delivers the pasted text as keys.
//!
//! The burst is collected from events that are already queued and then
//! inserted as one paste, through the same classification as a bracketed
//! paste. A line break inside the burst becomes a newline, so a pasted text
//! never submits itself; a person typing `ok` and Enter still submits, after
//! at most [`BURST_ENTER_HOLD`].
//!
//! Every pasted text, bracketed or burst, enters the input through
//! [`insert_pasted_text`]: a text made only of image file paths becomes image
//! chips, anything else is pasted as text.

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
pub(super) fn burst_text_char(key: &KeyEvent) -> Option<char> {
    if let Some(ch) = super::tui_loop::plain_character_from_key(key) {
        return (!ch.is_control()).then_some(ch);
    }
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) || key.modifiers != KeyModifiers::SHIFT {
        return None;
    }
    match key.code {
        KeyCode::Char(ch) if !ch.is_control() => Some(ch),
        _ => None,
    }
}

/// Longest gap between two keys of one burst: a typed character this close
/// before a recognised burst belongs to it. Keys a person types are tens of
/// milliseconds apart at the fastest; keys a terminal delivers for a paste
/// arrive back to back.
const BURST_JOIN_GAP: Duration = Duration::from_millis(10);

/// Most characters taken back from the input into one burst.
const MAX_JOINED_TYPED_CHARS: usize = 256;

/// The characters typed one by one just before a burst was recognised: the
/// first keys of a paste can arrive before the next ones are queued, and are
/// then inserted as typed text. Each character joins the run only when it
/// came at most [`BURST_JOIN_GAP`] after the previous one; any other key
/// ends the run.
#[derive(Default)]
pub(super) struct TypedRun {
    text: String,
    last_at: Option<Instant>,
}

impl TypedRun {
    /// A character was typed (inserted as a single key) at `at`.
    pub(super) fn note(&mut self, ch: char, at: Instant) {
        let continues = self
            .last_at
            .is_some_and(|last| at.saturating_duration_since(last) <= BURST_JOIN_GAP);
        if !continues || self.text.chars().nth(MAX_JOINED_TYPED_CHARS).is_some() {
            self.text.clear();
        }
        self.text.push(ch);
        self.last_at = Some(at);
    }

    /// Any other key or event: the run ends.
    pub(super) fn clear(&mut self) {
        self.text.clear();
        self.last_at = None;
    }

    /// The run, when the burst that starts at `burst_at` continues it; the
    /// run ends either way.
    fn take_joining(&mut self, burst_at: Instant) -> String {
        let joins = self
            .last_at
            .is_some_and(|last| burst_at.saturating_duration_since(last) <= BURST_JOIN_GAP);
        let text = std::mem::take(&mut self.text);
        self.last_at = None;
        if joins { text } else { String::new() }
    }
}

/// Take the characters of `run` that belong to the burst starting at
/// `burst_at` back out of both input copies, when they are still exactly the
/// text right before the cursor, and return them to be pasted with the
/// burst. Empty when nothing is taken back.
pub(super) fn take_back_typed_run(
    run: &mut TypedRun,
    burst_at: Instant,
    mirror: &std::sync::Arc<parking_lot::Mutex<super::tui::TuiState>>,
    chat_dispatcher: &super::dispatcher::ChatDispatcher,
) -> String {
    let typed = run.take_joining(burst_at);
    if typed.is_empty() {
        return typed;
    }
    let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
    {
        let mut guard = mirror.lock();
        if !guard.input.typed_tail_matches(&typed) {
            return String::new();
        }
        for _ in typed.chars() {
            let _ = guard.input.handle_key(backspace);
        }
        guard.sync_slash_menu();
    }
    for _ in typed.chars() {
        let _ = chat_dispatcher.dispatch_or_log(
            crate::chat::action::Action::KeyPressed(backspace),
            "chat.tui_key_burst_take_back",
        );
    }
    typed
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

/// Insert a pasted text into both input copies (the reducer's and the key
/// mirror's). When it consists only of paths of attachable image files, the
/// images are copied once, here, and both copies receive the same chips;
/// otherwise both paste the text, which each copy folds and guards the same
/// way.
pub(super) fn insert_pasted_text(
    text: String,
    mirror: &std::sync::Arc<parking_lot::Mutex<super::tui::TuiState>>,
    chat_dispatcher: &super::dispatcher::ChatDispatcher,
    attachments: &mut super::attachments::AttachmentStore,
    site: &'static str,
) {
    use crate::chat::action::Action;

    if let Some(images) = attachments.attach_pasted_paths(&text) {
        {
            let mut guard = mirror.lock();
            guard.input.insert_image_chips(&images);
            guard.sync_slash_menu();
        }
        let _ = chat_dispatcher.dispatch_or_log(Action::ImageChipsInserted(images), site);
    } else {
        {
            let mut guard = mirror.lock();
            guard.input.paste(&text);
            guard.sync_slash_menu();
        }
        let _ = chat_dispatcher.dispatch_or_log(Action::PasteReceived(text), site);
    }
}

#[cfg(all(test, feature = "terminal-tui"))]
mod tests;
