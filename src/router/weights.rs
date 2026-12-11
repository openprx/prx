//! Online Contextual Bandit router weight tuner (`router/weights`).
//!
//! Adapts per-intent (`conversation`, `code`, `analysis`, `tool_use`) scoring weights
//! `(alpha, beta, gamma, delta, epsilon)` via bounded Exponentiated-Gradient / Hedge
//! updates over zero-centered candidate feature advantages, persisted in the
//! reserved `self_system` memory namespace (`router/weights`).

use std::collections::BTreeMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::RouterConfig;
use crate::memory::{Memory, MemoryCategory};
use crate::router::intent::RouterIntent;
use crate::self_system::SELF_SYSTEM_SESSION_ID;

/// Reserved memory key protected by `validate_memory_write_target`.
pub const ROUTER_WEIGHTS_MEMORY_KEY: &str = "router/weights";

const WEIGHTS_SCHEMA_VERSION: u32 = 1;
const KNN_DEFAULT_WARM_ALPHA: f32 = 0.12;

/// Tuned weight vector for one `RouterIntent` arm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntentWeightArm {
    pub alpha: f32,
    pub beta: f32,
    pub gamma: f32,
    pub delta: f32,
    pub epsilon: f32,
    pub samples: u32,
    pub successes: u32,
    pub ema_reward: f32,
}

impl IntentWeightArm {
    #[must_use]
    pub const fn from_base(base: &RouterConfig) -> Self {
        Self {
            alpha: base.alpha,
            beta: base.beta,
            gamma: base.gamma,
            delta: base.delta,
            epsilon: base.epsilon,
            samples: 0,
            successes: 0,
            ema_reward: 0.0,
        }
    }
}

/// Durable multi-intent router weight state stored under `router/weights`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouterWeightsSnapshot {
    pub schema_version: u32,
    pub total_updates: u64,
    pub arms: BTreeMap<String, IntentWeightArm>,
}

/// Zero-centered candidate feature advantages & outcome telemetry for one routed turn.
#[derive(Debug, Clone, Copy)]
pub struct OnlineWeightObservation {
    pub similarity_advantage: f32,
    pub capability_advantage: f32,
    pub elo_advantage: f32,
    pub cost_saving_advantage: f32,
    pub latency_saving_advantage: f32,
    pub has_knn_signal: bool,
    pub cost_norm: f32,
    pub latency_norm: f32,
    pub fallback_used: bool,
    pub success: bool,
}

const fn sanitize_weight(value: f32, fallback: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback.clamp(min, max)
    }
}

fn project_arm_weights(arm: &mut IntentWeightArm, base: &RouterConfig, allow_alpha: bool) {
    arm.alpha = if allow_alpha {
        sanitize_weight(arm.alpha, base.alpha, 0.0, 0.45)
    } else {
        sanitize_weight(base.alpha, 0.0, 0.0, 0.45)
    };
    arm.beta = sanitize_weight(arm.beta, base.beta, 0.25, 0.75);
    arm.gamma = sanitize_weight(arm.gamma, base.gamma, 0.15, 0.65);
    arm.delta = sanitize_weight(arm.delta, base.delta, 0.02, 0.45);
    arm.epsilon = sanitize_weight(arm.epsilon, base.epsilon, 0.02, 0.40);

    // Keep positive quality mass normalized near the configured baseline mass so
    // total scores remain comparable across intents and cold/warm transitions.
    let base_positive = (base.alpha.max(0.0) + base.beta.max(0.0) + base.gamma.max(0.0)).clamp(0.70, 1.15);
    let target_positive = if arm.alpha > 0.0 && base.alpha == 0.0 {
        (base_positive + 0.08).min(1.15)
    } else {
        base_positive
    };
    let current_positive = arm.alpha + arm.beta + arm.gamma;
    if current_positive > f32::EPSILON {
        let scale = (target_positive / current_positive).clamp(0.75, 1.30);
        arm.alpha = (arm.alpha * scale).clamp(0.0, 0.45);
        arm.beta = (arm.beta * scale).clamp(0.25, 0.75);
        arm.gamma = (arm.gamma * scale).clamp(0.15, 0.65);
    }
}

