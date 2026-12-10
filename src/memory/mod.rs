//! Memory subsystem root: backend factories, embedding credential routing, and startup maintenance.

pub(crate) mod active_view;
pub mod agent_erasure;
pub mod agent_registry;
pub(crate) mod artifact_summary;
pub mod backend;
pub mod branch_copy;
pub mod child_sessions;
pub mod chunker;
pub mod compaction;
pub mod document;
pub mod embeddings;
pub mod encrypted_scope;
pub mod erasure;
pub mod fabric;
pub mod filter;
pub(crate) mod forgotten_tokens;
pub mod hygiene;
pub mod ingress_recovery;
pub mod lucid;
pub mod markdown;
pub mod message_retention;
pub mod none;
pub mod owner_predicate;
pub mod postgres;
pub mod principal;
pub(crate) mod printed_keys;
pub mod project_scope;
pub mod recovery_authority;
pub mod retrieval;
pub mod rf_messages;
pub(crate) mod router_history;
pub mod sealed_rows;
pub mod session_predicate;
pub(crate) mod session_transcript;
pub mod snapshot;
pub mod sqlite;
pub mod sync;
pub mod topic;
pub mod traits;
pub mod vector;
pub mod write_provenance;

pub use self::backend::{
    MemoryBackendKind, classify_memory_backend, default_memory_backend_key, memory_backend_profile,
    selectable_memory_backends, serves_tool_execution_ledger,
};
pub use self::fabric::{
    MemoryEventRecording, MemoryEventWatcher, MemoryFabric, MessageEventScope, RuntimeAuthorityGuard,
};
pub use self::filter::{should_autosave_content, should_autosave_content_with_min};
pub use self::lucid::LucidMemory;
pub use self::markdown::MarkdownMemory;
pub use self::none::NoneMemory;
pub use self::postgres::PostgresMemory;
pub use self::principal::MemoryWriteContext;
pub use self::rf_messages::{
    RfAdmission, RfAdmissionRefused, RfAttempt, RfAttemptLookup, RfDeletedAgent, RfForget, RfForgetCounts,
    RfForgetRefused, RfHistoryTurn, RfMessageDelete, RfMessageKey, RfReplyDelete, RfRun, RfRunTerminal,
};
pub use self::router_history::{
    RouterHistoryCommitReceipt, RouterHistoryDomain, RouterHistoryRead, RouterHistoryReadEvidence, RouterHistoryRow,
    RouterHistoryWriteEvidence,
};
pub use self::sqlite::SqliteMemory;
pub use self::traits::{
    AgentPartition, AgentPartitionUnreadable, AgentScopeRefused, AgentScopeUnsupported, CALLER_KEYED_SESSION_CHANNEL,
    ChatProfile, CompactionRun, CompactionRunInput, CompactionSourceEventRange, ConversationSessionOwner,
    ConversationSessionSummary, ConversationTurn, CopySweep, DocumentChunkRecord, DocumentIngestInput, DocumentRecord,
    DocumentSearchResult, ForgetReport, LifecycleState, Memory, MemoryCategory, MemoryDraft, MemoryDraftInput,
    MemoryEntry, MemoryEvent, MemoryEventInput, MemoryLink, MemoryLinkInput, MemoryPrincipal, MemoryReadMode,
    MemoryStoreMetadata, MemoryVisibility, MessageEvent, MessageEventInput, MessageEventSource, MessageEventSubject,
    PartitionKey, RetrievalTrace, RetrievalTraceInput, RetrievedContextItem, SealedLedgerPayload, SessionClaim,
    SessionContextQuery, SharedContextQuery, VerificationStatus,
};

#[cfg(all(test, not(doc)))]
mod agent_scope_tests;

use crate::config::{
    EmbeddingRouteConfig, IdentityBindingConfig, MemoryConfig, StorageProviderConfig, UserPolicyConfig,
};
use crate::runtime::sqlite_pool::begin_immediate;
use anyhow::{Context, Result as AnyResult};
use chrono::Local;
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

type BoxedMemory = Box<dyn Memory>;

/// Key prefix shared by Ramflux scoped writers and snapshot exclusion.
pub(crate) const RAMFLUX_MEMORY_KEY_PREFIX: &str = "rf:";

/// True for a ramflux conversation-scoped row of the shared base store.
///
/// Surfaces that read the base store without a ramflux memory view drop these
/// rows after the read; the view itself (`EncryptedScope`) reads them through
/// its inner store and is not filtered.
pub(crate) fn is_ramflux_scoped_key(key: &str) -> bool {
    key.starts_with(RAMFLUX_MEMORY_KEY_PREFIX)
}

fn dispatch_backend_construction(
    selected_backend: &str,
    workspace_root: &Path,
    mem_settings: &MemoryConfig,
    mut make_sqlite: impl FnMut() -> AnyResult<SqliteMemory>,
    mut make_postgres: impl FnMut() -> AnyResult<PostgresMemory>,
    context_tag: &str,
) -> AnyResult<BoxedMemory> {
    let classified = classify_memory_backend(selected_backend);
    let engine: BoxedMemory = match classified {
        MemoryBackendKind::Sqlite => Box::new(make_sqlite()?),
        MemoryBackendKind::Lucid => Box::new(LucidMemory::new(workspace_root, make_sqlite()?, mem_settings)),
        MemoryBackendKind::Postgres => Box::new(make_postgres()?),
        MemoryBackendKind::Markdown => Box::new(MarkdownMemory::new(workspace_root)),
        MemoryBackendKind::None => Box::new(NoneMemory::new()),
        _ => {
            tracing::warn!(
                backend = %crate::agent::diagnostics::text_class(selected_backend),
                storage_provider_context_is_empty = context_tag.is_empty(),
                "Unknown memory backend, falling back to markdown"
            );
            Box::new(MarkdownMemory::new(workspace_root))
        }
    };
    Ok(engine)
}

