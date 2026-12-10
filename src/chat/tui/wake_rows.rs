//! Messages that wake a turn (a mailbox message from another session, a
//! scheduled result) drawn as their own row, not as text the user typed.
//!
//! Display only: the stored user row and what the model receives keep the
//! raw `[message from <sender>]` form, and the `Ctrl+O` transcript viewer
//! shows it unchanged.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

/// The opening of a message another session or a scheduler delivered.
const WAKE_PREFIX: &str = "[message from ";

/// The opening of a scheduled result body.
const SCHEDULED_PREFIX: &str = "[Scheduled result] ";

/// Body rows shown under the row; the rest is in the transcript viewer.
const WAKE_PREVIEW_MAX_LINES: usize = 3;

/// Characters of a session id kept in a sender label.
const SESSION_ID_SHORT_CHARS: usize = 9;

/// The glyph of a row that is neither the user nor the assistant.
pub(super) const fn system_glyph(ascii: bool) -> &'static str {
    if ascii { "#" } else { "\u{25C6}" }
}

/// A readable sender: `xin` for the scheduler, a shortened session id with
/// its agent for another session (`chat-cahe… (main)`).
fn sender_label(raw: &str, ascii: bool) -> String {
    let (address, agent) = raw.rsplit_once('/').unwrap_or((raw, ""));
    let kind = address.split(':').next().unwrap_or(address);
    if kind == "xin" || kind == "cron" {
        return kind.to_owned();
    }
    let id = address.rsplit(':').next().unwrap_or(address);
    let ellipsis = if ascii { "..." } else { "\u{2026}" };
    let short = if id.chars().count() > SESSION_ID_SHORT_CHARS {
        format!(
            "{}{ellipsis}",
            id.chars().take(SESSION_ID_SHORT_CHARS).collect::<String>()
        )
    } else {
        id.to_owned()
    };
    if agent.is_empty() {
        short
    } else {
        format!("{short} ({agent})")
    }
}

/// Lines of a delivered body that carry nothing for a reader: blank lines,
/// empty `stdout:` / `stderr:` headers, the repeated exit status and the
/// store's transcript reference.
fn is_noise_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty()
        || matches!(trimmed, "stdout:" | "stderr:")
        || trimmed.starts_with("status=")
        || (trimmed.starts_with("(transcript ") && trimmed.ends_with(')'))
}

/// `HH:MM` of an RFC 3339 time, as written.
fn clock_of(timestamp: &str) -> Option<&str> {
    let (_, time) = timestamp.split_once('T')?;
    time.get(..5)
}

/// Push a wake message as its own row. Returns `false` when `content` is not
/// one, so the caller draws an ordinary user row.
pub(super) fn push_wake_message(lines: &mut Vec<Line<'_>>, content: &str, ascii: bool) -> bool {
    let Some(rest) = content.strip_prefix(WAKE_PREFIX) else {
        return false;
    };
    let Some((sender, body)) = rest.split_once(']') else {
        return false;
    };
    let sender = sender_label(sender, ascii);
    let separator = if ascii { " | " } else { " \u{00B7} " };
    let mut body_lines = body.lines().filter(|line| !is_noise_line(line));
    let (head, trailing) = match body_lines.next() {
        Some(first) if first.trim_start().starts_with(SCHEDULED_PREFIX) => {
            // `[Scheduled result] <name> finished at <time>:`
            let text = first
                .trim_start()
                .trim_start_matches(SCHEDULED_PREFIX)
                .trim_end_matches(':');
            let (what, clock) = text
                .rsplit_once(" at ")
                .map_or((text, None), |(what, at)| (what, clock_of(at.trim())));
            let mut head = format!("{sender}{separator}{what}");
            if let Some(summary) = body_lines.next() {
                head.push_str(separator);
                head.push_str(summary.trim());
            }
            (head, clock.map(str::to_owned))
        }
        Some(first) => (
            crate::i18n::tr_args(
                "chat.wake.message_from_body",
                &[("sender", &sender), ("sep", separator), ("body", first.trim())],
            ),
            None,
        ),
        None => (
            crate::i18n::tr_args("chat.wake.message_from", &[("sender", &sender)]),
            None,
        ),
    };
    let mut row = vec![
        Span::styled(
            format!("{} ", system_glyph(ascii)),
            Style::default().fg(super::status_style::emerald()),
        ),
        Span::styled(head, Style::default().add_modifier(Modifier::DIM)),
    ];
    if let Some(clock) = trailing {
        row.push(Span::styled(
            format!("  {clock}"),
            Style::default().fg(super::status_style::context()),
        ));
    }
    lines.push(Line::from(row));
    let rest: Vec<&str> = body_lines.collect();
    let pipe = if ascii { "| " } else { "\u{2502} " };
    for text in rest.iter().take(WAKE_PREVIEW_MAX_LINES) {
        lines.push(Line::from(Span::styled(
            format!("    {pipe}{}", text.trim_end()),
            Style::default().fg(super::status_style::context()),
        )));
    }
    let hidden = rest.len().saturating_sub(WAKE_PREVIEW_MAX_LINES);
    if hidden > 0 {
        let ellipsis = if ascii { "..." } else { "\u{2026}" };
        let count = hidden.to_string();
        let key = if hidden == 1 {
            "chat.wake.more_lines_one"
        } else {
            "chat.wake.more_lines_other"
        };
        lines.push(Line::from(Span::styled(
            crate::i18n::tr_args(key, &[("ellipsis", ellipsis), ("count", &count)]),
            Style::default().fg(super::status_style::context()),
        )));
    }
    lines.push(Line::from(""));
    true
}
