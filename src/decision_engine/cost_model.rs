//! Cost and latency estimates pinned before one turn's candidate generation.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

use crate::config::Config;
use crate::config::schema::CostConfig;
#[cfg(test)]
use crate::cost::estimate::estimate_cost;
use crate::cost::estimate::{cost_ceiling_configured, estimate_cost_with_validity, unpriced_is_admitted};
use crate::providers::catalog::ResolvedModel;
use crate::tools::capability::catalog::CapabilityEntry;
#[cfg(test)]
use crate::tools::capability::catalog::CatalogView;
#[cfg(test)]
use crate::tools::capability::contract::CapabilityRef;
use crate::tools::capability::contract::{CapabilityTarget, CausalActionKind, CostEstimate};

/// Test fixture for exact capability estimates. Production prices pinned
/// entries on demand through `RuntimeCostModel`; missing estimates stay
/// unknown and are rejected by G6.
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct CapabilityCostModel {
    /// Exact catalog binding. A same-family estimate cannot price a different
    /// schema or capability once this map is populated by the turn service.
    pub per_capability: BTreeMap<CapabilityRef, (CostEstimate, u32)>,
    /// Terminal estimate and legacy test fixtures. Production capability
    /// estimates are keyed by `CapabilityRef` above.
    pub estimates: BTreeMap<CapabilityTarget, (CostEstimate, u32)>,
}

/// Price only a capability the generator actually considers. A missing
/// estimate remains unknown and is rejected by the budget gate.
pub(crate) trait CostEstimateSource: Send + Sync {
    fn estimate_entry(&self, entry: &CapabilityEntry) -> Option<(CostEstimate, u32)>;
    fn estimate_terminal(&self) -> Option<(CostEstimate, u32)>;
    fn decision_overhead_ms(&self, _action: CausalActionKind, _entry: &CapabilityEntry) -> u32 {
        0
    }
}

#[cfg(test)]
impl CostEstimateSource for CapabilityCostModel {
    fn estimate_entry(&self, entry: &CapabilityEntry) -> Option<(CostEstimate, u32)> {
        self.per_capability
            .get(&CapabilityRef {
                id: entry.id.clone(),
                fingerprint: entry.fingerprint,
                generation: entry.generation,
            })
            .copied()
    }

    fn estimate_terminal(&self) -> Option<(CostEstimate, u32)> {
        self.estimates.get(&CapabilityTarget::None).copied()
    }
}

/// V1 family fallback estimates in milliseconds. Complete single-capability
/// outcomes can replace one capability's default with observed total-turn p50.
pub(crate) const LATENCY_DEFAULT_VERSION: &str = "family-latency-v1";

/// Borrowed estimates for only the pinned entries the generator admits.
/// The pricing validity fact is captured once for the turn; a missing price
/// remains unknown to G6 and is never converted to a free estimate.
pub(crate) struct RuntimeCostModel<'a> {
    model: &'a ResolvedModel,
    pricing: &'a CostConfig,
    observed_latency_ms: &'a BTreeMap<String, u32>,
    prices_valid: bool,
    zero_price_exempt: bool,
    warned_unpriced: AtomicBool,
    noted_subscription: AtomicBool,
    model_backed_retrieval: bool,
}

impl<'a> RuntimeCostModel<'a> {
    pub(crate) fn new(
        model: &'a ResolvedModel,
        config: &'a Config,
        observed_latency_ms: &'a BTreeMap<String, u32>,
    ) -> Self {
        Self {
            model,
            model_backed_retrieval: {
                let (provider, _) = crate::memory::configured_embedder(config);
                !matches!(
                    provider.trim().to_ascii_lowercase().as_str(),
                    "none" | "" | "local" | "local_hash" | "local-hash"
                )
            },
            pricing: &config.cost,
            observed_latency_ms,
            prices_valid: config.cost.prices.values().all(|price| price.is_finite_nonnegative()),
            zero_price_exempt: unpriced_is_admitted(model, cost_ceiling_configured(config, None)),
            warned_unpriced: AtomicBool::new(false),
            noted_subscription: AtomicBool::new(false),
        }
    }
}

