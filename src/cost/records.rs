//! Data structures for metered token usage, cost ledger rows, budget verdicts, and summaries.

use crate::llm::route_decision::TokenUsageSource;
use crate::memory::{AgentPartition, PartitionKey};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

const TOKENS_PER_MILLION: f64 = 1_000_000.0;

/// Ledger `billing` tag marking a `$0` subscription-covered turn settlement.
pub const SUBSCRIPTION_BILLING: &str = "subscription";

fn clamp_unit_rate(rate_per_million: f64) -> f64 {
    if rate_per_million.is_finite() && rate_per_million > 0.0 {
        rate_per_million
    } else {
        0.0
    }
}

/// Metered token counts and USD charge recorded for a single provider call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenUsage {
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub timestamp: DateTime<Utc>,
}

impl TokenUsage {
    /// Compute USD usage cost from token counts and per-million-token USD prices.
    ///
    /// Non-finite or negative rates are clamped to `0.0`.
    #[must_use]
    pub fn new(
        model_id: impl Into<String>,
        prompt_count: u64,
        completion_count: u64,
        prompt_usd_per_m: f64,
        completion_usd_per_m: f64,
    ) -> Self {
        let valid_in_rate = clamp_unit_rate(prompt_usd_per_m);
        let valid_out_rate = clamp_unit_rate(completion_usd_per_m);

        #[allow(clippy::cast_precision_loss)]
        let in_usd = (prompt_count as f64 / TOKENS_PER_MILLION) * valid_in_rate;
        #[allow(clippy::cast_precision_loss)]
        let out_usd = (completion_count as f64 / TOKENS_PER_MILLION) * valid_out_rate;

        Self {
            model: model_id.into(),
            input_tokens: prompt_count,
            output_tokens: completion_count,
            total_tokens: prompt_count.saturating_add(completion_count),
            cost_usd: in_usd + out_usd,
            timestamp: Utc::now(),
        }
    }

    /// Return the computed USD charge for this sample.
    #[must_use]
    pub const fn cost(&self) -> f64 {
        self.cost_usd
    }
}

/// Aggregation window associated with a budget check or spend summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsagePeriod {
    Session,
    Day,
    Month,
}

/// Persistent root-agent owner key shared by a root agent and its child runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootAgent {
    pub owner_id: String,
    pub name: String,
}

impl RootAgent {
    /// Derive the ledger root-agent identity from a memory partition handle.
    #[must_use]
    pub fn from_partition(partition: &AgentPartition) -> Self {
        let agent_name = match &partition.key {
            PartitionKey::Main => "main".to_owned(),
            PartitionKey::Named { name, .. } => name.as_str().to_owned(),
        };
        Self {
            owner_id: partition.owner_id.clone(),
            name: agent_name,
        }
    }
}

/// Persistent JSONL row stored in `state/costs.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_agent: Option<RootAgent>,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_sha256: Option<String>,
    pub usage: TokenUsage,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_source: Option<TokenUsageSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
}

impl CostRecord {
    /// Encode provider send count for persistence: omitted when `<= 1` to preserve row format.
    #[must_use]
    pub const fn requests_field(provider_sends: u64) -> Option<u64> {
        if provider_sends > 1 { Some(provider_sends) } else { None }
    }

    /// Effective request count represented by this ledger row (defaults to `1`).
    #[must_use]
    pub fn request_count(&self) -> u64 {
        self.requests.unwrap_or(1)
    }

    /// Build a standalone non-settlement ledger row assigned a fresh UUIDv4 `id`.
    #[must_use]
    pub fn new(session_key: impl Into<String>, sample: TokenUsage) -> Self {
        Self {
            root_agent: None,
            id: Uuid::new_v4().to_string(),
            settlement_id: None,
            settlement_sha256: None,
            usage: sample,
            session_id: session_key.into(),
            settlement_provider: None,
            settlement_source: None,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
            billing: None,
            requests: None,
        }
    }

