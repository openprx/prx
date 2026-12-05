//! A user message in the transcript pane: image markers shown as their
//! labels, and a long message folded to its first rows.
//!
//! This is a render-time view, so it applies to every source of a user line
//! (the echo, the admitted turn, a restored session). The `Ctrl+O`
//! transcript viewer shows the raw text, unfolded.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::borrow::Cow;
use unicode_width::UnicodeWidthChar;

/// A user message of more rows than this is folded.
const USER_MESSAGE_FOLD_ABOVE_ROWS: usize = 12;
/// Rows a folded user message keeps.
const USER_MESSAGE_FOLD_KEPT_ROWS: usize = 8;

/// The opening of a live image marker, as the multimodal parser reads it.
const IMAGE_MARKER_OPENING: &str = "[IMAGE:";

/// Push the rows of one user message: `> ` and its first row, the other rows
/// indented two cells, and for a message of more than 12 rows only the first
/// 8 plus a dim `… N more lines · M lines, C chars total` row, where M and C
/// count the whole message as shown.
pub(super) fn push_user_message<'a>(lines: &mut Vec<Line<'a>>, content: &'a str, ascii: bool) {
    push_user_message_for_width(lines, content, u16::MAX, ascii);
}

pub(super) fn push_user_message_for_width<'a>(lines: &mut Vec<Line<'a>>, content: &'a str, width: u16, ascii: bool) {
    let wrap_body_width = (4..u16::MAX)
        .contains(&width)
        .then(|| usize::from(width).saturating_sub(2).max(1));
    match user_text_for_display(content) {
        Cow::Borrowed(text) => push_rows(lines, text, text.lines().map(Cow::Borrowed), wrap_body_width, ascii),
        Cow::Owned(text) => {
            push_rows(
                lines,
                &text,
                text.lines().map(|row| Cow::Owned(row.to_string())),
                wrap_body_width,
                ascii,
            );
        }
    }
    lines.push(Line::from(""));
}

fn push_rows<'a>(
    lines: &mut Vec<Line<'a>>,
    text: &str,
    rows: impl Iterator<Item = Cow<'a, str>>,
    wrap_body_width: Option<usize>,
    ascii: bool,
) {
    let total_rows = text.lines().count();
    let kept = if total_rows > USER_MESSAGE_FOLD_ABOVE_ROWS {
        USER_MESSAGE_FOLD_KEPT_ROWS
    } else {
        total_rows
    };
    let rows = rows.take(kept);
    // Claude Code style: `> ` prompt in dim gray (no bold), content in the
    // default foreground on the same row; continuation rows are indented two
    // cells to align under the first character after the prompt.
    // Pre-wrapping into `width - 2` display-width slices keeps Row 0 within
    // `width` cells so ratatui never breaks at the ASCII space in `> ` before
    // a long CJK or unspaced run.
    let mut emitted_any = false;
    for row in rows {
        match (row, wrap_body_width) {
            (Cow::Borrowed(borrowed), Some(body_width)) => {
                for slice in split_display_slices(borrowed, body_width) {
                    push_visual_user_slice(lines, Cow::Borrowed(slice), !emitted_any);
                    emitted_any = true;
                }
            }
            (Cow::Owned(owned), Some(body_width)) => {
                for slice in split_display_slices(&owned, body_width) {
                    push_visual_user_slice(lines, Cow::Owned(slice.to_string()), !emitted_any);
                    emitted_any = true;
                }
            }
            (unwrapped, None) => {
                push_visual_user_slice(lines, unwrapped, !emitted_any);
                emitted_any = true;
            }
        }
    }
    if !emitted_any {
        push_visual_user_slice(lines, Cow::Borrowed(""), true);
    }
    if kept < total_rows {
        let hidden = total_rows.saturating_sub(kept);
        // The whole sent message: its rows as `str::lines` counts them (a
        // trailing newline opens no row) and its characters.
        let chars = text.chars().count();
        let (ellipsis, separator) = if ascii { ("...", "-") } else { ("\u{2026}", "\u{b7}") };
        let hidden_str = hidden.to_string();
        let total_str = total_rows.to_string();
        let chars_str = chars.to_string();
        let key = if hidden == 1 {
            "chat.user.folded_one"
        } else {
            "chat.user.folded_other"
        };
        lines.push(Line::from(Span::styled(
            crate::i18n::tr_args(
                key,
                &[
                    ("ellipsis", ellipsis),
                    ("hidden", &hidden_str),
                    ("sep", separator),
                    ("total", &total_str),
                    ("chars", &chars_str),
                ],
            ),
            Style::default().fg(Color::DarkGray),
        )));
    }
}