/// Resolves the lowercase active backend identifier, preferring a non-empty `[storage.provider]` override.
pub fn effective_memory_backend_name(
    configured_backend: &str,
    storage_override: Option<&StorageProviderConfig>,
) -> String {
    let raw_selection = storage_override
        .map(|provider_cfg| provider_cfg.provider.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| configured_backend.trim());
    raw_selection.to_ascii_lowercase()
}

/// Identifies legacy model-generated `assistant_resp` / `assistant_resp_*` autosave keys.
pub fn r#is_assistant_autosave_key(candidate_key: &str) -> bool {
    let trimmed = candidate_key.trim();
    trimmed.eq_ignore_ascii_case("assistant_resp")
        || (trimmed.len() >= "assistant_resp_".len()
            && trimmed
                .get(.."assistant_resp_".len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("assistant_resp_")))
}

#[derive(Clone, Eq, PartialEq)]
struct SelectedEmbedderSpec {
    vendor: String,
    model_id: String,
    vector_dims: usize,
    credential: Option<String>,
    endpoint_url: Option<String>,
}

impl std::fmt::Debug for SelectedEmbedderSpec {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redacted_cred = self.credential.as_ref().map(|_| "[REDACTED]");
        let mut dbg = formatter.debug_struct("SelectedEmbedderSpec");
        dbg.field("vendor", &self.vendor);
        dbg.field("model_id", &self.model_id);
        dbg.field("vector_dims", &self.vector_dims);
        dbg.field("credential", &redacted_cred);
        dbg.field("endpoint_url", &self.endpoint_url);
        std::fmt::DebugStruct::finish(&mut dbg)
    }
}

/// The root credential and the provider it was issued for.
///
/// The memory embedder may be a different vendor from the chat provider
/// (`[memory] embedding_provider`, or an `[[embedding_routes]]` entry), so the
/// root `api_key` is released to it only when it is the same provider
/// identity as the one the key was configured for. A route's own `api_key` is
/// that route's credential and is always used. No `Debug`: it holds a secret.
#[derive(Clone, Copy, Default)]
pub struct EmbeddingRootCredential<'a> {
    owner: Option<&'a str>,
    api_key: Option<&'a str>,
    api_url: Option<&'a str>,
    source_config: Option<&'a crate::config::Config>,
}

impl<'a> EmbeddingRootCredential<'a> {
    /// The root `api_key`, issued for the configured default provider (with
    /// the same catalog-owned fallback the provider resolution uses).
    #[must_use]
    pub fn from_config(config: &'a crate::config::Config) -> Self {
        Self {
            owner: Some(crate::providers::selection::default_provider(config)),
            api_key: config.api_key.as_deref(),
            api_url: config.api_url.as_deref(),
            source_config: Some(config),
        }
    }

    /// A credential the caller vouches was issued for `provider`.
    #[must_use]
    pub const fn issued_for(provider: &'a str, api_key: Option<&'a str>) -> Self {
        Self {
            owner: Some(provider),
            api_key,
            api_url: None,
            source_config: None,
        }
    }

    /// No root credential at all.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            owner: None,
            api_key: None,
            api_url: None,
            source_config: None,
        }
    }

    fn active_project_id(&self) -> Option<String> {
        self.source_config.and_then(crate::config::Config::active_project_id)
    }

    /// The root key and the base URL it belongs to, if `embedding_provider` is
    /// the provider the key was issued for.
    fn release_to(&self, embedding_provider: &str) -> (Option<String>, Option<String>) {
        let Some(key) =
            crate::providers::credential_for_provider_identity(embedding_provider, &[(self.owner, self.api_key)])
        else {
            return (None, None);
        };
        let honours_base_url =
            crate::providers::ProviderId::of(embedding_provider) == crate::providers::ProviderId::of("openai");
        let url = honours_base_url
            .then_some(self.api_url)
            .flatten()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string);
        (Some(key.to_string()), url)
    }
}

/// The provider and model the memory embedder of `config` selects, after
/// its `hint:` embedding route: the embedding default the configuration
/// transaction validates (PMM-D-5, D-078 T-3). No credential is read. An
/// embedding hint no route carries comes back unresolved (`hint:<x>`).
#[must_use]
pub(crate) fn configured_embedder(config: &crate::config::Config) -> (String, String) {
    let resolved = select_embedder_spec(
        &config.memory,
        &config.embedding_routes,
        EmbeddingRootCredential::none(),
    );
    (resolved.vendor, resolved.model_id)
}

