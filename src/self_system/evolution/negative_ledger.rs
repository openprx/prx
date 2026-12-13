//! Negative-Result Ledger (`<workspace>/self/evolve/negative_results.jsonl`).
//!
//! Records rejected, rolled-back, QA-failed, dry-run-failed, and replay-diverged
//! evolution hypotheses so L2, L3, and S8 proposers are explicitly informed of
//! previously failed approaches and do not repeat dead-end iterations.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_NEGATIVE_ENTRIES: usize = 500;
const MAX_FIELD_CHARS: usize = 512;

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Evolution subsystem domain where the failed attempt occurred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NegativeDomain {
    L1Calibration,
    L2Skill,
    L3Executable,
    S8CodeProposal,
    Replay,
}

impl NegativeDomain {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::L1Calibration => "l1_calibration",
            Self::L2Skill => "l2_skill",
            Self::L3Executable => "l3_executable",
            Self::S8CodeProposal => "s8_code_proposal",
            Self::Replay => "replay",
        }
    }
}

/// Classification of why an evolution hypothesis was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NegativeOutcomeKind {
    Rejected,
    RolledBack,
    QaFailed,
    DryRunFailed,
    Diverged,
}

impl NegativeOutcomeKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rejected => "rejected",
            Self::RolledBack => "rolled_back",
            Self::QaFailed => "qa_failed",
            Self::DryRunFailed => "dry_run_failed",
            Self::Diverged => "diverged",
        }
    }
}

/// Input payload for recording a failed/rejected evolution attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordNegativeResultInput {
    pub domain: NegativeDomain,
    pub subject: String,
    pub hypothesis: String,
    pub outcome_kind: NegativeOutcomeKind,
    pub reason: String,
}

/// Persistent negative-result entry stored as one JSON line in `negative_results.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegativeResultEntry {
    pub entry_id: String,
    pub recorded_at: DateTime<Utc>,
    pub domain: NegativeDomain,
    pub subject: String,
    pub hypothesis: String,
    pub outcome_kind: NegativeOutcomeKind,
    pub reason: String,
    pub attempts_count: u64,
}

/// Path to the workspace negative-result ledger.
#[must_use]
pub fn negative_ledger_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("evolve").join("negative_results.jsonl")
}

/// Record a failed evolution hypothesis, incrementing `attempts_count` when the exact
/// `(domain, subject, hypothesis)` fingerprint has failed before.
pub fn record_negative_result(workspace_dir: &Path, input: &RecordNegativeResultInput) -> Result<NegativeResultEntry> {
    record_negative_result_with_count(workspace_dir, input, 1)
}

/// Record a failed evolution hypothesis with an explicit occurrence count (`>= 1`).
pub fn record_negative_result_with_count(
    workspace_dir: &Path,
    input: &RecordNegativeResultInput,
    occurrences: u64,
) -> Result<NegativeResultEntry> {
    let increment = occurrences.max(1);
    let subject = sanitize_field(&input.subject, 200);
    let hypothesis = sanitize_field(&input.hypothesis, MAX_FIELD_CHARS);
    let reason = sanitize_field(&input.reason, MAX_FIELD_CHARS);
    if subject.is_empty() {
        bail!("negative-result subject cannot be empty");
    }
    if hypothesis.is_empty() {
        bail!("negative-result hypothesis cannot be empty");
    }
    if reason.is_empty() {
        bail!("negative-result reason cannot be empty");
    }

    let now = Utc::now();
    let entry_id = compute_entry_id(input.domain, &subject, &hypothesis);
    let mut entries = load_entries(workspace_dir)?;

    let recorded = if let Some(existing) = entries.iter_mut().find(|item| item.entry_id == entry_id) {
        existing.recorded_at = now;
        existing.outcome_kind = input.outcome_kind;
        existing.reason = reason;
        existing.attempts_count = existing.attempts_count.saturating_add(increment);
        existing.clone()
    } else {
        let created = NegativeResultEntry {
            entry_id,
            recorded_at: now,
            domain: input.domain,
            subject,
            hypothesis,
            outcome_kind: input.outcome_kind,
            reason,
            attempts_count: increment,
        };
        entries.push(created.clone());
        created
    };

    if entries.len() > MAX_NEGATIVE_ENTRIES {
        entries.sort_by_key(|item| std::cmp::Reverse(item.recorded_at));
        entries.truncate(MAX_NEGATIVE_ENTRIES);
    }
    save_entries(workspace_dir, &entries)?;
    Ok(recorded)
}

