#[derive(Debug, thiserror::Error)]
pub(crate) enum LedgerBlocked {
    #[error("cost ledger ends with an incomplete row")]
    TornTail,
    #[error("Metered usage settlement conflicts with the cost ledger")]
    Conflict,
}

#[cfg(test)]
pub(crate) use settlement::TestCrash;

#[cfg(test)]
use super::types::{BudgetCheck, UsagePeriod};
use super::types::{CostRecord, CostSettlement, TokenUsage};
use crate::config::schema::CostConfig;
use anyhow::{Context, Result, anyhow};
#[cfg(test)]
use chrono::NaiveDate;
use chrono::{Datelike, Utc};
#[cfg(test)]
use parking_lot::Mutex;
#[cfg(test)]
use std::collections::HashMap;
#[cfg(any(test, not(unix)))]
use std::fs;
use std::fs::File;
#[cfg(any(test, not(unix)))]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::io::Read;
#[cfg(test)]
use std::io::Write;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::sync::{Arc, OnceLock};

mod ledger;
mod report;
mod settlement;
mod storage;

use ledger::budget_check;
pub use ledger::{CostTracker, WorkspaceCostLedger};
pub use report::{CostTotals, ModelCostTotals, WorkspaceCostReport, workspace_cost_report};
#[cfg(test)]
pub(crate) use settlement::{crash_after_append, crash_before_append, force_io_error, take_recovery_projection_faults};
use storage::CostStorage;
#[cfg(test)]
use storage::resolve_storage_path;

const COST_LEDGER_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const COST_LEDGER_LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(20);
const MAX_READ_ONLY_BUDGET_BYTES: u64 = 8 * 1024 * 1024;

#[cfg(test)]
fn settlement_call_counts() -> &'static Mutex<HashMap<PathBuf, usize>> {
    static COUNTS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
    COUNTS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
pub(crate) fn settle_metered_call_count(workspace: &Path) -> usize {
    settlement_call_counts()
        .lock()
        .get(&workspace.join("state/costs.jsonl"))
        .copied()
        .unwrap_or_default()
}

#[cfg(unix)]
pub(super) fn read_state_ledger_bounded(workspace: &Path, filename: &str) -> Result<Option<String>> {
    use rustix::fs::{FileType, Mode, OFlags};

    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let root = rustix::fs::open(workspace, directory_flags, Mode::empty())
        .context("cost workspace cannot be opened safely")?;
    let state = match rustix::fs::openat(&root, "state", directory_flags, Mode::empty()) {
        Ok(state) => state,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error).context("cost state directory cannot be opened safely"),
    };
    let state_stat = rustix::fs::fstat(&state).context("cost state directory cannot be inspected")?;
    super::state_dir::validate(&workspace.join("state"), &state_stat)?;
    let fd = match rustix::fs::openat(
        &state,
        filename,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error).context("cost ledger cannot be opened safely"),
    };
    let stat = rustix::fs::fstat(&fd).context("cost ledger cannot be inspected")?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 || stat.st_mode & 0o022 != 0
    {
        return Err(anyhow!("cost ledger is not a private single-link regular file"));
    }
    if stat.st_size < 0 || stat.st_size as u64 > MAX_READ_ONLY_BUDGET_BYTES {
        return Err(anyhow!("cost ledger exceeds the read-only snapshot bound"));
    }
    let mut bytes = Vec::new();
    File::from(fd)
        .take(MAX_READ_ONLY_BUDGET_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("cost ledger snapshot cannot be read")?;
    if bytes.len() as u64 > MAX_READ_ONLY_BUDGET_BYTES {
        return Err(anyhow!("cost ledger changed beyond the read-only snapshot bound"));
    }
    let ledger = String::from_utf8(bytes).context("cost ledger is not UTF-8")?;
    if !ledger.is_empty() && !ledger.ends_with('\n') {
        return Err(LedgerBlocked::TornTail.into());
    }
    Ok(Some(ledger))
}

#[cfg(not(unix))]
pub(super) fn read_state_ledger_bounded(_workspace: &Path, _filename: &str) -> Result<Option<String>> {
    Err(anyhow!("safe read-only cost snapshots require Unix file handles"))
}

