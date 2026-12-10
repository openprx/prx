//! Durable JSONL ledger backing store, atomic legacy migration, and per-period rollups.

use super::{
    CostFileAccess, LedgerBlocked, acquire_cost_ledger_lock, ceil_micro_usd, open_cost_file, settlement_fingerprint,
};
use crate::cost::types::{CostRecord, ModelStats};
use crate::llm::route_decision::MeteredTokenUsageRecord;
use anyhow::{Context, Result, ensure};
use chrono::{Datelike, NaiveDate, Utc};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Resolve `state/costs.jsonl` inside `workspace_root`, migrating `.openprx/costs.db` atomically if needed.
pub(super) fn resolve_storage_path(workspace_root: &Path) -> Result<PathBuf> {
    let state_dir = workspace_root.join("state");
    let target_jsonl = state_dir.join("costs.jsonl");
    let legacy_db = workspace_root.join(".openprx").join("costs.db");

    crate::util::create_private_dir_all(&state_dir).context("failed to initialize private cost state directory")?;

    let _guard = acquire_cost_ledger_lock(&target_jsonl)?;
    if open_cost_file(&target_jsonl, CostFileAccess::Read)?.is_none()
        && let Some((legacy_handle, _)) = open_cost_file(&legacy_db, CostFileAccess::Read)?
    {
        publish_migrated_ledger(legacy_handle, &target_jsonl)?;
    }
    Ok(target_jsonl)
}

#[cfg(unix)]
fn publish_migrated_ledger(mut source_file: File, target_jsonl: &Path) -> Result<()> {
    let staging_filename = format!("costs.migration.{}.jsonl", Uuid::new_v4());
    let staging_path = target_jsonl.with_file_name(&staging_filename);
    let (mut staging_out, parent_handle) = open_cost_file(&staging_path, CostFileAccess::Migration)?
        .context("failed to allocate staging file for cost migration")?;

    std::io::copy(&mut source_file, &mut staging_out).context("failed copying legacy cost rows")?;
    staging_out
        .sync_all()
        .context("failed syncing staged cost migration file")?;

    let dir_fd = parent_handle.context("missing state directory descriptor during migration")?;
    rustix::fs::renameat(&dir_fd, staging_filename.as_str(), &dir_fd, "costs.jsonl")
        .context("failed atomically publishing migrated cost ledger")?;
    crate::cost::creation::sync_created_entry(&staging_out, &dir_fd, std::ffi::OsStr::new("costs.jsonl"), &dir_fd)?;
    Ok(())
}

#[cfg(not(unix))]
fn publish_migrated_ledger(mut source_file: File, target_jsonl: &Path) -> Result<()> {
    let staging_path = target_jsonl.with_file_name(format!("costs.migration.{}.jsonl", Uuid::new_v4()));
    let (mut staging_out, _) = open_cost_file(&staging_path, CostFileAccess::Migration)?
        .context("failed to allocate staging file for cost migration")?;
    std::io::copy(&mut source_file, &mut staging_out).context("failed copying legacy cost rows")?;
    staging_out
        .sync_all()
        .context("failed syncing staged cost migration file")?;
    drop(staging_out);
    std::fs::rename(&staging_path, target_jsonl).context("failed atomically publishing migrated cost ledger")?;
    Ok(())
}

/// Group in-memory session rows into per-model token, request, and USD totals.
#[must_use]
pub(super) fn aggregate_session_models(rows: &[CostRecord]) -> HashMap<String, ModelStats> {
    let mut rollup: HashMap<String, ModelStats> = HashMap::new();
    for item in rows {
        let bucket = rollup.entry(item.usage.model.clone()).or_insert_with(|| ModelStats {
            model: item.usage.model.clone(),
            cost_usd: 0.0,
            total_tokens: 0,
            request_count: 0,
        });
        bucket.cost_usd += item.usage.cost_usd;
        bucket.total_tokens = bucket.total_tokens.saturating_add(item.usage.total_tokens);
        let row_reqs = usize::try_from(item.request_count()).unwrap_or(usize::MAX);
        bucket.request_count = bucket.request_count.saturating_add(row_reqs);
    }
    rollup
}

/// File-backed JSONL cost ledger maintaining cached daily and monthly aggregates.
pub(super) struct CostStorage {
    pub(super) path: PathBuf,
    pub(super) daily_cost_usd: f64,
    pub(super) monthly_cost_usd: f64,
    pub(super) daily_micro_usd: u128,
    pub(super) monthly_micro_usd: u128,
    pub(super) cached_day: NaiveDate,
    pub(super) cached_year: i32,
    pub(super) cached_month: u32,
    seen_settlements: HashSet<String>,
}

impl CostStorage {
    pub(super) fn workspace(&self) -> Result<&Path> {
        self.path
            .parent()
            .and_then(Path::parent)
            .context("cost ledger path lacks workspace ancestor")
    }

