//! Credentials written after a secret word and whitespace, without `=` or `:`
//! (`token abc123zz`, `password Summer2024x`, `api key 0123abcd4567`).
//!
//! The pair scanner only sees `name = value` and `name: value`; in prose a
//! credential often follows its word directly. Prose uses the same words for
//! other things ("the token count", "secret sauce"), so the value decides:
//! only a value with a credential's shape ([`looks_like_a_spaced_credential`])
//! is masked, and only the value, never the word.

use regex::Regex;
use std::ops::Range;
use std::sync::LazyLock;

/// A secret word, whitespace on one line, then a run of the token alphabet
/// that does not start with `=` or `.` (so `token = compute()` stays a pair
/// for the pair scanner): capture 1 is the candidate value. The word must not
/// continue a word on its left (`mytoken`), though `auth_token` counts.
/// `bearer` is not listed: a bare `Bearer` already masks the next word at any
/// length.
static SPACED_CREDENTIAL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^a-z0-9])(?:token|secret|password|passwd|passphrase|api[ _-]?key|apikey)[ \t]+([a-z0-9+/_-][a-z0-9+/=_.-]*)",
    )
    .ok()
});

/// The shortest value masked after a secret word.
const MIN_LEN: usize = 8;

/// The shortest value masked on its alphabet alone (hex or base64 without a
/// letter-digit mix).
const MIN_ENCODED_LEN: usize = 16;

/// Whether a value after a secret word looks like a credential rather than a
/// word: at least [`MIN_LEN`] characters, not a path (`/`), and either both
/// letters and digits (`abc123zz`), or [`MIN_ENCODED_LEN`]+ characters that
/// are all hex digits or carry base64 punctuation with mixed-case letters.
/// `count`, `rotation`, `sauce`, `hunter2` (too short) and `2048` are not
/// credentials.
pub(super) fn looks_like_a_spaced_credential(value: &str) -> bool {
    if value.len() < MIN_LEN || value.starts_with('/') {
        return false;
    }
    let letter = value.bytes().any(|byte| byte.is_ascii_alphabetic());
    let digit = value.bytes().any(|byte| byte.is_ascii_digit());
    if letter && digit {
        return true;
    }
    if value.len() < MIN_ENCODED_LEN {
        return false;
    }
    let hex = value.bytes().all(|byte| byte.is_ascii_hexdigit());
    let base64 = value.bytes().any(|byte| matches!(byte, b'+' | b'/' | b'='))
        && value.bytes().any(|byte| byte.is_ascii_uppercase())
        && value.bytes().any(|byte| byte.is_ascii_lowercase());
    hex || base64
}

/// Push the span of every credential-shaped value after a secret word.
/// Trailing sentence punctuation (`.`, `-`) is not part of the value.
pub(super) fn spaced_credential_spans(text: &str, spans: &mut Vec<Range<usize>>) {
    let Some(pattern) = SPACED_CREDENTIAL.as_ref() else {
        return;
    };
    #[cfg(test)]
    super::record_redaction_work(text.len());
    for value in pattern.captures_iter(text).filter_map(|captures| captures.get(1)) {
        #[cfg(test)]
        super::record_redaction_work(value.len());
        let trimmed = value.as_str().trim_end_matches(['.', '-']);
        if looks_like_a_spaced_credential(trimmed) {
            spans.push(value.start()..value.start() + trimmed.len());
        }
    }
}