impl CostEstimateSource for RuntimeCostModel<'_> {
    fn decision_overhead_ms(&self, action: CausalActionKind, entry: &CapabilityEntry) -> u32 {
        // Versioned admission estimate for one model-backed retrieval hop.
        // Local catalog discovery has no model call. Paid transports still
        // reserve/settle their actual usage through AccountingScope.
        if self.model_backed_retrieval
            && action == CausalActionKind::Retrieve
            && matches!(entry.family, CapabilityTarget::Memory | CapabilityTarget::Document)
        {
            100
        } else {
            0
        }
    }

    fn estimate_entry(&self, entry: &CapabilityEntry) -> Option<(CostEstimate, u32)> {
        let cost = estimate_cost_with_validity(
            self.model,
            self.pricing,
            entry.schema_bytes,
            self.prices_valid,
            self.zero_price_exempt,
            &self.warned_unpriced,
            &self.noted_subscription,
        )?;
        let latency = self
            .observed_latency_ms
            .get(entry.id.as_str())
            .copied()
            .unwrap_or_else(|| default_latency_ms(entry.family));
        Some((cost, latency))
    }

    fn estimate_terminal(&self) -> Option<(CostEstimate, u32)> {
        let cost = estimate_cost_with_validity(
            self.model,
            self.pricing,
            0,
            self.prices_valid,
            self.zero_price_exempt,
            &self.warned_unpriced,
            &self.noted_subscription,
        )?;
        Some((cost, default_latency_ms(CapabilityTarget::None)))
    }
}

const fn default_latency_ms(target: CapabilityTarget) -> u32 {
    match target {
        CapabilityTarget::None => 250,
        CapabilityTarget::Memory | CapabilityTarget::Session => 40,
        CapabilityTarget::Skill | CapabilityTarget::Hook => 100,
        CapabilityTarget::NativeTool | CapabilityTarget::Filesystem => 150,
        CapabilityTarget::Mcp | CapabilityTarget::Wasm | CapabilityTarget::Document => 300,
        CapabilityTarget::Shell | CapabilityTarget::Web | CapabilityTarget::Im => 500,
    }
}