fn compute_contextual_reward(intent: &RouterIntent, obs: &OnlineWeightObservation) -> f32 {
    let cost_norm = obs.cost_norm.clamp(0.0, 1.0);
    let latency_norm = obs.latency_norm.clamp(0.0, 1.0);
    let fallback_penalty = if obs.fallback_used { 0.25 } else { 0.0 };
    if obs.success {
        let (cost_w, lat_w): (f32, f32) = match intent {
            RouterIntent::Conversation | RouterIntent::Summary | RouterIntent::Unknown => (0.32, 0.28),
            RouterIntent::Code | RouterIntent::Analysis | RouterIntent::LongDoc | RouterIntent::Tool => (0.16, 0.16),
        };
        let after_cost = (-cost_w).mul_add(cost_norm, 1.0 - fallback_penalty);
        (-lat_w).mul_add(latency_norm, after_cost).clamp(0.05, 1.0)
    } else {
        (-0.20_f32).mul_add(cost_norm, -0.80).clamp(-1.0, -0.25)
    }
}

impl RouterWeightsSnapshot {
    #[must_use]
    pub fn from_base(base: &RouterConfig) -> Self {
        let mut arms = BTreeMap::new();
        for intent in [
            RouterIntent::Conversation,
            RouterIntent::Code,
            RouterIntent::Analysis,
            RouterIntent::Summary,
            RouterIntent::LongDoc,
            RouterIntent::Tool,
        ] {
            arms.insert(intent.category_name().to_string(), IntentWeightArm::from_base(base));
        }
        Self {
            schema_version: WEIGHTS_SCHEMA_VERSION,
            total_updates: 0,
            arms,
        }
    }

    /// Build the effective `RouterConfig` for ranking `intent`.
    ///
    /// At `samples == 0` with no new KNN activation, returns `base` unchanged so
    /// cold-start routing matches the operator's static policy byte-for-byte.
    #[must_use]
    pub fn effective_router_config(
        &self,
        intent: &RouterIntent,
        base: &RouterConfig,
        has_knn_signal: bool,
    ) -> RouterConfig {
        let Some(arm) = self.arms.get(intent.category_name()) else {
            return base.clone();
        };
        if arm.samples == 0 && !(has_knn_signal && base.alpha == 0.0) {
            return base.clone();
        }
        let mut out = base.clone();
        if arm.samples == 0 && has_knn_signal && base.alpha == 0.0 {
            let mut warm = IntentWeightArm::from_base(base);
            warm.alpha = KNN_DEFAULT_WARM_ALPHA;
            project_arm_weights(&mut warm, base, true);
            out.alpha = warm.alpha;
            out.beta = warm.beta;
            out.gamma = warm.gamma;
            return out;
        }
        out.alpha = if has_knn_signal || base.alpha > 0.0 {
            arm.alpha
        } else {
            0.0
        };
        out.beta = arm.beta;
        out.gamma = arm.gamma;
        out.delta = arm.delta;
        out.epsilon = arm.epsilon;
        out
    }

