use serde::{Deserialize, Serialize};

/// Token usage information from a single API call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Model identifier (e.g., "anthropic/claude-sonnet-4-20250514")
    pub model: String,
    /// Input/prompt tokens
    pub input_tokens: u64,
    /// Output/completion tokens
    pub output_tokens: u64,
    /// Total tokens
    pub total_tokens: u64,
    /// Calculated cost in USD
    pub cost_usd: f64,
    /// Timestamp of the request
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

impl TokenUsage {
    fn sanitize_price(value: f64) -> f64 {
        if value.is_finite() && value > 0.0 { value } else { 0.0 }
    }

    /// Create a new token usage record.
    pub fn new(
        model: impl Into<String>,
        input_tokens: u64,
        output_tokens: u64,
        input_price_per_million: f64,
        output_price_per_million: f64,
    ) -> Self {
        let model = model.into();
        let input_price_per_million = Self::sanitize_price(input_price_per_million);
        let output_price_per_million = Self::sanitize_price(output_price_per_million);
        let total_tokens = input_tokens.saturating_add(output_tokens);

        // Calculate cost: (tokens / 1M) * price_per_million
        let input_cost = (input_tokens as f64 / 1_000_000.0) * input_price_per_million;
        let output_cost = (output_tokens as f64 / 1_000_000.0) * output_price_per_million;
        let cost_usd = input_cost + output_cost;

        Self {
            model,
            input_tokens,
            output_tokens,
            total_tokens,
            cost_usd,
            timestamp: chrono::Utc::now(),
        }
    }

    /// Get the total cost.
    pub const fn cost(&self) -> f64 {
        self.cost_usd
    }
}

/// Time period for cost aggregation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsagePeriod {
    Session,
    Day,
    Month,
}

/// The `billing` value of a `$0` subscription settlement row.
pub const SUBSCRIPTION_BILLING: &str = "subscription";

/// Root agent identity, stable across sessions and incarnations within a workspace ledger.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RootAgent {
    pub owner_id: String,
    pub name: String,
}

impl RootAgent {
    pub fn from_partition(partition: &crate::memory::AgentPartition) -> Self {
        Self {
            owner_id: partition.owner_id.clone(),
            name: match &partition.key {
                crate::memory::PartitionKey::Main => "main".to_owned(),
                crate::memory::PartitionKey::Named { name, .. } => name.as_str().to_owned(),
            },
        }
    }
}

/// A single cost record for persistent storage.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_agent: Option<RootAgent>,
    /// Unique identifier
    pub id: String,
    /// Stable terminal settlement identifier. Legacy/manual records omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_id: Option<String>,
    /// Canonical metered settlement digest. Legacy/manual rows omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_sha256: Option<String>,
    /// Token usage details
    pub usage: TokenUsage,
    /// Session identifier (for grouping)
    pub session_id: String,
    /// Settlement inputs the fingerprint covers that `usage` does not carry,
    /// so a row can be verified exactly. Absent on older rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_source: Option<crate::llm::route_decision::TokenUsageSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    /// The billing class of a settlement row outside the fingerprint:
    /// `Some("subscription")` on a `$0` subscription row (D9), absent on a
    /// metered row, so metered rows stay byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing: Option<String>,
    /// Provider sends of the settled turn's answered model rounds, outside
    /// the fingerprint. Written only when above one, so older rows and
    /// single-send turns stay byte-identical; absent counts as one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
}

impl CostRecord {
    /// The ledger value for a turn's provider sends: absent unless above one.
    #[must_use]
    pub const fn requests_field(sends: u64) -> Option<u64> {
        if sends > 1 { Some(sends) } else { None }
    }

    /// Requests this row counts in reports: its provider sends, one when
    /// the row does not record them.
    #[must_use]
    pub fn request_count(&self) -> u64 {
        self.requests.unwrap_or(1)
    }