#[cfg(unix)]
fn legacy_cost_ledger_present(workspace: &Path) -> Result<bool> {
    use rustix::fs::{Mode, OFlags};

    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let root = rustix::fs::open(workspace, directory_flags, Mode::empty())
        .context("cost workspace cannot be opened safely")?;
    let legacy_dir = match rustix::fs::openat(&root, ".openprx", directory_flags, Mode::empty()) {
        Ok(dir) => dir,
        Err(rustix::io::Errno::NOENT) => return Ok(false),
        Err(error) => return Err(error).context("legacy cost state cannot be opened safely"),
    };
    match rustix::fs::openat(
        &legacy_dir,
        "costs.db",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(_) => Ok(true),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(error) => Err(error).context("legacy cost ledger cannot be inspected safely"),
    }
}

#[cfg(not(unix))]
fn legacy_cost_ledger_present(_workspace: &Path) -> Result<bool> {
    Err(anyhow!("safe legacy cost inspection requires Unix file handles"))
}

/// Remaining daily/monthly spend, in micro-USD, from a bounded, read-only
/// ledger snapshot. The caller must recheck before a priced execution because
/// another process may append after this snapshot. An unsafe, malformed or
/// oversized ledger is an error, never treated as an empty one.
#[cfg(test)]
pub(crate) fn remaining_micro_usd_read_only(config: &CostConfig, workspace_dir: &Path) -> Result<u64> {
    remaining_micro_usd_read_only_inner(config, workspace_dir, None)
}

/// The same bounded ledger snapshot also applies the security policy's daily
/// ceiling to today's already charged amount. A separate read could observe
/// a different ledger version and overstate one of the remaining limits.
pub(crate) fn remaining_micro_usd_read_only_with_security_ceiling(
    config: &CostConfig,
    workspace_dir: &Path,
    max_cost_per_day_cents: u32,
) -> Result<u64> {
    let security_daily_micro = u128::from(max_cost_per_day_cents) * 10_000;
    remaining_micro_usd_read_only_inner(config, workspace_dir, Some(security_daily_micro))
}

fn remaining_micro_usd_read_only_inner(
    config: &CostConfig,
    workspace_dir: &Path,
    security_daily_micro: Option<u128>,
) -> Result<u64> {
    let spend = read_only_spend(config, workspace_dir)?;
    let remaining = spend
        .day_limit
        .saturating_sub(spend.daily)
        .min(spend.month_limit.saturating_sub(spend.monthly))
        .min(security_daily_micro.map_or(u128::MAX, |limit| limit.saturating_sub(spend.daily)));
    // Only reachable without any limit (the production caller always carries
    // the security ceiling): unlimited, not an error.
    Ok(u64::try_from(remaining).unwrap_or(u64::MAX))
}

/// A daily limit that today's charged amount has used up, in micro-USD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExhaustedDailyBudget {
    /// Today's (UTC) settled spend plus active reservations.
    pub(crate) spent_micro_usd: u128,
    /// The exhausted limit: the lower of `[cost] daily_limit_usd` and the
    /// security policy's `max_cost_per_day_cents`.
    pub(crate) limit_micro_usd: u128,
}

/// The daily limit with the lower remaining when today's spend has used it
/// up, read from the same bounded ledger snapshot as the remaining budget;
/// `None` while both daily limits have budget left.
pub(crate) fn exhausted_daily_budget_read_only(
    config: &CostConfig,
    workspace_dir: &Path,
    max_cost_per_day_cents: u32,
) -> Result<Option<ExhaustedDailyBudget>> {
    // No daily limit at all: nothing can be exhausted, so skip the ledger read.
    if config.daily_limit_usd.is_none() && max_cost_per_day_cents == u32::MAX {
        return Ok(None);
    }
    let spend = read_only_spend(config, workspace_dir)?;
    // Both limits charge the same daily figure, so the lower limit is the one
    // with the lower remaining.
    let limit = spend.day_limit.min(u128::from(max_cost_per_day_cents) * 10_000);
    Ok((spend.daily >= limit).then_some(ExhaustedDailyBudget {
        spent_micro_usd: spend.daily,
        limit_micro_usd: limit,
    }))
}

/// Charged amounts and configured limits of one read-only ledger snapshot.
struct ReadOnlySpend {
    daily: u128,
    monthly: u128,
    day_limit: u128,
    month_limit: u128,
}

