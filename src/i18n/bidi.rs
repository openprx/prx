//! Bidirectional text isolation and directional control stripping aligned with Ramflux.

use super::locale::{Direction, LocaleId};

const LRI: char = '\u{2066}';
const FSI: char = '\u{2068}';
const PDI: char = '\u{2069}';

#[must_use]
const fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

#[must_use]
const fn is_rtl_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{0590}'..='\u{05FF}'
            | '\u{0600}'..='\u{06FF}'
            | '\u{0750}'..='\u{077F}'
            | '\u{08A0}'..='\u{08FF}'
            | '\u{FB50}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFF}'
    )
}

/// Remove all Unicode bidirectional control characters from untrusted text.
#[must_use]
pub fn strip_controls(text: &str) -> String {
    if !text.chars().any(is_bidi_control) {
        return text.to_string();
    }
    text.chars().filter(|ch| !is_bidi_control(*ch)).collect()
}

/// Force an identifier, URL, path, or code token to render strictly left-to-right.
#[must_use]
pub fn ltr(text: &str) -> String {
    let clean = strip_controls(text);
    format!("{LRI}{clean}{PDI}")
}

/// Isolate an interpolated message argument when active locale is RTL or the
/// argument itself contains RTL / directional control characters.
/// Leaves ordinary LTR text in LTR locales untouched.
#[must_use]
pub fn argument(text: &str, locale: LocaleId) -> String {
    let has_control = text.chars().any(is_bidi_control);
    let has_rtl = text.chars().any(is_rtl_char);
    if locale.direction() == Direction::Ltr && !has_control && !has_rtl {
        return text.to_string();
    }
    let clean = strip_controls(text);
    format!("{FSI}{clean}{PDI}")
}
