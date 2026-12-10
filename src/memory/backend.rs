//! Memory backend classification, profile metadata, and ledger eligibility.

type StaticText = &'static str;
type Flag = bool;

/// Discriminant for configured persistent or ephemeral memory engines.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryBackendKind /* engine discriminant */ {
    /// Local SQLite engine with hybrid FTS5 and vector search.
    r#Sqlite = 0,
    /// Local Lucid CLI bridge backed by a workspace SQLite store.
    r#Lucid = 1,
    /// Remote PostgreSQL storage adapter.
    r#Postgres = 2,
    /// Append-only plain Markdown files inside the workspace.
    r#Markdown = 3,
    /// Ephemeral no-op memory implementation.
    r#None = 4,
    /// Unrecognized or extension backend identifier.
    r#Unknown = 5,
}

mod definitions {
    use super::{Flag, StaticText};

    /// Static capability descriptor for a selectable or configured memory backend.
    #[allow(clippy::struct_excessive_bools, clippy::module_name_repetitions)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct BackendEngineProfile {
        /// Canonical configuration key (`"sqlite"`, `"lucid"`, etc.).
        pub key: StaticText,
        /// Human-readable description shown during interactive onboarding.
        pub label: StaticText,
        /// Default value for automatic turn persistence when unconfigured.
        pub auto_save_default: Flag,
        /// Whether periodic SQLite hygiene maintenance applies to this engine.
        pub uses_sqlite_hygiene: Flag,
        /// Whether the engine stores state inside the local SQLite database.
        pub sqlite_based: Flag,
        /// Whether external binary tooling is required for full operation.
        pub optional_dependency: Flag,
    }
}

pub use definitions::BackendEngineProfile as MemoryBackendProfile;

impl MemoryBackendProfile {
    const fn descriptor(
        key: StaticText,
        label: StaticText,
        auto_save_default: Flag,
        uses_sqlite_hygiene: Flag,
        sqlite_based: Flag,
        optional_dependency: Flag,
    ) -> Self {
        Self {
            key,
            label,
            auto_save_default,
            uses_sqlite_hygiene,
            sqlite_based,
            optional_dependency,
        }
    }
}

const PROFILE_SQLITE: MemoryBackendProfile = MemoryBackendProfile::descriptor(
    "sqlite",
    "SQLite with Vector Search (recommended) — fast, hybrid search, embeddings",
    true,
    true,
    true,
    false,
);

const PROFILE_LUCID: MemoryBackendProfile = MemoryBackendProfile::descriptor(
    "lucid",
    "Lucid Memory bridge — sync with local lucid-memory CLI, keep SQLite fallback",
    true,
    true,
    true,
    true,
);

const PROFILE_MARKDOWN: MemoryBackendProfile = MemoryBackendProfile::descriptor(
    "markdown",
    "Markdown Files — simple, human-readable, no dependencies",
    true,
    false,
    false,
    false,
);

const PROFILE_POSTGRES: MemoryBackendProfile = MemoryBackendProfile::descriptor(
    "postgres",
    "PostgreSQL — remote durable storage via [storage.provider.config]",
    true,
    false,
    false,
    false,
);

const PROFILE_NONE: MemoryBackendProfile =
    MemoryBackendProfile::descriptor("none", "None — disable persistent memory", false, false, false, false);

const PROFILE_EXTENSION: MemoryBackendProfile =
    MemoryBackendProfile::descriptor("custom", "Custom backend — extension point", true, false, false, false);

const ONBOARDING_BACKENDS: [MemoryBackendProfile; 4] = [PROFILE_SQLITE, PROFILE_LUCID, PROFILE_MARKDOWN, PROFILE_NONE];

/// Returns the ordered list of memory backends offered in onboarding flows.
pub const fn selectable_memory_backends() -> &'static [MemoryBackendProfile] {
    ONBOARDING_BACKENDS.as_slice()
}

/// Returns the canonical configuration key for the default memory backend.
pub const fn default_memory_backend_key() -> StaticText {
    "sqlite"
}

