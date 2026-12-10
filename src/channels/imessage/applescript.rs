//! Recipient validation, AppleScript literal escaping, and `osascript` execution for iMessage.

use anyhow::{Result, bail};

const MIN_E164_DIGITS: usize = 7;
const MAX_E164_DIGITS: usize = 15;

/// Escape quotes, backslashes, line breaks, tabs, and strip raw control characters
/// before interpolating text into an `AppleScript` string literal.
pub(super) fn escape_applescript_literal(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ctrl if ctrl.is_control() => {}
            normal => out.push(normal),
        }
    }
    out
}

fn is_valid_phone_recipient(candidate: &str) -> bool {
    let Some(rest) = candidate.strip_prefix('+') else {
        return false;
    };
    if !rest.chars().all(|ch| ch.is_ascii_digit() || matches!(ch, ' ' | '-')) {
        return false;
    }
    let digit_count = rest.chars().filter(char::is_ascii_digit).count();
    (MIN_E164_DIGITS..=MAX_E164_DIGITS).contains(&digit_count)
}

fn is_valid_email_recipient(candidate: &str) -> bool {
    let Some((local_part, domain_part)) = candidate.split_once('@') else {
        return false;
    };
    if local_part.is_empty() || domain_part.is_empty() || domain_part.contains('@') {
        return false;
    }
    let valid_local = local_part
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-'));
    let valid_domain = domain_part.contains('.')
        && !domain_part.starts_with('.')
        && !domain_part.ends_with('.')
        && domain_part
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '-'));

    valid_local && valid_domain
}

/// Validate that an iMessage target is either an E.164-like phone number or an email handle.
pub(super) fn is_valid_recipient_handle(raw_target: &str) -> bool {
    let trimmed = raw_target.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    if trimmed.starts_with('+') {
        is_valid_phone_recipient(trimmed)
    } else {
        is_valid_email_recipient(trimmed)
    }
}

fn build_messages_send_script(escaped_recipient: &str, escaped_body: &str) -> String {
    format!(
        "tell application \"Messages\"\n    set activeAccount to 1st account whose service type = iMessage\n    set buddyRef to participant \"{escaped_recipient}\" of activeAccount\n    send \"{escaped_body}\" to buddyRef\nend tell"
    )
}

/// Validate and send an outbound iMessage via macOS `osascript`.
pub(super) async fn dispatch_imessage_applescript(recipient: &str, content: &str) -> Result<()> {
    if !is_valid_recipient_handle(recipient) {
        bail!("Invalid iMessage recipient: expected +<phone> or <user@domain> handle");
    }

    let safe_recipient = escape_applescript_literal(recipient.trim());
    let safe_body = escape_applescript_literal(content);
    let script_source = build_messages_send_script(&safe_recipient, &safe_body);

    let proc_out = tokio::process::Command::new("osascript")
        .arg("-e")
        .arg(&script_source)
        .kill_on_drop(true)
        .output()
        .await?;

    if !proc_out.status.success() {
        let err_text = String::from_utf8_lossy(&proc_out.stderr);
        bail!("osascript iMessage send failed: {err_text}");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applescript_escaper_neutralizes_quotes_backslashes_newlines_and_control_bytes() {
        assert_eq!(escape_applescript_literal(""), "");
        assert_eq!(escape_applescript_literal("plain ascii"), "plain ascii");
        assert_eq!(escape_applescript_literal("unicode 🦀 text"), "unicode 🦀 text");
        assert_eq!(escape_applescript_literal(r#"quote "here""#), r#"quote \"here\""#);
        assert_eq!(escape_applescript_literal(r"a\b\c"), r"a\\b\\c");
        assert_eq!(
            escape_applescript_literal("first\nsecond\r\nthird\tend"),
            "first\\nsecond\\r\\nthird\\tend"
        );
        assert_eq!(
            escape_applescript_literal("nul\0esc\x1bdel\x7fok"),
            "nulescdelok",
            "non-whitespace control bytes must be stripped"
        );

        let payload = r#"" & do shell script "uname -a" & ""#;
        let escaped = escape_applescript_literal(payload);
        assert_eq!(escaped, r#"\" & do shell script \"uname -a\" & \""#);
        let chars: Vec<char> = escaped.chars().collect();
        for (idx, ch) in chars.iter().copied().enumerate() {
            if ch == '"' {
                assert!(
                    idx > 0 && chars.get(idx - 1) == Some(&'\\'),
                    "every double quote in escaped literal must be preceded by a backslash (idx={idx})"
                );
            }
        }
    }

    #[test]
    fn recipient_validator_accepts_phones_and_emails_and_blocks_injection_vectors() {
        for valid in [
            "+1234567890",
            "+1 415 555 0100",
            "+1-415-555-0100",
            "+447911123456",
            "+81312345678",
            "  +15551234567  ",
            "prx_user@example.com",
            "first.last+tag@mail.example.org",
            "  operator@icloud.com  ",
        ] {
            assert!(
                is_valid_recipient_handle(valid),
                "expected valid iMessage handle: {valid}"
            );
        }

        for invalid in [
            "",
            "   ",
            "15551234567",
            "+123456",
            "+1234567890123456",
            "+1555123\" & quit",
            "no-at-symbol.example.com",
            "missing-domain@",
            "@missing-local.com",
            "local@no-tld",
            "two@@example.com",
            "bad<tag>@example.com",
            "user@example.com; rm -rf /",
            "user\0@example.com",
            "user\n@example.com",
            r#"" & do shell script "id" & ""#,
        ] {
            assert!(
                !is_valid_recipient_handle(invalid),
                "expected invalid iMessage handle to be rejected: {invalid:?}"
            );
        }
    }
}