    /// Perform one bounded Exponentiated-Gradient / Hedge update for `intent`.
    pub fn observe(
        &mut self,
        intent: &RouterIntent,
        base: &RouterConfig,
        obs: OnlineWeightObservation,
    ) -> IntentWeightArm {
        let key = intent.category_name().to_string();
        let arm = self.arms.entry(key).or_insert_with(|| IntentWeightArm::from_base(base));

        let eta = (0.08 / 0.04_f32.mul_add(arm.samples as f32, 1.0).sqrt()).clamp(0.015, 0.08);
        let reward = compute_contextual_reward(intent, &obs);

        if obs.has_knn_signal && arm.alpha < 0.05 {
            arm.alpha = KNN_DEFAULT_WARM_ALPHA;
        }

        let quality_recovery = if !obs.success || obs.fallback_used {
            match intent {
                RouterIntent::Code | RouterIntent::Analysis | RouterIntent::LongDoc | RouterIntent::Tool => 0.35,
                RouterIntent::Conversation | RouterIntent::Summary | RouterIntent::Unknown => 0.20,
            }
        } else {
            0.0
        };

        let g_alpha = if obs.has_knn_signal {
            (reward * obs.similarity_advantage.clamp(-1.0, 1.0)).clamp(-0.6, 0.6)
        } else {
            0.0
        };
        let g_beta = reward
            .mul_add(obs.capability_advantage.clamp(-1.0, 1.0), quality_recovery * 0.7)
            .clamp(-0.6, 0.6);
        let g_gamma = reward
            .mul_add(obs.elo_advantage.clamp(-1.0, 1.0), quality_recovery)
            .clamp(-0.6, 0.6);
        let g_delta = if obs.success && !obs.fallback_used {
            (reward * obs.cost_saving_advantage.clamp(-1.0, 1.0)).clamp(-0.5, 0.5)
        } else {
            -0.35
        };
        let g_epsilon = if obs.success && !obs.fallback_used {
            (reward * obs.latency_saving_advantage.clamp(-1.0, 1.0)).clamp(-0.5, 0.5)
        } else {
            -0.25
        };

        if obs.has_knn_signal || arm.alpha > 0.0 {
            arm.alpha *= (eta * g_alpha).exp();
        }
        arm.beta *= (eta * g_beta).exp();
        arm.gamma *= (eta * g_gamma).exp();
        arm.delta *= (eta * g_delta).exp();
        arm.epsilon *= (eta * g_epsilon).exp();

        project_arm_weights(arm, base, obs.has_knn_signal || arm.alpha > 0.0);

        arm.samples = arm.samples.saturating_add(1);
        if obs.success {
            arm.successes = arm.successes.saturating_add(1);
        }
        arm.ema_reward = if arm.samples == 1 {
            reward
        } else {
            arm.ema_reward.mul_add(0.85, reward * 0.15)
        };
        self.total_updates = self.total_updates.saturating_add(1);
        arm.clone()
    }

    /// Reconcile global penalty vs quality pressure from batch L1 telemetry LCB.
    pub fn reconcile_from_lcb(&mut self, base: &RouterConfig, completed_rate_lcb: f64, p90_duration_ms: u64) -> bool {
        let mut changed = false;
        for (intent_key, arm) in &mut self.arms {
            let before = arm.clone();
            if completed_rate_lcb < 0.65 {
                // Shift weight toward Elo/capability and relax cost penalty so weak cheap models stop winning.
                arm.gamma = (arm.gamma * 1.08).clamp(0.15, 0.65);
                arm.beta = (arm.beta * 1.04).clamp(0.25, 0.75);
                arm.delta = (arm.delta * 0.88).clamp(0.02, 0.45);
                if p90_duration_ms > 3_500 {
                    arm.epsilon = (arm.epsilon * 1.06).clamp(0.02, 0.40);
                }
                arm.samples = arm.samples.max(1);
            } else if completed_rate_lcb >= 0.85 && intent_key == "conversation" {
                // Safe to favour cost & latency efficiency on lightweight conversation turns.
                arm.delta = (arm.delta * 1.08).clamp(0.02, 0.45);
                arm.epsilon = (arm.epsilon * 1.06).clamp(0.02, 0.40);
                arm.samples = arm.samples.max(1);
            }
            let allow_alpha = arm.alpha > 0.0 || base.alpha > 0.0;
            project_arm_weights(arm, base, allow_alpha);
            if *arm != before {
                changed = true;
            }
        }
        if changed {
            self.total_updates = self.total_updates.saturating_add(1);
        }
        changed
    }
}

