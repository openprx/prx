//! Cron expression normalization, timezone-aware occurrence calculation, and schedule validation.

use crate::cron::Schedule;
use anyhow::{Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use cron::Schedule as ParsedCronTable;
use std::str::FromStr;

/// Compute the next UTC firing timestamp strictly after `reference` (or the target instant for `Schedule::At`).
///
/// # Errors
///
/// Fails when a cron expression or IANA timezone is malformed, when no future
/// occurrence exists, or when an interval `every_ms` is zero or overflows `DateTime<Utc>`.
pub fn next_run_for_schedule(sched: &'_ Schedule, reference: DateTime<Utc>) -> Result<DateTime<Utc>> {
    match sched {
        Schedule::Cron {
            expr: raw_expr,
            tz: maybe_zone,
        } => {
            let canonical_expr = normalize_expression(raw_expr)?;
            let table = ParsedCronTable::from_str(&canonical_expr)
                .with_context(|| format!("Invalid cron expression: {raw_expr}"))?;

            match maybe_zone.as_deref() {
                Some(zone_label) => {
                    let iana_tz = chrono_tz::Tz::from_str(zone_label)
                        .with_context(|| format!("Invalid IANA timezone: {zone_label}"))?;
                    let local_anchor = reference.with_timezone(&iana_tz);
                    let upcoming_local = table
                        .after(&local_anchor)
                        .next()
                        .ok_or_else(|| anyhow::anyhow!("Cron expression has no upcoming timestamp: {raw_expr}"))?;
                    return Ok(upcoming_local.with_timezone(&Utc));
                }
                None => table
                    .after(&reference)
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("Cron expression has no upcoming timestamp: {raw_expr}")),
            }
        }
        Schedule::At { at: target_instant } => return Ok(*target_instant),
        Schedule::Every { every_ms: period_ms } => {
            let raw_period = *period_ms;
            anyhow::ensure!(raw_period > 0, "Invalid schedule: every_ms must be greater than zero");
            let signed_ms = i64::try_from(raw_period).context("Invalid schedule: every_ms exceeds i64 range")?;
            let step = ChronoDuration::milliseconds(signed_ms);
            reference
                .checked_add_signed(step)
                .ok_or_else(|| anyhow::anyhow!("Invalid schedule: every_ms overflowed DateTime<Utc>"))
        }
    }
}

/// Verify that `sched` is well-formed and legal relative to `current_time`.
///
/// `Schedule::At` timestamps must lie strictly after `current_time`; `Schedule::Every`
/// intervals must be strictly positive; `Schedule::Cron` expressions and timezones must parse
/// and yield at least one upcoming fire time.
pub fn validate_schedule(sched: &'_ Schedule, current_time: DateTime<Utc>) -> Result<()> {
    match sched {
        Schedule::Cron { expr: raw_expr, .. } => {
            let _canonical = normalize_expression(raw_expr)?;
            let _upcoming = next_run_for_schedule(sched, current_time)?;
        }
        Schedule::At { at: target_instant } => {
            anyhow::ensure!(
                *target_instant > current_time,
                "Invalid schedule: 'at' timestamp must lie in the future"
            );
        }
        Schedule::Every { every_ms: period_ms } => {
            anyhow::ensure!(*period_ms > 0, "Invalid schedule: every_ms must be greater than zero");
        }
    }
    Ok(())
}

/// Extract the raw cron expression string when `sched` is [`Schedule::Cron`], or `None` otherwise.
#[must_use]
pub fn schedule_cron_expression(sched: &'_ Schedule) -> Option<String> {
    if let Schedule::Cron { expr: raw_expr, .. } = sched {
        return Some(raw_expr.clone());
    }
    None
}

/// Normalize 5-field POSIX crontab expressions into the 6/7-field format (with leading seconds)
/// required by the `cron` crate.
pub fn normalize_expression(raw_expr: &'_ str) -> Result<String> {
    let stripped = raw_expr.trim();
    let tokens = stripped.split_whitespace().count();
    if tokens == 5 {
        return Ok(format!("0 {stripped}"));
    }
    if tokens == 6 || tokens == 7 {
        return Ok(String::from(stripped));
    }
    anyhow::bail!("Invalid cron expression: '{stripped}' has {tokens} fields (expected 5, 6, or 7)")
}

#[cfg(test)] // cron-schedule-tests
mod tests {
    use super::*;
    use chrono::{TimeZone, Timelike};

    fn cron_sched(pattern: &str, zone: Option<&str>) -> Schedule {
        Schedule::Cron {
            expr: String::from(pattern),
            tz: zone.map(String::from),
        }
    }