    /// Build a canonical idempotent settlement row keyed by `terminal_id`.
    #[must_use]
    pub fn from_settlement(session_key: impl Into<String>, terminal_id: impl Into<String>, sample: TokenUsage) -> Self {
        let key = terminal_id.into();
        Self {
            root_agent: None,
            id: key.clone(),
            settlement_id: Some(key),
            settlement_sha256: None,
            usage: sample,
            session_id: session_key.into(),
            settlement_provider: None,
            settlement_source: None,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
            billing: None,
            requests: None,
        }
    }
}

/// Outcome of comparing projected spend against configured `[cost]` ceilings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BudgetCheck {
    /// Spend is within configured ceilings (or no ceilings are configured).
    Allowed,
    /// Spend crossed `warn_at_percent` of an explicit ceiling without exceeding it.
    Warning {
        current_usd: f64,
        limit_usd: f64,
        period: UsagePeriod,
    },
    /// Spend exceeds an explicitly configured ceiling.
    Exceeded {
        current_usd: f64,
        limit_usd: f64,
        period: UsagePeriod,
    },
}

/// Outcome returned when settling terminal metered usage into the cost ledger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CostSettlement {
    Disabled,
    UnknownPricing,
    Subscription {
        #[serde(default)]
        provider: String,
        #[serde(default)]
        model: String,
        #[serde(default)]
        prompt_tokens: u64,
        #[serde(default)]
        completion_tokens: u64,
        #[serde(default)]
        total_tokens: u64,
    },
    Replayed,
    Recorded {
        budget: BudgetCheck,
    },
    ProjectionPending,
    Failed {
        error: String,
    },
}

/// Session and calendar-period cost rollup returned by [`super::tracker::CostTracker::get_summary`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CostSummary {
    pub session_cost_usd: f64,
    pub daily_cost_usd: f64,
    pub monthly_cost_usd: f64,
    pub total_tokens: u64,
    pub request_count: usize,
    pub by_model: HashMap<String, ModelStats>,
}

/// Per-model token, USD, and request rollup within a [`CostSummary`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelStats {
    pub model: String,
    pub cost_usd: f64,
    pub total_tokens: u64,
    pub request_count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_usage_computes_rates_handles_zero_and_clamps_invalid_prices() {
        let priced = TokenUsage::new("anthropic/claude-sonnet", 1_000, 500, 3.0, 15.0);
        assert!((priced.cost() - 0.0105).abs() < 1e-6);
        assert_eq!(priced.input_tokens, 1_000);
        assert_eq!(priced.output_tokens, 500);
        assert_eq!(priced.total_tokens, 1_500);

        let empty = TokenUsage::new("anthropic/claude-sonnet", 0, 0, 3.0, 15.0);
        assert!(empty.cost_usd.abs() < f64::EPSILON);
        assert_eq!(empty.total_tokens, 0);

        let sanitized = TokenUsage::new("anthropic/claude-sonnet", 2_000, 2_000, -4.5, f64::NAN);
        assert!(sanitized.cost_usd.abs() < f64::EPSILON);
        assert_eq!(sanitized.total_tokens, 4_000);
    }

    #[test]
    fn cost_record_builders_populate_ids_and_request_counts() {
        let sample = TokenUsage::new("openai/gpt-4o", 200, 80, 2.5, 10.0);
        let ad_hoc = CostRecord::new("sess-alpha", sample.clone());
        assert_eq!(ad_hoc.session_id, "sess-alpha");
        assert_ne!(ad_hoc.id, "");
        assert!(ad_hoc.settlement_id.is_none());
        assert_eq!(ad_hoc.request_count(), 1);
        assert_eq!(CostRecord::requests_field(1), None);
        assert_eq!(CostRecord::requests_field(3), Some(3));

        let settled = CostRecord::from_settlement("sess-beta", "settle-42", sample);
        assert_eq!(settled.id, "settle-42");
        assert_eq!(settled.settlement_id.as_deref(), Some("settle-42"));
    }
}