/// `content` as the transcript shows it: a live `[IMAGE:...]` marker right
/// after an `[Image #N ...]` label is hidden (the label already says what it
/// is), and any other live marker is shown as `[image: <file name>]`. A
/// marker with no payload, or only dots, is not live and stays as written.
pub(super) fn user_text_for_display(content: &str) -> Cow<'_, str> {
    if !content.contains(IMAGE_MARKER_OPENING) {
        return Cow::Borrowed(content);
    }
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(start) = rest.find(IMAGE_MARKER_OPENING) {
        let after = rest
            .get(start.saturating_add(IMAGE_MARKER_OPENING.len())..)
            .unwrap_or_default();
        let Some(end) = after.find(']') else {
            break;
        };
        let head = rest.get(..start).unwrap_or_default();
        let payload = after.get(..end).unwrap_or_default().trim();
        let marker = rest
            .get(
                start
                    ..start
                        .saturating_add(IMAGE_MARKER_OPENING.len())
                        .saturating_add(end)
                        .saturating_add(1),
            )
            .unwrap_or_default();
        if payload.is_empty() || payload.chars().all(|ch| ch == '.' || ch == '\u{2026}') {
            out.push_str(head);
            out.push_str(marker);
        } else if follows_image_label(head) {
            out.push_str(head.strip_suffix(' ').unwrap_or(head));
        } else {
            out.push_str(head);
            let name = std::path::Path::new(payload)
                .file_name()
                .map_or_else(|| payload.to_string(), |name| name.to_string_lossy().into_owned());
            out.push_str(&crate::i18n::tr_args("chat.user.image_badge", &[("name", &name)]));
        }
        rest = after.get(end.saturating_add(1)..).unwrap_or_default();
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Whether `head` ends with an `[Image #...]` label, optionally followed by
/// one space.
fn follows_image_label(head: &str) -> bool {
    let head = head.strip_suffix(' ').unwrap_or(head);
    head.ends_with(']')
        && head
            .rfind('[')
            .and_then(|open| head.get(open..))
            .is_some_and(|label| label.starts_with("[Image #"))
}

fn push_visual_user_slice<'a>(lines: &mut Vec<Line<'a>>, slice: Cow<'a, str>, is_first: bool) {
    if is_first {
        lines.push(Line::from(vec![
            Span::styled("> ", Style::default().fg(Color::DarkGray)),
            Span::raw(slice),
        ]));
    } else {
        lines.push(Line::from(vec![Span::raw("  "), Span::raw(slice)]));
    }
}

fn split_display_slices(row: &str, body_width: usize) -> Vec<&str> {
    let body_width = body_width.max(1);
    if row.is_empty() {
        return vec![""];
    }
    let mut slices = Vec::new();
    let mut start = 0usize;
    let mut cols = 0usize;
    for (idx, ch) in row.char_indices() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cols > 0 && cols.saturating_add(ch_width) > body_width {
            if let Some(slice) = row.get(start..idx) {
                slices.push(slice);
            }
            start = idx;
            cols = 0;
        }
        cols = cols.saturating_add(ch_width);
    }
    if let Some(slice) = row.get(start..) {
        slices.push(slice);
    }
    if slices.is_empty() {
        slices.push("");
    }
    slices
}