fn select_embedder_spec(
    mem_cfg: &MemoryConfig,
    routes: &[EmbeddingRouteConfig],
    root_cred: EmbeddingRootCredential<'_>,
) -> SelectedEmbedderSpec {
    let base_vendor = mem_cfg.embedding_provider.trim();
    let (base_secret, base_endpoint) = root_cred.release_to(base_vendor);
    let base_spec = SelectedEmbedderSpec {
        vendor: base_vendor.to_owned(),
        model_id: mem_cfg.embedding_model.trim().to_owned(),
        vector_dims: mem_cfg.embedding_dimensions,
        credential: base_secret,
        endpoint_url: base_endpoint,
    };

    let configured_model_str = mem_cfg.embedding_model.as_str();
    let raw_hint = configured_model_str.strip_prefix("hint:").map_or("", str::trim);
    if raw_hint.is_empty() {
        return base_spec;
    }

    let Some(matched_route) = routes.iter().find(|entry| entry.hint.trim() == raw_hint) else {
        let hint_class = crate::agent::diagnostics::text_class(raw_hint);
        tracing::warn!(hint = %hint_class, "unmatched embedding route hint; reverting to base [memory] embedder settings");
        return base_spec;
    };

    let route_vendor = matched_route.provider.trim();
    let route_model = matched_route.model.trim();
    let route_dims = matched_route.dimensions.unwrap_or(mem_cfg.embedding_dimensions);
    if route_vendor.is_empty() || route_model.is_empty() || route_dims == 0 {
        let hint_class = crate::agent::diagnostics::text_class(raw_hint);
        tracing::warn!(hint = %hint_class, "incomplete embedding route entry; reverting to base [memory] embedder settings");
        return base_spec;
    }

    let explicit_route_key = match matched_route.api_key.as_ref() {
        Some(raw_secret) if !raw_secret.trim().is_empty() => Some(raw_secret.trim().to_owned()),
        _ => None,
    };

    let (credential, endpoint_url) =
        explicit_route_key.map_or_else(|| root_cred.release_to(route_vendor), |secret| (Some(secret), None));
    SelectedEmbedderSpec {
        vendor: route_vendor.to_owned(),
        model_id: route_model.to_owned(),
        vector_dims: route_dims,
        credential,
        endpoint_url,
    }
}

/// Preserve concrete local computation authority for Router admission. Other
/// providers remain ordinary dynamic embedders and gain no local-call permit.
pub(crate) enum ConfiguredEmbedding {
    LocalHash(Arc<embeddings::LocalHashEmbedding>),
    Other(Arc<dyn embeddings::EmbeddingProvider>),
}

pub(crate) fn create_configured_embedder(config: &crate::config::Config) -> ConfiguredEmbedding {
    let resolved = select_embedder_spec(
        &config.memory,
        &config.embedding_routes_with_references(),
        EmbeddingRootCredential::from_config(config),
    );
    let catalog = crate::providers::selection::catalog_for(config);
    if resolved.vendor.trim().eq_ignore_ascii_case("local")
        && crate::providers::selection::check_embedder(&catalog, &resolved.vendor, &resolved.model_id).is_ok()
    {
        ConfiguredEmbedding::LocalHash(Arc::new(embeddings::LocalHashEmbedding::new(
            &resolved.model_id,
            resolved.vector_dims,
        )))
    } else {
        ConfiguredEmbedding::Other(Arc::from(build_embedder(&resolved, &catalog)))
    }
}

pub fn create_embedder_from_config(config: &crate::config::Config) -> Arc<dyn embeddings::EmbeddingProvider> {
    match create_configured_embedder(config) {
        ConfiguredEmbedding::LocalHash(embedder) => embedder,
        ConfiguredEmbedding::Other(embedder) => embedder,
    }
}

/// Build the embedder `resolved` selects, after resolving it for embeddings
/// against `catalog`. A selection the resolver refuses is reported and builds
/// the no-op embedder (memory then recalls by keyword).
fn build_embedder(
    resolved: &SelectedEmbedderSpec,
    catalog: &crate::providers::catalog::CatalogView,
) -> Box<dyn embeddings::EmbeddingProvider> {
    if let Err(refusal) = crate::providers::selection::check_embedder(catalog, &resolved.vendor, &resolved.model_id) {
        tracing::warn!(
            provider = %crate::providers::redact_endpoint_userinfo(&resolved.vendor),
            model = %crate::providers::redact_endpoint_userinfo(&resolved.model_id),
            refusal = %crate::agent::diagnostics::error_class(&refusal),
            "embedder refused, memory recall falls back to keywords"
        );
        return Box::new(embeddings::NoopEmbedding);
    }
    embeddings::create_embedding_provider_with_base_url(
        &resolved.vendor,
        resolved.credential.as_deref(),
        resolved.endpoint_url.as_deref(),
        &resolved.model_id,
        resolved.vector_dims,
    )
}

/// File name of the dedicated tool-execution ledger, opened inside the
/// workspace `memory/` directory when the configured backend cannot serve as
/// one itself.
const TOOL_LEDGER_DB_FILE: &str = "tool-ledger.db";

/// Process-wide cache of dedicated ledgers, keyed by ledger file path.
static TOOL_LEDGERS: std::sync::OnceLock<parking_lot::Mutex<std::collections::HashMap<PathBuf, Arc<SqliteMemory>>>> =
    std::sync::OnceLock::new();

/// Resolve the durable ledger that backs tool-execution idempotency.
pub fn tool_execution_ledger(memory: &Arc<dyn Memory>, workspace_dir: &Path) -> Option<Arc<dyn Memory>> {
    if backend::serves_tool_execution_ledger(memory.name()) {
        return Some(Arc::clone(memory));
    }
    dedicated_tool_execution_ledger(workspace_dir)
}

/// Open the workspace-local tool-execution ledger without consulting a memory backend.
pub fn dedicated_tool_execution_ledger(workspace_dir: &Path) -> Option<Arc<dyn Memory>> {
    let path = workspace_dir.join("memory").join(TOOL_LEDGER_DB_FILE);
    let cache = TOOL_LEDGERS.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()));
    let mut guard = cache.lock();
    if let Some(existing) = guard.get(&path) {
        return Some(Arc::clone(existing) as Arc<dyn Memory>);
    }
    match SqliteMemory::new_with_path(path.clone()) {
        Ok(ledger) => {
            let ledger = Arc::new(ledger);
            guard.insert(path, Arc::clone(&ledger));
            Some(ledger as Arc<dyn Memory>)
        }
        Err(error) => {
            tracing::error!(
                path = %crate::agent::diagnostics::text_class(&path.display().to_string()),
                error = %crate::agent::diagnostics::error_class(&error),
                "unable to open the dedicated tool-execution ledger; side-effecting tools will be refused"
            );
            None
        }
    }
}