fn read_only_spend(config: &CostConfig, workspace_dir: &Path) -> Result<ReadOnlySpend> {
    for limit in [config.daily_limit_usd, config.monthly_limit_usd].into_iter().flatten() {
        if !limit.is_finite() || limit < 0.0 {
            return Err(anyhow!("cost limits are not finite nonnegative amounts"));
        }
    }
    let workspace = workspace_dir
        .canonicalize()
        .with_context(|| "cost workspace cannot be resolved")?;
    let ledger = read_state_ledger_bounded(&workspace, "costs.jsonl")?;
    if ledger.is_none() && legacy_cost_ledger_present(&workspace)? {
        return Err(anyhow!(
            "legacy cost ledger needs migration before a read-only budget snapshot"
        ));
    }
    let now = Utc::now();
    let mut daily = 0_u128;
    let mut monthly = 0_u128;
    if let Some(ledger) = ledger {
        for (index, line) in ledger.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let record: CostRecord =
                serde_json::from_str(line).with_context(|| format!("cost ledger row {} is malformed", index + 1))?;
            let cost = record.usage.cost_usd;
            if !cost.is_finite() || cost < 0.0 {
                return Err(anyhow!("cost ledger contains an invalid amount"));
            }
            let micro = ceil_micro_usd(cost)?;
            let date = record.usage.timestamp.date_naive();
            if date == now.date_naive() {
                daily = daily
                    .checked_add(micro)
                    .ok_or_else(|| anyhow!("daily cost ledger aggregate overflows"))?;
            }
            if date.year() == now.year() && date.month() == now.month() {
                monthly = monthly
                    .checked_add(micro)
                    .ok_or_else(|| anyhow!("monthly cost ledger aggregate overflows"))?;
            }
        }
    }
    // Unknown sent liability remains charged against every current period,
    // including after a day/month rollover, until authoritative settlement.
    let pending = super::reservation::Reservations::load(&workspace)?.active_micro_usd()?;
    daily = daily.checked_add(pending).context("daily reserved cost overflows")?;
    monthly = monthly
        .checked_add(pending)
        .context("monthly reserved cost overflows")?;
    Ok(ReadOnlySpend {
        daily,
        monthly,
        day_limit: day_limit_micro_usd(config)?,
        month_limit: month_limit_micro_usd(config)?,
    })
}

/// The daily limit in micro-USD; `u128::MAX` when none is configured.
pub(super) fn day_limit_micro_usd(config: &CostConfig) -> Result<u128> {
    config.daily_limit_usd.map_or(Ok(u128::MAX), floor_micro_usd)
}

/// The monthly limit in micro-USD; `u128::MAX` when none is configured.
pub(super) fn month_limit_micro_usd(config: &CostConfig) -> Result<u128> {
    config.monthly_limit_usd.map_or(Ok(u128::MAX), floor_micro_usd)
}

pub(crate) fn ceil_micro_usd(usd: f64) -> Result<u128> {
    exact_micro_usd(usd, true)
}

fn floor_micro_usd(usd: f64) -> Result<u128> {
    exact_micro_usd(usd, false)
}

/// Convert the exact binary64 value, not a rounded floating-point product.
/// Charges round upward and limits downward at the micro-USD boundary.
fn exact_micro_usd(usd: f64, round_up: bool) -> Result<u128> {
    if !usd.is_finite() || usd < 0.0 {
        return Err(anyhow!("cost amount is not finite and nonnegative"));
    }
    if usd == 0.0 {
        return Ok(0);
    }
    let bits = usd.to_bits();
    let exponent_bits = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1_u64 << 52) - 1);
    let (significand, exponent) = if exponent_bits == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1_u64 << 52), exponent_bits - 1023 - 52)
    };
    let numerator = u128::from(significand) * 1_000_000;
    if exponent >= 0 {
        let multiplier = 1_u128
            .checked_shl(exponent as u32)
            .ok_or_else(|| anyhow!("cost amount is out of range"))?;
        return numerator
            .checked_mul(multiplier)
            .ok_or_else(|| anyhow!("cost amount is out of range"));
    }
    let shift = exponent.unsigned_abs();
    if shift >= 128 {
        return Ok(u128::from(round_up));
    }
    let divisor = 1_u128 << shift;
    let whole = numerator / divisor;
    Ok(whole + u128::from(round_up && numerator % divisor != 0))
}

/// Open authority-bearing files relative to the verified state directory.
/// Creation does not grant permission to follow a link or use a shared inode.
#[derive(Clone, Copy)]
pub(super) enum CostFileAccess {
    Read,
    Append,
    Migration,
    Lock,
}

