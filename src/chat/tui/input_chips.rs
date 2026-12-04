//! Chips in the chat input box: a long paste folded behind a one-line
//! placeholder, and an attached image shown as `[Image #N name WxH]`.
//!
//! A chip lives in the draft as a sentinel token (`U+E000 "paste:" id U+E001`)
//! inside one line; the hidden text is kept in [`PasteChip::content`]. The
//! token is atomic: the cursor jumps over it and Backspace or Delete removes
//! it whole. Text the user enters never carries `U+E001`, and a pasted
//! `U+E000` right before `paste:` is replaced, so no input can forge a token
//! and make the draft expand a chip it does not show.

use super::input::{InputDraftSnapshot, PasteChip, TuiInput};
use super::{INPUT_MAX_BYTES, PASTE_CHIP_SENTINEL_END, PASTE_CHIP_SENTINEL_START, PASTE_FOLD_CHAR_THRESHOLD};
use super::{PASTE_FOLD_LINE_THRESHOLD, input::clamp_str_to_byte_len};
use crate::chat::attachments::PreparedImage;
use std::borrow::Cow;

/// What replaces a sentinel character that would let input forge a chip token.
const FORGED_SENTINEL_REPLACEMENT: char = '\u{FFFD}';

/// The name space every chip token opens with, after its start sentinel.
const CHIP_TOKEN_NAMESPACE: &str = "paste:";

/// One submitted input in the history ring: the text that was sent and, when
/// the draft held chips, the draft itself, so recalling the entry shows the
/// placeholders again instead of the expanded text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    /// The submitted (expanded) text; reverse search matches against it.
    pub text: String,
    pub(super) draft: Option<InputDraftSnapshot>,
}

impl From<String> for HistoryEntry {
    fn from(text: String) -> Self {
        Self { text, draft: None }
    }
}

/// Pasted text with every CR LF pair and every lone CR turned into LF.
/// Terminals and tmux deliver pasted line breaks as CR.
pub(super) fn normalize_paste_newlines(text: &str) -> Cow<'_, str> {
    if text.contains('\r') {
        Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

/// Text entering the draft with no chip sentinel it could forge a token with:
/// every `U+E001` and every `U+E000` directly followed by `paste:` become
/// `U+FFFD`. A lone `U+E000` (a private-use glyph) is kept.
pub(super) fn guard_chip_sentinels(text: &str) -> Cow<'_, str> {
    if !text.contains(PASTE_CHIP_SENTINEL_START) && !text.contains(PASTE_CHIP_SENTINEL_END) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for (idx, ch) in text.char_indices() {
        let forged = ch == PASTE_CHIP_SENTINEL_END
            || (ch == PASTE_CHIP_SENTINEL_START
                && text
                    .get(idx.saturating_add(ch.len_utf8())..)
                    .is_some_and(|tail| tail.starts_with(CHIP_TOKEN_NAMESPACE)));
        out.push(if forged { FORGED_SENTINEL_REPLACEMENT } else { ch });
    }
    Cow::Owned(out)
}

/// A typed character, with the end sentinel replaced (see [`guard_chip_sentinels`]).
pub(super) const fn guard_typed_char(ch: char) -> char {
    if ch == PASTE_CHIP_SENTINEL_END {
        FORGED_SENTINEL_REPLACEMENT
    } else {
        ch
    }
}

/// Lines of pasted text as a reader counts them: a trailing newline does not
/// open another line.
pub(super) fn pasted_line_count(text: &str) -> usize {
    text.lines().count()
}

/// Whether a paste folds into a chip: more than 5 lines or more than 1000
/// characters.
pub(super) fn should_fold_paste(text: &str) -> bool {
    pasted_line_count(text) > PASTE_FOLD_LINE_THRESHOLD || text.chars().nth(PASTE_FOLD_CHAR_THRESHOLD).is_some()
}

/// The visible label of a folded paste, e.g. `[Pasted text #1: 400 lines, 23512 chars]`.
pub(super) fn text_chip_placeholder(id: usize, content: &str) -> String {
    let lines = pasted_line_count(content);
    let chars = content.chars().count();
    let id_str = id.to_string();
    let lines_str = lines.to_string();
    let chars_str = chars.to_string();
    let lines_label = crate::i18n::tr_args(
        if lines == 1 {
            "chat.tool.lines_one"
        } else {
            "chat.tool.lines_other"
        },
        &[("count", &lines_str)],
    );
    let chars_label = crate::i18n::tr_args(
        if chars == 1 {
            "chat.ui.chars_one"
        } else {
            "chat.ui.chars_other"
        },
        &[("count", &chars_str)],
    );
    crate::i18n::tr_args(
        "chat.input.pasted_chip",
        &[("id", &id_str), ("lines", &lines_label), ("chars", &chars_label)],
    )
}

/// The visible label of image chip `id`, e.g. `[Image #1 shot.png 1024x768]`;
/// without the size when it is not known.
fn image_chip_label(id: usize, image: &PreparedImage) -> String {
    match image.dimensions {
        Some((width, height)) => format!("[Image #{id} {} {width}x{height}]", image.display_name),
        None => format!("[Image #{id} {}]", image.display_name),
    }
}

