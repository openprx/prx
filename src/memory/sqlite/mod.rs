mod agent_erasure;
mod agent_migration;
mod agent_purge;
mod agent_registry;
mod approval_grants;
mod audit_scrub;
mod branch_copy;
mod chat_record_scrub;
mod child_sessions;
mod child_turns;
mod derived_sweep;
mod documents;
mod drafts;
mod event_append;
mod event_batch;
mod events;
mod evolution;
mod ingress_recovery;
pub(crate) mod ledger_effective;
pub mod mailbox;
mod mailbox_continuation;
mod mailbox_schema;
mod memory_impl;
mod message_retention;
mod mirror;
mod owner_event_type;
mod project_defects;
mod purge_drain;
mod recall;
mod recovery_authority;
mod recovery_backup;
mod recovery_keys;
mod recovery_outbox;
mod recovery_terminal;
pub(crate) mod remote_tree;
mod rf_attachments;
mod rf_delete;
mod rf_forget;
mod rf_messages;
mod sealed_reseal;
mod session_event_ids;
mod session_event_type;
mod sync_journal;
mod sync_lifecycle;
mod sync_projection;
mod sync_retained;
mod sync_snapshot;
mod sync_woken;
mod tool_document;
mod transcript_index;
mod transcript_rows;
mod transcript_search;
mod turn_final_rows;
mod write_log;

#[cfg(unix)]
pub(crate) use ingress_recovery::{
    IngressLockReach, MAX_INSPECTED_ROWS, UnsettledIngressRow, inspect_unsettled_ingress,
};
#[cfg(unix)]
pub(crate) use recovery_keys::inspect_recovery_directory;
#[cfg(test)]
pub(crate) use recovery_outbox::{
    forge_acknowledged_cost_for_test, forge_error_cost_for_test, insert_raw_for_test, remove_cost_for_test,
    sign_outbox_for_test, skip_outbox_mac_verify, usage_digest_for_test,
};
#[cfg(test)]
pub(crate) use recovery_terminal::crash_before_commit;
pub(crate) use recovery_terminal::map_after_prefix;
mod history_retention;
mod router_history;
mod router_learning;
mod rows;
mod schema;
pub(crate) mod terminal_epoch;

use super::embeddings::EmbeddingProvider;
use super::principal::{ChatType, MemoryWriteContext, Principal, Role, Visibility, resolve_principal};
use super::traits::{MemoryPrincipal, MessageEvent, MessageEventInput};
use super::vector;
mod erasure_pool;
mod shared_pool;
mod statement_cache;
use anyhow::Context;
use chrono::{DateTime, Utc};
use erasure_pool::MemoryPool as SqliteConnectionPool;
use recall::VECTOR_CANDIDATE_CAP;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) use agent_migration::{scope_coalesce_set, scope_conflict_guard};

pub use approval_grants::{
    SqliteTaskEventMirror, append_task_event_mirror, append_task_event_mirror_idempotent, init_approval_grant_schema,
    is_approval_grant_revoked, revoke_approval_grant,
};

const DEFAULT_CONVERSATION_LIMIT: usize = 50;
const MAX_CONVERSATION_QUERY_LIMIT: usize = 500;
/// Placeholder dialect for D4 read-merge `session_key` predicate fragments.
const SQLITE_DIALECT: crate::memory::session_predicate::PlaceholderDialect =
    crate::memory::session_predicate::PlaceholderDialect::Sqlite;

/// The single construction of a read principal from a trusted write context.
///
/// Every scoped SQLite read and the context-carrying write path resolve their
/// principal here, so the C03 / V02-R5 owner anchor cannot be attached at one
/// site and forgotten at another.
fn sqlite_read_principal(conn: &Connection, context: &MemoryWriteContext) -> Principal {
    let fallback = Principal {
        user_id: "anonymous:unknown:unknown".to_string(),
        role: Role::Anonymous,
        projects: Vec::new(),
        visibility_ceiling: Visibility::Private,
        blocked_patterns: Vec::new(),
        current_channel: context.channel.clone().unwrap_or_default(),
        current_chat_id: context.chat_id.clone().unwrap_or_default(),
        current_chat_type: context
            .chat_type
            .as_deref()
            .map(ChatType::from_str)
            .unwrap_or(ChatType::Dm),
        raw_sender: context.raw_sender.clone().unwrap_or_default(),
        acl_enforced: true,
        owner_id: None,
        require_owner_match: false,
    };
    if context.channel.is_some() && context.raw_sender.is_some() {
        resolve_principal(conn, context).unwrap_or(fallback)
    } else {
        fallback
    }
    .with_owner_scope(context)
}

