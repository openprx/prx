use crate::config::RouterConfig;
use crate::router::capability::ModelCapabilityEntry;
use crate::router::intent::RouterIntent;
use std::collections::HashMap;

const REFERENCE_COST_PER_MILLION_USD: f32 = 15.0;
const REFERENCE_TOKEN_BUDGET: f32 = 32_768.0;
const UCB_EXPLORATION_COEFFICIENT: f32 = 0.05;
const UCB_EXPLORATION_CAP: f32 = 0.08;
const RELIABILITY_FAILURE_PENALTY_WEIGHT: f32 = 0.25;

#[derive(Debug, Clone)]
pub struct ModelScore {
    pub model_id: String,
    pub provider: String,
    pub similarity_score: f32,
    pub capability_score: f32,
    pub elo_score: f32,
    pub reliability_score: f32,
    pub exploration_bonus: f32,
    pub cost_penalty: f32,
    pub latency_penalty: f32,
    pub total_score: f32,
    pub filtered_reason: Option<String>,
    pub filtered_detail: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RouterResult {
    pub chosen_model: Option<String>,
    pub chosen_provider: Option<String>,
    pub score: f32,
    pub candidates: Vec<ModelScore>,
    pub intent: String,
    pub estimated_tokens: usize,
}

pub(crate) fn normalize_elo(elo: f32) -> f32 {
    ((elo - 800.0) / 400.0).clamp(0.0, 1.0)
}

pub(crate) fn normalize_cost_penalty(cost_per_million_tokens: f32, estimated_tokens: usize) -> f32 {
    if !cost_per_million_tokens.is_finite() || cost_per_million_tokens <= 0.0 {
        return 0.0;
    }
    let rate_norm = (cost_per_million_tokens / REFERENCE_COST_PER_MILLION_USD).clamp(0.0, 1.0);
    let token_norm = ((estimated_tokens.max(256) as f32).ln() / REFERENCE_TOKEN_BUDGET.ln()).clamp(0.4, 1.25);
    (rate_norm * token_norm).clamp(0.0, 1.0)
}

fn ucb_exploration_bonus(sample_count: u32, total_samples: u32) -> f32 {
    if total_samples == 0 {
        return 0.0;
    }
    let total_ln = ((total_samples as f32) + 1.0).ln().max(0.0);
    let denom = (sample_count as f32) + 1.0;
    (UCB_EXPLORATION_COEFFICIENT * (total_ln / denom).sqrt()).clamp(0.0, UCB_EXPLORATION_CAP)
}

pub(crate) fn capability_score(intent: &RouterIntent, model: &ModelCapabilityEntry) -> f32 {
    if model.config.categories.is_empty() {
        return 0.7;
    }

    if model
        .config
        .categories
        .iter()
        .any(|category| category.eq_ignore_ascii_case(intent.category_name()))
    {
        1.0
    } else if matches!(intent, RouterIntent::Analysis)
        && model
            .config
            .categories
            .iter()
            .any(|category| category.eq_ignore_ascii_case("reasoning"))
    {
        0.9
    } else {
        0.5
    }
}

pub fn compute_score(
    intent: &RouterIntent,
    estimated_tokens: usize,
    model: &ModelCapabilityEntry,
    config: &RouterConfig,
    similarity: f32,
) -> ModelScore {
    compute_score_with_samples(intent, estimated_tokens, model, config, similarity, 0)
}

pub fn compute_score_with_samples(
    intent: &RouterIntent,
    estimated_tokens: usize,
    model: &ModelCapabilityEntry,
    config: &RouterConfig,
    similarity: f32,
    total_samples: u32,
) -> ModelScore {
    if estimated_tokens > model.config.max_context {
        return ModelScore {
            model_id: model.config.model_id.clone(),
            provider: model.config.provider.clone(),
            similarity_score: 0.0,
            capability_score: 0.0,
            elo_score: 0.0,
            reliability_score: 0.0,
            exploration_bonus: 0.0,
            cost_penalty: 0.0,
            latency_penalty: 0.0,
            total_score: f32::MIN,
            filtered_reason: Some("context_exceeded".to_string()),
            filtered_detail: Some(format!(
                "estimated tokens {estimated_tokens} exceed max_context {}",
                model.config.max_context
            )),
        };
    }

    let capability = capability_score(intent, model);
    let reliability_score = if model.success_rate.is_finite() {
        model.success_rate.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let raw_elo_score = normalize_elo(model.dynamic_elo);
    let elo_score = raw_elo_score * reliability_score.mul_add(0.5, 0.5);
    let reliability_penalty = (1.0 - reliability_score) * RELIABILITY_FAILURE_PENALTY_WEIGHT;
    let exploration_bonus = ucb_exploration_bonus(model.sample_count, total_samples);
    let cost_penalty = normalize_cost_penalty(model.config.cost_per_million_tokens, estimated_tokens);
    let latency_penalty = model.recent_latency_ms.min(5_000) as f32 / 5_000.0;
    let base_score = config.epsilon.mul_add(
        -latency_penalty,
        config.delta.mul_add(
            -cost_penalty,
            config
                .gamma
                .mul_add(elo_score, config.alpha.mul_add(similarity, config.beta * capability)),
        ),
    );
    let total_score = base_score + exploration_bonus - reliability_penalty;

    ModelScore {
        model_id: model.config.model_id.clone(),
        provider: model.config.provider.clone(),
        similarity_score: similarity,
        capability_score: capability,
        elo_score,
        reliability_score,
        exploration_bonus,
        cost_penalty,
        latency_penalty,
        total_score,
        filtered_reason: None,
        filtered_detail: None,
    }
}

#[allow(clippy::implicit_hasher)]
pub fn rank_models(
    intent: &RouterIntent,
    estimated_tokens: usize,
    models: &[ModelCapabilityEntry],
    config: &RouterConfig,
    similarity_scores: Option<&HashMap<String, f32>>,
) -> RouterResult {
    rank_models_by(intent, estimated_tokens, models, config, |model| {
        similarity_scores
            .and_then(|scores| scores.get(&model.config.model_id))
            .copied()
            .unwrap_or(0.0)
    })
}

fn rank_models_by(
    intent: &RouterIntent,
    estimated_tokens: usize,
    models: &[ModelCapabilityEntry],
    config: &RouterConfig,
    similarity: impl Fn(&ModelCapabilityEntry) -> f32,
) -> RouterResult {
    let total_samples: u32 = models
        .iter()
        .fold(0_u32, |acc, model| acc.saturating_add(model.sample_count));

    let mut candidates: Vec<ModelScore> = models
        .iter()
        .map(|model| {
            compute_score_with_samples(
                intent,
                estimated_tokens,
                model,
                config,
                similarity(model),
                total_samples,
            )
        })
        .collect();

    candidates.sort_by(|a, b| {
        b.total_score.partial_cmp(&a.total_score).unwrap_or_else(|| {
            tracing::warn!(
                "Router scoring: NaN comparison for models {} vs {}, treating as equal",
                a.model_id,
                b.model_id
            );
            std::cmp::Ordering::Equal
        })
    });

    let best = candidates.iter().find(|candidate| candidate.filtered_reason.is_none());

    RouterResult {
        chosen_model: best.map(|candidate| candidate.model_id.clone()),
        chosen_provider: best.map(|candidate| candidate.provider.clone()),
        score: best.map_or(0.0, |candidate| candidate.total_score),
        candidates,
        intent: intent.category_name().to_string(),
        estimated_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{RouterConfig, RouterModelConfig};

    fn make_router_config() -> RouterConfig {
        RouterConfig {
            alpha: 0.0,
            beta: 0.5,
            gamma: 0.3,
            delta: 0.1,
            epsilon: 0.1,
            knn_min_records: 10,
            knn_k: 7,
            models: Vec::new(),
        }
    }

    fn model(
        model_id: &str,
        provider: &str,
        categories: &[&str],
        cost: f32,
        max_context: usize,
    ) -> ModelCapabilityEntry {
        ModelCapabilityEntry {
            config: RouterModelConfig {
                model_id: model_id.to_string(),
                provider: provider.to_string(),
                cost_per_million_tokens: cost,
                max_context,
                reserved_output_tokens: None,
                latency_ms: 2_000,
                categories: categories.iter().map(|value| (*value).to_string()).collect(),
                elo_rating: 1_000.0,
            },
            dynamic_elo: 1_000.0,
            success_rate: 1.0,
            recent_latency_ms: 2_000,
            sample_count: 0,
        }
    }

    #[test]
    fn test_capability_score() {
        let config = make_router_config();
        let models = vec![
            model("general", "openrouter", &["conversation"], 1.0, 128_000),
            model("coder", "openrouter", &["code"], 1.0, 128_000),
        ];

        let result = rank_models(&RouterIntent::Code, 500, &models, &config, None);
        assert_eq!(result.chosen_model.as_deref(), Some("coder"));
    }

    #[test]
    fn test_context_filter() {
        let config = make_router_config();
        let models = vec![
            model("tiny", "openrouter", &["code"], 1.0, 100),
            model("wide", "openrouter", &["code"], 1.0, 10_000),
        ];

        let result = rank_models(&RouterIntent::Code, 500, &models, &config, None);
        assert_eq!(result.chosen_model.as_deref(), Some("wide"));
        assert!(result.candidates.iter().any(|candidate| {
            candidate.model_id == "tiny" && candidate.filtered_reason.as_deref() == Some("context_exceeded")
        }));
    }

    #[test]
    fn test_cost_preference() {
        let config = make_router_config();
        let models = vec![
            model("expensive", "openrouter", &["analysis"], 50.0, 128_000),
            model("cheap", "openrouter", &["analysis"], 1.0, 128_000),
        ];

        let result = rank_models(&RouterIntent::Analysis, 8_000, &models, &config, None);
        assert_eq!(result.chosen_model.as_deref(), Some("cheap"));
    }

    #[test]
    fn test_reliability_and_ucb_exploration() {
        let config = make_router_config();
        let mut degraded = model("degraded", "openrouter", &["code"], 1.0, 128_000);
        degraded.success_rate = 0.25;
        degraded.sample_count = 40;

        let mut healthy = model("healthy", "openrouter", &["code"], 1.0, 128_000);
        healthy.success_rate = 0.98;
        healthy.sample_count = 2;

        let result = rank_models(&RouterIntent::Code, 1_000, &[degraded, healthy], &config, None);
        assert_eq!(result.chosen_model.as_deref(), Some("healthy"));
        let winner = &result.candidates[0];
        assert!(winner.exploration_bonus > 0.0);
    }

    #[test]
    fn test_no_models_fallback() {
        let config = make_router_config();
        let result = rank_models(&RouterIntent::Conversation, 100, &[], &config, None);
        assert!(result.chosen_model.is_none());
        assert!(result.chosen_provider.is_none());
        assert!(result.candidates.is_empty());
    }
}
