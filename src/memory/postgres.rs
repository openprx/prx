//! PostgreSQL persistent memory adapter root, connection pool bootstrap, and table namespace helpers.

mod access;
mod decision_reads;
mod embedding;
mod events;
mod ingress_recovery;
mod memory_impl;
mod pool;
mod router_history;
mod router_learning;
mod rows;
mod schema;
#[cfg(test)]
mod tests;

pub use pool::PostgresPoolStats;
pub(crate) use pool::{POSTGRES_DEFAULT_POOL_MAX_SIZE, PostgresConnectionPool, PostgresSessionContext};
pub(crate) use rows::{quote_identifier, related_table_name, validate_identifier};

use super::embeddings;
use super::principal::ScopeParam;
use anyhow::{Context, Result as AnyResult};
use pool::POSTGRES_DEFAULT_CONNECT_TIMEOUT_SECS;
use postgres::NoTls;
use std::sync::Arc;
use std::time::Duration;

type TableIdent = String;
type OptionalTimeoutSecs = Option<u64>;

/// D11: lower the shared dialect-agnostic scope parameters into owned strings
/// that the Postgres backend can bind by reference.
///
/// Every scope bind is a text column, so each [`ScopeParam`] becomes a `String`.
/// Returning owned values lets the caller hold them alive for the duration of
/// the `client.query` call and bind `&String` (which implements
/// `postgres::types::ToSql`) — keeping the query fully parameterized (rule 9).
fn scope_params_to_strings(params: Vec<ScopeParam>) -> Vec<String> {
    params
        .into_iter()
        .map(|param| match param {
            ScopeParam::Text(text) => text,
        })
        .collect()
}

/// Placeholder dialect for D4 read-merge `session_key` predicate fragments.
const PG_DIALECT: crate::memory::session_predicate::PlaceholderDialect =
    crate::memory::session_predicate::PlaceholderDialect::Postgres;

/// Upper bound in seconds on PostgreSQL TCP/TLS connection establishment waits.
const POSTGRES_CONNECT_TIMEOUT_CAP_SECS: u64 = 5 * 60;

const POSTGRES_EMBEDDING_CACHE_MAX_ROWS: i64 = 10_000;

/// FIX-P2-03: safety cap on the BYTEA-fallback (no-pgvector) candidate scan.
///
/// When pgvector is unavailable we cannot `ORDER BY` vector distance in SQL, so
/// candidates must be re-ranked in-process by cosine similarity. The original
/// code fetched *every* matching row (unbounded scan = DoS risk on large
/// tables); the fix bounds the scan. This is a **pure safety valve** to prevent
/// an unbounded scan — NOT a relevance proxy. It is deliberately much larger
/// than the typical `4 * limit` candidate pool the pgvector path uses, so the
/// in-process cosine re-rank still sees enough genuinely-similar rows and we do
/// not silently drop "older but more similar" records by truncating on
/// recency. This is the known, documented degradation tradeoff of running
/// without pgvector. Candidates are bounded *after* the scope/owner/session
/// `WHERE` filter, so a narrow scope keeps the scan small regardless.
const POSTGRES_BYTEA_FALLBACK_CANDIDATE_CAP: i64 = 4_096;

struct QualifiedTables {
    schema_ident: TableIdent,
    primary: TableIdent,
    message_events: TableIdent,
    memory_events: TableIdent,
    drafts: TableIdent,
    documents: TableIdent,
    document_chunks: TableIdent,
    memory_links: TableIdent,
    retrieval_traces: TableIdent,
    compaction_runs: TableIdent,
    embedding_cache: TableIdent,
}

impl QualifiedTables {
    fn resolve(schema_name: &str, base_table: &str) -> AnyResult<Self> {
        validate_storage_namespace(schema_name, base_table)?;
        let quoted_schema = quote_identifier(schema_name);
        let quoted_base = quote_identifier(base_table);
        let qualify_related = |suffix: &str| -> AnyResult<TableIdent> {
            let derived = related_table_name(base_table, suffix)?;
            Ok(format!("{quoted_schema}.{}", quote_identifier(&derived)))
        };
        Ok(Self {
            primary: format!("{quoted_schema}.{quoted_base}"),
            message_events: qualify_related("_message_events")?,
            memory_events: qualify_related("_memory_events")?,
            drafts: qualify_related("_drafts")?,
            documents: qualify_related("_documents")?,
            document_chunks: qualify_related("_document_chunks")?,
            memory_links: qualify_related("_memory_links")?,
            retrieval_traces: qualify_related("_retrieval_traces")?,
            compaction_runs: qualify_related("_compaction_runs")?,
            embedding_cache: qualify_related("_embedding_cache")?,
            schema_ident: quoted_schema,
        })
    }
}