/// The backend's own unrestricted principal, used for compatibility reads that
/// deliberately bypass the ACL (Observe mode).
///
/// It carries no owner anchor and never requires an owner match: it must never
/// be handed to an owner-isolated caller, which is why every isolated read
/// forces Enforce mode before the choice is made.
fn sqlite_owner_read_principal() -> Principal {
    Principal {
        user_id: "system:memory_backend".to_string(),
        role: Role::Owner,
        projects: Vec::new(),
        visibility_ceiling: Visibility::Public,
        blocked_patterns: Vec::new(),
        current_channel: String::new(),
        current_chat_id: String::new(),
        current_chat_type: ChatType::Dm,
        raw_sender: String::new(),
        acl_enforced: false,
        owner_id: None,
        require_owner_match: false,
    }
}

const MAX_HYDRATED_SESSIONS: usize = 100;
const SESSION_PREVIEW_CHARS: usize = 120;

/// Connection-scoped settings replayed on every pooled reader.
///
/// PRAGMAs are per-connection state, so a pooled reader is useless unless it is
/// configured exactly like the writer. `query_only` is not listed here: the
/// pool always adds it, and it is the safety net for this module's read/write
/// split — a statement that mutates the database fails loudly on a reader
/// instead of silently competing with the writer for SQLite's write lock.
const SQLITE_READER_PRAGMAS: &str =
    "PRAGMA foreign_keys = ON; PRAGMA mmap_size = 8388608; PRAGMA cache_size = -2000; PRAGMA temp_store = MEMORY;";

/// Production-grade PRAGMA tuning for the writer.
///
/// `journal_mode = WAL` is absent on purpose: the pool sets it itself, because
/// pooled readers are unsound without it. `secure_delete` zeros a cell when it
/// is removed so a later `wal_checkpoint(TRUNCATE)` does not leave the payload
/// in a free block of `brain.db`.
const SQLITE_WRITER_PRAGMAS: &str = "PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON; PRAGMA secure_delete = ON; PRAGMA mmap_size = 8388608; PRAGMA cache_size = -2000; PRAGMA temp_store = MEMORY;";

/// Reader-pool and writer-contention counters for this backend.
///
/// Re-exported from the shared pool so callers keep reaching it at
/// `memory::sqlite::SqlitePoolStats`.
pub use crate::runtime::sqlite_pool::SqlitePoolStats;

/// Make `path` and its parent owner-only, plus any sqlite wal siblings.
#[cfg(unix)]
fn restrict_owner_mode(db_path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let restrict = |path: &Path, mode: u32| -> anyhow::Result<()> {
        if path.exists() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    };
    if let Some(parent) = db_path.parent() {
        restrict(parent, 0o700)?;
    }
    restrict(db_path, 0o600)?;
    let mut wal = db_path.as_os_str().to_os_string();
    wal.push("-wal");
    restrict(Path::new(&wal), 0o600)?;
    let mut shm = db_path.as_os_str().to_os_string();
    shm.push("-shm");
    restrict(Path::new(&shm), 0o600)?;
    Ok(())
}

#[cfg(not(unix))]
fn restrict_owner_mode(_db_path: &Path) -> anyhow::Result<()> {
    // Unix mode bits have no Windows equivalent. Native filesystem ACLs apply.
    Ok(())
}

const DEFAULT_SQLITE_DENSE_WEIGHT: f32 = 0.7_f32;
const DEFAULT_SQLITE_LEXICAL_WEIGHT: f32 = 0.3_f32;
const DEFAULT_SQLITE_EMBEDDING_CACHE_CAP: usize = 10_000;

type SharedEmbedder = Arc<dyn EmbeddingProvider>;
type SqliteOut<T> = anyhow::Result<T>;

mod backend_handle {
    use super::{Arc, PathBuf, SharedEmbedder, SqliteConnectionPool, mailbox, recovery_authority, sync_journal};