/// List recorded negative results, optionally filtered by domain and subject substring.
pub fn list_negative_results(
    workspace_dir: &Path,
    domain: Option<NegativeDomain>,
    subject_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<NegativeResultEntry>> {
    let needle = subject_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let mut entries: Vec<NegativeResultEntry> = load_entries(workspace_dir)?
        .into_iter()
        .filter(|entry| domain.is_none_or(|d| entry.domain == d))
        .filter(|entry| {
            needle.as_deref().is_none_or(|q| {
                entry.subject.to_ascii_lowercase().contains(q)
                    || entry.hypothesis.to_ascii_lowercase().contains(q)
                    || entry.reason.to_ascii_lowercase().contains(q)
            })
        })
        .collect();

    entries.sort_by(|a, b| {
        b.recorded_at
            .cmp(&a.recorded_at)
            .then_with(|| b.attempts_count.cmp(&a.attempts_count))
    });
    entries.truncate(limit.max(1));
    Ok(entries)
}

/// Render relevant negative-result entries as a bounded constraint block for evolution proposers.
pub fn render_negative_constraints(
    workspace_dir: &Path,
    domain: NegativeDomain,
    subject_hints: &[&str],
    max_entries: usize,
) -> Result<Option<String>> {
    if !negative_ledger_path(workspace_dir).is_file() {
        return Ok(None);
    }
    let lowered_hints: Vec<String> = subject_hints
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect();

    let mut matched: Vec<NegativeResultEntry> = load_entries(workspace_dir)?
        .into_iter()
        .filter(|entry| entry.domain == domain)
        .filter(|entry| {
            if lowered_hints.is_empty() {
                true
            } else {
                let subj = entry.subject.to_ascii_lowercase();
                lowered_hints
                    .iter()
                    .any(|hint| subj.contains(hint.as_str()) || hint.contains(subj.as_str()))
            }
        })
        .collect();

    if matched.is_empty() {
        return Ok(None);
    }

    matched.sort_by(|a, b| {
        b.recorded_at
            .cmp(&a.recorded_at)
            .then_with(|| b.attempts_count.cmp(&a.attempts_count))
    });

    let mut out = String::from("Previously failed or rejected approaches (DO NOT repeat these exact failures):\n");
    for entry in matched.into_iter().take(max_entries.max(1)) {
        out.push_str(&format!(
            "- [{} | {} x{}] subject=`{}` | hypothesis: {} | failure: {}\n",
            entry.entry_id,
            entry.outcome_kind.as_str(),
            entry.attempts_count,
            entry.subject,
            entry.hypothesis,
            entry.reason
        ));
    }
    Ok(Some(out))
}

fn compute_entry_id(domain: NegativeDomain, subject: &str, hypothesis: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"prx-negative-result-v1\0");
    hasher.update(domain.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(subject.to_ascii_lowercase().as_bytes());
    hasher.update(b"\0");
    hasher.update(hypothesis.to_ascii_lowercase().as_bytes());
    let digest = hex::encode(hasher.finalize());
    let prefix: String = digest.chars().take(16).collect();
    format!("neg-{prefix}")
}

fn sanitize_field(raw: &str, max_chars: usize) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

fn load_entries(workspace_dir: &Path) -> Result<Vec<NegativeResultEntry>> {
    let path = negative_ledger_path(workspace_dir);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("failed reading negative-result ledger {}", path.display()))?;
    let mut items = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<NegativeResultEntry>(trimmed) {
            items.push(entry);
        }
    }
    Ok(items)
}

fn save_entries(workspace_dir: &Path, entries: &[NegativeResultEntry]) -> Result<()> {
    let path = negative_ledger_path(workspace_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("failed creating {}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
                .with_context(|| format!("failed setting 0700 on {}", parent.display()))?;
        }
    }
    let tmp_path = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut file = fs::File::create(&tmp_path)
        .with_context(|| format!("failed creating temp negative ledger {}", tmp_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", tmp_path.display()))?;
    }
    for entry in entries {
        let line = serde_json::to_string(entry).context("failed serializing negative-result entry")?;
        writeln!(file, "{line}")
            .with_context(|| format!("failed writing temp negative ledger {}", tmp_path.display()))?;
    }
    file.sync_all()
        .with_context(|| format!("failed syncing temp negative ledger {}", tmp_path.display()))?;
    fs::rename(&tmp_path, &path).with_context(|| {
        format!(
            "failed atomically replacing {} with {}",
            path.display(),
            tmp_path.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_ledger_deduplicates_attempts_and_renders_proposer_constraints() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(
            render_negative_constraints(dir.path(), NegativeDomain::S8CodeProposal, &["src/greeting.rs"], 5)
                .expect("empty")
                .is_none()
        );

        let first = record_negative_result(
            dir.path(),
            &RecordNegativeResultInput {
                domain: NegativeDomain::S8CodeProposal,
                subject: "src/greeting.rs".to_string(),
                hypothesis: "replace line 2 with stale context".to_string(),
                outcome_kind: NegativeOutcomeKind::DryRunFailed,
                reason: "hunk context mismatch at line 2".to_string(),
            },
        )
        .expect("record first");
        assert_eq!(first.attempts_count, 1);

        let second = record_negative_result(
            dir.path(),
            &RecordNegativeResultInput {
                domain: NegativeDomain::S8CodeProposal,
                subject: "src/greeting.rs".to_string(),
                hypothesis: "replace line 2 with stale context".to_string(),
                outcome_kind: NegativeOutcomeKind::DryRunFailed,
                reason: "still mismatched at line 2".to_string(),
            },
        )
        .expect("record second");
        assert_eq!(second.entry_id, first.entry_id);
        assert_eq!(second.attempts_count, 2);

        let block = render_negative_constraints(dir.path(), NegativeDomain::S8CodeProposal, &["src/greeting.rs"], 5)
            .expect("render constraints")
            .expect("non-empty constraints");
        assert!(block.contains("dry_run_failed x2"));
        assert!(block.contains("still mismatched at line 2"));
        assert!(
            render_negative_constraints(dir.path(), NegativeDomain::L3Executable, &["src/greeting.rs"], 5)
                .expect("other domain")
                .is_none()
        );
    }
}