/// Load persisted router weights from `memory`, falling back cleanly to `base`.
pub async fn load_router_weights(memory: &dyn Memory, base: &RouterConfig) -> RouterWeightsSnapshot {
    let Some(entry) = memory.get(ROUTER_WEIGHTS_MEMORY_KEY).await.ok().flatten() else {
        return RouterWeightsSnapshot::from_base(base);
    };
    let Ok(mut parsed) = serde_json::from_str::<RouterWeightsSnapshot>(&entry.content) else {
        return RouterWeightsSnapshot::from_base(base);
    };
    if parsed.schema_version != WEIGHTS_SCHEMA_VERSION {
        return RouterWeightsSnapshot::from_base(base);
    }
    for intent in [
        RouterIntent::Conversation,
        RouterIntent::Code,
        RouterIntent::Analysis,
        RouterIntent::Summary,
        RouterIntent::LongDoc,
        RouterIntent::Tool,
    ] {
        let arm = parsed
            .arms
            .entry(intent.category_name().to_string())
            .or_insert_with(|| IntentWeightArm::from_base(base));
        let allow_alpha = arm.alpha > 0.0 || base.alpha > 0.0;
        project_arm_weights(arm, base, allow_alpha);
    }
    parsed
}

/// Persist router weights into the ACL-protected `router/weights` slot.
pub async fn persist_router_weights(snapshot: &RouterWeightsSnapshot, memory: &dyn Memory) -> Result<()> {
    let payload = serde_json::to_string(snapshot)?;
    memory
        .store(
            ROUTER_WEIGHTS_MEMORY_KEY,
            &payload,
            MemoryCategory::Custom("router".to_string()),
            Some(SELF_SYSTEM_SESSION_ID),
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::none::NoneMemory;

    #[test]
    fn cold_start_preserves_exact_base_config_and_warms_knn_alpha_when_ready() {
        let base = RouterConfig::default();
        let snap = RouterWeightsSnapshot::from_base(&base);

        let cold = snap.effective_router_config(&RouterIntent::Code, &base, false);
        assert!((cold.alpha - base.alpha).abs() < f32::EPSILON);
        assert!((cold.beta - base.beta).abs() < f32::EPSILON);
        assert!((cold.gamma - base.gamma).abs() < f32::EPSILON);
        assert!((cold.delta - base.delta).abs() < f32::EPSILON);

        let knn_warm = snap.effective_router_config(&RouterIntent::Code, &base, true);
        assert!(
            knn_warm.alpha >= 0.10,
            "expected warm KNN alpha, got {}",
            knn_warm.alpha
        );
    }

    #[test]
    fn failures_shift_code_intent_toward_quality_and_reduce_cost_penalty() {
        let base = RouterConfig::default();
        let mut snap = RouterWeightsSnapshot::from_base(&base);
        let before_delta = base.delta;
        let before_gamma = base.gamma;

        for _ in 0..8 {
            snap.observe(
                &RouterIntent::Code,
                &base,
                OnlineWeightObservation {
                    similarity_advantage: 0.2,
                    capability_advantage: -0.3,
                    elo_advantage: -0.4,
                    cost_saving_advantage: 0.5,
                    latency_saving_advantage: 0.3,
                    has_knn_signal: true,
                    cost_norm: 0.1,
                    latency_norm: 0.2,
                    fallback_used: true,
                    success: false,
                },
            );
        }

        let tuned = snap.effective_router_config(&RouterIntent::Code, &base, true);
        assert!(
            tuned.gamma > before_gamma,
            "gamma should rise after cheap-model failures"
        );
        assert!(
            tuned.delta < before_delta,
            "delta cost penalty should relax after failures"
        );
        assert!(tuned.alpha > 0.0);
    }

    #[tokio::test]
    async fn persist_and_load_roundtrip_on_none_memory_is_safe() {
        let base = RouterConfig::default();
        let snap = RouterWeightsSnapshot::from_base(&base);
        persist_router_weights(&snap, &NoneMemory).await.expect("persist ok");
        let loaded = load_router_weights(&NoneMemory, &base).await;
        assert_eq!(loaded.schema_version, 1);
    }
}