    /// Workspace SQLite persistent memory engine combining FTS5 lexical search, dense vector BLOBs, and event ledgers.
    #[derive(Clone)]
    pub struct SqliteBackendHandle {
        pub(super) pool: Arc<SqliteConnectionPool>,
        #[cfg(test)]
        pub(super) recovery_activation_attempts: Arc<std::sync::atomic::AtomicUsize>,
        #[cfg(test)]
        pub(super) recovery_key_load_sites: Arc<parking_lot::Mutex<Vec<recovery_authority::RecoveryKeyLoadSite>>>,
        #[cfg(test)]
        pub(super) recovery_key_load_probe: Arc<parking_lot::Mutex<Option<recovery_authority::RecoveryKeyLoadProbe>>>,
        /// First activation refusal when key material is unavailable; never cleared or retried.
        pub(super) recovery_unavailable: Arc<std::sync::OnceLock<String>>,
        /// The one shared, once-only "unavailable" warning for this handle.
        pub(super) recovery_warned: Arc<std::sync::OnceLock<()>>,
        /// Capsule keys that failed to load. Remembered so no capsule retries them.
        pub(super) recovery_unusable: Arc<parking_lot::Mutex<std::collections::HashSet<String>>>,
        /// Serializes check, load and failure publication for this handle's activation.
        pub(super) recovery_activation: Arc<parking_lot::Mutex<()>>,
        /// Fixed striped gates serializing check, load and failure publication per
        /// capsule key id. The set never grows, whatever ids stored capsules name.
        pub(super) recovery_key_gates: Arc<[parking_lot::Mutex<()>; recovery_authority::RECOVERY_KEY_GATES]>,
        pub(super) ingress_owners: Arc<super::super::ingress_recovery::IngressOwnerCache>,
        pub(super) sync_runtime: Arc<sync_journal::Runtime>,
        pub(super) mailbox_runtime: Arc<mailbox::runtime::Runtime>,
        pub(super) db_path: PathBuf,
        pub(super) acl_enabled: bool,
        pub(super) embedder: SharedEmbedder,
        pub(super) vector_weight: f32,
        pub(super) keyword_weight: f32,
        pub(super) cache_max: usize,
        /// Ceiling on the candidates one vector recall scores; see `[memory] vector_candidate_cap`.
        pub(super) vector_candidate_cap: usize,
        /// Run provenance of this view's writes; `None` on the plain backend.
        pub(super) write_provenance: Option<Arc<crate::memory::write_provenance::WriteProvenance>>,
        /// Default active `project_id` bound from `Config::active_project_id()`.
        pub(super) default_project_id: Option<String>,
        /// Explicit per-view project scope override (`Project`, `Global`, or `CrossProject`).
        pub(super) project_scope_mode: Option<crate::memory::project_scope::ProjectScopeMode>,
        /// Optional evidence lineage metadata attached to this view's memory writes.
        pub(super) write_lineage: Option<Arc<crate::memory::project_scope::MemoryWriteLineage>>,
    }
}

pub use backend_handle::SqliteBackendHandle as SqliteMemory;

#[cfg(test)]
pub struct WriterRelease {
    flag: parking_lot::Mutex<bool>,
    cv: parking_lot::Condvar,
}

#[cfg(test)]
impl WriterRelease {
    pub fn new() -> Self {
        Self {
            flag: parking_lot::Mutex::new(false),
            cv: parking_lot::Condvar::new(),
        }
    }

    pub fn wait(&self) {
        let mut flag = self.flag.lock();
        while !*flag {
            self.cv.wait(&mut flag);
        }
    }

    pub fn release(&self) {
        *self.flag.lock() = true;
        self.cv.notify_all();
    }

    pub fn reset(&self) {
        *self.flag.lock() = false;
    }
}

#[cfg(test)]
pub type WriterHold = std::sync::Arc<dyn Fn(&WriterRelease, tokio::sync::oneshot::Sender<()>) + Send + Sync>;

impl backend_handle::SqliteBackendHandle {
    fn noop_shared_embedder() -> SharedEmbedder {
        Arc::new(super::embeddings::NoopEmbedding)
    }

    /// Hold the sqlite writer until `release` is signaled, then notify `entered`.
    #[cfg(test)]
    #[must_use]
    pub fn writer_hold(&self) -> WriterHold {
        let pool = std::sync::Arc::clone(&self.pool);
        std::sync::Arc::new(
            move |release: &WriterRelease, entered: tokio::sync::oneshot::Sender<()>| {
                let _guard = pool.write();
                let _ = entered.send(());
                release.wait();
            },
        )
    }