    #[core::prelude::v1::test]
    fn next_run_handles_every_at_utc_cron_and_iana_timezones() {
        let base = Utc
            .with_ymd_and_hms(2026, 2, 16, 0, 0, 0)
            .single()
            .expect("test: fixed UTC instant");

        let interval_sched = Schedule::Every { every_ms: 45_000 };
        let next_interval = next_run_for_schedule(&interval_sched, base).expect("test: valid interval");
        assert_eq!(
            (next_interval - base).num_milliseconds(),
            45_000,
            "test: Every advances by exact milliseconds"
        );

        let target_time = base + ChronoDuration::minutes(15);
        let once_sched = Schedule::At { at: target_time };
        let resolved_once = next_run_for_schedule(&once_sched, base).expect("test: At schedule");
        assert_eq!(resolved_once, target_time, "test: At returns exact timestamp");

        let utc_cron = cron_sched("30 14 * * *", None);
        let utc_fire = next_run_for_schedule(&utc_cron, base).expect("test: UTC cron");
        assert_eq!((utc_fire.hour(), utc_fire.minute()), (14, 30), "test: UTC 14:30");

        let pacific_cron = cron_sched("0 9 * * *", Some("America/Los_Angeles"));
        let pacific_fire = next_run_for_schedule(&pacific_cron, base).expect("test: LA timezone cron");
        let expected_utc = Utc
            .with_ymd_and_hms(2026, 2, 16, 17, 0, 0)
            .single()
            .expect("test: 09:00 PST in UTC");
        assert_eq!(pacific_fire, expected_utc, "test: 09:00 PST converts to 17:00 UTC");
    }

    #[core::prelude::v1::test]
    fn next_run_rejects_zero_interval_malformed_cron_and_unknown_timezone() {
        let anchor = Utc::now();
        let zero_err = next_run_for_schedule(&Schedule::Every { every_ms: 0 }, anchor).is_err();
        assert!(zero_err, "test: zero every_ms rejected");

        let bad_cron_err = next_run_for_schedule(&cron_sched("invalid-expr", None), anchor).is_err();
        assert!(bad_cron_err, "test: invalid cron syntax rejected");

        let bad_tz_err = next_run_for_schedule(&cron_sched("0 9 * * *", Some("Invalid/Zone_Name")), anchor).is_err();
        assert!(bad_tz_err, "test: unknown IANA timezone rejected");
    }

    #[core::prelude::v1::test]
    fn expression_normalizer_accepts_5_6_7_fields_and_rejects_other_arities() {
        assert_eq!(
            normalize_expression("  */5 * * * *  ").expect("test: 5-field trimmed"),
            "0 */5 * * * *",
            "test: 5-field expression gains leading zero second"
        );
        assert_eq!(
            normalize_expression("15 */5 * * * *").expect("test: 6-field"),
            "15 */5 * * * *",
            "test: 6-field expression preserved"
        );
        assert_eq!(
            normalize_expression("0 0 12 * * * 2027").expect("test: 7-field"),
            "0 0 12 * * * 2027",
            "test: 7-field expression preserved"
        );
        assert!(normalize_expression("* * *").is_err(), "test: 3-field rejected");
        assert!(
            normalize_expression("0 0 0 0 0 0 0 0").is_err(),
            "test: 8-field rejected"
        );
    }

    #[core::prelude::v1::test]
    fn schedule_validator_and_expression_extractor_enforce_contracts() {
        let reference = Utc::now();
        assert!(
            validate_schedule(&cron_sched("*/10 * * * *", None), reference).is_ok(),
            "test: valid cron passes"
        );
        assert!(
            validate_schedule(&cron_sched("broken", None), reference).is_err(),
            "test: broken cron fails"
        );

        let earlier = reference - ChronoDuration::minutes(30);
        let later = reference + ChronoDuration::minutes(30);
        assert!(
            validate_schedule(&Schedule::At { at: earlier }, reference).is_err(),
            "test: past At fails"
        );
        assert!(
            validate_schedule(&Schedule::At { at: later }, reference).is_ok(),
            "test: future At passes"
        );

        assert!(
            validate_schedule(&Schedule::Every { every_ms: 0 }, reference).is_err(),
            "test: zero Every fails"
        );
        assert!(
            validate_schedule(&Schedule::Every { every_ms: 2_500 }, reference).is_ok(),
            "test: positive Every passes"
        );

        assert_eq!(
            schedule_cron_expression(&cron_sched("0 8 * * *", None)).as_deref(),
            Some("0 8 * * *"),
            "test: extracts cron expression"
        );
        assert!(
            schedule_cron_expression(&Schedule::Every { every_ms: 1_000 }).is_none(),
            "test: Every has no cron expression"
        );
        assert!(
            schedule_cron_expression(&Schedule::At { at: later }).is_none(),
            "test: At has no cron expression"
        );
    }
}
