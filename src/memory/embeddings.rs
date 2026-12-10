//! Vector embedding provider contract, local feature-hash embedder, and OpenAI-compatible HTTP client.

use anyhow::Result as AnyResult;
use async_trait::async_trait as prx_async_trait;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

type EmbeddingMatrix = Vec<Vec<f32>>;
type EmbeddingVector = Vec<f32>;
type TextBatch<'a, 'b> = &'a [&'b str];
type DimCount = usize;
type Flag = bool;
type BoxedEmbedder = Box<dyn EmbeddingProvider>;

const OPENROUTER_EMBED_BASE: &str = "https://openrouter.ai/api/v1";
const NOOP_PROVIDER_ID: &str = "none";
const OPENAI_PROVIDER_ID: &str = "openai";
const ZERO_VECTOR_WIDTH: usize = 0;

mod contracts {
    use super::{AnyResult, DimCount, EmbeddingMatrix, EmbeddingVector, Flag, TextBatch, prx_async_trait};

    /// Pluggable text-to-vector encoder used by persistent memory indices.
    #[prx_async_trait]
    pub trait VectorEmbeddingEngine: Send + Sync {
        /// Actual supported transport fields, snapshotted only for paid admission.
        fn accounting_targets(&self) -> Option<crate::providers::AccountingTargets> {
            None
        }

        /// True only for a provider with physical-send accounting instrumentation.
        fn supports_attempt_accounting(&self) -> Flag {
            false
        }

        /// Canonical identifier of the embedding backend (`"none"`, `"local"`, `"openai"`, etc.).
        fn r#name(&self) -> &'_ str;

        /// Fixed output vector width produced by this encoder.
        fn dimensions(&'_ self) -> usize;

        /// Configured model identifier, or `""` when unconfigured.
        fn model(&self) -> &'_ str {
            ""
        }

        /// Encodes a slice of UTF-8 strings into dense `f32` vectors.
        async fn r#embed(&self, batch: TextBatch<'_, '_>) -> AnyResult<EmbeddingMatrix>;

        /// Encodes one UTF-8 string into a dense `f32` vector.
        async fn r#embed_one(&self, single_input: &str) -> AnyResult<EmbeddingVector> {
            let single_batch = [single_input];
            let mut batch_vectors = self.embed(&single_batch).await?;
            batch_vectors
                .pop()
                .ok_or_else(|| anyhow::anyhow!("Empty embedding result"))
        }
    }

    /// Disabled encoder used when retrieval runs in lexical-only mode.
    pub struct DisabledEmbeddingEngine;

    /// HTTP encoder speaking the OpenAI `/embeddings` JSON protocol.
    pub struct HttpOpenAiEmbedding {
        pub(super) base_url: String,
        pub(super) api_key: String,
        pub(super) model: String,
        pub(super) vector_width: DimCount,
    }
}

pub use contracts::{
    DisabledEmbeddingEngine as NoopEmbedding, HttpOpenAiEmbedding as OpenAiEmbedding,
    VectorEmbeddingEngine as EmbeddingProvider,
};

#[prx_async_trait]
impl EmbeddingProvider for contracts::DisabledEmbeddingEngine {
    fn name(&self) -> &'_ str {
        NOOP_PROVIDER_ID
    }

    fn dimensions(&'_ self) -> usize {
        ZERO_VECTOR_WIDTH
    }

    fn model(&self) -> &'_ str {
        NOOP_PROVIDER_ID
    }

    async fn embed(&self, _batch: TextBatch<'_, '_>) -> AnyResult<EmbeddingMatrix> {
        Ok(EmbeddingMatrix::default())
    }
}

/// Credential-free deterministic feature-hash embeddings.
///
/// This lightweight provider keeps vector recall available on a fresh install
/// without downloading a model or sending memory content over the network. It
/// captures token and character n-gram similarity; users who need richer
/// semantic matching can still select an OpenAI-compatible embedding model.
pub struct LocalHashEmbedding {
    model_id: String,
    vector_width: DimCount,
}

