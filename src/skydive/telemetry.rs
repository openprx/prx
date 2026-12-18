//! `SixClocksTelemetry` JSONL logger and deterministic replay aggregator for `PRX-Skydive`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::research::joint_regression::SixClocksBreakdown;

/// One recorded Six-Clocks perception-to-feedback cycle sample persisted as JSONL.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SixClocksSample {
    pub frame_rev: u64,
    pub observation_ms: f64,
    pub transport_ms: f64,
    pub inference_ms: f64,
    pub dispatch_ms: f64,
    pub app_response_ms: f64,
    pub feedback_ms: f64,
    pub recorded_at_utc: String,
}

impl SixClocksSample {
    /// Construct a validated sample stamped with the current UTC RFC-3339 timestamp.
    pub fn from_breakdown(frame_rev: u64, breakdown: SixClocksBreakdown) -> Result<Self> {
        breakdown.validate()?;
        Ok(Self {
            frame_rev,
            observation_ms: breakdown.observation_ms,
            transport_ms: breakdown.transport_ms,
            inference_ms: breakdown.inference_ms,
            dispatch_ms: breakdown.dispatch_ms,
            app_response_ms: breakdown.app_response_ms,
            feedback_ms: breakdown.feedback_ms,
            recorded_at_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        })
    }

    /// Convert back into a [`SixClocksBreakdown`].
    #[must_use]
    pub const fn breakdown(&self) -> SixClocksBreakdown {
        SixClocksBreakdown {
            observation_ms: self.observation_ms,
            transport_ms: self.transport_ms,
            inference_ms: self.inference_ms,
            dispatch_ms: self.dispatch_ms,
            app_response_ms: self.app_response_ms,
            feedback_ms: self.feedback_ms,
        }
    }

    /// Total closed-loop latency (ms) for this sample.
    #[must_use]
    pub fn total_ms(&self) -> f64 {
        self.breakdown().total_ms()
    }
}

/// Replay aggregation summary computed over a stream of [`SixClocksSample`] records.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SixClocksTelemetrySummary {
    pub count: usize,
    pub total_p50_ms: f64,
    pub total_p95_ms: f64,
    pub total_max_ms: f64,
    pub mean_breakdown: SixClocksBreakdown,
}

fn nearest_rank_percentile(sorted: &[f64], percentile: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((percentile / 100.0) * (sorted.len() as f64)).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len().saturating_sub(1));
    sorted.get(idx).copied().unwrap_or(0.0)
}

/// Append-only JSONL telemetry writer and replay aggregator for Six-Clocks timing cycles.
#[derive(Clone, Debug)]
pub struct SixClocksTelemetryLogger {
    path: PathBuf,
}

impl SixClocksTelemetryLogger {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one validated [`SixClocksSample`] line to the JSONL log file (`0600` on Unix).
    pub fn append(&self, sample: &SixClocksSample) -> Result<()> {
        sample.breakdown().validate()?;
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed creating telemetry directory {}", parent.display()))?;
        }
        let mut line = serde_json::to_string(sample).context("failed serializing SixClocksSample")?;
        line.push('\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("failed opening telemetry JSONL {}", self.path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        file.write_all(line.as_bytes())
            .with_context(|| format!("failed writing telemetry line to {}", self.path.display()))?;
        file.flush()
            .with_context(|| format!("failed flushing telemetry JSONL {}", self.path.display()))?;
        Ok(())
    }

    /// Read and strictly validate all [`SixClocksSample`] lines from the JSONL file.
    pub fn read_all(&self) -> Result<Vec<SixClocksSample>> {
        let raw = fs::read_to_string(&self.path)
            .with_context(|| format!("failed reading telemetry JSONL {}", self.path.display()))?;
        let mut out = Vec::new();
        for (line_idx, line) in raw.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let sample: SixClocksSample = serde_json::from_str(trimmed)
                .with_context(|| format!("invalid SixClocksSample JSON at line {}", line_idx + 1))?;
            sample.breakdown().validate()?;
            out.push(sample);
        }
        Ok(out)
    }

    /// Replay the JSONL log and aggregate p50/p95/max total latency and per-clock means.
    pub fn replay_summary(&self) -> Result<SixClocksTelemetrySummary> {
        let samples = self.read_all()?;
        Self::aggregate(&samples)
    }

    /// Deterministically aggregate an in-memory slice of [`SixClocksSample`] entries.
    pub fn aggregate(samples: &[SixClocksSample]) -> Result<SixClocksTelemetrySummary> {
        if samples.is_empty() {
            bail!("cannot aggregate empty SixClocksSample set");
        }
        let mut totals = Vec::with_capacity(samples.len());
        let (mut obs, mut tr, mut inf, mut disp, mut app, mut fb) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        for s in samples {
            s.breakdown().validate()?;
            totals.push(s.total_ms());
            obs += s.observation_ms;
            tr += s.transport_ms;
            inf += s.inference_ms;
            disp += s.dispatch_ms;
            app += s.app_response_ms;
            fb += s.feedback_ms;
        }
        totals.sort_by(|a, b| a.total_cmp(b));
        let n = samples.len() as f64;
        let total_max_ms = totals.last().copied().unwrap_or(0.0);
        Ok(SixClocksTelemetrySummary {
            count: samples.len(),
            total_p50_ms: nearest_rank_percentile(&totals, 50.0),
            total_p95_ms: nearest_rank_percentile(&totals, 95.0),
            total_max_ms,
            mean_breakdown: SixClocksBreakdown {
                observation_ms: obs / n,
                transport_ms: tr / n,
                inference_ms: inf / n,
                dispatch_ms: disp / n,
                app_response_ms: app / n,
                feedback_ms: fb / n,
            },
        })
    }
}