fn validate_storage_namespace(schema_name: &str, base_table: &str) -> AnyResult<()> {
    let schema_label = "storage schema";
    let table_label = "storage table";
    validate_identifier(schema_name, schema_label)?;
    validate_identifier(base_table, table_label)?;
    Ok(())
}

mod store_definition {
    use super::{PostgresConnectionPool, TableIdent, embeddings};
    use std::sync::Arc;

    /// Durable PostgreSQL memory store supporting SQL lexical search and optional `pgvector` indexing.
    pub struct PgMemoryBackend {
        pub(super) ingress_owners: crate::memory::ingress_recovery::IngressOwnerCache,
        pub(super) ingress_owner_id: std::sync::OnceLock<uuid::Uuid>,
        pub(super) client: Arc<PostgresConnectionPool>,
        /// Quoted schema identifier (for example `"public"`). Used to build the
        /// qualified names of schema-scoped helper tables (sessions,
        /// conversation_turns, identity_bindings, user_policies, access_audit_log)
        /// that live directly under the schema rather than off the base table.
        pub(super) schema_ident: TableIdent,
        pub(super) qualified_table: TableIdent,
        pub(super) qualified_message_events_table: TableIdent,
        pub(super) qualified_memory_events_table: TableIdent,
        pub(super) qualified_drafts_table: TableIdent,
        pub(super) qualified_documents_table: TableIdent,
        pub(super) qualified_document_chunks_table: TableIdent,
        pub(super) qualified_memory_links_table: TableIdent,
        pub(super) qualified_retrieval_traces_table: TableIdent,
        pub(super) qualified_compaction_runs_table: TableIdent,
        pub(super) qualified_embedding_cache_table: TableIdent,
        pub(super) embedding_cache_max_rows: i64,
        pub(super) pgvector_available: bool,
        pub(super) embedder: Arc<dyn embeddings::EmbeddingProvider>,
        pub(super) vector_weight: f32,
        pub(super) keyword_weight: f32,
    }
}

pub use store_definition::PgMemoryBackend as PostgresMemory;

impl store_definition::PgMemoryBackend {
    /// Inspect a key namespace without initializing or mutating the configured
    /// PostgreSQL schema. Identifiers are validated before interpolation and
    /// the prefix remains a bound query parameter.
    pub fn read_key_prefix_read_only(
        db_url: &str,
        schema: &str,
        table: &str,
        timeout_override_secs: OptionalTimeoutSecs,
        prefix: &str,
    ) -> AnyResult<Vec<(String, String)>> {
        validate_storage_namespace(schema, table)?;
        let target_relation = format!("{}.{}", quote_identifier(schema), quote_identifier(table));
        let mut config = db_url
            .parse::<postgres::Config>()
            .context("invalid postgres connection URL")?;
        config.connect_timeout(Duration::from_secs(
            timeout_override_secs
                .unwrap_or(POSTGRES_DEFAULT_CONNECT_TIMEOUT_SECS)
                .min(POSTGRES_CONNECT_TIMEOUT_CAP_SECS),
        ));
        let mut client = config
            .connect(NoTls)
            .context("connect to postgres memory for fitness inspection")?;
        let mut transaction = client
            .build_transaction()
            .read_only(true)
            .start()
            .context("start read-only fitness inspection")?;
        transaction.execute("SELECT set_config('prx.rls_bypass', 'on', true)", &[])?;
        let escaped = prefix.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let pattern = format!("{escaped}%");
        let statement =
            format!("SELECT key, content FROM {target_relation} WHERE key LIKE $1 ESCAPE '\\' ORDER BY key");
        let rows = transaction.query(&statement, &[&pattern])?;
        transaction.rollback()?;
        Ok(rows.into_iter().map(|row| (row.get(0), row.get(1))).collect())
    }

