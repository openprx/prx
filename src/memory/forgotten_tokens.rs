//! The identifier-like tokens of a forgotten memory value, and the scrub of a
//! text against them.
//!
//! When a memory is forgotten, the SHA-256 digests of its value's qualifying
//! tokens are kept (never the value or a token itself). The text a context
//! switch summarizes, and the summary it stores or carries forward, are
//! scrubbed against those digests, so a forgotten code, id, key or long number
//! does not come back through a handoff note.
//!
//! The tokenizer is shared by both sides:
//!
//! - a *word* is a maximal run of characters that are Unicode alphanumeric,
//!   `-` or `_`;
//! - the candidates of a word are the word itself and each part of it split on
//!   `-` and `_`;
//! - a candidate is compared in Unicode lower case, and *qualifies* when it
//!   has at least [`MIN_TOKEN_CHARS`] characters and either contains at least
//!   one ASCII digit and one alphabetic character, or consists of ASCII digits
//!   only;
//! - its digest is the lowercase hex SHA-256 of its UTF-8 bytes.
//!
//! The scrub walks the words of a text left to right: a word whose own digest
//! is forgotten becomes [`FORGOTTEN_PLACEHOLDER`]; otherwise each forgotten part
//! of it does, and the separators stay. Every other character is kept as it
//! is, so the structure of the text (headings, bullets, lines) is unchanged.
//!
//! Limit: covered are identifier-like tokens (codes, ids, keys, numbers of six
//! or more digits) in the exact spelling of the forgotten value, in any letter
//! case. Not covered: values made of plain words only (a name, a phrase),
//! paraphrases, spelled-out or reformatted forms (`0b4c 4d3a`), tokens shorter
//! than six characters, sealed values of an encrypted scope (unreadable when
//! they are forgotten), the transcript itself and `transcript_history_lookup`
//! results, the live recent messages, and a handoff note written before the
//! forget (it is scrubbed only when it is folded or carried into a later note).

use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};

/// What replaces a forgotten token in a scrubbed text.
pub(crate) const FORGOTTEN_PLACEHOLDER: &str = "[forgotten]";

/// Shortest candidate, in characters, that qualifies as a token.
const MIN_TOKEN_CHARS: usize = 6;

/// The digests of every qualifying token of `text`.
pub(crate) fn qualifying_digests(text: &str) -> BTreeSet<String> {
    let mut digests = BTreeSet::new();
    for word in words(text) {
        if let Some(digest) = qualifying_digest(word) {
            digests.insert(digest);
        }
        if word.contains(is_separator) {
            digests.extend(word.split(is_separator).filter_map(qualifying_digest));
        }
    }
    digests
}

/// `text` with every token whose digest is in `digests` replaced by
/// [`FORGOTTEN_PLACEHOLDER`], and the number of replacements.
pub(crate) fn scrub(text: &str, digests: &HashSet<String>) -> (String, usize) {
    if digests.is_empty() {
        return (text.to_string(), 0);
    }
    let is_forgotten = |candidate: &str| qualifying_digest(candidate).is_some_and(|digest| digests.contains(&digest));
    let mut out = String::with_capacity(text.len());
    let mut replaced = 0_usize;
    let mut rest = text;
    while let Some(start) = rest.find(is_word_char) {
        let Some((before, from_word)) = rest.split_at_checked(start) else {
            break;
        };
        out.push_str(before);
        rest = from_word;
        let end = rest
            .find(|character: char| !is_word_char(character))
            .unwrap_or(rest.len());
        let Some((word, after)) = rest.split_at_checked(end) else {
            break;
        };
        if is_forgotten(word) {
            out.push_str(FORGOTTEN_PLACEHOLDER);
            replaced = replaced.saturating_add(1);
        } else if !word.contains(is_separator) {
            out.push_str(word);
        } else {
            // Each part, then the separator that ended it (none after the last).
            let mut part_rest = word;
            loop {
                let part_end = part_rest.find(is_separator).unwrap_or(part_rest.len());
                let Some((part, tail)) = part_rest.split_at_checked(part_end) else {
                    out.push_str(part_rest);
                    break;
                };
                if is_forgotten(part) {
                    out.push_str(FORGOTTEN_PLACEHOLDER);
                    replaced = replaced.saturating_add(1);
                } else {
                    out.push_str(part);
                }
                let mut tail_chars = tail.chars();
                let Some(separator) = tail_chars.next() else {
                    break;
                };
                out.push(separator);
                part_rest = tail_chars.as_str();
            }
        }
        rest = after;
    }
    out.push_str(rest);
    (out, replaced)
}

/// The words of `text`, in order.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !is_word_char(character))
        .filter(|word| !word.is_empty())
}

const fn is_separator(character: char) -> bool {
    matches!(character, '-' | '_')
}

fn is_word_char(character: char) -> bool {
    character.is_alphanumeric() || is_separator(character)
}

/// The digest of `candidate` when it qualifies as a token.
fn qualifying_digest(candidate: &str) -> Option<String> {
    let normalized = candidate.to_lowercase();
    qualifies(&normalized).then(|| hex::encode(Sha256::digest(normalized.as_bytes())))
}

fn qualifies(normalized: &str) -> bool {
    if normalized.chars().count() < MIN_TOKEN_CHARS {
        return false;
    }
    let has_digit = normalized.chars().any(|character| character.is_ascii_digit());
    let has_alphabetic = normalized.chars().any(char::is_alphabetic);
    let digits_only = normalized.chars().all(|character| character.is_ascii_digit());
    (has_digit && has_alphabetic) || digits_only
}