#[cfg(unix)]
pub(super) fn open_cost_file(path: &Path, access: CostFileAccess) -> Result<Option<(File, Option<File>)>> {
    use rustix::fs::{FileType, Mode, OFlags};
    let parent = path.parent().context("cost storage has no directory")?;
    let workspace = parent.parent().context("cost storage has no workspace")?;
    let directory = parent.file_name().context("cost storage directory has no name")?;
    let filename = path.file_name().context("cost storage has no filename")?;
    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let root = rustix::fs::open(workspace, directory_flags, Mode::empty())?;
    let state = match rustix::fs::openat(&root, directory, directory_flags, Mode::empty()) {
        Ok(state) => state,
        Err(rustix::io::Errno::NOENT) if matches!(access, CostFileAccess::Read) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    super::state_dir::validate(parent, &rustix::fs::fstat(&state)?)?;
    let flags = match access {
        CostFileAccess::Read => OFlags::RDONLY,
        CostFileAccess::Append => OFlags::WRONLY | OFlags::APPEND,
        CostFileAccess::Migration => OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
        CostFileAccess::Lock => OFlags::RDWR | OFlags::CREATE,
    };
    let creates = matches!(access, CostFileAccess::Append | CostFileAccess::Migration);
    let creation_flags = if creates {
        OFlags::CREATE | OFlags::EXCL
    } else {
        OFlags::empty()
    };
    let secure_flags = flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let (fd, created) =
        match rustix::fs::openat(&state, filename, secure_flags | creation_flags, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => (fd, creates),
            Err(rustix::io::Errno::EXIST) if matches!(access, CostFileAccess::Append) => (
                rustix::fs::openat(&state, filename, secure_flags, Mode::RUSR | Mode::WUSR)?,
                false,
            ),
            Err(rustix::io::Errno::NOENT) if matches!(access, CostFileAccess::Read) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
    let file = File::from(fd);
    let state = File::from(state);
    let validate = || -> Result<()> {
        let stat = rustix::fs::fstat(&file)?;
        anyhow::ensure!(
            FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
                && stat.st_nlink == 1
                && stat.st_mode & 0o022 == 0,
            "cost file is not a private single-link regular file"
        );
        Ok(())
    };
    if created {
        super::creation::with_created_entry(&file, &state, filename, || {
            validate()?;
            // CostStorage may have just created state; persist that entry too.
            File::from(root).sync_all()?;
            Ok(())
        })?;
    } else {
        validate()?;
    }
    Ok(Some((file, created.then_some(state))))
}

// Keep ordinary cost recording available on non-Unix platforms. This path
// retains native file locking and does not claim Unix openat/ACL guarantees.
#[cfg(not(unix))]
pub(super) fn open_cost_file(path: &Path, access: CostFileAccess) -> Result<Option<(File, Option<File>)>> {
    let parent = path.parent().context("cost storage has no directory")?;
    let directory = match fs::symlink_metadata(parent) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && matches!(access, CostFileAccess::Read) => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        directory.is_dir() && !directory.file_type().is_symlink(),
        "unsafe cost directory"
    );
    match fs::symlink_metadata(path) {
        Ok(metadata) => anyhow::ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "unsafe cost file"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if matches!(access, CostFileAccess::Read) {
                return Ok(None);
            }
        }
        Err(error) => return Err(error.into()),
    }
    let mut options = OpenOptions::new();
    match access {
        CostFileAccess::Read => {
            options.read(true);
        }
        CostFileAccess::Append => {
            options.append(true).create(true);
        }
        CostFileAccess::Migration => {
            options.write(true).create_new(true);
        }
        CostFileAccess::Lock => {
            options.read(true).write(true).create(true).truncate(false);
        }
    }
    let file = options.open(path)?;
    anyhow::ensure!(file.metadata()?.is_file(), "cost file is not regular");
    // Portable std has no directory sync facility on Windows. Preserve its
    // prior file-sync contract rather than disabling basic usage settlement.
    Ok(Some((file, None)))
}

pub(super) struct CostLedgerLockGuard {
    _file: File,
}

pub(super) fn acquire_cost_ledger_lock(path: &Path) -> Result<CostLedgerLockGuard> {
    let lock_path = path.with_extension("jsonl.lock");
    let (file, _) = open_cost_file(&lock_path, CostFileAccess::Lock)
        .with_context(|| format!("Failed to open cost ledger lock {}", lock_path.display()))?
        .context("cost ledger lock was not created")?;
    let started = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(CostLedgerLockGuard { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                if started.elapsed() > COST_LEDGER_LOCK_TIMEOUT {
                    anyhow::bail!("Timed out waiting for cost ledger lock {}", lock_path.display());
                }
                std::thread::sleep(COST_LEDGER_LOCK_POLL);
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(error)
                    .with_context(|| format!("Failed to acquire cost ledger lock {}", lock_path.display()));
            }
        }
    }
}