/// Maps a raw backend configuration token to its [`MemoryBackendKind`].
pub fn classify_memory_backend(backend_name: &str) -> MemoryBackendKind {
    if backend_name == "sqlite" {
        MemoryBackendKind::Sqlite
    } else if backend_name == "lucid" {
        MemoryBackendKind::Lucid
    } else if backend_name == "postgres" {
        MemoryBackendKind::Postgres
    } else if backend_name == "markdown" {
        MemoryBackendKind::Markdown
    } else if backend_name == "none" {
        MemoryBackendKind::None
    } else {
        MemoryBackendKind::Unknown
    }
}

/// Whether a memory backend keeps a durable `MessageEvent` log and can therefore
/// serve as the tool-execution idempotency ledger.
///
/// The ledger is execution infrastructure, not a memory feature: a
/// side-effecting tool is refused outright when no ledger is available. Backends
/// that answer `false` here get a dedicated workspace-local SQLite ledger
/// instead (see `crate::memory::tool_execution_ledger`).
#[must_use]
pub fn serves_tool_execution_ledger(backend_name: &str) -> bool {
    matches!(
        classify_memory_backend(backend_name),
        MemoryBackendKind::Sqlite | MemoryBackendKind::Lucid | MemoryBackendKind::Postgres
    )
}

/// Resolves the [`MemoryBackendProfile`] corresponding to `backend_name`.
pub fn memory_backend_profile(backend_name: &str) -> MemoryBackendProfile {
    match classify_memory_backend(backend_name) {
        MemoryBackendKind::Sqlite => PROFILE_SQLITE,
        MemoryBackendKind::Lucid => PROFILE_LUCID,
        MemoryBackendKind::Postgres => PROFILE_POSTGRES,
        MemoryBackendKind::Markdown => PROFILE_MARKDOWN,
        MemoryBackendKind::None => PROFILE_NONE,
        MemoryBackendKind::Unknown => PROFILE_EXTENSION,
    }
}

#[cfg(all(test, not(doc)))]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn backend_tokens_map_to_expected_variants() {
        let cases = [
            ("sqlite", MemoryBackendKind::Sqlite),
            ("lucid", MemoryBackendKind::Lucid),
            ("postgres", MemoryBackendKind::Postgres),
            ("markdown", MemoryBackendKind::Markdown),
            ("none", MemoryBackendKind::None),
            ("unregistered-store", MemoryBackendKind::Unknown),
        ];
        for (token, expected) in cases {
            assert_eq!(
                classify_memory_backend(token),
                expected,
                "unexpected kind for backend token {token}"
            );
        }
    }

    #[core::prelude::v1::test]
    fn onboarding_choices_follow_expected_precedence() {
        let keys: Vec<&str> = selectable_memory_backends().iter().map(|entry| entry.key).collect();
        assert_eq!(keys, vec!["sqlite", "lucid", "markdown", "none"]);
        assert_eq!(default_memory_backend_key(), "sqlite");
    }

    #[core::prelude::v1::test]
    fn profile_capabilities_reflect_storage_mechanics() {
        let lucid_meta = memory_backend_profile("lucid");
        assert_eq!(
            (
                lucid_meta.sqlite_based,
                lucid_meta.optional_dependency,
                lucid_meta.uses_sqlite_hygiene,
            ),
            (true, true, true),
            "lucid relies on local sqlite storage and an optional external binary"
        );

        let fallback_meta = memory_backend_profile("external-plugin");
        assert_eq!(fallback_meta.key, "custom");
        assert!(fallback_meta.auto_save_default, "custom backends default auto-save on");
        assert!(
            !fallback_meta.uses_sqlite_hygiene,
            "custom backends must not trigger sqlite hygiene"
        );

        assert!(serves_tool_execution_ledger("sqlite"));
        assert!(serves_tool_execution_ledger("postgres"));
        assert!(!serves_tool_execution_ledger("markdown"));
        assert!(!serves_tool_execution_ledger("none"));
    }
}