    /// [`Self::new`] with a pool of its own instead of the process-wide one,
    /// so tests can make independent connections contend on SQLite's lock.
    #[cfg(test)]
    pub(crate) fn new_unshared_for_test(workspace_dir: &Path) -> SqliteOut<Self> {
        shared_pool::UNSHARED_FOR_TEST.set(true);
        let memory = Self::new(workspace_dir);
        shared_pool::UNSHARED_FOR_TEST.set(false);
        memory
    }

    /// Opens `<workspace_root>/memory/brain.db` with default hybrid weights and a disabled embedder.
    pub fn r#new(workspace_root: &Path) -> SqliteOut<Self> {
        Self::with_embedder_with_acl(
            workspace_root,
            Self::noop_shared_embedder(),
            DEFAULT_SQLITE_DENSE_WEIGHT,
            DEFAULT_SQLITE_LEXICAL_WEIGHT,
            DEFAULT_SQLITE_EMBEDDING_CACHE_CAP,
            Option::None,
            false,
            Option::None,
        )
    }

    /// Return the workspace directory backing `self.db_path` (`<workspace>/memory/brain.db` -> `<workspace>`).
    pub(crate) fn db_workspace_dir(&self) -> Option<PathBuf> {
        let parent = self.db_path.parent()?;
        if parent.file_name().and_then(std::ffi::OsStr::to_str) == Some("memory") {
            parent.parent().map(Path::to_path_buf)
        } else {
            Some(parent.to_path_buf())
        }
    }

    /// Opens an explicit SQLite database file path with default hybrid weights and ACL disabled.
    pub fn new_with_path(database_file: PathBuf) -> SqliteOut<Self> {
        Self::with_embedder_and_path_with_acl(
            database_file,
            Self::noop_shared_embedder(),
            DEFAULT_SQLITE_DENSE_WEIGHT,
            DEFAULT_SQLITE_LEXICAL_WEIGHT,
            DEFAULT_SQLITE_EMBEDDING_CACHE_CAP,
            Option::None,
            false,
            Option::None,
        )
    }

    /// Build SQLite memory using an explicit database file path and ACL mode.
    pub fn new_with_path_and_acl(database_file: PathBuf, acl_enabled: bool) -> SqliteOut<Self> {
        Self::with_embedder_and_path_with_acl(
            database_file,
            Self::noop_shared_embedder(),
            DEFAULT_SQLITE_DENSE_WEIGHT,
            DEFAULT_SQLITE_LEXICAL_WEIGHT,
            DEFAULT_SQLITE_EMBEDDING_CACHE_CAP,
            Option::None,
            acl_enabled,
            Option::None,
        )
    }

    /// Opens `<workspace_root>/memory/brain.db` with a caller-supplied embedding engine and optional lock timeout.
    pub fn r#with_embedder(
        workspace_root: &Path,
        embedding_engine: SharedEmbedder,
        dense_weight: f32,
        lexical_weight: f32,
        cache_capacity: usize,
        lock_timeout_secs: Option<u64>,
    ) -> SqliteOut<Self> {
        Self::with_embedder_with_acl(
            workspace_root,
            embedding_engine,
            dense_weight,
            lexical_weight,
            cache_capacity,
            lock_timeout_secs,
            false,
            Option::None,
        )
    }

    /// Build SQLite memory with optional open timeout, ACL mode and reader-pool size.
    ///
    /// `read_pool_size` bounds how many reader connections may exist, not how
    /// much work may run: a caller that finds every reader busy queues for one.
    /// `None` derives it from the available CPUs — see
    /// [`crate::runtime::sqlite_pool::default_read_pool_size`].
    #[allow(clippy::too_many_arguments)]
    pub fn with_embedder_with_acl(
        workspace_root: &Path,
        embedding_engine: SharedEmbedder,
        dense_weight: f32,
        lexical_weight: f32,
        cache_capacity: usize,
        lock_timeout_secs: Option<u64>,
        acl_enabled: bool,
        read_pool_size: Option<usize>,
    ) -> SqliteOut<Self> {
        let resolved_db_file = workspace_root.join("memory/brain.db");
        Self::with_embedder_and_path_with_acl(
            resolved_db_file,
            embedding_engine,
            dense_weight,
            lexical_weight,
            cache_capacity,
            lock_timeout_secs,
            acl_enabled,
            read_pool_size,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_embedder_and_path_with_acl(
        target_db_file: PathBuf,
        embedding_engine: SharedEmbedder,
        dense_weight: f32,
        lexical_weight: f32,
        cache_capacity: usize,
        lock_timeout_secs: Option<u64>,
        acl_enabled: bool,
        read_pool_size: Option<usize>,
    ) -> SqliteOut<Self> {
        // Refuse a backup attempt directory before anything is created or opened.
        let admitted_db_file = match (target_db_file.parent(), target_db_file.file_name()) {
            (Some(parent), Some(name)) => {
                let parent = if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                };
                recovery_keys::ensure_admitted(parent)?.join(name)
            }
            _ => target_db_file,
        };
        if let Some(parent_dir) = admitted_db_file.parent() {
            std::fs::create_dir_all(parent_dir)?;
        }

        // One base pool per process: a second open of this file reuses the live
        // pool and skips the one-time schema and hook sequence (see `shared_pool`).
        let (pool, sync_runtime) = shared_pool::open_shared(
            &admitted_db_file,
            read_pool_size.unwrap_or_else(crate::runtime::sqlite_pool::default_read_pool_size),
            lock_timeout_secs,
        )?;
        // Every open re-tightens the mode; the first open already did so before schema init.
        restrict_owner_mode(&admitted_db_file)?;
        let mailbox_runtime = mailbox::runtime::for_database(&admitted_db_file)?;
        let handle = Self {
            sync_runtime,
            pool,
            ingress_owners: Default::default(),
            mailbox_runtime,
            recovery_unavailable: Default::default(),
            recovery_warned: Default::default(),
            recovery_unusable: Default::default(),
            recovery_activation: Default::default(),
            recovery_key_gates: Default::default(),
            #[cfg(test)]
            recovery_activation_attempts: Default::default(),
            #[cfg(test)]
            recovery_key_load_sites: Default::default(),
            #[cfg(test)]
            recovery_key_load_probe: Default::default(),
            db_path: admitted_db_file,
            acl_enabled,
            embedder: embedding_engine,
            vector_weight: dense_weight,
            keyword_weight: lexical_weight,
            cache_max: cache_capacity,
            vector_candidate_cap: VECTOR_CANDIDATE_CAP,
            write_provenance: None,
            default_project_id: None,
            project_scope_mode: None,
            write_lineage: None,
        };
        Ok(handle)
    }

    /// Configure the default active `project_id` for this backend handle.
    #[must_use]
    pub fn with_project_id(mut self, project_id: Option<String>) -> Self {
        self.default_project_id = project_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        self
    }

    /// Effective `(active_project_id, cross_project)` for read paths.
    pub(super) fn effective_read_scope(&self) -> (Option<String>, bool) {
        match self.project_scope_mode.as_ref() {
            Some(crate::memory::project_scope::ProjectScopeMode::Project(pid)) => (Some(pid.clone()), false),
            Some(crate::memory::project_scope::ProjectScopeMode::Global) => (None, false),
            Some(crate::memory::project_scope::ProjectScopeMode::CrossProject { active_project_id }) => (
                active_project_id
                    .clone()
                    .or_else(crate::memory::project_scope::current_project_id)
                    .or_else(|| self.default_project_id.clone()),
                true,
            ),
            None => (
                crate::memory::project_scope::current_project_id().or_else(|| self.default_project_id.clone()),
                false,
            ),
        }
    }

    /// Effective `project_id` to write onto a `memories` row for `key`.
    pub(super) fn effective_write_project_id(&self, key: &str) -> Option<String> {
        if key.starts_with("chat_session:")
            || key.starts_with("rf:")
            || key.starts_with("self/")
            || key.starts_with("router/")
        {
            return None;
        }
        match self.project_scope_mode.as_ref() {
            Some(crate::memory::project_scope::ProjectScopeMode::Global) => None,
            Some(crate::memory::project_scope::ProjectScopeMode::Project(pid)) => Some(pid.clone()),
            Some(crate::memory::project_scope::ProjectScopeMode::CrossProject { active_project_id }) => {
                active_project_id
                    .clone()
                    .or_else(crate::memory::project_scope::current_project_id)
                    .or_else(|| self.default_project_id.clone())
            }
            None => crate::memory::project_scope::current_project_id().or_else(|| self.default_project_id.clone()),
        }
    }

    /// Override how many embedded memories one vector recall may score.
    ///
    /// Wired from `[memory] vector_candidate_cap`. A cap of zero would score
    /// nothing at all, so it is clamped back to the shipped floor rather than
    /// silently disabling vector recall.
    #[must_use]
    pub const fn with_vector_candidate_cap(mut self, cap: usize) -> Self {
        self.vector_candidate_cap = if cap == 0 { VECTOR_CANDIDATE_CAP } else { cap };
        self
    }

    /// Snapshot of reader-pool and writer contention counters.
    ///
    /// Nothing here throttles: the numbers exist so saturation is observable
    /// rather than enforced.
    pub fn pool_stats(&self) -> SqlitePoolStats {
        self.pool.stats()
    }

    fn sanitize_conversation_limit(limit: usize) -> i64 {
        let normalized = if limit == 0 {
            DEFAULT_CONVERSATION_LIMIT
        } else {
            limit.min(MAX_CONVERSATION_QUERY_LIMIT)
        };
        i64::try_from(normalized).unwrap_or(i64::MAX)
    }

    fn sanitize_conversation_offset(offset: usize) -> i64 {
        i64::try_from(offset).unwrap_or(i64::MAX)
    }

    fn sanitize_hydrated_sessions_limit(limit: usize) -> i64 {
        let normalized = if limit == 0 {
            MAX_HYDRATED_SESSIONS
        } else {
            limit.min(MAX_HYDRATED_SESSIONS)
        };
        i64::try_from(normalized).unwrap_or(i64::MAX)
    }

    fn normalize_conversation_timestamp(timestamp: Option<&str>) -> String {
        if let Some(value) = timestamp.map(str::trim).filter(|value| !value.is_empty()) {
            if DateTime::parse_from_rfc3339(value).is_ok() {
                return value.to_string();
            }
        }
        Utc::now().to_rfc3339()
    }

    fn conversation_preview(content: &str) -> String {
        let preview: String = content.chars().take(SESSION_PREVIEW_CHARS).collect();
        if content.chars().count() > SESSION_PREVIEW_CHARS {
            format!("{preview}...")
        } else {
            preview
        }
    }

    fn is_system_principal(principal: &MemoryPrincipal) -> bool {
        principal
            .agent_id
            .as_deref()
            .is_some_and(super::principal::is_system_principal)
            || principal
                .persona_id
                .as_deref()
                .is_some_and(super::principal::is_system_principal)
    }

    /// D4 read-merge: legacy `session_key` candidate(s) that bind to *new
    /// trailing* SQL placeholders, in addition to the canonical key which keeps
    /// its original placeholder. Returns the deduplicated tail of
    /// [`MemoryPrincipal::session_key_candidates`] (everything after the
    /// canonical key). Empty when there is no distinct legacy key, in which case
    /// the predicate degrades to the historical single-key form.
    fn legacy_session_key_params(principal: &MemoryPrincipal) -> Vec<String> {
        let mut candidates = principal.session_key_candidates();
        if candidates.is_empty() {
            candidates
        } else {
            candidates.split_off(1)
        }
    }

    /// C03 owner isolation: 1-based placeholder index for the owner parameter.
    ///
    /// The owner id always binds *after* the D4 legacy session keys, so the
    /// index is the first free trailing slot once those are accounted for.
    /// `legacy_start` is the same first-trailing-placeholder index the legacy
    /// keys were laid out from.
    const fn owner_index(legacy_start: usize, legacy_key_count: usize) -> usize {
        legacy_start + legacy_key_count
    }

    /// D4 read-merge: placeholder indices for the `session_key` predicate.
    ///
    /// `canonical_index` is the existing placeholder bound to
    /// `principal.session_key`; `legacy_start` is the first *new trailing*
    /// placeholder index. With no distinct legacy key the result is
    /// `[canonical_index]` (byte-identical single-key predicate); otherwise the
    /// canonical index is followed by consecutive trailing indices for each
    /// legacy key. When the principal has no `session_key` at all the result is
    /// empty (predicate becomes `FALSE`, matching nothing, as before).
    fn session_indices(
        canonical_index: usize,
        legacy_start: usize,
        principal: &MemoryPrincipal,
        legacy_keys: &[String],
    ) -> Vec<usize> {
        if principal
            .session_key
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            return Vec::new();
        }
        let mut indices = Vec::with_capacity(1 + legacy_keys.len());
        indices.push(canonical_index);
        for offset in 0..legacy_keys.len() {
            indices.push(legacy_start + offset);
        }
        indices
    }
}

