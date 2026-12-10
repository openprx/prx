//! Secret-redacting, middle-eliding formatter for public component error summaries.

use crate::security::redaction::redact_secrets;

pub(super) const PUBLIC_SUMMARY_CHAR_BUDGET: usize = 200;
const OPENING_SEGMENT_CHARS: usize = 80;
const MIDDLE_SPLICE_MARKER: &str = " ... ";
const ENDPOINT_SCAN_WINDOW_CHARS: usize = 4096;

/// Scrub control characters and secrets from `raw_text` and cap its length while
/// preserving both the leading context and the trailing root-cause message.
#[must_use]
pub(super) fn scrub_public_error(raw_text: &str) -> String {
    let single_line: String = raw_text
        .chars()
        .map(|codepoint| if codepoint.is_control() { ' ' } else { codepoint })
        .collect();
    let trimmed = single_line.trim();

    let pre_redaction = clip_middle(trimmed, ENDPOINT_SCAN_WINDOW_CHARS * 2, ENDPOINT_SCAN_WINDOW_CHARS);
    let redacted = redact_secrets(&pre_redaction);
    clip_middle(&redacted, PUBLIC_SUMMARY_CHAR_BUDGET, OPENING_SEGMENT_CHARS)
}

fn clip_middle(text: &str, max_total_chars: usize, leading_chars: usize) -> String {
    let total_chars = text.chars().count();
    if total_chars <= max_total_chars {
        return text.to_owned();
    }

    let marker_chars = MIDDLE_SPLICE_MARKER.chars().count();
    let trailing_chars = max_total_chars
        .saturating_sub(leading_chars)
        .saturating_sub(marker_chars);
    let prefix: String = text.chars().take(leading_chars).collect();
    let suffix_offset = total_chars.saturating_sub(trailing_chars);
    let suffix: String = text.chars().skip(suffix_offset).collect();
    format!("{prefix}{MIDDLE_SPLICE_MARKER}{suffix}")
}