/// Instantiates the configured memory backend for `workspace_root` using an embedder-scoped `api_key`.
pub fn r#create_memory(mem_cfg: &MemoryConfig, workspace_root: &Path, api_key: Option<&str>) -> AnyResult<BoxedMemory> {
    let root = EmbeddingRootCredential::issued_for(&mem_cfg.embedding_provider, api_key);
    create_memory_with_storage_and_routes_with_acl(mem_cfg, &[], None, workspace_root, root, &[], &[])
}

/// Instantiates the configured memory backend with an optional `[storage.provider]` override.
pub fn r#create_memory_with_storage(
    mem_cfg: &MemoryConfig,
    storage_override: Option<&StorageProviderConfig>,
    workspace_root: &Path,
    root_cred: EmbeddingRootCredential<'_>,
) -> AnyResult<BoxedMemory> {
    create_memory_with_storage_and_routes_with_acl(mem_cfg, &[], storage_override, workspace_root, root_cred, &[], &[])
}

/// Instantiates the configured memory backend with optional storage override and embedding routes.
pub fn r#create_memory_with_storage_and_routes(
    mem_cfg: &MemoryConfig,
    routes: &[EmbeddingRouteConfig],
    storage_override: Option<&StorageProviderConfig>,
    workspace_root: &Path,
    root_cred: EmbeddingRootCredential<'_>,
) -> AnyResult<BoxedMemory> {
    create_memory_with_storage_and_routes_with_acl(
        mem_cfg,
        routes,
        storage_override,
        workspace_root,
        root_cred,
        &[],
        &[],
    )
}

#[allow(clippy::cast_possible_truncation, clippy::module_name_repetitions)]
fn open_configured_sqlite_engine(
    mem_cfg: &MemoryConfig,
    workspace_root: &Path,
    embed_spec: &SelectedEmbedderSpec,
    default_project_id: Option<String>,
) -> AnyResult<SqliteMemory> {
    let embedding_engine: Arc<dyn embeddings::EmbeddingProvider> = Arc::from(build_embedder(
        embed_spec,
        &crate::providers::catalog::CatalogView::default(),
    ));
    let dense_w = mem_cfg.vector_weight as f32;
    let lexical_w = mem_cfg.keyword_weight as f32;
    let engine = SqliteMemory::with_embedder_with_acl(
        workspace_root,
        embedding_engine,
        dense_w,
        lexical_w,
        mem_cfg.embedding_cache_size,
        mem_cfg.sqlite_open_timeout_secs,
        mem_cfg.acl_enabled,
        mem_cfg.sqlite_read_pool_size,
    )?
    .with_vector_candidate_cap(mem_cfg.vector_candidate_cap)
    .with_project_id(default_project_id);
    Ok(engine)
}

#[allow(clippy::cast_possible_truncation, clippy::module_name_repetitions)]
fn open_configured_postgres_engine(
    storage_override: Option<&StorageProviderConfig>,
    embed_spec: &SelectedEmbedderSpec,
    mem_cfg: &MemoryConfig,
) -> AnyResult<PostgresMemory> {
    let pg_cfg = storage_override.context("memory backend 'postgres' requires [storage.provider.config] settings")?;
    let raw_db_url = pg_cfg.db_url.as_ref().map(|s| s.trim()).unwrap_or_default();
    if raw_db_url.is_empty() {
        anyhow::bail!("memory backend 'postgres' requires [storage.provider.config].db_url (or dbURL)");
    }

    let embedding_engine: Arc<dyn embeddings::EmbeddingProvider> = Arc::from(build_embedder(
        embed_spec,
        &crate::providers::catalog::CatalogView::default(),
    ));
    let dense_w = mem_cfg.vector_weight as f32;
    let lexical_w = mem_cfg.keyword_weight as f32;
    PostgresMemory::with_embedder_and_cache(
        raw_db_url,
        &pg_cfg.schema,
        &pg_cfg.table,
        pg_cfg.connect_timeout_secs,
        embedding_engine,
        dense_w,
        lexical_w,
        mem_cfg.embedding_cache_size,
        pg_cfg.pool_max_size,
    )
}