/// Total input bytes an `embed` call hashes on the caller's task before it is
/// moved to the blocking pool.
///
/// Feature hashing is synchronous CPU work with no I/O and no await point, so a
/// large batch would otherwise occupy a runtime worker for its whole duration.
/// A single short recall query costs far less than a task hand-off, so it stays
/// inline; anything larger is offloaded.
pub(crate) const LOCAL_EMBED_INLINE_BUDGET_BYTES: usize = 2048;

impl LocalHashEmbedding {
    /// Creates a deterministic local feature-hash encoder with the given model label and vector width.
    pub fn new(model_label: &str, vector_width: DimCount) -> Self {
        Self {
            model_id: model_label.to_owned(),
            vector_width,
        }
    }

    fn add_feature(vector: &mut [f32], feature: &str, weight: f32) {
        let digest = Sha256::digest(feature.as_bytes());
        let Some(index_bytes) = digest.get(..8).and_then(|bytes| bytes.try_into().ok()) else {
            return;
        };
        let Some(sign_byte) = digest.get(8).copied() else {
            return;
        };
        let Some(len) = u64::try_from(vector.len()).ok().filter(|len| *len > 0) else {
            return;
        };
        let index = usize::try_from(u64::from_le_bytes(index_bytes) % len).unwrap_or(0);
        let signed_weight = if sign_byte & 1 == 0 { weight } else { -weight };
        if let Some(value) = vector.get_mut(index) {
            *value += signed_weight;
        }
    }

    fn embed_text(&self, text: &str) -> EmbeddingVector {
        let mut vector = vec![0.0; self.vector_width];
        if vector.is_empty() {
            return vector;
        }

        let normalized = text.nfkc().flat_map(char::to_lowercase).collect::<String>();
        for token in normalized
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|token| !token.is_empty())
        {
            Self::add_feature(&mut vector, &format!("token:{token}"), 2.0);

            let chars = token.chars().collect::<Vec<_>>();
            for width in 2..=3 {
                for gram in chars.windows(width) {
                    let gram = gram.iter().collect::<String>();
                    Self::add_feature(&mut vector, &format!("char{width}:{gram}"), 1.0);
                }
            }
        }

        let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
        if norm > 0.0 {
            for value in &mut vector {
                *value /= norm;
            }
        }
        vector
    }
}

#[prx_async_trait]
impl EmbeddingProvider for LocalHashEmbedding {
    fn name(&self) -> &'_ str {
        "local"
    }

    fn dimensions(&'_ self) -> usize {
        self.vector_width
    }

    fn model(&self) -> &'_ str {
        &self.model_id
    }

    async fn embed(&self, batch: TextBatch<'_, '_>) -> AnyResult<EmbeddingMatrix> {
        let total_bytes = batch.iter().map(|text| text.len()).sum::<usize>();
        if total_bytes <= LOCAL_EMBED_INLINE_BUDGET_BYTES {
            return Ok(batch.iter().map(|text| self.embed_text(text)).collect());
        }

        let owned = batch.iter().map(|text| (*text).to_string()).collect::<Vec<_>>();
        let offloaded = Self::new(&self.model_id, self.vector_width);
        crate::runtime::blocking::spawn_blocking(move || {
            owned
                .iter()
                .map(|text| offloaded.embed_text(text))
                .collect::<EmbeddingMatrix>()
        })
        .await
        .map_err(|error| anyhow::anyhow!("local embedding task failed: {error}"))
    }
}

impl contracts::HttpOpenAiEmbedding {
    /// Creates an OpenAI-compatible HTTP embedding client, stripping any trailing `/` from `endpoint_root`.
    #[allow(clippy::use_self)]
    pub fn new(endpoint_root: &str, secret_key: &str, model_name: &str, vector_width: DimCount) -> Self {
        let normalized_root = endpoint_root.trim_end_matches('/').to_owned();
        contracts::HttpOpenAiEmbedding {
            base_url: normalized_root,
            api_key: secret_key.to_owned(),
            model: model_name.to_owned(),
            vector_width,
        }
    }

