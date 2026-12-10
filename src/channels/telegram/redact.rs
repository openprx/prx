//! Token redaction and bounded diagnostic formatting for Telegram Bot API calls.

use std::borrow::Cow;
use std::error::Error as StdError;

/// Placeholder substituted for bot credentials and sensitive URL paths in logs/errors.
pub(super) const REDACTED_MARKER: &str = "[REDACTED]";
/// Maximum character length retained from any Bot API error payload or transport message.
pub(super) const MAX_DIAGNOSTIC_CHARS: usize = 512;
/// Suffix appended whenever diagnostic output exceeds [`MAX_DIAGNOSTIC_CHARS`].
pub(super) const TRUNCATED_SUFFIX: &str = "… [truncated]";

/// Scrub every occurrence of `bot_token` from `raw_text` before bounding its length.
///
/// Redaction always runs prior to truncation so a length cut can never leave a partial
/// token prefix exposed at the end of a diagnostic string.
pub(super) fn scrub_diagnostic(bot_token: &str, raw_text: &str) -> String {
    let scrubbed: Cow<'_, str> = if bot_token.is_empty() {
        Cow::Borrowed(raw_text)
    } else {
        Cow::Owned(raw_text.replace(bot_token, REDACTED_MARKER))
    };

    let mut iter = scrubbed.chars();
    let mut bounded: String = iter.by_ref().take(MAX_DIAGNOSTIC_CHARS).collect();
    if iter.next().is_some() {
        bounded.push_str(TRUNCATED_SUFFIX);
    }
    bounded
}

/// Convert a `reqwest::Error` into an `anyhow::Error` stripped of its request URL
/// and scrubbed of any echoed `bot_token` across its entire error-source chain.
pub(super) fn scrub_reqwest_error(bot_token: &str, err: reqwest::Error) -> anyhow::Error {
    let url_stripped = err.without_url();
    let mut chain_summary = url_stripped.to_string();
    let mut cursor = StdError::source(&url_stripped);
    while let Some(cause) = cursor {
        chain_summary.push_str(": ");
        chain_summary.push_str(&cause.to_string());
        cursor = cause.source();
    }
    anyhow::anyhow!(scrub_diagnostic(bot_token, &chain_summary))
}

/// Render a media URL as `scheme://host/[REDACTED]` for safe logging.
///
/// Drops credentials, path segments (which may carry `/file/bot<TOKEN>/...`),
/// query strings, and fragments. Non-URL strings are replaced wholesale with [`REDACTED_MARKER`].
pub(super) fn redact_url_origin_only(candidate: &str) -> String {
    let Ok(parsed) = reqwest::Url::parse(candidate) else {
        return REDACTED_MARKER.to_string();
    };
    parsed.host_str().map_or_else(
        || format!("{}:{REDACTED_MARKER}", parsed.scheme()),
        |host| format!("{}://{host}/{REDACTED_MARKER}", parsed.scheme()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_SECRET: &str = "987654321:AAFakeSecretTokenForUnitTest_XYZ987";

    #[test]
    fn scrub_diagnostic_masks_repeated_tokens_and_truncates_safely() {
        let repeated = format!("call /bot{SAMPLE_SECRET}/getMe then /bot{SAMPLE_SECRET}/sendMessage");
        let cleaned = scrub_diagnostic(SAMPLE_SECRET, &repeated);
        assert!(
            !cleaned.contains(SAMPLE_SECRET),
            "raw token must not survive: {cleaned}"
        );
        assert_eq!(cleaned.matches(REDACTED_MARKER).count(), 2);

        let boundary_straddling = format!(
            "{}{SAMPLE_SECRET}{}",
            "ü".repeat(MAX_DIAGNOSTIC_CHARS - 4),
            "ü".repeat(40)
        );
        let clipped = scrub_diagnostic(SAMPLE_SECRET, &boundary_straddling);
        assert!(
            !clipped.contains("AAFakeSecret"),
            "partial token must never remain at truncation boundary: {clipped}"
        );
        assert!(clipped.ends_with(TRUNCATED_SUFFIX));
        assert_eq!(
            clipped.chars().count(),
            MAX_DIAGNOSTIC_CHARS + TRUNCATED_SUFFIX.chars().count()
        );

        assert_eq!(
            scrub_diagnostic(SAMPLE_SECRET, "Bad Request: chat not found"),
            "Bad Request: chat not found"
        );
    }

    #[test]
    fn redact_url_origin_only_hides_paths_userinfo_queries_and_raw_tokens() {
        let tg_file = format!("https://api.telegram.org/file/bot{SAMPLE_SECRET}/photos/img.jpg");
        assert_eq!(redact_url_origin_only(&tg_file), "https://api.telegram.org/[REDACTED]");

        let signed = format!("https://op:{SAMPLE_SECRET}@cdn.example.org/asset.png?sig={SAMPLE_SECRET}#frag");
        assert_eq!(redact_url_origin_only(&signed), "https://cdn.example.org/[REDACTED]");

        assert_eq!(redact_url_origin_only(SAMPLE_SECRET), "[REDACTED]");
    }
}
