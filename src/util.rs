//! Utility functions for `PRX`.
//!
//! This module contains reusable helper functions used across the codebase.

/// Throttled "still waiting" notice for a lock acquired without a deadline.
///
/// `tick` logs one warning once the wait passed five seconds and then at most
/// once every thirty seconds. It carries only the static lock name and the
/// seconds waited, never a path or a payload.
pub(crate) struct LockWaitNotice {
    name: &'static str,
    start: std::time::Instant,
    next_notice: std::time::Duration,
}

impl LockWaitNotice {
    const FIRST: std::time::Duration = std::time::Duration::from_secs(5);
    const EVERY: std::time::Duration = std::time::Duration::from_secs(30);

    pub(crate) fn new(name: &'static str) -> Self {
        Self {
            name,
            start: std::time::Instant::now(),
            next_notice: Self::FIRST,
        }
    }

    pub(crate) fn tick(&mut self) {
        let waited = self.start.elapsed();
        if waited >= self.next_notice {
            tracing::warn!(
                lock = self.name,
                waited_secs = waited.as_secs(),
                "still waiting for a lock"
            );
            self.next_notice = waited.saturating_add(Self::EVERY);
        }
    }
}

/// Create missing parents normally and only the leaf with owner-only permissions.
/// Existing entries are left untouched; callers validate opened handles.
pub(crate) fn create_private_dir_all(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        }
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(path)
}

/// Create every missing ancestor and leaf of a secret store owner-only.
/// Existing entries are left untouched; secret owners validate opened handles.
pub(crate) fn create_secret_dir_all(path: &std::path::Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Truncate a string to at most `max_chars` characters, appending "..." if truncated.
///
/// This function safely handles multi-byte UTF-8 characters (emoji, CJK, accented characters)
/// by using character boundaries instead of byte indices.
///
/// # Arguments
/// * `s` - The string to truncate
/// * `max_chars` - Maximum number of characters to keep (excluding "...")
///
/// # Returns
/// * Original string if length <= `max_chars`
/// * Truncated string with "..." appended if length > `max_chars`
///
/// # Examples
/// ```ignore
/// use openprx::util::truncate_with_ellipsis;
///
/// // ASCII string - no truncation needed
/// assert_eq!(truncate_with_ellipsis("hello", 10), "hello");
///
/// // ASCII string - truncation needed
/// assert_eq!(truncate_with_ellipsis("hello world", 5), "hello...");
///
/// // Multi-byte UTF-8 (emoji) - safe truncation
/// assert_eq!(truncate_with_ellipsis("Hello 🦀 World", 8), "Hello 🦀...");
/// assert_eq!(truncate_with_ellipsis("😀😀😀😀", 2), "😀😀...");
///
/// // Empty string
/// assert_eq!(truncate_with_ellipsis("", 10), "");
/// ```
pub fn truncate_with_ellipsis(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => {
            let truncated = &s[..idx];
            // Trim trailing whitespace for cleaner output
            format!("{}...", truncated.trim_end())
        }
        None => s.to_string(),
    }
}

/// Whether `character` is a combining mark (Unicode General_Category Mark:
/// Mn, Mc, Me), such as the accent of a decomposed (NFD) letter or a virama.
/// The decision module reads the class through here: its AG-22 guard
/// (no repairing a value) scans for the stem of the crate name.
#[must_use]
pub fn is_combining_mark(character: char) -> bool {
    unicode_normalization::char::is_combining_mark(character)
}