    /// Create a new cost record.
    pub fn new(session_id: impl Into<String>, usage: TokenUsage) -> Self {
        Self {
            root_agent: None,
            id: uuid::Uuid::new_v4().to_string(),
            settlement_id: None,
            settlement_sha256: None,
            usage,
            session_id: session_id.into(),
            settlement_provider: None,
            settlement_source: None,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
            billing: None,
            requests: None,
        }
    }

    pub fn from_settlement(session_id: impl Into<String>, settlement_id: impl Into<String>, usage: TokenUsage) -> Self {
        let settlement_id = settlement_id.into();
        Self {
            root_agent: None,
            id: settlement_id.clone(),
            settlement_id: Some(settlement_id),
            settlement_sha256: None,
            usage,
            session_id: session_id.into(),
            settlement_provider: None,
            settlement_source: None,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
            billing: None,
            requests: None,
        }
    }
}

/// Budget enforcement result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum BudgetCheck {
    /// Within budget, request can proceed
    Allowed,
    /// Warning threshold exceeded but request can proceed
    Warning {
        current_usd: f64,
        limit_usd: f64,
        period: UsagePeriod,
    },
    /// Budget exceeded, request blocked
    Exceeded {
        current_usd: f64,
        limit_usd: f64,
        period: UsagePeriod,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CostSettlement {
    Disabled,
    UnknownPricing,
    /// Subscription billing. The call is named by provider, model, and token
    /// counts. No per-token amount is written to the cost ledger.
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
    /// Metered usage is committed to the recovery outbox; the ledger projection is pending.
    ProjectionPending,
    Failed {
        error: String,
    },
}

/// Cost summary for reporting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostSummary {
    /// Total cost for the session
    pub session_cost_usd: f64,
    /// Total cost for the day
    pub daily_cost_usd: f64,
    /// Total cost for the month
    pub monthly_cost_usd: f64,
    /// Total tokens used
    pub total_tokens: u64,
    /// Number of requests
    pub request_count: usize,
    /// Breakdown by model
    pub by_model: std::collections::HashMap<String, ModelStats>,
}

/// Statistics for a specific model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelStats {
    /// Model name
    pub model: String,
    /// Total cost for this model
    pub cost_usd: f64,
    /// Total tokens for this model
    pub total_tokens: u64,
    /// Number of requests for this model
    pub request_count: usize,
}

impl Default for CostSummary {
    fn default() -> Self {
        Self {
            session_cost_usd: 0.0,
            daily_cost_usd: 0.0,
            monthly_cost_usd: 0.0,
            total_tokens: 0,
            request_count: 0,
            by_model: std::collections::HashMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_usage_calculation() {
        let usage = TokenUsage::new("test/model", 1000, 500, 3.0, 15.0);

        // Expected: (1000/1M)*3 + (500/1M)*15 = 0.003 + 0.0075 = 0.0105
        assert!((usage.cost_usd - 0.0105).abs() < 0.0001);
        assert_eq!(usage.input_tokens, 1000);
        assert_eq!(usage.output_tokens, 500);
        assert_eq!(usage.total_tokens, 1500);
    }

    #[test]
    fn token_usage_zero_tokens() {
        let usage = TokenUsage::new("test/model", 0, 0, 3.0, 15.0);
        assert!(usage.cost_usd.abs() < f64::EPSILON);
        assert_eq!(usage.total_tokens, 0);
    }

    #[test]
    fn token_usage_negative_or_non_finite_prices_are_clamped() {
        let usage = TokenUsage::new("test/model", 1000, 1000, -3.0, f64::NAN);
        assert!(usage.cost_usd.abs() < f64::EPSILON);
        assert_eq!(usage.total_tokens, 2000);
    }

    #[test]
    fn cost_record_creation() {
        let usage = TokenUsage::new("test/model", 100, 50, 1.0, 2.0);
        let record = CostRecord::new("session-123", usage);

        assert_eq!(record.session_id, "session-123");
        assert!(!record.id.is_empty(), "expected a non-empty value");
        assert_eq!(record.usage.model, "test/model");
    }
}