    fn transport_client() -> reqwest::Client {
        let scope = "memory.embeddings";
        crate::config::build_runtime_proxy_client(scope)
            .inspect_err(|err| {
                tracing::error!(
                    error = %crate::agent::diagnostics::error_class(err),
                    "proxy build failed for memory.embeddings, using direct"
                );
            })
            .unwrap_or_else(|_| reqwest::Client::new())
    }

    fn resolve_endpoint_url(&self) -> String {
        if let Ok(parsed) = reqwest::Url::parse(&self.base_url) {
            let clean_path = parsed.path().trim_end_matches('/');
            if clean_path.ends_with("/embeddings") {
                return self.base_url.as_str().to_owned();
            }
            if !clean_path.is_empty() && clean_path != "/" {
                return [self.base_url.as_str(), "/embeddings"].concat();
            }
        }
        [self.base_url.as_str(), "/v1/embeddings"].concat()
    }
}

#[prx_async_trait]
impl EmbeddingProvider for contracts::HttpOpenAiEmbedding {
    fn accounting_targets(&self) -> Option<crate::providers::AccountingTargets> {
        Some(crate::providers::AccountingTargets::embedding(
            &self.model,
            self.resolve_endpoint_url(),
            &self.api_key,
        ))
    }

    fn supports_attempt_accounting(&self) -> Flag {
        true
    }

    fn name(&self) -> &'_ str {
        OPENAI_PROVIDER_ID
    }

    fn dimensions(&'_ self) -> usize {
        self.vector_width
    }

    fn model(&self) -> &'_ str {
        &self.model
    }

    #[allow(clippy::cast_possible_truncation, clippy::module_name_repetitions)]
    async fn embed(&self, batch: TextBatch<'_, '_>) -> AnyResult<EmbeddingMatrix> {
        if batch.is_empty() {
            return Ok(EmbeddingMatrix::default());
        }

        let model_label = self.model.as_str();
        let payload = serde_json::json!({ "input": batch, "model": model_label });

        let target_url = self.resolve_endpoint_url();
        let bearer_value = ["Bearer ", self.api_key.as_str()].concat();
        let request_builder = Self::transport_client()
            .post(&target_url)
            .header(reqwest::header::AUTHORIZATION, bearer_value)
            .header(reqwest::header::CONTENT_TYPE, "application/json");

        let http_response = crate::providers::attempt_accounting::send_json(
            request_builder,
            &self.model,
            &target_url,
            Some(&self.api_key),
            &payload,
            crate::providers::attempt_accounting::PhysicalKind::Embedding,
        )
        .await;
        let http_response = http_response?;

        let response_status = http_response.status();
        if !response_status.is_success() {
            let error_body = http_response.text().await.unwrap_or_default();
            anyhow::bail!("Embedding API error {response_status}: {error_body}");
        }

        let parsed_payload: serde_json::Value = http_response.json().await?;
        let Some(entries) = parsed_payload.get("data").and_then(serde_json::Value::as_array) else {
            anyhow::bail!("Invalid embedding response: missing 'data'");
        };

        let mut matrix = EmbeddingMatrix::with_capacity(entries.len());
        for row in entries {
            let Some(raw_coords) = row.get("embedding").and_then(serde_json::Value::as_array) else {
                anyhow::bail!("Invalid embedding item");
            };
            let vector: EmbeddingVector = raw_coords
                .iter()
                .filter_map(|coord| coord.as_f64().map(|num| num as f32))
                .collect();
            matrix.push(vector);
        }

        Ok(matrix)
    }
}

/// Instantiates an [`EmbeddingProvider`] from configuration using vendor-default base URLs.
pub fn r#create_embedding_provider(
    provider_name: &str,
    credential: Option<&str>,
    model_name: &str,
    vector_width: DimCount,
) -> BoxedEmbedder {
    create_embedding_provider_with_base_url(provider_name, credential, None, model_name, vector_width)
}