/// `stored` with every chip token replaced by the chip's content, in one pass.
/// A start sentinel that opens no known token is kept as it is.
pub(super) fn expand_chip_tokens(stored: &str, chips: &[PasteChip], capacity: usize) -> String {
    if chips.is_empty() {
        return stored.to_string();
    }
    let mut out = String::with_capacity(capacity);
    let mut rest = stored;
    while let Some(pos) = rest.find(PASTE_CHIP_SENTINEL_START) {
        out.push_str(rest.get(..pos).unwrap_or_default());
        let tail = rest.get(pos..).unwrap_or_default();
        if let Some(chip) = chips.iter().find(|chip| tail.starts_with(&chip.token)) {
            out.push_str(&chip.content);
            rest = tail.get(chip.token.len()..).unwrap_or_default();
        } else {
            out.push(PASTE_CHIP_SENTINEL_START);
            rest = tail.get(PASTE_CHIP_SENTINEL_START.len_utf8()..).unwrap_or_default();
        }
    }
    out.push_str(rest);
    out
}

impl TuiInput {
    /// The token of text chip `id`.
    pub(super) fn paste_chip_token(id: usize) -> String {
        format!("{PASTE_CHIP_SENTINEL_START}{CHIP_TOKEN_NAMESPACE}{id}{PASTE_CHIP_SENTINEL_END}")
    }

    /// The token of image chip `id` (its own number space, in the same
    /// token name space as text chips).
    fn image_chip_token(id: usize) -> String {
        format!("{PASTE_CHIP_SENTINEL_START}{CHIP_TOKEN_NAMESPACE}i{id}{PASTE_CHIP_SENTINEL_END}")
    }

    /// Insert one chip per image at the cursor. A chip shows its label and
    /// one trailing space, which belong to the chip: one Backspace (or
    /// Delete) removes both, as for a text chip. It expands to the label and
    /// a live `[IMAGE:<stored copy>]` marker plus that space, so the label
    /// stays in the text the model reads and the multimodal path turns the
    /// marker into the image. Images that no longer fit the draft cap are
    /// left out and `truncated` is set.
    pub fn insert_image_chips(&mut self, images: &[PreparedImage]) {
        for image in images {
            self.snap_cursor_after_chip();
            let id = self.next_image_chip_id;
            let label = image_chip_label(id, image);
            let content = format!("{label} [IMAGE:{}] ", image.stored_path);
            if self.byte_len().saturating_add(content.len()) > INPUT_MAX_BYTES {
                self.truncated = true;
                return;
            }
            self.next_image_chip_id = self.next_image_chip_id.saturating_add(1);
            let token = Self::image_chip_token(id);
            self.paste_chips.push(PasteChip {
                token: token.clone(),
                placeholder: format!("{label} "),
                content,
            });
            self.insert_chip_token(&token);
        }
    }

    /// Put back a message that was not sent: into the draft when it is
    /// empty, as the user had it before Enter (its chips as chips, from the
    /// history entry Enter recorded for it; plain text when no entry holds
    /// it); otherwise the draft the user is typing stays, and the message is
    /// already in the input history. Returns whether it went into the draft.
    pub fn restore_unsent(&mut self, text: &str) -> bool {
        let recorded = self.history.iter().rposition(|entry| entry.text.trim() == text.trim());
        if !self.is_empty() {
            if recorded.is_none() {
                self.record_history(text.to_string());
            }
            return false;
        }
        match recorded {
            Some(pos) => self.load_history_entry(pos),
            None => self.set_text(text),
        }
        self.clear_navigation_state();
        true
    }

    /// Whether `typed` is exactly the text right before the cursor, on the
    /// cursor's line (typed characters hold no line break and no chip).
    pub(crate) fn typed_tail_matches(&self, typed: &str) -> bool {
        let (line_idx, offset) = self.cursor;
        self.lines
            .get(line_idx)
            .and_then(|line| line.get(..offset))
            .is_some_and(|before| before.ends_with(typed))
    }

    /// Drop the chips whose token is no longer in the draft (after an edit
    /// that removed a range of text), so the hidden text is not sent and the
    /// size accounting stays exact.
    pub(super) fn reconcile_chips(&mut self) {
        if self.paste_chips.is_empty() {
            return;
        }
        let lines = &self.lines;
        self.paste_chips
            .retain(|chip| lines.iter().any(|line| line.contains(&chip.token)));
    }

    /// Insert `text` (already normalised, guarded and made inert) as a folded
    /// chip at the cursor. Text over the draft cap is cut at a character
    /// boundary and `truncated` is set.
    pub(super) fn insert_folded_paste(&mut self, text: &str) {
        self.snap_cursor_after_chip();
        let remaining = INPUT_MAX_BYTES.saturating_sub(self.byte_len());
        if remaining == 0 {
            self.truncated = true;
            return;
        }
        let content = if text.len() > remaining {
            self.truncated = true;
            clamp_str_to_byte_len(text, remaining).to_string()
        } else {
            text.to_string()
        };
        if content.is_empty() {
            return;
        }
        let id = self.next_paste_chip_id;
        self.next_paste_chip_id = self.next_paste_chip_id.saturating_add(1);
        let token = Self::paste_chip_token(id);
        let placeholder = text_chip_placeholder(id, &content);
        self.paste_chips.push(PasteChip {
            token: token.clone(),
            placeholder,
            content,
        });
        self.insert_chip_token(&token);
    }

    /// Push a submitted draft onto the history ring, with the draft itself
    /// when it held chips.
    pub(super) fn record_submitted_draft(&mut self, text: String) {
        let draft = (!self.paste_chips.is_empty()).then(|| self.draft_snapshot());
        self.record_history_entry(HistoryEntry { text, draft });
    }

    /// Show history entry `pos` in the draft: its chips when it kept them,
    /// else its text.
    pub(super) fn load_history_entry(&mut self, pos: usize) {
        let Some(entry) = self.history.get(pos).cloned() else {
            return;
        };
        match entry.draft {
            Some(draft) => self.restore_draft_snapshot(draft),
            None => self.set_text(&entry.text),
        }
    }
}