/// Build one immutable estimate table from the catalog, PMM-selected model,
/// and the pinned generation's pricing policy. Missing pricing stays
/// missing: G6 must not treat an unknown price as zero.
#[cfg(test)]
pub(crate) fn build_cost_model(
    catalog: &CatalogView<'_>,
    model: &ResolvedModel,
    pricing: &CostConfig,
    observed_latency_ms: &BTreeMap<String, u32>,
) -> CapabilityCostModel {
    let mut per_capability = BTreeMap::new();
    for entry in catalog.iter_entries() {
        if let Some(cost) = estimate_cost(model, pricing, entry.schema_bytes, true) {
            per_capability.insert(
                CapabilityRef {
                    id: entry.id.clone(),
                    fingerprint: entry.fingerprint,
                    generation: entry.generation,
                },
                (
                    cost,
                    observed_latency_ms
                        .get(entry.id.as_str())
                        .copied()
                        .unwrap_or_else(|| default_latency_ms(entry.family)),
                ),
            );
        }
    }
    let mut estimates = BTreeMap::new();
    if let Some(cost) = estimate_cost(model, pricing, 0, true) {
        estimates.insert(
            CapabilityTarget::None,
            (cost, default_latency_ms(CapabilityTarget::None)),
        );
    }
    CapabilityCostModel {
        per_capability,
        estimates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::catalog::{
        CatalogView as ProviderCatalogView, Requirement, Selection, UnknownPolicy, resolve,
    };
    use crate::providers::credentials::{ConfigCredentialSource, CredentialRef};
    use crate::tools::capability::catalog::{CapabilityCatalog, CatalogSources, SurfacePolicy};
    use crate::tools::traits::{Tool, ToolResult};
    use async_trait::async_trait;

    fn model(config: &crate::config::Config, provider: &str, model: &str) -> ResolvedModel {
        resolve(
            &Selection {
                provider,
                model,
                credential: CredentialRef::ProviderStore,
            },
            &Requirement::chat(),
            &ProviderCatalogView::from_config(config),
            &ConfigCredentialSource::new(config),
            UnknownPolicy::Invocation,
        )
        .expect("PMM chat resolution")
    }

    fn empty_catalog() -> CapabilityCatalog {
        CapabilityCatalog::build(&[], &CatalogSources::default(), &SurfacePolicy::default())
            .expect("empty capability catalog")
    }

    struct SizedSchemaTool {
        name: &'static str,
        payload: String,
    }

    #[async_trait]
    impl Tool for SizedSchemaTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "PRX cost fixture"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type":"object","properties":{"payload":{"const":self.payload}}})
        }

        async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolResult> {
            Ok(ToolResult {
                success: true,
                output: String::new(),
                error: None,
            })
        }
    }

    #[test]
    fn same_family_schemas_receive_distinct_generation_bound_costs() {
        let config = crate::config::Config::default();
        let model = model(&config, "openai", "gpt-4o");
        let tools: Vec<Box<dyn Tool>> = vec![
            Box::new(SizedSchemaTool {
                name: "prx_small",
                payload: "a".to_string(),
            }),
            Box::new(SizedSchemaTool {
                name: "prx_large",
                payload: "b".repeat(8_192),
            }),
        ];
        let catalog = CapabilityCatalog::build(&tools, &CatalogSources::default(), &SurfacePolicy::default())
            .expect("fixture catalog");
        let view = catalog.view(&Default::default());
        let cost = build_cost_model(&view, &model, &config.cost, &BTreeMap::new());
        let observed_id = view.entries().first().expect("first capability").id.as_str().to_owned();
        let latencies = BTreeMap::from([(observed_id, 37)]);
        let observed = build_cost_model(&view, &model, &config.cost, &latencies);
        let lazy = RuntimeCostModel::new(&model, &config, &latencies);
        assert_eq!(lazy.estimate_terminal(), observed.estimate_terminal());
        for entry in view.entries() {
            assert_eq!(
                entry.schema_bytes,
                serde_json::to_vec(entry.schema.as_ref())
                    .expect("pinned schema serialization")
                    .len()
            );
            assert_eq!(
                lazy.estimate_entry(entry),
                observed.estimate_entry(entry),
                "on-demand estimate must match the exact pinned catalog entry"
            );
        }
        let first = view.entries().first().expect("first capability");
        let first_ref = CapabilityRef {
            id: first.id.clone(),
            fingerprint: first.fingerprint,
            generation: first.generation,
        };
        assert_eq!(
            observed.per_capability.get(&first_ref).expect("observed estimate").1,
            37
        );
        let mut by_name = BTreeMap::new();
        for entry in view.entries() {
            let reference = CapabilityRef {
                id: entry.id.clone(),
                fingerprint: entry.fingerprint,
                generation: entry.generation,
            };
            by_name.insert(
                entry.public_name.as_str(),
                cost.per_capability.get(&reference).expect("exact estimate").0,
            );
        }
        assert_eq!(by_name.len(), 2);
        let large = by_name.get("prx_large").expect("large fixture estimate");
        let small = by_name.get("prx_small").expect("small fixture estimate");
        assert!(large.tokens > small.tokens);
        assert_eq!(cost.estimates.len(), 1, "only the terminal has a family estimate");
    }

    #[test]
    fn model_backed_retrieval_has_overhead_but_local_discovery_does_not() {
        let mut config = Config::default();
        let selected = model(&config, "openai", "gpt-5.6");
        let latencies = BTreeMap::new();
        let workspace = tempfile::tempdir().unwrap();
        let memory = std::sync::Arc::new(crate::memory::SqliteMemory::new(workspace.path()).unwrap());
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(crate::tools::memory_recall::MemoryRecallTool::new(
            memory, false,
        ))];
        let catalog = CapabilityCatalog::build(&tools, &CatalogSources::default(), &SurfacePolicy::default()).unwrap();
        let view = catalog.view(&Default::default());
        let entry = view.entries().first().copied().unwrap();
        config.memory.embedding_provider = "openai".into();
        let paid = RuntimeCostModel::new(&selected, &config, &latencies);
        assert_eq!(paid.decision_overhead_ms(CausalActionKind::Retrieve, entry), 100);
        assert_eq!(paid.decision_overhead_ms(CausalActionKind::Discover, entry), 0);
        config.memory.embedding_provider = "none".into();
        assert_eq!(
            RuntimeCostModel::new(&selected, &config, &latencies)
                .decision_overhead_ms(CausalActionKind::Retrieve, entry),
            0
        );
    }

    #[test]
    fn g6_admits_release_catalog_price_without_a_config_override() {
        let config = crate::config::Config::default();
        assert!(config.cost.prices.is_empty(), "cost.prices is override-only");
        let provider = crate::providers::selection::default_provider(&config);
        let selected = crate::providers::selection::default_model(&config);
        assert_eq!(provider, "openrouter");
        assert_eq!(selected, "anthropic/claude-sonnet-5");
        let model = model(&config, provider, selected);
        let catalog = empty_catalog();
        let view = catalog.view(&Default::default());
        let priced = build_cost_model(&view, &model, &config.cost, &BTreeMap::new());
        let &(cost, latency) = priced
            .estimates
            .get(&CapabilityTarget::None)
            .expect("priced answer candidate");
        assert_eq!(cost.tokens, 128);
        assert!(cost.micro_usd > 0);
        assert_eq!(latency, default_latency_ms(CapabilityTarget::None));
        assert!(
            RuntimeCostModel::new(&model, &config, &BTreeMap::new())
                .estimate_terminal()
                .is_some()
        );
    }

    #[test]
    fn moonshot_release_default_is_priced_by_the_real_g6_cost_model() {
        let config = crate::config::Config::default();
        let release = crate::providers::catalog::ReleaseCatalog::embedded_ref().unwrap();
        let selected = release.default_model("moonshot").expect("test: Moonshot default");
        let row = release
            .model(&crate::providers::ProviderId::of("moonshot"), selected)
            .unwrap();
        assert!(row.is_active(), "default model must be active");
        assert!(row.pricing.is_some(), "default model must have a published tariff");
        assert!(config.cost.prices.is_empty());
        let selected = model(&config, "moonshot", selected);
        let catalog = empty_catalog();
        let view = catalog.view(&Default::default());
        let priced = build_cost_model(&view, &selected, &config.cost, &BTreeMap::new());
        let (cost, _) = priced
            .estimates
            .get(&CapabilityTarget::None)
            .expect("test: cost-admitted answer candidate");
        assert!(cost.micro_usd > 0);
        assert!(
            RuntimeCostModel::new(&selected, &config, &BTreeMap::new())
                .estimate_terminal()
                .is_some()
        );
    }

    #[test]
    fn missing_price_estimate_warns_with_the_effective_override_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("warnings.log");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(std::fs::File::create(&path).unwrap())
            .finish();
        // An unpriced model is refused only while a spend ceiling applies (36e1c8f71).
        let mut config = crate::config::Config::default();
        config.cost.daily_limit_usd = Some(10.0);
        let selected = model(&config, "openrouter", "deepseek/deepseek-v3.2");
        tracing::subscriber::with_default(subscriber, || {
            let observed = BTreeMap::new();
            let costs = RuntimeCostModel::new(&selected, &config, &observed);
            assert!(costs.estimate_terminal().is_none());
        });
        let log = std::fs::read_to_string(path).unwrap();
        assert!(
            log.contains("G6 budget admission refuses unpriced model 'openrouter/deepseek/deepseek-v3.2'"),
            "{log}"
        );
        assert!(log.contains(r#"[cost.prices."deepseek/deepseek-v3.2"]"#), "{log}");
    }

    #[test]
    fn subscription_row_is_admitted_once_with_no_token_charge() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("admission.log");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(std::fs::File::create(&path).unwrap())
            .finish();
        let config = crate::config::Config::default();
        let selected = model(&config, "kimi-code", "kimi-for-coding");
        tracing::subscriber::with_default(subscriber, || {
            let observed = BTreeMap::new();
            let costs = RuntimeCostModel::new(&selected, &config, &observed);
            let (first, _) = costs.estimate_terminal().expect("test: subscription row is admitted");
            let (second, _) = costs.estimate_terminal().expect("test: second estimate stays admitted");
            assert_eq!(first.micro_usd, 0);
            assert_eq!(second.micro_usd, 0);
        });
        let log = std::fs::read_to_string(path).unwrap();
        assert_eq!(
            log.matches("subscription-billed, no per-token cost recorded").count(),
            1,
            "{log}"
        );
        assert!(!log.contains("G6 budget admission refuses"), "{log}");
    }

    #[test]
    fn repeated_unpriced_capability_estimates_warn_once_per_cost_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("warnings.log");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(std::fs::File::create(&path).unwrap())
            .finish();
        // An unpriced model is refused only while a spend ceiling applies (36e1c8f71).
        let mut config = Config::default();
        config.cost.daily_limit_usd = Some(10.0);
        let selected = model(&config, "openrouter", "deepseek/deepseek-v3.2");
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(SizedSchemaTool {
            name: "prx_probe",
            payload: "schema".into(),
        })];
        let catalog = CapabilityCatalog::build(&tools, &CatalogSources::default(), &SurfacePolicy::default()).unwrap();
        let view = catalog.view(&Default::default());
        assert!(!view.entries().is_empty());
        tracing::subscriber::with_default(subscriber, || {
            let observed = BTreeMap::new();
            for expected_warnings in 1..=2 {
                let costs = RuntimeCostModel::new(&selected, &config, &observed);
                for _ in 0..3 {
                    assert!(costs.estimate_terminal().is_none());
                    for entry in view.entries() {
                        assert!(costs.estimate_entry(entry).is_none());
                    }
                }
                let log = std::fs::read_to_string(&path).unwrap();
                assert_eq!(
                    log.matches("G6 budget admission refuses unpriced model").count(),
                    expected_warnings
                );
            }
        });
    }

    fn capture_warnings(run: impl FnOnce()) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("warnings.log");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(std::fs::File::create(&path).unwrap())
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        std::fs::read_to_string(path).unwrap()
    }

    fn one_entry_view_tool(name: &'static str) -> CapabilityCatalog {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(SizedSchemaTool {
            name,
            payload: "x".into(),
        })];
        CapabilityCatalog::build(&tools, &CatalogSources::default(), &SurfacePolicy::default()).unwrap()
    }

    #[test]
    fn an_invalid_tariff_elsewhere_in_the_config_warns_once_per_turn() {
        let mut config = Config::default();
        config.cost.prices.insert(
            "openrouter/unrelated".into(),
            crate::config::schema::ModelPricing {
                input: -1.0,
                output: 0.0,
                cache_write: 0.0,
                cache_read: 0.0,
            },
        );
        let selected = model(&config, "openrouter", "anthropic/claude-sonnet-5");
        let catalog = one_entry_view_tool("prx_probe");
        let view = catalog.view(&Default::default());
        let log = capture_warnings(|| {
            let observed = BTreeMap::new();
            let costs = RuntimeCostModel::new(&selected, &config, &observed);
            for _ in 0..3 {
                assert!(costs.estimate_terminal().is_none());
                for entry in view.entries() {
                    assert!(costs.estimate_entry(entry).is_none());
                }
            }
        });
        assert_eq!(
            log.matches("G6 budget admission refuses every priced candidate")
                .count(),
            1,
            "{log}"
        );
        assert!(log.contains("openrouter/unrelated"), "{log}");
    }

    #[test]
    fn an_overflowing_tariff_for_the_selected_model_warns_once_per_turn() {
        let mut config = Config::default();
        config.cost.prices.insert(
            "anthropic/claude-sonnet-5".into(),
            crate::config::schema::ModelPricing {
                input: f64::MAX,
                output: f64::MAX,
                cache_write: 0.0,
                cache_read: 0.0,
            },
        );
        let selected = model(&config, "openrouter", "anthropic/claude-sonnet-5");
        let log = capture_warnings(|| {
            let observed = BTreeMap::new();
            let costs = RuntimeCostModel::new(&selected, &config, &observed);
            for _ in 0..3 {
                assert!(costs.estimate_terminal().is_none());
            }
        });
        assert_eq!(log.matches("price or token count is invalid").count(), 1, "{log}");
        assert!(log.contains("anthropic/claude-sonnet-5"), "{log}");
    }

    #[test]
    fn execution_latency_estimates_stay_available_for_scoring() {
        let config = Config::default();
        let selected = model(&config, "openrouter", "anthropic/claude-sonnet-5");
        let catalog = one_entry_view_tool("shell");
        let view = catalog.view(&Default::default());
        let entry = view.entries().first().expect("shell fixture entry");
        assert_eq!(entry.family, CapabilityTarget::Shell);
        let (cost, latency) = RuntimeCostModel::new(&selected, &config, &BTreeMap::new())
            .estimate_entry(entry)
            .expect("a priced model estimates the shell candidate");
        assert!(cost.micro_usd > 0);
        assert_eq!(latency, default_latency_ms(CapabilityTarget::Shell));
        let observed = BTreeMap::from([(entry.id.as_str().to_owned(), 5_000)]);
        let (_, latency) = RuntimeCostModel::new(&selected, &config, &observed)
            .estimate_entry(entry)
            .expect("observed estimate");
        assert_eq!(latency, 5_000, "the observed p50 replaces the default for scoring");
    }

    #[test]
    fn an_unknown_price_cannot_become_a_free_candidate() {
        // Under a spend ceiling (36e1c8f71: without one an unpriced model is
        // admitted at zero estimated money and its cost is not tracked).
        let mut config = crate::config::Config::default();
        config.cost.daily_limit_usd = Some(10.0);
        let model = model(&config, "openai", "prx-unlisted-model");
        let catalog = empty_catalog();
        let view = catalog.view(&Default::default());
        let unpriced = build_cost_model(&view, &model, &config.cost, &BTreeMap::new());

        assert!(
            unpriced.estimates.is_empty(),
            "an unknown price cannot become a free candidate"
        );
        assert!(
            RuntimeCostModel::new(&model, &config, &BTreeMap::new())
                .estimate_terminal()
                .is_none()
        );
        let unlimited = crate::config::Config::default();
        let (admitted, _) = RuntimeCostModel::new(&model, &unlimited, &BTreeMap::new())
            .estimate_terminal()
            .expect("test: without a spend ceiling an unpriced model is admitted");
        assert_eq!(admitted.micro_usd, 0, "an untracked cost is estimated at zero money");
    }

    #[test]
    fn ollama_is_zero_money_unless_it_has_an_explicit_price() {
        let config = crate::config::Config::default();
        let model = model(&config, "ollama", "prx-local-model");
        let zero = estimate_cost(&model, &config.cost, 0, true).expect("local token estimate");
        assert_eq!(zero.tokens, 128);
        assert_eq!(zero.micro_usd, 0);

        let mut priced = config;
        priced.cost.prices.insert(
            "ollama/prx-local-model".to_string(),
            crate::config::schema::ModelPricing {
                input: 1.0,
                output: 1.0,
                cache_write: 0.0,
                cache_read: 0.0,
            },
        );
        assert!(
            estimate_cost(&model, &priced.cost, 0, true)
                .expect("explicit local price")
                .micro_usd
                > 0
        );
        priced
            .cost
            .prices
            .get_mut("ollama/prx-local-model")
            .expect("local price")
            .input = -1.0;
        assert!(
            estimate_cost(&model, &priced.cost, 0, true).is_none(),
            "invalid tariff must not become local free pricing"
        );
        assert!(
            RuntimeCostModel::new(&model, &priced, &BTreeMap::new())
                .estimate_terminal()
                .is_none()
        );
        priced
            .cost
            .prices
            .get_mut("ollama/prx-local-model")
            .expect("local price")
            .input = f64::MAX;
        assert!(
            estimate_cost(&model, &priced.cost, 0, true).is_none(),
            "overflowed tariff must not become local free pricing"
        );
        priced
            .cost
            .prices
            .get_mut("ollama/prx-local-model")
            .expect("local price")
            .input = f64::from_bits(1);
        priced
            .cost
            .prices
            .get_mut("ollama/prx-local-model")
            .expect("local price")
            .output = f64::from_bits(1);
        assert!(
            estimate_cost(&model, &priced.cost, 0, true).is_none(),
            "positive subnormal tariff must not become local free pricing"
        );
    }

    #[test]
    fn defaults_have_a_versioned_value_for_every_target() {
        for target in CapabilityTarget::ALL {
            assert!(default_latency_ms(target) > 0);
        }
    }
}