/// Instantiates an [`EmbeddingProvider`] honouring an optional endpoint `override_base_url` for OpenAI.
pub fn r#create_embedding_provider_with_base_url(
    provider_name: &str,
    credential: Option<&str>,
    override_base_url: Option<&str>,
    model_name: &str,
    vector_width: DimCount,
) -> BoxedEmbedder {
    let trimmed_provider = provider_name.trim();
    if trimmed_provider.eq_ignore_ascii_case("local") {
        return Box::new(LocalHashEmbedding::new(model_name, vector_width));
    }

    let resolved_secret = credential.unwrap_or_default();
    match crate::providers::classify_provider(trimmed_provider) {
        crate::providers::ProviderIdentity::ByoEndpoint {
            dialect: crate::providers::ByoDialect::OpenAiCompatible,
            base_url: endpoint,
        } => Box::new(OpenAiEmbedding::new(
            &endpoint,
            resolved_secret,
            model_name,
            vector_width,
        )),
        crate::providers::ProviderIdentity::Catalog("openai") => Box::new(OpenAiEmbedding::new(
            override_base_url.unwrap_or("https://api.openai.com"),
            resolved_secret,
            model_name,
            vector_width,
        )),
        crate::providers::ProviderIdentity::Catalog("openrouter") => Box::new(OpenAiEmbedding::new(
            OPENROUTER_EMBED_BASE,
            resolved_secret,
            model_name,
            vector_width,
        )),
        _ => {
            let fallback: Box<dyn EmbeddingProvider> = Box::new(NoopEmbedding);
            fallback
        }
    }
}