    pub(super) fn new(ledger_file: &Path) -> Result<Self> {
        if let Some(dir) = ledger_file.parent() {
            crate::util::create_private_dir_all(dir)
                .with_context(|| format!("failed creating cost ledger directory {}", dir.display()))?;
        }

        let clock = Utc::now();
        let today = clock.date_naive();
        let mut store = Self {
            path: ledger_file.to_path_buf(),
            daily_cost_usd: 0.0,
            monthly_cost_usd: 0.0,
            daily_micro_usd: 0,
            monthly_micro_usd: 0,
            cached_day: today,
            cached_year: clock.year(),
            cached_month: clock.month(),
            seen_settlements: HashSet::new(),
        };
        store.rebuild_aggregates(store.cached_day, store.cached_year, store.cached_month)?;
        store.index_settlement_keys()?;
        Ok(store)
    }

    pub(super) fn refresh_from_disk(&mut self) -> Result<()> {
        let clock = Utc::now();
        let today = clock.date_naive();
        let yr = clock.year();
        let mo = clock.month();
        self.rebuild_aggregates(today, yr, mo)?;
        self.index_settlement_keys()
    }

    fn index_settlement_keys(&mut self) -> Result<()> {
        let mut keys = HashSet::new();
        self.for_each_record(|row| {
            if let Some(key) = row.settlement_id {
                keys.insert(key);
            }
        })?;
        self.seen_settlements = keys;
        Ok(())
    }

    pub(super) fn has_settlement(&self, key: &str) -> bool {
        self.seen_settlements.contains(key)
    }

    pub(super) fn settlement_billing(&self, key: &str) -> Result<Option<String>> {
        let mut matched_class = None;
        self.for_each_record(|row| {
            if row.settlement_id.as_deref() == Some(key) {
                matched_class = row.billing;
            }
        })?;
        Ok(matched_class)
    }

    pub(super) fn verify_replayed_settlement(
        &self,
        candidate: &MeteredTokenUsageRecord,
        expected_usd: f64,
    ) -> Result<()> {
        let expected_sha = settlement_fingerprint(candidate, expected_usd)?;
        let qualified_model = format!("{}/{}", candidate.provider, candidate.model);
        let mut hit_count = 0_usize;
        let mut mismatch = false;

        self.for_each_record(|row| {
            if row.settlement_id != candidate.settlement_id {
                return;
            }
            hit_count += 1;
            let same_usage = row.usage.model == qualified_model
                && row.usage.input_tokens == candidate.prompt_tokens
                && row.usage.output_tokens == candidate.completion_tokens
                && row.usage.total_tokens == candidate.total_tokens
                && row.usage.cost_usd.to_bits() == expected_usd.to_bits();
            let sha_diverged = row
                .settlement_sha256
                .as_deref()
                .is_some_and(|recorded| recorded != expected_sha);
            mismatch |= !same_usage || sha_diverged;
        })?;

        ensure!(hit_count == 1 && !mismatch, LedgerBlocked::Conflict);
        Ok(())
    }

    pub(super) fn for_each_record<F>(&self, mut visitor: F) -> Result<()>
    where
        F: FnMut(CostRecord),
    {
        let Some((handle, _)) = open_cost_file(&self.path, CostFileAccess::Read)
            .with_context(|| format!("failed opening cost ledger {}", self.path.display()))?
        else {
            return Ok(());
        };

        let mut buffered = BufReader::new(handle);
        let mut line_buf = String::new();
        let mut row_idx = 0_usize;

        loop {
            line_buf.clear();
            let read_len = buffered.read_line(&mut line_buf).with_context(|| {
                format!(
                    "failed reading row {} from cost ledger {}",
                    row_idx + 1,
                    self.path.display()
                )
            })?;
            if read_len == 0 {
                break;
            }
            row_idx += 1;
            ensure!(line_buf.ends_with('\n'), LedgerBlocked::TornTail);

            let body = line_buf.trim();
            if body.is_empty() {
                continue;
            }

            let parsed: CostRecord =
                serde_json::from_str(body).with_context(|| format!("cost ledger row {row_idx} is malformed"))?;
            ensure!(
                parsed.usage.cost_usd.is_finite() && parsed.usage.cost_usd >= 0.0,
                "cost ledger contains an invalid amount"
            );
            visitor(parsed);
        }
        Ok(())
    }