/// Instantiates the configured memory backend with storage override, embedding routes, and startup ACL records.
pub fn create_memory_with_storage_and_routes_with_acl(
    mem_cfg: &MemoryConfig,
    routes: &[EmbeddingRouteConfig],
    storage_override: Option<&StorageProviderConfig>,
    workspace_root: &Path,
    root_cred: EmbeddingRootCredential<'_>,
    identity_bindings: &[IdentityBindingConfig],
    user_policies: &[UserPolicyConfig],
) -> AnyResult<BoxedMemory> {
    let selected_name = effective_memory_backend_name(&mem_cfg.backend, storage_override);
    #[cfg(feature = "wasm-plugins")]
    if selected_name.starts_with("wasm:") {
        return crate::plugins::runtime::resolve_process_storage(&selected_name)
            .ok_or_else(|| anyhow::anyhow!("WASM storage backend '{selected_name}' is not loaded in this process"));
    }
    let resolved_kind = classify_memory_backend(&selected_name);
    let sqlite_family = matches!(resolved_kind, MemoryBackendKind::Sqlite | MemoryBackendKind::Lucid);
    let active_project = root_cred.active_project_id();
    let embed_spec = select_embedder_spec(mem_cfg, routes, root_cred);

    if mem_cfg.auto_hydrate && sqlite_family && snapshot::should_hydrate(workspace_root) {
        tracing::info!("cold boot detected; restoring core memories from workspace snapshot");
        match snapshot::hydrate_from_snapshot(workspace_root) {
            Ok(restored_total) => {
                let hydrated_entries: usize = restored_total;
                if hydrated_entries > 0 {
                    tracing::info!(hydrated_entries, "restored core memories from workspace snapshot");
                }
            }
            Err(hydrate_err) => {
                tracing::warn!(
                    error = %crate::agent::diagnostics::error_class(&hydrate_err),
                    "memory hydration failed"
                );
            }
        }
    }

    let instance = dispatch_backend_construction(
        selected_name.as_str(),
        workspace_root,
        mem_cfg,
        || open_configured_sqlite_engine(mem_cfg, workspace_root, &embed_spec, active_project.clone()),
        || open_configured_postgres_engine(storage_override, &embed_spec, mem_cfg),
        "",
    )?;

    if let Err(hygiene_err) = hygiene::run_if_due(mem_cfg, workspace_root) {
        tracing::warn!(
            error = %crate::agent::diagnostics::error_class(&hygiene_err),
            "memory hygiene skipped"
        );
    }
    message_retention::run_once(instance.as_ref(), mem_cfg.message_retention_days, 2);
    if sqlite_family {
        if let Err(snap_err) = snapshot::export_snapshot(workspace_root) {
            tracing::warn!(
                error = %crate::agent::diagnostics::error_class(&snap_err),
                "memory snapshot skipped"
            );
        }
        if let Err(acl_err) = upsert_acl_bootstrap(workspace_root, identity_bindings, user_policies) {
            tracing::warn!(
                error = %crate::agent::diagnostics::error_class(&acl_err),
                "memory ACL bootstrap upsert skipped"
            );
        }
    }

    Ok(instance)
}

fn upsert_acl_bootstrap(
    workspace_dir: &Path,
    identity_bindings: &[IdentityBindingConfig],
    user_policies: &[UserPolicyConfig],
) -> AnyResult<()> {
    if identity_bindings.is_empty() && user_policies.is_empty() {
        return Ok(());
    }

    let db_path = workspace_dir.join("memory").join("brain.db");
    let mut conn = Connection::open(db_path)?;
    crate::runtime::sqlite_pool::install_busy_handler(&mut conn)?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;

    let tx = begin_immediate(&conn)?;
    let now = Local::now().to_rfc3339();

    for binding in identity_bindings {
        tx.execute(
            "INSERT INTO identity_bindings (id, user_id, channel, channel_account, display_name, bound_at, bound_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'system')
             ON CONFLICT(channel, channel_account) DO UPDATE SET
                 user_id = excluded.user_id,
                 display_name = excluded.display_name,
                 bound_at = excluded.bound_at,
                 bound_by = excluded.bound_by",
            params![
                Uuid::new_v4().to_string(),
                binding.user_id,
                binding.channel,
                binding.channel_account,
                binding.display_name,
                now
            ],
        )?;
    }

    for policy in user_policies {
        let projects = serde_json::to_string(&policy.projects)?;
        let blocked_patterns = serde_json::to_string(&policy.blocked_patterns)?;
        tx.execute(
            "INSERT INTO user_policies (user_id, role, projects, visibility_ceiling, blocked_patterns, policy_version, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)
             ON CONFLICT(user_id) DO UPDATE SET
                 role = excluded.role,
                 projects = excluded.projects,
                 visibility_ceiling = excluded.visibility_ceiling,
                 blocked_patterns = excluded.blocked_patterns,
                 policy_version = excluded.policy_version,
                 updated_at = excluded.updated_at",
            params![
                policy.user_id,
                policy.role,
                projects,
                policy.visibility_ceiling,
                blocked_patterns,
                now
            ],
        )?;
    }

    tx.commit()?;
    Ok(())
}

/// Opens a persistent local memory backend suitable for CLI data migration (`sqlite`, `lucid`, or `markdown`).
pub fn create_memory_for_migration(target_backend: &str, workspace_root: &Path) -> AnyResult<BoxedMemory> {
    if target_backend.starts_with("wasm:") {
        anyhow::bail!("memory migration for WASM storage backend '{target_backend}' is unsupported");
    }
    match classify_memory_backend(target_backend) {
        MemoryBackendKind::None => {
            anyhow::bail!(
                "memory backend 'none' disables persistence; choose sqlite, lucid, or markdown before migration"
            )
        }
        MemoryBackendKind::Postgres => {
            anyhow::bail!(
                "memory migration for backend 'postgres' is unsupported; migrate with sqlite or markdown first"
            )
        }
        _ => {}
    }

    let baseline_cfg = MemoryConfig::default();
    dispatch_backend_construction(
        target_backend,
        workspace_root,
        &baseline_cfg,
        || SqliteMemory::new(workspace_root),
        || anyhow::bail!("postgres backend is inapplicable to local workspace migration"),
        "migration",
    )
}

#[cfg(all(test, not(doc)))]
mod tests {
    use super::*;
    use crate::config::{EmbeddingRouteConfig, StorageProviderConfig};
    use tempfile::TempDir;

    /// D-067: hygiene and snapshot export run after `SqliteMemory` initializes its tables.
    #[core::prelude::v1::test]
    fn hygiene_and_snapshot_run_after_the_schema_exists_on_a_fresh_workspace() {
        let sandbox = TempDir::new().expect("test: tempdir");
        let memory_dir = sandbox.path().join("memory");
        std::fs::create_dir_all(&memory_dir).expect("test: create memory dir");
        Connection::open(memory_dir.join("brain.db"))
            .expect("test: open pre-existing brain.db")
            .execute_batch("CREATE TABLE other_store (id TEXT PRIMARY KEY);")
            .expect("test: seed unrelated table");
        let mut mem_cfg = MemoryConfig::default();
        mem_cfg.backend = String::from("sqlite");
        let engine = create_memory(&mem_cfg, sandbox.path(), Option::None).expect("test: build sqlite memory");
        assert_eq!(engine.name(), "sqlite", "expected sqlite engine");
        assert!(
            sandbox.path().join("state").join("memory_hygiene_state.json").is_file(),
            "hygiene completed and recorded its run"
        );
    }