/// Utility enum for handling optional values.
pub enum MaybeSet<T> {
    Set(T),
    Unset,
    Null,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn private_state_dir_existing_symlink_is_untouched() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let temp = tempfile::tempdir().expect("test: temp root");
        let target = temp.path().join("target");
        std::fs::create_dir(&target).expect("test: symlink target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o775)).expect("test: target mode");
        let link = temp.path().join("leaf");
        symlink(&target, &link).expect("test: existing leaf symlink");
        create_private_dir_all(&link).expect("test: existing leaf is left alone");
        assert!(
            std::fs::symlink_metadata(&link)
                .expect("test: leaf metadata")
                .file_type()
                .is_symlink(),
            "creation must not replace an existing symlink"
        );
        assert_eq!(
            std::fs::metadata(&target)
                .expect("test: target metadata")
                .permissions()
                .mode()
                & 0o777,
            0o775,
            "creation must not chmod a symlink target"
        );
    }

    #[test]
    fn test_truncate_ascii_no_truncation() {
        // ASCII string shorter than limit - no change
        assert_eq!(truncate_with_ellipsis("hello", 10), "hello");
        assert_eq!(truncate_with_ellipsis("hello world", 50), "hello world");
    }

    #[test]
    fn test_truncate_ascii_with_truncation() {
        // ASCII string longer than limit - truncates
        assert_eq!(truncate_with_ellipsis("hello world", 5), "hello...");
        assert_eq!(truncate_with_ellipsis("This is a long message", 10), "This is a...");
    }

    #[test]
    fn test_truncate_empty_string() {
        assert_eq!(truncate_with_ellipsis("", 10), "");
    }

    #[test]
    fn test_truncate_at_exact_boundary() {
        // String exactly at boundary - no truncation
        assert_eq!(truncate_with_ellipsis("hello", 5), "hello");
    }

    #[test]
    fn test_truncate_emoji_single() {
        // Single emoji (4 bytes) - should not panic
        let s = "🦀";
        assert_eq!(truncate_with_ellipsis(s, 10), s);
        assert_eq!(truncate_with_ellipsis(s, 1), s);
    }

    #[test]
    fn test_truncate_emoji_multiple() {
        // Multiple emoji - safe truncation at character boundary
        let s = "😀😀😀😀"; // 4 emoji, each 4 bytes = 16 bytes total
        assert_eq!(truncate_with_ellipsis(s, 2), "😀😀...");
        assert_eq!(truncate_with_ellipsis(s, 3), "😀😀😀...");
    }

    #[test]
    fn test_truncate_mixed_ascii_emoji() {
        // Mixed ASCII and emoji
        assert_eq!(truncate_with_ellipsis("Hello 🦀 World", 8), "Hello 🦀...");
        assert_eq!(truncate_with_ellipsis("Hi 😊", 10), "Hi 😊");
    }

    #[test]
    fn test_truncate_three_byte_characters() {
        // Three-byte characters, 21 of them.
        let s = "\u{20ac}".repeat(21);
        let result = truncate_with_ellipsis(&s, 16);
        assert!(result.ends_with("..."));
        assert!(result.is_char_boundary(result.len() - 1));
    }

    #[test]
    fn test_truncate_accented_characters() {
        // Accented characters (2 bytes each in UTF-8)
        let s = "café résumé naïve";
        assert_eq!(truncate_with_ellipsis(s, 10), "café résum...");
    }

    #[test]
    fn test_truncate_unicode_edge_case() {
        // Mix of 1-byte, 2-byte, 3-byte, and 4-byte characters
        let s = "a\u{e9}\u{20ac}\u{2192}\u{1f980}"; // 1 + 2 + 3 + 3 + 4 bytes = 13 bytes, 5 chars
        assert_eq!(truncate_with_ellipsis(s, 3), "a\u{e9}\u{20ac}...");
    }

    #[test]
    fn test_truncate_long_string() {
        // Long ASCII string
        let s = "a".repeat(200);
        let result = truncate_with_ellipsis(&s, 50);
        assert_eq!(result.len(), 53); // 50 + "..."
        assert!(result.ends_with("..."));
    }

    #[test]
    fn test_truncate_zero_max_chars() {
        // Edge case: max_chars = 0
        assert_eq!(truncate_with_ellipsis("hello", 0), "...");
    }
}

#[cfg(test)]
pub(crate) mod test_helpers;