    /// Delete an exact key namespace in one PostgreSQL transaction.
    pub fn delete_key_prefix_transactional(
        db_url: &str,
        schema: &str,
        table: &str,
        timeout_override_secs: OptionalTimeoutSecs,
        prefix: &str,
    ) -> AnyResult<usize> {
        validate_storage_namespace(schema, table)?;
        let target_relation = format!("{}.{}", quote_identifier(schema), quote_identifier(table));
        let mut config = db_url
            .parse::<postgres::Config>()
            .context("invalid postgres connection URL")?;
        config.connect_timeout(Duration::from_secs(
            timeout_override_secs
                .unwrap_or(POSTGRES_DEFAULT_CONNECT_TIMEOUT_SECS)
                .min(POSTGRES_CONNECT_TIMEOUT_CAP_SECS),
        ));
        let mut client = config
            .connect(NoTls)
            .context("connect to postgres memory for fitness migration")?;
        let mut transaction = client.transaction()?;
        transaction.execute("SELECT set_config('prx.rls_bypass', 'on', true)", &[])?;
        let escaped = prefix.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let pattern = format!("{escaped}%");
        let statement = format!("DELETE FROM {target_relation} WHERE key LIKE $1 ESCAPE '\\'");
        let affected = transaction.execute(&statement, &[&pattern])?;
        transaction.commit()?;
        usize::try_from(affected).context("PostgreSQL returned an invalid deleted fitness row count")
    }

    pub fn new(db_url: &str, schema: &str, table: &str, timeout_override_secs: OptionalTimeoutSecs) -> AnyResult<Self> {
        Self::with_embedder(
            db_url,
            schema,
            table,
            timeout_override_secs,
            Arc::new(embeddings::NoopEmbedding),
            0.35,
            0.65,
        )
    }

    pub fn with_embedder(
        db_url: &str,
        schema: &str,
        table: &str,
        timeout_override_secs: OptionalTimeoutSecs,
        embedder: Arc<dyn embeddings::EmbeddingProvider>,
        vector_weight: f32,
        keyword_weight: f32,
    ) -> AnyResult<Self> {
        Self::with_embedder_and_cache(
            db_url,
            schema,
            table,
            timeout_override_secs,
            embedder,
            vector_weight,
            keyword_weight,
            usize::try_from(POSTGRES_EMBEDDING_CACHE_MAX_ROWS).unwrap_or(10_000),
            POSTGRES_DEFAULT_POOL_MAX_SIZE,
        )
    }

    pub fn with_embedder_and_cache(
        db_url: &str,
        schema: &str,
        table: &str,
        timeout_override_secs: OptionalTimeoutSecs,
        embedder: Arc<dyn embeddings::EmbeddingProvider>,
        vector_weight: f32,
        keyword_weight: f32,
        cache_max: usize,
        pool_max_size: usize,
    ) -> AnyResult<Self> {
        let tables = QualifiedTables::resolve(schema, table)?;
        let pool_outcome = Self::initialize_pool(
            db_url.to_owned(),
            timeout_override_secs,
            pool_max_size,
            &tables,
            embedder.dimensions(),
        );
        let (pool, pgvector_available) = pool_outcome?;

        let instance = Self {
            client: pool,
            schema_ident: tables.schema_ident,
            qualified_table: tables.primary,
            ingress_owners: crate::memory::ingress_recovery::IngressOwnerCache::default(),
            ingress_owner_id: std::sync::OnceLock::new(),
            qualified_message_events_table: tables.message_events,
            qualified_memory_events_table: tables.memory_events,
            qualified_drafts_table: tables.drafts,
            qualified_documents_table: tables.documents,
            qualified_document_chunks_table: tables.document_chunks,
            qualified_memory_links_table: tables.memory_links,
            qualified_retrieval_traces_table: tables.retrieval_traces,
            qualified_compaction_runs_table: tables.compaction_runs,
            qualified_embedding_cache_table: tables.embedding_cache,
            embedding_cache_max_rows: i64::try_from(cache_max.max(1)).unwrap_or(POSTGRES_EMBEDDING_CACHE_MAX_ROWS),
            pgvector_available,
            embedder,
            vector_weight,
            keyword_weight,
        };
        Ok(instance)
    }