    #[core::prelude::v1::test]
    fn memory_factories_instantiate_expected_backends_and_reject_invalid_targets() {
        for (requested, expected_name) in [
            ("sqlite", "sqlite"),
            ("markdown", "markdown"),
            ("lucid", "lucid"),
            ("none", "none"),
            ("unrecognized-store", "markdown"),
        ] {
            let sandbox = TempDir::new().expect("test: tempdir");
            let mut mem_cfg = MemoryConfig::default();
            mem_cfg.backend = String::from(requested);
            let engine = create_memory(&mem_cfg, sandbox.path(), Option::None).expect("test: create_memory");
            assert_eq!(engine.name(), expected_name, "unexpected backend for {requested}");
        }

        let mig_dir = TempDir::new().expect("test: migration tempdir");
        let lucid_mig = create_memory_for_migration("lucid", mig_dir.path()).expect("test: lucid migration");
        assert_eq!(lucid_mig.name(), "lucid");

        let Err(none_err) = create_memory_for_migration("none", mig_dir.path()) else {
            panic!("test: none must fail migration");
        };
        assert!(none_err.to_string().contains("disables persistence"));

        let mut pg_override = StorageProviderConfig::default();
        pg_override.provider = String::from("postgres");
        pg_override.db_url = Option::None;
        assert_eq!(effective_memory_backend_name("sqlite", Some(&pg_override)), "postgres");

        let mut pg_mem_cfg = MemoryConfig::default();
        pg_mem_cfg.backend = String::from("postgres");
        let Err(pg_err) = create_memory_with_storage(
            &pg_mem_cfg,
            Some(&pg_override),
            mig_dir.path(),
            EmbeddingRootCredential::none(),
        ) else {
            panic!("test: postgres without db_url must fail");
        };
        assert!(pg_err.to_string().contains("db_url"));
    }

    #[core::prelude::v1::test]
    fn legacy_assistant_autosave_keys_are_classified_case_insensitively() {
        for positive in ["assistant_resp", "assistant_resp_99", "  ASSISTANT_RESP_token "] {
            assert!(
                is_assistant_autosave_key(positive),
                "expected {positive} to match legacy assistant autosave prefix"
            );
        }
        for negative in ["assistant_response", "user_msg_42", "core_fact"] {
            assert!(
                !is_assistant_autosave_key(negative),
                "expected {negative} not to match assistant autosave prefix"
            );
        }
    }

    #[core::prelude::v1::test]
    fn embedder_route_selection_handles_direct_routed_missing_and_malformed_hints() {
        let root_cred = EmbeddingRootCredential::issued_for("openai", Some("root-oai-secret"));

        let mut direct_cfg = MemoryConfig::default();
        direct_cfg.embedding_provider = String::from("openai");
        direct_cfg.embedding_model = String::from("text-embedding-3-small");
        direct_cfg.embedding_dimensions = 1536;
        let direct_actual = select_embedder_spec(&direct_cfg, &[], root_cred);
        let direct_expected = SelectedEmbedderSpec {
            vendor: String::from("openai"),
            model_id: String::from("text-embedding-3-small"),
            vector_dims: 1536,
            credential: Some(String::from("root-oai-secret")),
            endpoint_url: None,
        };
        assert_eq!(direct_actual, direct_expected);

        let mut hinted_cfg = MemoryConfig::default();
        hinted_cfg.embedding_provider = String::from("none");
        hinted_cfg.embedding_model = String::from("hint:dense");
        hinted_cfg.embedding_dimensions = 1536;
        let route_dims = 1024_usize;
        let valid_route = EmbeddingRouteConfig {
            hint: String::from("dense"),
            provider: String::from("custom:https://embed.example.org/v1"),
            model: String::from("bge-large"),
            dimensions: Option::Some(route_dims),
            api_key: Some(String::from("dedicated-route-secret")),
            credential_ref: None,
        };
        let routed_actual = select_embedder_spec(&hinted_cfg, std::slice::from_ref(&valid_route), root_cred);
        let routed_expected = SelectedEmbedderSpec {
            vendor: String::from("custom:https://embed.example.org/v1"),
            model_id: String::from("bge-large"),
            vector_dims: 1024,
            credential: Some(String::from("dedicated-route-secret")),
            endpoint_url: None,
        };
        assert_eq!(routed_actual, routed_expected);

        let mut fallback_cfg = direct_cfg;
        fallback_cfg.embedding_model = String::from("hint:dense");
        let expected_fallback = SelectedEmbedderSpec {
            vendor: String::from("openai"),
            model_id: String::from("hint:dense"),
            vector_dims: 1536,
            credential: Some(String::from("root-oai-secret")),
            endpoint_url: None,
        };
        assert_eq!(select_embedder_spec(&fallback_cfg, &[], root_cred), expected_fallback);

        let mut broken_route = valid_route;
        broken_route.provider.clear();
        broken_route.dimensions = Option::Some(0_usize);
        broken_route.api_key = Option::None;
        let broken_actual = select_embedder_spec(&fallback_cfg, &[broken_route], root_cred);
        assert_eq!(broken_actual, expected_fallback);
    }