    pub(super) fn rebuild_aggregates(
        &mut self,
        target_day: NaiveDate,
        target_year: i32,
        target_month: u32,
    ) -> Result<()> {
        let mut sum_day_usd = 0.0_f64;
        let mut sum_month_usd = 0.0_f64;
        let mut sum_day_micro = Some(0_u128);
        let mut sum_month_micro = Some(0_u128);

        self.for_each_record(|row| {
            let utc_stamp = row.usage.timestamp.naive_utc();
            let row_micro = ceil_micro_usd(row.usage.cost_usd).ok();

            if utc_stamp.date() == target_day {
                sum_day_usd += row.usage.cost_usd;
                sum_day_micro = sum_day_micro.zip(row_micro).and_then(|(acc, add)| acc.checked_add(add));
            }
            if utc_stamp.year() == target_year && utc_stamp.month() == target_month {
                sum_month_usd += row.usage.cost_usd;
                sum_month_micro = sum_month_micro
                    .zip(row_micro)
                    .and_then(|(acc, add)| acc.checked_add(add));
            }
        })?;

        ensure!(
            sum_day_usd.is_finite() && sum_month_usd.is_finite(),
            "cost ledger aggregate overflows"
        );
        self.daily_micro_usd = sum_day_micro.context("daily cost ledger micro-USD aggregate overflows")?;
        self.monthly_micro_usd = sum_month_micro.context("monthly cost ledger micro-USD aggregate overflows")?;
        self.daily_cost_usd = sum_day_usd;
        self.monthly_cost_usd = sum_month_usd;
        self.cached_day = target_day;
        self.cached_year = target_year;
        self.cached_month = target_month;
        Ok(())
    }

    fn sync_calendar_window(&mut self) -> Result<()> {
        let clock = Utc::now();
        let today = clock.date_naive();
        let yr = clock.year();
        let mo = clock.month();
        if today != self.cached_day || yr != self.cached_year || mo != self.cached_month {
            self.rebuild_aggregates(today, yr, mo)?;
        }
        Ok(())
    }

    pub(super) fn add_record(&mut self, row: CostRecord) -> Result<()> {
        self.sync_calendar_window()?;

        let row_micro = ceil_micro_usd(row.usage.cost_usd)?;
        let row_time = row.usage.timestamp.naive_utc();
        let in_current_day = row_time.date() == self.cached_day;
        let in_current_month = row_time.year() == self.cached_year && row_time.month() == self.cached_month;

        let next_day_micro = self
            .daily_micro_usd
            .checked_add(if in_current_day { row_micro } else { 0 })
            .context("daily cost ledger micro-USD aggregate overflows")?;
        let next_month_micro = self
            .monthly_micro_usd
            .checked_add(if in_current_month { row_micro } else { 0 })
            .context("monthly cost ledger micro-USD aggregate overflows")?;

        let mut payload = serde_json::to_vec(&row)?;
        payload.push(b'\n');

        let (mut handle, created_dir) = open_cost_file(&self.path, CostFileAccess::Append)
            .with_context(|| format!("failed opening cost ledger {} for append", self.path.display()))?
            .context("cost ledger handle was not created")?;

        let flush_outcome = (|| -> Result<()> {
            handle
                .write_all(&payload)
                .with_context(|| format!("failed appending row to {}", self.path.display()))?;
            handle
                .sync_all()
                .with_context(|| format!("failed syncing {}", self.path.display()))?;
            Ok(())
        })();

        #[cfg(unix)]
        if let Some(dir_fd) = created_dir.as_ref() {
            let leaf = self.path.file_name().context("cost ledger lacks file name")?;
            crate::cost::creation::with_created_entry(&handle, dir_fd, leaf, || {
                flush_outcome?;
                dir_fd.sync_all()?;
                Ok(())
            })?;
        } else {
            flush_outcome?;
        }

        #[cfg(not(unix))]
        {
            let _ = created_dir;
            flush_outcome?;
        }

        self.daily_micro_usd = next_day_micro;
        self.monthly_micro_usd = next_month_micro;
        if let Some(settle_key) = row.settlement_id.as_ref() {
            self.seen_settlements.insert(settle_key.clone());
        }
        if in_current_day {
            self.daily_cost_usd += row.usage.cost_usd;
        }
        if in_current_month {
            self.monthly_cost_usd += row.usage.cost_usd;
        }
        Ok(())
    }

    pub(super) fn get_aggregated_costs(&mut self) -> Result<(f64, f64)> {
        self.sync_calendar_window()?;
        Ok((self.daily_cost_usd, self.monthly_cost_usd))
    }

    pub(super) fn get_cost_for_date(&self, target_day: NaiveDate) -> Result<f64> {
        let mut acc = 0.0_f64;
        self.for_each_record(|row| {
            if row.usage.timestamp.naive_utc().date() == target_day {
                acc += row.usage.cost_usd;
            }
        })?;
        Ok(acc)
    }

    pub(super) fn get_cost_for_month(&self, target_year: i32, target_month: u32) -> Result<f64> {
        let mut acc = 0.0_f64;
        self.for_each_record(|row| {
            let stamp = row.usage.timestamp.naive_utc();
            if stamp.year() == target_year && stamp.month() == target_month {
                acc += row.usage.cost_usd;
            }
        })?;
        Ok(acc)
    }
}
