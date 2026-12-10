//! What a forget did besides removing the memory.

/// The result of [`crate::memory::Memory::forget_reporting`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ForgetReport {
    /// Whether a memory was found and removed.
    pub removed: bool,
    /// The sweep of the forgotten value's autosaved copies; `None` when the
    /// backend does not sweep them or does not report it.
    pub copies: Option<CopySweep>,
}

/// The sweep of a forgotten value's autosaved copies (counts only, no text).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CopySweep {
    /// Copies removed from the store, and so from recall and search.
    pub removed: usize,
    /// Copies this store could not read (sealed rows of an encrypted scope):
    /// left as they are.
    pub unreadable: usize,
    /// The forgotten value was too short to search for: only the memory
    /// itself was forgotten.
    pub value_too_short: bool,
    /// The forgotten value could not be read here (a sealed memory): its
    /// copies were not searched for.
    pub value_unreadable: bool,
}

impl CopySweep {
    /// The sum of two sweeps (a forget can remove several rows of one key).
    #[must_use]
    pub const fn merged(self, other: Self) -> Self {
        Self {
            removed: self.removed.saturating_add(other.removed),
            unreadable: self.unreadable.saturating_add(other.unreadable),
            value_too_short: self.value_too_short || other.value_too_short,
            value_unreadable: self.value_unreadable || other.value_unreadable,
        }
    }
}
