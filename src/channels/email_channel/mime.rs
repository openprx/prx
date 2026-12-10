//! MIME body extraction, HTML tag stripping, and outbound subject parsing.

use crate::channels::traits::SendMessage;
use mail_parser::{Message as ParsedMime, MessageParser, MimeHeaders};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const DEFAULT_OUTBOUND_SUBJECT: &str = "OpenPRX Message";
const FALLBACK_EMPTY_BODY: &str = "(no readable content)";
const FALLBACK_MISSING_SUBJECT: &str = "(no subject)";

#[derive(Debug, Clone)]
pub(super) struct ExtractedEnvelope {
    pub(super) message_id: String,
    pub(super) sender_address: String,
    pub(super) formatted_content: String,
    pub(super) unix_timestamp: u64,
}

/// Remove HTML markup tags (`<...>`) and stray closing angle brackets, then
/// collapse runs of whitespace into single ASCII spaces.
pub(super) fn strip_html_tags(raw_html: &str) -> String {
    let mut plain = String::with_capacity(raw_html.len());
    let mut inside_tag = false;

    for ch in raw_html.chars() {
        if ch == '<' {
            inside_tag = true;
        } else if ch == '>' {
            inside_tag = false;
        } else if !inside_tag {
            plain.push(ch);
        }
    }

    let mut collapsed = String::with_capacity(plain.len());
    for token in plain.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(token);
    }
    collapsed
}

/// Resolve the outbound email `(subject, body)` pair from [`SendMessage`].
pub(super) fn split_outbound_subject_and_body(message: &SendMessage) -> (&str, &str) {
    if let Some(explicit) = message.subject.as_deref() {
        return (explicit, message.content.as_str());
    }
    if let Some(after_header) = message.content.strip_prefix("Subject: ") {
        if let Some((subject_line, body_tail)) = after_header.split_once('\n') {
            return (subject_line, body_tail.trim());
        }
    }
    (DEFAULT_OUTBOUND_SUBJECT, message.content.as_str())
}

/// Parse an RFC 822 / MIME byte buffer into an [`ExtractedEnvelope`].
pub(super) fn decode_rfc822_message(raw_bytes: &[u8]) -> Option<ExtractedEnvelope> {
    let mime = MessageParser::default().parse(raw_bytes)?;
    let sender_address = sender_from_mime(&mime);
    let subject = mime.subject().unwrap_or(FALLBACK_MISSING_SUBJECT);
    let body = readable_body_from_mime(&mime);
    let formatted_content = format!("Subject: {subject}\n\n{body}");
    let message_id = mime
        .message_id()
        .map(str::to_string)
        .unwrap_or_else(|| format!("gen-{}", Uuid::new_v4()));
    let unix_timestamp = timestamp_from_mime(&mime);

    Some(ExtractedEnvelope {
        message_id,
        sender_address,
        formatted_content,
        unix_timestamp,
    })
}

fn sender_from_mime(mime: &ParsedMime<'_>) -> String {
    mime.from()
        .and_then(|addrs| addrs.first())
        .and_then(|first| first.address())
        .map(str::to_string)
        .unwrap_or_else(|| "unknown".to_string())
}

fn readable_body_from_mime(mime: &ParsedMime<'_>) -> String {
    if let Some(plain_part) = mime.body_text(0) {
        let trimmed = plain_part.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(html_part) = mime.body_html(0) {
        let stripped = strip_html_tags(html_part.as_ref());
        if !stripped.is_empty() {
            return stripped;
        }
    }
    for attachment in mime.attachments() {
        let is_text = MimeHeaders::content_type(attachment).is_some_and(|ct| ct.ctype() == "text");
        if is_text {
            if let Ok(utf8_body) = std::str::from_utf8(attachment.contents()) {
                let filename = MimeHeaders::attachment_name(attachment).unwrap_or("file");
                return format!("[Attachment: {filename}]\n{utf8_body}");
            }
        }
    }
    FALLBACK_EMPTY_BODY.to_string()
}

fn timestamp_from_mime(mime: &ParsedMime<'_>) -> u64 {
    if let Some(dt) = mime.date() {
        let maybe_utc = chrono::NaiveDate::from_ymd_opt(i32::from(dt.year), u32::from(dt.month), u32::from(dt.day))
            .and_then(|day| day.and_hms_opt(u32::from(dt.hour), u32::from(dt.minute), u32::from(dt.second)));
        return maybe_utc
            .and_then(|naive| u64::try_from(naive.and_utc().timestamp()).ok())
            .unwrap_or(0);
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_html_tags_handles_nested_attributes_and_malformed_markup() {
        assert_eq!(strip_html_tags("<p>Hello</p>"), "Hello");
        assert_eq!(
            strip_html_tags("<div>\n  <p>Hello <strong>World</strong></p>\n</div>"),
            "Hello World"
        );
        assert_eq!(strip_html_tags("<a href=\"https://example.org\">Portal</a>"), "Portal");
        assert_eq!(strip_html_tags("LineA<br/>LineB"), "LineALineB");
        assert_eq!(strip_html_tags("<p>Unclosed"), "Unclosed");
        assert_eq!(strip_html_tags("Text>with>brackets"), "Textwithbrackets");
        assert_eq!(strip_html_tags("<span>&lt;literal&gt;</span>"), "&lt;literal&gt;");
        assert_eq!(strip_html_tags(""), "");
    }

    #[test]
    fn split_outbound_subject_prefers_explicit_then_inline_header_then_default() {
        let with_explicit = SendMessage::with_subject("Body payload", "prx_user@example.org", "Alert");
        assert_eq!(
            split_outbound_subject_and_body(&with_explicit),
            ("Alert", "Body payload")
        );

        let with_inline = SendMessage::new("Subject: Daily Digest\n\nAll checks passed.", "prx_user@example.org");
        assert_eq!(
            split_outbound_subject_and_body(&with_inline),
            ("Daily Digest", "All checks passed.")
        );

        let plain = SendMessage::new("Quick update", "prx_user@example.org");
        assert_eq!(
            split_outbound_subject_and_body(&plain),
            ("OpenPRX Message", "Quick update")
        );
    }

    #[test]
    fn decode_rfc822_message_extracts_headers_and_html_fallback() {
        let raw = concat!(
            "From: PRXOperator <operator@example.org>\r\n",
            "To: bot@example.org\r\n",
            "Subject: Status Check\r\n",
            "Message-ID: <msg-42@example.org>\r\n",
            "Date: Wed, 10 Dec 2026 08:30:00 +0000\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<html><body><p>System <b>ready</b></p></body></html>\r\n"
        );
        let parsed = decode_rfc822_message(raw.as_bytes()).expect("test: valid RFC822 message parses");
        assert_eq!(parsed.sender_address, "operator@example.org");
        assert_eq!(parsed.message_id, "msg-42@example.org");
        assert_eq!(parsed.formatted_content, "Subject: Status Check\n\nSystem ready");
        assert!(
            parsed.unix_timestamp > 0,
            "RFC822 date should convert to positive epoch"
        );
    }
}