    #[core::prelude::v1::test]
    fn tool_execution_ledger_reuses_a_backend_that_already_keeps_an_event_log() {
        let dir = tempfile::TempDir::new().expect("test: tempdir");
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(dir.path()).expect("test: sqlite memory"));
        let ledger = tool_execution_ledger(&memory, dir.path()).expect("test: ledger");
        assert!(
            Arc::ptr_eq(&memory, &ledger),
            "a ledger-capable backend must serve as its own ledger"
        );
    }

    #[core::prelude::v1::test]
    fn tool_execution_ledger_opens_a_dedicated_store_for_a_backend_without_an_event_log() {
        let dir = tempfile::TempDir::new().expect("test: tempdir");
        let memory: Arc<dyn Memory> = Arc::new(MarkdownMemory::new(dir.path()));
        let ledger = tool_execution_ledger(&memory, dir.path()).expect("test: ledger");
        assert_eq!(ledger.name(), "sqlite");
        assert!(
            dir.path().join("memory").join(TOOL_LEDGER_DB_FILE).exists(),
            "the dedicated ledger must be a real file in the workspace"
        );
        let again = tool_execution_ledger(&memory, dir.path()).expect("test: ledger");
        assert!(
            Arc::ptr_eq(&ledger, &again),
            "the dedicated ledger must be opened once per workspace"
        );
    }

    #[core::prelude::v1::test]
    fn tool_execution_ledger_is_absent_when_the_dedicated_store_cannot_be_opened() {
        let dir = tempfile::TempDir::new().expect("test: tempdir");
        let blocked = dir.path().join("workspace-is-a-file");
        std::fs::write(&blocked, "not a directory").expect("test: block the workspace");
        let memory: Arc<dyn Memory> = Arc::new(NoneMemory::new());
        assert!(
            tool_execution_ledger(&memory, &blocked).is_none(),
            "an unopenable ledger must stay absent so side effects keep being refused"
        );
    }
}

/// C0-D: the root key belongs to the configured default provider. The
/// embedder receives it only when it is that provider.
#[cfg(all(test, not(doc)))]
mod embedder_credential_tests {
    use crate::config::Config;
    use crate::providers::credential_probe::CredentialProbe;

    const ROOT_SENTINEL: &str = "C0-EMBED-ROOT-SENTINEL";
    const ROUTE_SENTINEL: &str = "C0-EMBED-ROUTE-SENTINEL";