#[cfg(test)]
mod tests;

/// Narrow read-only observations over actual owned fixture databases.
/// No arbitrary SQL or raw connection is exposed to fixture callers.
#[cfg(test)]
pub(crate) mod fixture_readback;
#[cfg(test)]
pub(crate) mod golden_vectors;

#[cfg(test)]
impl SqliteMemory {
    pub(crate) fn clear_recovery_key_load_sites(&self) {
        self.recovery_key_load_sites.lock().clear();
    }

    pub(crate) fn recovery_key_load_sites(&self) -> Vec<recovery_authority::RecoveryKeyLoadSite> {
        self.recovery_key_load_sites.lock().clone()
    }

    pub(crate) fn set_recovery_key_load_probe(&self, probe: impl Fn() + Send + Sync + 'static) {
        *self.recovery_key_load_probe.lock() = Some(Arc::new(probe));
    }

    /// Seed a historical payload without changing its event identity.
    pub(crate) fn replace_event_payload_for_test(&self, event_id: &str, payload: &str) -> anyhow::Result<()> {
        let updated = self.pool.write().execute(
            "UPDATE message_events SET raw_payload_json = ?1 WHERE event_id = ?2",
            params![payload, event_id],
        )?;
        anyhow::ensure!(updated == 1, "historical event not found");
        Ok(())
    }

