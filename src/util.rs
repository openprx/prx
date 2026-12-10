//! Shared filesystem, lock-notice, Unicode, and tri-state primitives across `openprx`.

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

/// Clip `input` to at most `char_budget` Unicode scalar values, strip trailing space before the
/// cut point, and append `"..."` whenever characters were omitted.
#[must_use]
pub fn truncate_with_ellipsis(input: &str, char_budget: usize) -> String {
    let Some((cut_byte, _)) = input.char_indices().nth(char_budget) else {
        return input.to_owned();
    };
    let prefix = input.get(..cut_byte).unwrap_or_default().trim_end();
    let mut out = String::with_capacity(prefix.len().saturating_add(3));
    out.push_str(prefix);
    out.push_str("...");
    out
}

/// Whether `character` is a combining mark (Unicode General_Category Mark:
/// Mn, Mc, Me), such as the accent of a decomposed (NFD) letter or a virama.
/// The decision module reads the class through here: its AG-22 guard
/// (no repairing a value) scans for the stem of the crate name.
#[must_use]
pub fn is_combining_mark(character: char) -> bool {
    unicode_normalization::char::is_combining_mark(character)
}

mod patch {
    /// Tri-state patch representation distinguishing explicit assignment, omission, and clearing.
    pub enum PatchField<V> {
        /// Assign a concrete value.
        Set(V),
        /// Leave the existing field untouched.
        Unset, // retain existing value
        /// Explicitly clear the field to null / none.
        Null, // clear existing value
    }
}

pub use patch::PatchField as MaybeSet;

#[cfg(test)] // unit-test module
mod tests {
    use super::*;

    #[cfg(unix)]
    #[cfg_attr(test, test)]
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

    #[cfg_attr(test, test)]
    fn truncate_with_ellipsis_preserves_inputs_within_budget() {
        assert_eq!(truncate_with_ellipsis("", 8), "", "empty input stays empty");
        assert_eq!(
            truncate_with_ellipsis("prx", 3),
            "prx",
            "exact char boundary is not clipped"
        );
        assert_eq!(
            truncate_with_ellipsis("prx runtime", 32),
            "prx runtime",
            "short ASCII stays intact"
        );
        assert_eq!(
            truncate_with_ellipsis("🦀", 1),
            "🦀",
            "single 4-byte scalar fits budget=1"
        );
    }

    #[cfg_attr(test, test)]
    fn truncate_with_ellipsis_clips_on_scalar_boundaries_and_trims_space() {
        assert_eq!(
            truncate_with_ellipsis("alpha beta", 6),
            "alpha...",
            "trailing space at cut point must be trimmed before ellipsis"
        );
        assert_eq!(
            truncate_with_ellipsis("alpha", 0),
            "...",
            "zero budget yields bare ellipsis for non-empty text"
        );
        assert_eq!(
            truncate_with_ellipsis("a\u{e9}\u{20ac}\u{2192}\u{1f980}", 3),
            "a\u{e9}\u{20ac}...",
            "mixed 1/2/3/4-byte UTF-8 scalars must split cleanly at char index 3"
        );
        let repeated = "\u{1f600}".repeat(4);
        assert_eq!(
            truncate_with_ellipsis(&repeated, 2),
            "\u{1f600}\u{1f600}...",
            "multi-scalar emoji sequence clips without panicking"
        );
    }
}

#[cfg(test)]
pub(crate) mod test_helpers;
