//! Workspace cost tracker facade, session rollup queries, and optional budget evaluation.

use super::storage::{CostStorage, aggregate_session_models, resolve_storage_path};
use super::{
    acquire_cost_ledger_lock, ceil_micro_usd, day_limit_micro_usd, month_limit_micro_usd, read_state_ledger_bounded,
};
use crate::config::schema::CostConfig;
use crate::cost::reservation::Reservations;
use crate::cost::types::{BudgetCheck, CostRecord, CostSettlement, CostSummary, RootAgent, TokenUsage, UsagePeriod};
use crate::llm::route_decision::MeteredTokenUsageRecord;
use anyhow::{Context, Result, anyhow};
use chrono::{NaiveDate, Utc};
use parking_lot::{Mutex, MutexGuard};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

/// Workspace-scoped token cost ledger and optional ceiling evaluator.
///
/// When `[cost]` leaves `daily_limit_usd` and `monthly_limit_usd` unset (the PRX default),
/// budget checks are unrestricted (`BudgetCheck::Allowed`).
pub struct WorkspaceCostLedger {
    pub(super) config: CostConfig,
    pub(super) storage: Arc<Mutex<CostStorage>>,
    pub(super) session_id: String,
    pub(super) session_costs: Arc<Mutex<Vec<CostRecord>>>,
}

/// Public alias preserving the crate-wide `CostTracker` type name.
pub type CostTracker = WorkspaceCostLedger;

impl WorkspaceCostLedger {
    /// Return a shared tracker backed by the workspace's canonical storage while binding `cfg`.
    pub fn for_workspace(cfg: CostConfig, workspace_root: &Path) -> Result<Arc<Self>> {
        static WORKSPACE_CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<CostTracker>>>> = OnceLock::new();

        let canonical_root = workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        let cache = WORKSPACE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let mut table = cache.lock();

        if let Some(cached) = table.get(&canonical_root) {
            if cached.config == cfg {
                return Ok(Arc::clone(cached));
            }
            let rebound = Arc::new(Self {
                config: cfg,
                storage: Arc::clone(&cached.storage),
                session_id: cached.session_id.clone(),
                session_costs: Arc::clone(&cached.session_costs),
            });
            table.insert(canonical_root, Arc::clone(&rebound));
            return Ok(rebound);
        }

        let created = Arc::new(Self::new(cfg, &canonical_root)?);
        table.insert(canonical_root, Arc::clone(&created));
        Ok(created)
    }