/// One coherent, read-only view of existing physical owners. Missing old
/// evidence is Unknown (None), never a fresh empty tracker or a zero balance.
/// No mkdir, migration, reservation, settlement, projection refresh or write.
pub(crate) fn physical_scopes_read_only(
    workspace: &Path,
    scopes: &[String],
) -> Result<Option<std::collections::BTreeMap<String, super::reservation::ScopeUsage>>> {
    anyhow::ensure!(
        scopes.len() <= 64
            && scopes
                .iter()
                .all(|scope| scope.len() == 64 && scope.bytes().all(|byte| byte.is_ascii_hexdigit()))
            && scopes.iter().collect::<std::collections::BTreeSet<_>>().len() == scopes.len(),
        "invalid or repeated physical scope snapshot"
    );
    let path = workspace.join("state").join("costs.jsonl.lock");
    let Some((file, _)) = open_cost_file(&path, CostFileAccess::Read)? else {
        return Ok(None);
    };
    let started = std::time::Instant::now();
    loop {
        match file.try_lock_shared() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                if started.elapsed() > COST_LEDGER_LOCK_TIMEOUT {
                    return Err(anyhow!("timed out reading the existing physical ledger"));
                }
                std::thread::sleep(COST_LEDGER_LOCK_POLL);
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    let _lock = CostLedgerLockGuard { _file: file };
    // Existing bounded no-follow readers and reservation replay validate every
    // terminal cost projection while the same original writer lock is shared.
    if read_state_ledger_bounded(workspace, super::reservation::JOURNAL)?.is_none()
        || read_state_ledger_bounded(workspace, "costs.jsonl")?.is_none()
    {
        return Ok(None);
    }
    let reservations = super::reservation::Reservations::load(workspace)?;
    let mut result = std::collections::BTreeMap::new();
    for scope in scopes {
        let mut usage = reservations.scope_usage(scope)?;
        usage.models = reservations.scope_models(workspace, scope, &std::collections::BTreeSet::new())?;
        anyhow::ensure!(
            !usage.unresolved && usage.calls == usage.settled_calls,
            "physical owner still has unresolved work"
        );
        result.insert(scope.clone(), usage);
    }
    Ok(Some(result))
}

impl WorkspaceCostLedger {
    /// Reserve a previously proved transport bound. This does not establish
    /// the bound itself or authorize a provider; callers must retain admission.
    #[cfg(test)]
    pub(crate) fn reserve_attempt(
        &self,
        request: super::reservation::ReservationRequest,
    ) -> Result<super::reservation::ReservationReceipt> {
        let config = self.config.clone();
        let mut store_guard = self.lock_storage();
        let _ledger_lock = acquire_cost_ledger_lock(&store_guard.path)?;
        store_guard.refresh_from_disk()?;
        let workspace = store_guard.workspace()?;
        let mut reservations = super::reservation::Reservations::load(workspace)?;
        let active = reservations.active_micro_usd()?;
        let daily = store_guard
            .daily_micro_usd
            .checked_add(active)
            .context("daily reserved cost overflows")?;
        let monthly = store_guard
            .monthly_micro_usd
            .checked_add(active)
            .context("monthly reserved cost overflows")?;
        let remaining = day_limit_micro_usd(&config)?
            .saturating_sub(daily)
            .min(month_limit_micro_usd(&config)?.saturating_sub(monthly))
            .min(u128::from(request.security_daily_micro_usd).saturating_sub(daily));
        reservations.reserve(workspace, request, remaining)
    }

    /// Reserve the versioned local estimate under the actual ledger lock.
    #[cfg(test)]
    pub(crate) fn reserve_estimated_attempt(
        &self,
        request: super::reservation::EstimatedReservationRequest,
    ) -> Result<super::reservation::ReservationReceipt> {
        let config = self.config.clone();
        let mut store_guard = self.lock_storage();
        let _ledger_lock = acquire_cost_ledger_lock(&store_guard.path)?;
        store_guard.refresh_from_disk()?;
        let workspace = store_guard.workspace()?;
        let mut reservations = super::reservation::Reservations::load(workspace)?;
        let active = reservations.active_micro_usd()?;
        let daily = store_guard
            .daily_micro_usd
            .checked_add(active)
            .context("daily reserved cost overflows")?;
        let monthly = store_guard
            .monthly_micro_usd
            .checked_add(active)
            .context("monthly reserved cost overflows")?;
        let remaining = day_limit_micro_usd(&config)?
            .saturating_sub(daily)
            .min(month_limit_micro_usd(&config)?.saturating_sub(monthly))
            .min(u128::from(request.reservation.security_daily_micro_usd).saturating_sub(daily));
        reservations.reserve_estimated(workspace, request, remaining)
    }

    /// Append an estimated reservation and its dispatched state in one synced
    /// batch under the actual ledger lock before a latency-bounded physical send.
    #[cfg(test)]
    pub(crate) fn reserve_dispatched_estimated_attempt(
        &self,
        request: super::reservation::EstimatedReservationRequest,
        may_dispatch: impl FnOnce() -> bool,
    ) -> Result<super::reservation::ReservationReceipt> {
        self.reserve_dispatched_estimated_attempt_with_limit(request, None, may_dispatch)
    }

    pub(crate) fn reserve_dispatched_estimated_attempt_with_limit(
        &self,
        request: super::reservation::EstimatedReservationRequest,
        call_limit: Option<u64>,
        may_dispatch: impl FnOnce() -> bool,
    ) -> Result<super::reservation::ReservationReceipt> {
        let config = self.config.clone();
        let mut store_guard = self.lock_storage();
        let _ledger_lock = acquire_cost_ledger_lock(&store_guard.path)?;
        store_guard.refresh_from_disk()?;
        let workspace = store_guard.workspace()?;
        let mut reservations = super::reservation::Reservations::load(workspace)?;
        if let Some(limit) = call_limit {
            anyhow::ensure!(
                reservations.scope_usage(&request.reservation.turn_id)?.calls < limit,
                "experiment physical-call allowance exhausted"
            );
        }
        let active = reservations.active_micro_usd()?;
        let daily = store_guard
            .daily_micro_usd
            .checked_add(active)
            .context("daily reserved cost overflows")?;
        let monthly = store_guard
            .monthly_micro_usd
            .checked_add(active)
            .context("monthly reserved cost overflows")?;
        let remaining = day_limit_micro_usd(&config)?
            .saturating_sub(daily)
            .min(month_limit_micro_usd(&config)?.saturating_sub(monthly))
            .min(u128::from(request.reservation.security_daily_micro_usd).saturating_sub(daily));
        anyhow::ensure!(may_dispatch(), "attempt deadline elapsed before durable dispatch");
        reservations.reserve_dispatched_estimated(workspace, request, remaining)
    }

    /// Bounded by the existing ledger loader; no accounting mutations.
    pub(crate) fn physical_scope_usage(&self, scope: &str) -> Result<super::reservation::ScopeUsage> {
        self.physical_scope_usage_since(scope, &std::collections::BTreeSet::new())
    }
    /// A case observes only attempts created after its owned snapshot. Parent
    /// admission always reads the complete ledger and cannot use this filter.
    pub(crate) fn physical_scope_usage_since(
        &self,
        scope: &str,
        previous: &std::collections::BTreeSet<String>,
    ) -> Result<super::reservation::ScopeUsage> {
        let mut store_guard = self.lock_storage();
        let _ledger_lock = acquire_cost_ledger_lock(&store_guard.path)?;
        store_guard.refresh_from_disk()?;
        let workspace = store_guard.workspace()?;
        let reservations = super::reservation::Reservations::load(workspace)?;
        let mut usage = reservations.scope_usage_since(scope, previous)?;
        usage.models = reservations.scope_models(workspace, scope, previous)?;
        Ok(usage)
    }

    /// Release a completed dispatch batch whose unique receipt has never been
    /// handed to a transport. Dispatched/unknown transport receipts cannot use
    /// this path; the runtime keeps them outside its unclaimed wrapper.
    pub(crate) fn release_unclaimed_estimated_attempt(
        &self,
        receipt: &super::reservation::ReservationReceipt,
    ) -> Result<()> {
        let mut store_guard = self.lock_storage();
        let _ledger_lock = acquire_cost_ledger_lock(&store_guard.path)?;
        store_guard.refresh_from_disk()?;
        let workspace = store_guard.workspace()?;
        super::reservation::Reservations::load(workspace)?.release_unclaimed_estimated(workspace, receipt)
    }

    /// Persist before initiating a physical send. This transition is one-use;
    /// a repeated call cannot authorize another physical attempt.
    #[cfg(test)]
    pub(crate) fn mark_attempt_dispatched(&self, receipt: &super::reservation::ReservationReceipt) -> Result<()> {
        self.transition_reservation(receipt, true)
    }

    /// Explicitly release only a reservation that has never been dispatched.
    /// Dropping a receipt never releases potentially chargeable liability.
    #[cfg(test)]
    pub(crate) fn release_unsent_attempt(&self, receipt: &super::reservation::ReservationReceipt) -> Result<()> {
        self.transition_reservation(receipt, false)
    }

    #[cfg(test)]
    fn transition_reservation(&self, receipt: &super::reservation::ReservationReceipt, dispatch: bool) -> Result<()> {
        let config = self.config.clone();
        let mut store_guard = self.lock_storage();
        let _ledger_lock = acquire_cost_ledger_lock(&store_guard.path)?;
        store_guard.refresh_from_disk()?;
        let workspace = store_guard.workspace()?;
        let mut reservations = super::reservation::Reservations::load(workspace)?;
        if dispatch {
            let pending = reservations.active_micro_usd()?;
            let daily = store_guard
                .daily_micro_usd
                .checked_add(pending)
                .context("daily reserved cost overflows")?;
            let monthly = store_guard
                .monthly_micro_usd
                .checked_add(pending)
                .context("monthly reserved cost overflows")?;
            anyhow::ensure!(
                daily <= u128::from(receipt.security_daily_micro_usd()),
                "reserved dispatch exceeds security ceiling"
            );
            let budget = budget_check(
                &config,
                store_guard.daily_cost_usd,
                store_guard.monthly_cost_usd,
                daily,
                monthly,
                0.0,
            )?;
            anyhow::ensure!(
                !matches!(budget, BudgetCheck::Exceeded { .. }),
                "reserved dispatch exceeds current budget"
            );
        }
        reservations.transition(workspace, receipt, dispatch)
    }

    /// Restore accounting ownership for reconciliation, never permission to
    /// resend. The recovered receipt still fails the one-use dispatch check.
    #[cfg(test)]
    pub(crate) fn recover_dispatched_attempt(
        &self,
        request: super::reservation::ReservationRequest,
    ) -> Result<super::reservation::ReservationReceipt> {
        let store_guard = self.lock_storage();
        let _ledger_lock = acquire_cost_ledger_lock(&store_guard.path)?;
        let workspace = store_guard.workspace()?;
        super::reservation::Reservations::load(workspace)?.recover(workspace, request)
    }

    /// Reconcile only an already persisted canonical attempt settlement. The
    /// cost write precedes this transition, so interruption retains both the
    /// charge and conservative hold rather than releasing unpaid liability.
    #[cfg(test)]
    pub(crate) fn reconcile_reserved_attempt(
        &self,
        receipt: &super::reservation::ReservationReceipt,
        record: &crate::llm::route_decision::MeteredTokenUsageRecord,
    ) -> Result<()> {
        anyhow::ensure!(
            record.settlement_id.as_deref() == Some(receipt.attempt_id()),
            "reserved settlement does not identify this physical attempt"
        );
        let cost = record.cost_usd.context("reserved settlement price is unknown")?;
        let actual = ceil_micro_usd(cost)?;
        let mut store_guard = self.lock_storage();
        let _ledger_lock = acquire_cost_ledger_lock(&store_guard.path)?;
        store_guard.refresh_from_disk()?;
        store_guard.verify_replayed_settlement(record, cost)?;
        let digest = settlement_fingerprint(record, cost)?;
        let mut projection = None;
        store_guard.for_each_record(|stored| {
            if stored.settlement_id == record.settlement_id {
                projection = Some(stored);
            }
        })?;
        let projection = projection.context("reservation settlement cost projection is missing")?;
        anyhow::ensure!(
            projection.settlement_sha256.as_deref() == Some(digest.as_str()),
            "reservation settlement requires a canonical cost projection"
        );
        let row_digest = super::reservation::cost_row_sha256(&projection)?;
        let workspace = store_guard.workspace()?;
        let mut reservations = super::reservation::Reservations::load(workspace)?;
        reservations.settle(workspace, receipt, actual, digest, row_digest)
    }

    /// Reconcile only a known, already durably metered estimated attempt.
    /// Partial/missing usage must retain the dispatched reservation instead.
    #[cfg(test)]
    pub(crate) fn reconcile_estimated_attempt(
        &self,
        receipt: &super::reservation::ReservationReceipt,
        record: &crate::llm::route_decision::MeteredTokenUsageRecord,
    ) -> Result<()> {
        anyhow::ensure!(
            record.settlement_id.as_deref() == Some(receipt.attempt_id()),
            "reserved settlement does not identify this physical attempt"
        );
        let cost = record.cost_usd.context("reserved settlement price is unknown")?;
        let actual = ceil_micro_usd(cost)?;
        let mut store_guard = self.lock_storage();
        let _ledger_lock = acquire_cost_ledger_lock(&store_guard.path)?;
        store_guard.refresh_from_disk()?;
        store_guard.verify_replayed_settlement(record, cost)?;
        settlement::reconcile_durable_projection(&store_guard, receipt, record, actual, None)
    }
}

/// Versioned settlement identity excludes wall time and tracker session. The
/// explicit tuple stays stable if the metered record gains unrelated fields.
pub(super) fn settlement_fingerprint(
    record: &crate::llm::route_decision::MeteredTokenUsageRecord,
    cost_usd: f64,
) -> Result<String> {
    let mut bytes = serde_json::to_vec(&(
        "prx-cost-settlement-v1",
        &record.provider,
        &record.model,
        record.prompt_tokens,
        record.completion_tokens,
        record.total_tokens,
        record.cache_creation_input_tokens,
        record.cache_read_input_tokens,
        &record.source,
        cost_usd.to_bits(),
    ))?;
    if let Some(root) = &record.root_agent {
        bytes.extend(serde_json::to_vec(root)?);
    }
    Ok(hex::encode(<sha2::Sha256 as sha2::Digest>::digest(bytes)))
}

/// Whether a stored settlement row carries the fingerprint the ledger derives
/// for it. A row written with its settlement inputs (provider, source and cache
/// counts) is checked exactly. An older row lacks them, so every split of the
/// model string and both sources are tried with no cache tokens; a legacy row
/// that settled cache usage does not verify (fail closed).
pub(crate) fn settlement_row_is_authentic(row: &CostRecord) -> bool {
    use crate::llm::route_decision::{MeteredTokenUsageRecord, TokenUsageSource};
    let (Some(settlement_id), Some(digest)) = (row.settlement_id.as_deref(), row.settlement_sha256.as_deref()) else {
        return false;
    };
    if settlement_id.trim().is_empty() {
        return false;
    }
    let usage = &row.usage;
    let matches = |provider: &str, model: &str, source: TokenUsageSource| {
        let record = MeteredTokenUsageRecord {
            root_agent: row.root_agent.clone(),
            settlement_id: Some(settlement_id.to_string()),
            provider: provider.to_string(),
            model: model.to_string(),
            prompt_tokens: usage.input_tokens,
            completion_tokens: usage.output_tokens,
            total_tokens: usage.total_tokens,
            cache_creation_input_tokens: row.cache_creation_input_tokens.unwrap_or(0),
            cache_read_input_tokens: row.cache_read_input_tokens.unwrap_or(0),
            source,
            cost_usd: Some(usage.cost_usd),
            settlement_class: None,
        };
        settlement_fingerprint(&record, usage.cost_usd).is_ok_and(|expected| expected == digest)
    };
    if let (Some(provider), Some(source)) = (row.settlement_provider.as_deref(), row.settlement_source) {
        return usage
            .model
            .strip_prefix(provider)
            .and_then(|rest| rest.strip_prefix('/'))
            .is_some_and(|model| matches(provider, model, source));
    }
    usage.model.match_indices('/').any(|(at, _)| {
        let (provider, model) = usage.model.split_at(at);
        [TokenUsageSource::Reported, TokenUsageSource::Estimated]
            .into_iter()
            .any(|source| matches(provider, model.trim_start_matches('/'), source))
    })
}

#[cfg(all(test, not(doctest)))]
mod tests;

#[cfg(test)]
pub(crate) fn probe_ledger_lock_contention() -> Result<String> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("costs.jsonl");
    let _held = acquire_cost_ledger_lock(&path)?;
    let error = match acquire_cost_ledger_lock(&path) {
        Ok(_) => anyhow::bail!("test: second ledger owner unexpectedly acquired held lock"),
        Err(error) => error,
    };
    Ok(format!("{error:#}"))
}