    /// Remove a session's projected transcript rows of `role`, leaving their
    /// durable events: the store a process leaves when it exits between a
    /// terminal commit and its transcript projection. Returns the rows removed.
    pub(crate) fn remove_conversation_turns_for_test(&self, session_key: &str, role: &str) -> anyhow::Result<usize> {
        Ok(self.pool.write().execute(
            "DELETE FROM conversation_turns WHERE session_key = ?1 AND role = ?2",
            params![session_key, role],
        )?)
    }

    /// Corrupt source metadata while retaining the durable event identity.
    pub(crate) fn replace_event_channel_for_test(&self, event_id: &str, channel: &str) -> anyhow::Result<()> {
        let updated = self.pool.write().execute(
            "UPDATE message_events SET channel = ?1 WHERE event_id = ?2",
            params![channel, event_id],
        )?;
        anyhow::ensure!(updated == 1, "source event not found");
        Ok(())
    }

    /// Corrupt the ingress source while retaining the durable event identity.
    pub(crate) fn replace_event_source_for_test(&self, run_id: &str, source: &str) -> anyhow::Result<()> {
        let updated = self.pool.write().execute(
            "UPDATE message_events SET source = ?1 WHERE run_id = ?2",
            params![source, run_id],
        )?;
        anyhow::ensure!(updated >= 1, "source event not found");
        Ok(())
    }

    /// Corrupt stored event bytes while retaining the durable event identity.
    pub(crate) fn replace_event_content_for_test(&self, event_id: &str, content: &str) -> anyhow::Result<()> {
        let updated = self.pool.write().execute(
            "UPDATE message_events SET content = ?1 WHERE event_id = ?2",
            params![content, event_id],
        )?;
        anyhow::ensure!(updated == 1, "content event not found");
        Ok(())
    }

    /// Attempt to relabel a settled recovery receipt; the immutable trigger refuses this.
    pub(crate) fn replace_recovery_attestation_state_for_test(&self, state: &str) -> anyhow::Result<()> {
        self.pool
            .write()
            .execute("UPDATE recovery_attestations SET state = ?1", params![state])?;
        Ok(())
    }

    pub(crate) fn reject_user_events_for_test(&self) -> anyhow::Result<()> {
        self.pool.write().execute_batch(
            "CREATE TRIGGER reject_test_ingress BEFORE INSERT ON message_events
             WHEN NEW.role = 'user' BEGIN SELECT RAISE(ABORT, 'inbound write rejected by store'); END;",
        )?;
        Ok(())
    }
}