    /// Open or initialize the JSONL cost ledger inside `workspace_root`.
    pub fn new(cfg: CostConfig, workspace_root: &Path) -> Result<Self> {
        let ledger_path = resolve_storage_path(workspace_root)?;
        let store = CostStorage::new(&ledger_path)
            .with_context(|| format!("failed opening cost ledger at {}", ledger_path.display()))?;

        Ok(Self {
            config: cfg,
            storage: Arc::new(Mutex::new(store)),
            session_id: Uuid::new_v4().to_string(),
            session_costs: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// Unique identifier generated for this in-process tracker session.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub(super) fn lock_storage(&self) -> MutexGuard<'_, CostStorage> {
        self.storage.lock()
    }

    pub(super) fn lock_session_costs(&self) -> MutexGuard<'_, Vec<CostRecord>> {
        self.session_costs.lock()
    }

    /// Compute today's settled micro-USD spend attributed to `owner` under the cross-process lock.
    pub fn root_agent_spend_today(&self, owner: &RootAgent) -> Result<u128> {
        let store = self.lock_storage();
        let _guard = acquire_cost_ledger_lock(&store.path)?;
        let contents = read_state_ledger_bounded(store.workspace()?, "costs.jsonl")?.unwrap_or_default();
        let utc_today = Utc::now().date_naive();

        let mut acc_micro = 0_u128;
        for raw in contents.lines() {
            if raw.trim().is_empty() {
                continue;
            }
            let entry: CostRecord = serde_json::from_str(raw)?;
            if entry.root_agent.as_ref() == Some(owner) && entry.usage.timestamp.date_naive() == utc_today {
                let row_micro = ceil_micro_usd(entry.usage.cost_usd)?;
                acc_micro = acc_micro
                    .checked_add(row_micro)
                    .context("root agent daily spend overflows")?;
            }
        }
        Ok(acc_micro)
    }

    /// Evaluate `projected_usd` plus settled and active reserved spend against configured limits.
    pub fn check_budget(&self, projected_usd: f64) -> Result<BudgetCheck> {
        if !projected_usd.is_finite() || projected_usd < 0.0 {
            return Err(anyhow!("Estimated cost must be a finite, non-negative value"));
        }

        let cfg = self.config.clone();
        let mut store = self.lock_storage();
        let _guard = acquire_cost_ledger_lock(&store.path)?;
        store.refresh_from_disk()?;
        let (day_usd, month_usd) = store.get_aggregated_costs()?;

        let held_micro = Reservations::load(store.workspace()?)?.active_micro_usd()?;
        let day_micro = store
            .daily_micro_usd
            .checked_add(held_micro)
            .context("daily reserved cost overflows")?;
        let month_micro = store
            .monthly_micro_usd
            .checked_add(held_micro)
            .context("monthly reserved cost overflows")?;

        budget_check(&cfg, day_usd, month_usd, day_micro, month_micro, projected_usd)
    }

    /// Append a direct `TokenUsage` row to the durable ledger and update the session view.
    pub fn record_usage(&self, sample: TokenUsage) -> Result<()> {
        if !sample.cost_usd.is_finite() || sample.cost_usd < 0.0 {
            return Err(anyhow!("Token usage cost must be a finite, non-negative value"));
        }

        let row = CostRecord::new(&self.session_id, sample);
        {
            let mut store = self.lock_storage();
            let _guard = acquire_cost_ledger_lock(&store.path)?;
            store.refresh_from_disk()?;
            store.add_record(row.clone())?;
        }
        self.lock_session_costs().push(row);
        Ok(())
    }

    /// Settle a single-send terminal metered usage record idempotently.
    pub fn settle_metered(&self, record: &MeteredTokenUsageRecord) -> Result<CostSettlement> {
        self.settle_metered_sends(record, 1)
    }

    /// Settle a terminal metered usage record spanning `sends` answered provider calls.
    pub(crate) fn settle_metered_sends(&self, record: &MeteredTokenUsageRecord, sends: u64) -> Result<CostSettlement> {
        #[cfg(test)]
        {
            let ledger_path = self.lock_storage().path.clone();
            *super::settlement_call_counts().lock().entry(ledger_path).or_default() += 1;
        }
        self.settle_metered_inner(record, None, CostRecord::requests_field(sends))
    }

    /// Build a combined session + calendar-day + calendar-month cost summary.
    pub fn get_summary(&self) -> Result<CostSummary> {
        let (day_usd, month_usd) = {
            let mut store = self.lock_storage();
            let _guard = acquire_cost_ledger_lock(&store.path)?;
            store.refresh_from_disk()?;
            store.get_aggregated_costs()?
        };

        let rows = self.lock_session_costs();
        let mut sess_usd = 0.0_f64;
        let mut sess_tokens = 0_u64;
        let mut sess_requests = 0_usize;

        for item in rows.iter() {
            sess_usd += item.usage.cost_usd;
            sess_tokens = sess_tokens.saturating_add(item.usage.total_tokens);
            let reqs = usize::try_from(item.request_count()).unwrap_or(usize::MAX);
            sess_requests = sess_requests.saturating_add(reqs);
        }

        Ok(CostSummary {
            session_cost_usd: sess_usd,
            daily_cost_usd: day_usd,
            monthly_cost_usd: month_usd,
            total_tokens: sess_tokens,
            request_count: sess_requests,
            by_model: aggregate_session_models(&rows),
        })
    }

    /// Sum settled USD charges recorded on `day` (UTC).
    pub fn get_daily_cost(&self, day: NaiveDate) -> Result<f64> {
        let mut store = self.lock_storage();
        let _guard = acquire_cost_ledger_lock(&store.path)?;
        store.refresh_from_disk()?;
        store.get_cost_for_date(day)
    }

    /// Sum settled USD charges recorded during `(year, month)` (UTC).
    pub fn get_monthly_cost(&self, year: i32, month: u32) -> Result<f64> {
        let mut store = self.lock_storage();
        let _guard = acquire_cost_ledger_lock(&store.path)?;
        store.refresh_from_disk()?;
        store.get_cost_for_month(year, month)
    }
}

/// Compare projected micro-USD totals against configured ceilings and warning thresholds.
pub(super) fn budget_check(
    cfg: &CostConfig,
    day_usd: f64,
    month_usd: f64,
    day_micro: u128,
    month_micro: u128,
    add_usd: f64,
) -> Result<BudgetCheck> {
    let delta_micro = ceil_micro_usd(add_usd)?;
    let day_cap = day_limit_micro_usd(cfg)?;
    let month_cap = month_limit_micro_usd(cfg)?;

    let next_day = day_micro
        .checked_add(delta_micro)
        .context("daily projected cost overflows")?;
    let next_month = month_micro
        .checked_add(delta_micro)
        .context("monthly projected cost overflows")?;

    if let Some(cap_usd) = cfg.daily_limit_usd
        && next_day > day_cap
    {
        return Ok(BudgetCheck::Exceeded {
            current_usd: day_usd,
            limit_usd: cap_usd,
            period: UsagePeriod::Day,
        });
    }
    if let Some(cap_usd) = cfg.monthly_limit_usd
        && next_month > month_cap
    {
        return Ok(BudgetCheck::Exceeded {
            current_usd: month_usd,
            limit_usd: cap_usd,
            period: UsagePeriod::Month,
        });
    }

    let pct = u128::from(cfg.warn_at_percent.min(100));
    let warn_threshold = |cap: u128| (cap / 100) * pct + ((cap % 100) * pct).div_ceil(100);

    if let Some(cap_usd) = cfg.daily_limit_usd
        && next_day >= warn_threshold(day_cap)
    {
        return Ok(BudgetCheck::Warning {
            current_usd: day_usd,
            limit_usd: cap_usd,
            period: UsagePeriod::Day,
        });
    }
    if let Some(cap_usd) = cfg.monthly_limit_usd
        && next_month >= warn_threshold(month_cap)
    {
        return Ok(BudgetCheck::Warning {
            current_usd: month_usd,
            limit_usd: cap_usd,
            period: UsagePeriod::Month,
        });
    }

    Ok(BudgetCheck::Allowed)
}