    /// Build the connection pool and run schema initialisation through it.
    ///
    /// Initialisation runs on a dedicated OS thread because this constructor is
    /// reachable from an async context, and the blocking `postgres` client
    /// cannot open a connection from inside a Tokio runtime.
    fn initialize_pool(
        connection_url: String,
        timeout_override_secs: OptionalTimeoutSecs,
        pool_max_size: usize,
        tables: &QualifiedTables,
        embedding_dimensions: usize,
    ) -> AnyResult<(Arc<PostgresConnectionPool>, bool)> {
        let pool = Arc::new(PostgresConnectionPool::new(
            connection_url,
            timeout_override_secs,
            pool_max_size,
        ));
        let concrete_pool = Arc::clone(&pool);
        let metrics_source: Arc<dyn crate::runtime::registry::PoolStatsSource> = concrete_pool;
        crate::runtime::registry::register_pool(&metrics_source);

        let init_pool = Arc::clone(&pool);
        let schema_ns = tables.schema_ident.clone();
        let primary_rel = tables.primary.clone();
        let msg_events_rel = tables.message_events.clone();
        let mem_events_rel = tables.memory_events.clone();
        let drafts_rel = tables.drafts.clone();
        let docs_rel = tables.documents.clone();
        let chunks_rel = tables.document_chunks.clone();
        let links_rel = tables.memory_links.clone();
        let traces_rel = tables.retrieval_traces.clone();
        let compaction_rel = tables.compaction_runs.clone();
        let cache_rel = tables.embedding_cache.clone();

        let worker = std::thread::Builder::new()
            .name(String::from("prx-pg-schema-bootstrap"))
            .spawn(move || -> AnyResult<bool> {
                init_pool.with_client(|client| {
                    Self::init_schema(
                        client,
                        &schema_ns,
                        &primary_rel,
                        &msg_events_rel,
                        &mem_events_rel,
                        &drafts_rel,
                        &docs_rel,
                        &chunks_rel,
                        &links_rel,
                        &traces_rel,
                        &compaction_rel,
                        &cache_rel,
                        embedding_dimensions,
                    )
                })
            })
            .context("could not spawn PostgreSQL schema bootstrap worker")?;

        let pgvector_available = match worker.join() {
            Ok(outcome) => outcome?,
            Err(_) => anyhow::bail!("PostgreSQL initializer thread panicked"),
        };
        Ok((pool, pgvector_available))
    }

    /// Current connection pool utilisation, for observability surfaces.
    pub fn pool_stats(&self) -> PostgresPoolStats {
        self.client.stats()
    }

    /// Qualified name of a schema-scoped helper table (lives directly under the
    /// schema, like `agent_identity_bindings` / `approval_grants`).
    ///
    /// `name` is a hard-coded ASCII identifier supplied only by this module, so
    /// it carries no injection risk; `schema_ident` is validated+quoted at
    /// construction.
    fn schema_scoped_table(&self, name: &str) -> String {
        format!("{}.{}", self.schema_ident, name)
    }

    fn qualified_sessions_table(&self) -> String {
        self.schema_scoped_table("sessions")
    }

    fn qualified_conversation_turns_table(&self) -> String {
        self.schema_scoped_table("conversation_turns")
    }

    fn qualified_identity_bindings_table(&self) -> String {
        self.schema_scoped_table("identity_bindings")
    }

    fn qualified_chat_profiles_table(&self) -> String {
        self.schema_scoped_table("chat_profiles")
    }

    fn qualified_user_policies_table(&self) -> String {
        self.schema_scoped_table("user_policies")
    }

    fn qualified_access_audit_log_table(&self) -> String {
        self.schema_scoped_table("access_audit_log")
    }
}

/// URL of the live PostgreSQL that the crate's `#[ignore]`d PostgreSQL tests
/// need (memory, cron, webhook, schema migration and fitness CLI).
///
/// Those tests used to `return` early when `OPENPRX_TEST_POSTGRES_URL` was
/// unset and so reported a skip as a pass. They are now ignored by default
/// (counted as ignored, never as passed) and run only on request, e.g.
/// `OPENPRX_TEST_POSTGRES_URL=postgres://... cargo test --all-features --lib
/// -- --ignored postgres`. Asking for them without the URL is a failure, not a
/// silent pass. This is the only place in the crate that reads the variable.
#[cfg(test)]
pub(crate) fn live_postgres_url() -> String {
    std::env::var("OPENPRX_TEST_POSTGRES_URL").expect(
        "test: OPENPRX_TEST_POSTGRES_URL must point at a disposable PostgreSQL \
         database when the live PostgreSQL tests are run with --ignored",
    )
}