    fn root_config(temp: &tempfile::TempDir) -> Config {
        let mut config = Config::default();
        config.workspace_dir = temp.path().to_path_buf();
        config.config_path = temp.path().join("config.toml");
        config.default_provider = Some("openai".to_string());
        config.api_key = Some(ROOT_SENTINEL.to_string());
        config.memory.embedding_model = "probe-embed".to_string();
        config.memory.embedding_dimensions = 3;
        config
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_embedding_provider_other_than_the_default_does_not_receive_the_root_key() {
        let temp = tempfile::tempdir().expect("test: temp dir");
        let probe = CredentialProbe::start().await;
        let mut config = root_config(&temp);
        config.memory.embedding_provider = probe.custom_provider();

        let embedder = super::create_embedder_from_config(&config);
        let _vectors = embedder.embed(&["probe"]).await;

        assert_eq!(probe.requests().len(), 1);
        assert!(
            !probe.saw(ROOT_SENTINEL),
            "the root key reached another embedding vendor"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_keyless_embedding_route_does_not_inherit_the_root_key() {
        let temp = tempfile::tempdir().expect("test: temp dir");
        let probe = CredentialProbe::start().await;
        let mut config = root_config(&temp);
        config.memory.embedding_model = "hint:semantic".to_string();
        config.embedding_routes = vec![crate::config::EmbeddingRouteConfig {
            hint: "semantic".to_string(),
            provider: probe.custom_provider(),
            model: "probe-embed".to_string(),
            dimensions: Some(3),
            api_key: None,
            credential_ref: None,
        }];

        let embedder = super::create_embedder_from_config(&config);
        let _vectors = embedder.embed(&["probe"]).await;

        assert_eq!(probe.requests().len(), 1);
        assert!(
            !probe.saw(ROOT_SENTINEL),
            "the root key reached a keyless embedding route"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn own_credentials_still_reach_their_embedders() {
        let temp = tempfile::tempdir().expect("test: temp dir");
        let own = CredentialProbe::start().await;
        let routed = CredentialProbe::start().await;
        let mut config = root_config(&temp);
        config.default_provider = Some(own.custom_provider());
        config.memory.embedding_provider = own.custom_provider();

        let embedder = super::create_embedder_from_config(&config);
        let _vectors = embedder.embed(&["probe"]).await;
        assert!(own.saw(ROOT_SENTINEL));

        config.memory.embedding_model = "hint:semantic".to_string();
        config.embedding_routes = vec![crate::config::EmbeddingRouteConfig {
            hint: "semantic".to_string(),
            provider: routed.custom_provider(),
            model: "probe-embed".to_string(),
            dimensions: Some(3),
            api_key: Some(ROUTE_SENTINEL.to_string()),
            credential_ref: None,
        }];
        let embedder = super::create_embedder_from_config(&config);
        let _vectors = embedder.embed(&["probe"]).await;
        assert!(routed.saw(ROUTE_SENTINEL) && !routed.saw(ROOT_SENTINEL));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn migrated_embedding_routes_send_each_stored_key_only_to_its_route() {
        let temp = tempfile::tempdir().expect("test: temp dir");
        let first = CredentialProbe::start().await;
        let second = CredentialProbe::start().await;
        let mut config = root_config(&temp);
        config.secrets.encrypt = false;
        config.memory.embedding_model = "hint:first".to_string();
        config.embedding_routes = [
            (&first, "first", "PRX-EMBED-FIRST-KEY"),
            (&second, "second", "PRX-EMBED-SECOND-KEY"),
        ]
        .into_iter()
        .map(|(probe, hint, key)| crate::config::EmbeddingRouteConfig {
            hint: hint.to_string(),
            provider: probe.custom_provider(),
            model: "probe-embed".to_string(),
            dimensions: Some(3),
            api_key: Some(key.to_string()),
            credential_ref: None,
        })
        .collect();

        let report = crate::config::manage::migrate::report(&config).expect("test: migration report");
        let values = crate::config::manage::migrate::inline_values(&config, &report);
        let references =
            crate::config::manage::credentials::CredentialReferences::for_config(&config).expect("test: references");
        for key in &report.inline_keys {
            if key.path.starts_with("embedding_routes[") {
                references
                    .set(
                        &key.provider,
                        &key.reference_name,
                        values.get(&key.path).expect("test: inline route key"),
                    )
                    .expect("test: store migrated route key");
            }
        }
        let mut migrated = crate::config::manage::migrate::migrated(&config, &report);
        assert!(migrated.embedding_routes.iter().all(|route| route.api_key.is_none()));
        assert_ne!(
            migrated
                .embedding_routes
                .first()
                .and_then(|route| route.credential_ref.as_ref()),
            migrated
                .embedding_routes
                .get(1)
                .and_then(|route| route.credential_ref.as_ref())
        );

        super::create_embedder_from_config(&migrated)
            .embed(&["probe"])
            .await
            .expect("test: first migrated embedding request");
        assert_eq!(first.requests().len(), 1);
        assert!(
            first
                .requests()
                .first()
                .is_some_and(|request| request.path.ends_with("/embeddings"))
        );
        assert!(first.saw("PRX-EMBED-FIRST-KEY"));
        assert!(!first.saw("PRX-EMBED-SECOND-KEY"));
        assert!(!first.saw(ROOT_SENTINEL));
        assert!(second.requests().is_empty());

        migrated.memory.embedding_model = "hint:second".to_string();
        super::create_embedder_from_config(&migrated)
            .embed(&["probe"])
            .await
            .expect("test: second migrated embedding request");
        assert_eq!(second.requests().len(), 1);
        assert!(
            second
                .requests()
                .first()
                .is_some_and(|request| request.path.ends_with("/embeddings"))
        );
        assert!(second.saw("PRX-EMBED-SECOND-KEY"));
        assert!(!second.saw("PRX-EMBED-FIRST-KEY"));
        assert!(!second.saw(ROOT_SENTINEL));
    }

    #[core::prelude::v1::test]
    fn the_root_key_reaches_the_embedder_only_with_its_base_url() {
        let temp = tempfile::tempdir().expect("test: temp dir");
        let mut config = root_config(&temp);
        config.api_url = Some("https://gateway.corp.example/v1".to_string());
        config.memory.embedding_provider = "openai".to_string();

        let resolved = super::select_embedder_spec(
            &config.memory,
            &config.embedding_routes,
            super::EmbeddingRootCredential::from_config(&config),
        );
        assert_eq!(resolved.credential.as_deref(), Some(ROOT_SENTINEL));
        assert_eq!(
            resolved.endpoint_url.as_deref(),
            Some("https://gateway.corp.example/v1")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn f8_wire_the_openai_embedder_uses_the_root_url() {
        let temp = tempfile::tempdir().expect("test: temp dir");
        let probe = CredentialProbe::start().await;
        let mut config = root_config(&temp);
        config.api_url = Some(probe.base_url());
        config.memory.embedding_provider = "openai".to_string();

        let embedder = super::create_embedder_from_config(&config);
        let _vectors = embedder.embed(&["probe"]).await;

        assert_eq!(probe.requests().len(), 1);
        assert!(probe.saw(ROOT_SENTINEL));
    }
}

/// PMM-C (embedding surface): the embedder a configuration selects is
/// resolved for embeddings before it is built.
#[cfg(all(test, not(doc)))]
mod embedder_selection_tests {
    use super::create_embedder_from_config;
    use crate::config::{Config, EmbeddingRouteConfig};

    fn config_with(provider: &str, model: &str) -> Config {
        let mut config = Config::default();
        config.memory.embedding_provider = provider.to_string();
        config.memory.embedding_model = model.to_string();
        config.memory.embedding_dimensions = 8;
        config
    }

    #[core::prelude::v1::test]
    fn an_embedding_route_to_a_chat_only_model_builds_no_embedder() {
        let mut config = config_with("none", "hint:semantic");
        config.embedding_routes = vec![EmbeddingRouteConfig {
            hint: "semantic".into(),
            provider: "openai".into(),
            model: "gpt-4o".into(),
            dimensions: Some(8),
            api_key: Some("PMMC-EMBED-KEY".into()),
            credential_ref: None,
        }];
        config.providers.models.push(
            toml::from_str("provider = \"openai\"\nmodel = \"gpt-4o\"\noperations = [\"chat\"]\n")
                .expect("test: declaration"),
        );
        assert_eq!(
            create_embedder_from_config(&config).name(),
            "none",
            "a model declared chat-only was built as an embedder"
        );
    }

    #[core::prelude::v1::test]
    fn every_spelling_of_an_embedding_provider_builds_its_embedder() {
        assert_eq!(
            create_embedder_from_config(&config_with("OpenAI", "text-embedding-3-small")).name(),
            "openai"
        );
        assert_eq!(
            create_embedder_from_config(&config_with(" openai ", "text-embedding-3-small")).name(),
            "openai"
        );
        assert_eq!(
            create_embedder_from_config(&config_with("local", "prx-local-hash-v1")).name(),
            "local"
        );
        assert_eq!(create_embedder_from_config(&config_with("none", "x")).name(), "none");
        assert_eq!(
            create_embedder_from_config(&config_with("anthropic", "claude-embed")).name(),
            "none",
            "no embedding adapter"
        );
    }
}