#[cfg(all(test, not(doc)))]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn disabled_embedder_yields_empty_batches_and_rejects_single_lookup() {
        let disabled = NoopEmbedding;
        assert_eq!(
            (disabled.name(), disabled.model(), disabled.dimensions()),
            ("none", "none", 0)
        );
        assert!(
            disabled.embed(&[]).await.expect("test: empty batch").is_empty(),
            "empty batch must stay empty"
        );
        assert!(
            disabled
                .embed(&["alpha", "beta"])
                .await
                .expect("test: multi batch")
                .is_empty(),
            "disabled embedder produces zero vectors"
        );
        assert!(
            disabled.embed_one("alpha").await.is_err(),
            "embed_one must fail when no vector is returned"
        );
    }

    #[core::prelude::v1::test]
    fn provider_factory_routes_known_dialects_and_degrades_unknown_to_noop() {
        let local = create_embedding_provider("local", None, "prx-local-hash-v1", 384);
        assert_eq!(
            (local.name(), local.model(), local.dimensions()),
            ("local", "prx-local-hash-v1", 384)
        );

        for unsupported in ["none", "", "cohere", "custom:"] {
            let built = create_embedding_provider(unsupported, None, "m", 512);
            assert_eq!(built.name(), "none", "expected noop for {unsupported}");
        }

        let oai_with_key = create_embedding_provider("openai", Some("sk-sample"), "text-embedding-3-small", 1536);
        assert_eq!((oai_with_key.name(), oai_with_key.dimensions()), ("openai", 1536));

        let oai_keyless = create_embedding_provider("openai", None, "text-embedding-3-small", 1536);
        assert_eq!((oai_keyless.name(), oai_keyless.dimensions()), ("openai", 1536));

        let openrouter = create_embedding_provider("openrouter", Some("sk-or"), "openai/text-embedding-3-small", 1536);
        assert_eq!((openrouter.name(), openrouter.dimensions()), ("openai", 1536));

        let byo = create_embedding_provider("custom:http://127.0.0.1:8088", None, "bge-m3", 1024);
        assert_eq!((byo.name(), byo.dimensions()), ("openai", 1024));
    }

    #[core::prelude::v1::test]
    fn openai_url_resolution_respects_root_versioned_and_explicit_paths() {
        let cases = [
            ("https://api.openai.com/", "https://api.openai.com/v1/embeddings"),
            ("https://api.openai.com", "https://api.openai.com/v1/embeddings"),
            (OPENROUTER_EMBED_BASE, "https://openrouter.ai/api/v1/embeddings"),
            (
                "https://gateway.example.com/v1",
                "https://gateway.example.com/v1/embeddings",
            ),
            (
                "https://gateway.example.com/api/coding/v3",
                "https://gateway.example.com/api/coding/v3/embeddings",
            ),
            (
                "https://gateway.example.com/api/v2/embeddings",
                "https://gateway.example.com/api/v2/embeddings",
            ),
        ];

        let trimmed_check = OpenAiEmbedding::new("https://api.openai.com/", "token", "m", 256);
        assert_eq!(trimmed_check.base_url, "https://api.openai.com");
        assert_eq!(trimmed_check.dimensions(), 256);

        for (raw_base, expected_endpoint) in cases {
            let client = OpenAiEmbedding::new(raw_base, "token", "emb-model", 768);
            assert_eq!(
                client.resolve_endpoint_url(),
                expected_endpoint,
                "unexpected endpoint for base {raw_base}"
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn local_embeddings_are_deterministic_normalized_and_similarity_sensitive() {
        let provider = LocalHashEmbedding::new("prx-local-hash-v1", 384);
        let vectors = provider
            .embed(&[
                "release deployment failed",
                "deployment failure during release",
                "garden flowers",
            ])
            .await
            .unwrap();

        assert_eq!(vectors.len(), 3);
        assert!(vectors.iter().all(|vector| vector.len() == 384));
        for vector in &vectors {
            let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
            assert!((norm - 1.0).abs() < 0.0001);
        }

        let first = vectors.first().unwrap();
        let second = vectors.get(1).unwrap();
        let third = vectors.get(2).unwrap();
        let related = crate::memory::vector::cosine_similarity(first, second);
        let unrelated = crate::memory::vector::cosine_similarity(first, third);
        assert!(related > unrelated, "related={related}, unrelated={unrelated}");

        let repeated = provider.embed_one("release deployment failed").await.unwrap();
        assert_eq!(first, &repeated);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn large_local_batches_are_offloaded_and_match_the_inline_result() {
        let provider = LocalHashEmbedding::new("prx-local-hash-v1", 384);
        let long = "release deployment failed ".repeat(200);
        assert!(
            long.len() > LOCAL_EMBED_INLINE_BUDGET_BYTES,
            "fixture must cross the offload threshold"
        );
        let short = "release deployment failed";
        assert!(short.len() <= LOCAL_EMBED_INLINE_BUDGET_BYTES);

        let offloaded = provider.embed(&[long.as_str()]).await.unwrap();
        let inline = provider.embed_text(&long);
        assert_eq!(offloaded.len(), 1);
        assert_eq!(offloaded.first().unwrap(), &inline);

        let inline_batch = provider.embed(&[short]).await.unwrap();
        assert_eq!(inline_batch.first().unwrap(), &provider.embed_text(short));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn offloaded_local_embedding_yields_before_it_finishes() {
        use std::future::Future as _;

        let provider = LocalHashEmbedding::new("prx-local-hash-v1", 384);
        let long = "release deployment failed ".repeat(4000);
        assert!(long.len() > LOCAL_EMBED_INLINE_BUDGET_BYTES);

        let batch = [long.as_str()];
        let mut future = std::pin::pin!(provider.embed(&batch));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(
            future.as_mut().poll(&mut context).is_pending(),
            "a large local batch must be handed to the blocking pool, not hashed on the runtime worker"
        );

        let vectors = future.await.unwrap();
        assert_eq!(vectors.len(), 1);
        assert_eq!(vectors.first().unwrap(), &provider.embed_text(&long));
    }
}
