//! Unified Lesson Layer (`<workspace>/self/evolve/lessons.json`).
//!
//! Captures distilled operational lessons from completed episodes, user corrections,
//! retry recoveries, and skill lifecycle observations. Lessons are deduplicated by
//! normalized scope + trigger + guidance fingerprint, scored by empirical outcome
//! (`success_after_use` / `use_count` with Laplace smoothing), automatically retired
//! when expired or consistently harmful, and rendered into a bounded prompt section
//! for both runtime chat turns and L3/S8 evolution proposers.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::security::redaction::redact_secrets;

use super::negative_ledger::NegativeDomain;

const LESSONS_SCHEMA_VERSION: u32 = 1;
const MAX_LESSONS: usize = 200;
const MAX_EVIDENCE_IDS: usize = 16;
const MAX_ATTRIBUTED_EVIDENCE_HASHES: usize = 128;
const DEFAULT_TTL_DAYS: i64 = 90;
const MIN_OUTCOMES_FOR_AUTO_RETIRE: u64 = 5;
const AUTO_RETIRE_EFFECTIVENESS_FLOOR: f64 = 0.25;
const MAX_FIELD_CHARS: usize = 512;
const MAX_ERROR_CLASS_CHARS: usize = 64;

const CODING_DOMAIN_ALIASES: &[&str] = &["coding", "code", "rust", "s8", "s8_code_proposal", "dev", "programming"];
const RUNTIME_DOMAIN_ALIASES: &[&str] = &["runtime", "ops", "tool", "tools", "execution", "shell"];
const L1_DOMAIN_ALIASES: &[&str] = &["l1", "l1_calibration", "calibration"];
const L2_DOMAIN_ALIASES: &[&str] = &["l2", "l2_skill"];
const L3_DOMAIN_ALIASES: &[&str] = &["l3", "l3_executable", "executable"];
const REPLAY_DOMAIN_ALIASES: &[&str] = &["replay"];
const GLOBAL_DOMAIN_ALIASES: &[&str] = &["global"];

/// Canonicalize an evolution domain / lesson scope tag using the unified taxonomy.
///
/// Maps historical aliases (`"code"`, `"rust"`, `"s8"`, `"s8_code_proposal"`, `"dev"`,
/// `"programming"` -> `"coding"`; `"ops"`, `"tool"`, `"tools"`, `"execution"`, `"shell"`
/// -> `"runtime"`; `""` / `"all"` -> `"global"`) to their canonical domain identifier
/// while passing through sanitized custom domains unchanged.
#[must_use]
pub fn canonicalize_evolution_domain(raw: &str) -> String {
    let cleaned = sanitize_raw_domain(raw);
    if cleaned.is_empty() || cleaned == "global" || cleaned == "all" {
        return "global".to_string();
    }
    if CODING_DOMAIN_ALIASES.contains(&cleaned.as_str()) {
        return "coding".to_string();
    }
    if RUNTIME_DOMAIN_ALIASES.contains(&cleaned.as_str()) {
        return "runtime".to_string();
    }
    if L1_DOMAIN_ALIASES.contains(&cleaned.as_str()) {
        return "l1".to_string();
    }
    if L2_DOMAIN_ALIASES.contains(&cleaned.as_str()) {
        return "l2".to_string();
    }
    if L3_DOMAIN_ALIASES.contains(&cleaned.as_str()) {
        return "l3".to_string();
    }
    if REPLAY_DOMAIN_ALIASES.contains(&cleaned.as_str()) {
        return "replay".to_string();
    }
    cleaned
}

/// Expand a query or stored domain tag into its canonical domain plus all historical
/// aliases in the same domain family.
///
/// Allows legacy persisted lessons (e.g. `"code"`, `"rust"`, `"s8"`, `"coding"`) and
/// canonical lessons to match bidirectionally without leaking across unrelated domains.
#[must_use]
pub fn expand_domain_aliases(tag: &str) -> Vec<String> {
    let canonical = canonicalize_evolution_domain(tag);
    let family: Option<&[&str]> = match canonical.as_str() {
        "coding" => Some(CODING_DOMAIN_ALIASES),
        "runtime" => Some(RUNTIME_DOMAIN_ALIASES),
        "l1" => Some(L1_DOMAIN_ALIASES),
        "l2" => Some(L2_DOMAIN_ALIASES),
        "l3" => Some(L3_DOMAIN_ALIASES),
        "replay" => Some(REPLAY_DOMAIN_ALIASES),
        "global" => Some(GLOBAL_DOMAIN_ALIASES),
        _ => None,
    };
    family.map_or_else(
        || vec![canonical],
        |aliases| aliases.iter().map(|alias| (*alias).to_string()).collect(),
    )
}

/// Map any evolution domain or historical alias to the corresponding [`NegativeDomain`].
#[must_use]
pub fn map_evolution_domain_to_negative(domain: &str) -> NegativeDomain {
    match canonicalize_evolution_domain(domain).as_str() {
        "coding" => NegativeDomain::S8CodeProposal,
        "l1" => NegativeDomain::L1Calibration,
        "l3" => NegativeDomain::L3Executable,
        "replay" => NegativeDomain::Replay,
        _ => NegativeDomain::L2Skill,
    }
}

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Origin category for a learned operational lesson.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LessonSource {
    Episode,
    UserCorrection,
    RetryRecovery,
    SkillLifecycle,
    Manual,
}

impl LessonSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Episode => "episode",
            Self::UserCorrection => "user_correction",
            Self::RetryRecovery => "retry_recovery",
            Self::SkillLifecycle => "skill_lifecycle",
            Self::Manual => "manual",
        }
    }
}

/// Input payload to upsert a lesson into the workspace lesson ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordLessonInput {
    pub scope_tag: String,
    pub source: LessonSource,
    pub trigger: String,
    pub guidance: String,
    pub evidence_id: Option<String>,
    pub ttl_days: Option<i64>,
}

/// Structured, redacted recovery evidence attached to a distilled operational lesson.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LessonRecoveryDetails {
    pub error_class: Option<String>,
    pub param_diff_summary: Option<String>,
    pub recovery_evidence: Option<String>,
}

/// Persistent lesson entry stored inside `<workspace>/self/evolve/lessons.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvolveLesson {
    pub lesson_id: String,
    pub scope_tag: String,
    pub source: LessonSource,
    pub trigger: String,
    pub guidance: String,
    pub evidence_ids: Vec<String>,
    pub use_count: u64,
    pub success_after_use: u64,
    pub failure_after_use: u64,
    pub active: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub error_class: Option<String>,
    #[serde(default)]
    pub param_diff_summary: Option<String>,
    #[serde(default)]
    pub recovery_evidence: Option<String>,
    #[serde(default)]
    pub attributed_successes: u32,
    #[serde(default)]
    pub attributed_failures: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributed_evidence_hashes: Vec<String>,
}

impl EvolveLesson {
    /// Laplace-smoothed empirical effectiveness score in `(0.0, 1.0)`.
    ///
    /// Unseen lessons start at `0.50` so newly distilled rules can be tested, rising
    /// toward `1.0` after verified successes and dropping below `0.25` after repeated failures.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn effectiveness_score(&self) -> f64 {
        let num = (self.success_after_use.saturating_add(1)) as f64;
        let den = (self.use_count.saturating_add(2)) as f64;
        num / den
    }

    #[must_use]
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|exp| exp <= now)
    }

    #[must_use]
    pub fn is_eligible(&self, now: DateTime<Utc>) -> bool {
        self.active && !self.is_expired(now)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LessonStoreFile {
    schema_version: u32,
    lessons: Vec<EvolveLesson>,
}

impl Default for LessonStoreFile {
    fn default() -> Self {
        Self {
            schema_version: LESSONS_SCHEMA_VERSION,
            lessons: Vec::new(),
        }
    }
}

/// Path to the workspace unified lesson ledger.
#[must_use]
pub fn lessons_store_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("evolve").join("lessons.json")
}

/// Record or reinforce a distilled operational lesson in `<workspace>/self/evolve/lessons.json`.
pub fn record_lesson(workspace_dir: &Path, input: &RecordLessonInput) -> Result<EvolveLesson> {
    record_lesson_with_details(workspace_dir, input, &LessonRecoveryDetails::default())
}

/// Record or reinforce a distilled operational lesson with structured, redacted recovery details.
pub fn record_lesson_with_details(
    workspace_dir: &Path,
    input: &RecordLessonInput,
    details: &LessonRecoveryDetails,
) -> Result<EvolveLesson> {
    let scope_tag = canonicalize_evolution_domain(&input.scope_tag);
    let trigger = sanitize_field(&input.trigger, MAX_FIELD_CHARS);
    let guidance = sanitize_field(&input.guidance, MAX_FIELD_CHARS);
    if trigger.is_empty() {
        bail!("lesson trigger cannot be empty");
    }
    if guidance.is_empty() {
        bail!("lesson guidance cannot be empty");
    }

    let error_class = details
        .error_class
        .as_deref()
        .map(|raw| sanitize_field(&redact_secrets(raw), MAX_ERROR_CLASS_CHARS))
        .filter(|s| !s.is_empty());
    let param_diff_summary = details
        .param_diff_summary
        .as_deref()
        .map(|raw| sanitize_field(&redact_secrets(raw), MAX_FIELD_CHARS))
        .filter(|s| !s.is_empty());
    let recovery_evidence = details
        .recovery_evidence
        .as_deref()
        .map(|raw| sanitize_field(&redact_secrets(raw), MAX_FIELD_CHARS))
        .filter(|s| !s.is_empty());

    let now = Utc::now();
    let ttl_days = input.ttl_days.unwrap_or(DEFAULT_TTL_DAYS).clamp(1, 3650);
    let expires_at = Some(now + Duration::days(ttl_days));
    let lesson_id = compute_lesson_id(&scope_tag, &trigger, &guidance);

    let mut store = load_store(workspace_dir)?;
    let entry = if let Some(existing) = store.lessons.iter_mut().find(|item| item.lesson_id == lesson_id) {
        existing.updated_at = now;
        existing.expires_at = expires_at;
        existing.active = true;
        if let Some(cls) = error_class {
            existing.error_class = Some(cls);
        }
        if let Some(diff) = param_diff_summary {
            existing.param_diff_summary = Some(diff);
        }
        if let Some(ev) = recovery_evidence {
            existing.recovery_evidence = Some(ev);
        }
        if let Some(ev) = input
            .evidence_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            && !existing.evidence_ids.contains(&ev)
        {
            if existing.evidence_ids.len() >= MAX_EVIDENCE_IDS {
                existing.evidence_ids.remove(0);
            }
            existing.evidence_ids.push(ev);
        }
        existing.clone()
    } else {
        let mut evidence_ids = Vec::new();
        if let Some(ev) = input.evidence_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            evidence_ids.push(ev.to_owned());
        }
        let created = EvolveLesson {
            lesson_id,
            scope_tag,
            source: input.source,
            trigger,
            guidance,
            evidence_ids,
            use_count: 0,
            success_after_use: 0,
            failure_after_use: 0,
            active: true,
            created_at: now,
            updated_at: now,
            expires_at,
            error_class,
            param_diff_summary,
            recovery_evidence,
            attributed_successes: 0,
            attributed_failures: 0,
            attributed_evidence_hashes: Vec::new(),
        };
        store.lessons.push(created.clone());
        created
    };

    prune_store(&mut store, now);
    save_store(workspace_dir, &store)?;
    Ok(entry)
}

/// Update empirical outcome counters for a lesson and auto-retire consistently harmful rules.
pub fn record_lesson_outcome(workspace_dir: &Path, lesson_id: &str, succeeded: bool) -> Result<EvolveLesson> {
    let mut store = load_store(workspace_dir)?;
    let now = Utc::now();
    let Some(lesson) = store.lessons.iter_mut().find(|item| item.lesson_id == lesson_id) else {
        bail!("lesson `{lesson_id}` not found");
    };
    lesson.use_count = lesson.use_count.saturating_add(1);
    if succeeded {
        lesson.success_after_use = lesson.success_after_use.saturating_add(1);
    } else {
        lesson.failure_after_use = lesson.failure_after_use.saturating_add(1);
    }
    lesson.updated_at = now;
    if lesson.use_count >= MIN_OUTCOMES_FOR_AUTO_RETIRE
        && lesson.effectiveness_score() < AUTO_RETIRE_EFFECTIVENESS_FLOOR
    {
        lesson.active = false;
    }
    let updated = lesson.clone();
    save_store(workspace_dir, &store)?;
    Ok(updated)
}

/// Record an empirically attributed outcome for a lesson ONLY when `target_lesson_id`
/// was genuinely injected into the turn context (`injected_lesson_ids`) AND the
/// `evidence_hash` has not already been recorded for this lesson (idempotent dedup).
///
/// Returns `Ok(true)` when the attribution counters were updated, or `Ok(false)` when
/// the lesson was not injected, does not exist, or the `evidence_hash` was already recorded.
pub fn record_attributed_lesson_outcome(
    workspace_dir: &Path,
    injected_lesson_ids: &[String],
    target_lesson_id: &str,
    succeeded: bool,
    evidence_hash: &str,
) -> Result<bool> {
    let target_id = target_lesson_id.trim();
    let ev_hash = evidence_hash.trim();
    if target_id.is_empty() || ev_hash.is_empty() {
        return Ok(false);
    }
    if !injected_lesson_ids.iter().any(|id| id.trim() == target_id) {
        return Ok(false);
    }
    if !lessons_store_path(workspace_dir).is_file() {
        return Ok(false);
    }
    let mut store = load_store(workspace_dir)?;
    let Some(lesson) = store.lessons.iter_mut().find(|item| item.lesson_id == target_id) else {
        return Ok(false);
    };
    if lesson
        .attributed_evidence_hashes
        .iter()
        .any(|existing| existing == ev_hash)
    {
        return Ok(false);
    }
    if lesson.attributed_evidence_hashes.len() >= MAX_ATTRIBUTED_EVIDENCE_HASHES {
        lesson.attributed_evidence_hashes.remove(0);
    }
    lesson.attributed_evidence_hashes.push(ev_hash.to_owned());

    let now = Utc::now();
    lesson.use_count = lesson.use_count.saturating_add(1);
    if succeeded {
        lesson.attributed_successes = lesson.attributed_successes.saturating_add(1);
        lesson.success_after_use = lesson.success_after_use.saturating_add(1);
    } else {
        lesson.attributed_failures = lesson.attributed_failures.saturating_add(1);
        lesson.failure_after_use = lesson.failure_after_use.saturating_add(1);
    }
    lesson.updated_at = now;
    if lesson.use_count >= MIN_OUTCOMES_FOR_AUTO_RETIRE
        && lesson.effectiveness_score() < AUTO_RETIRE_EFFECTIVENESS_FLOOR
    {
        lesson.active = false;
    }
    save_store(workspace_dir, &store)?;
    Ok(true)
}

/// List lessons filtered by optional scope tag and active status, sorted by score descending.
pub fn list_lessons(
    workspace_dir: &Path,
    scope_filter: Option<&str>,
    include_inactive: bool,
    limit: usize,
) -> Result<Vec<EvolveLesson>> {
    let store = load_store(workspace_dir)?;
    let now = Utc::now();
    let filter_aliases: Option<Vec<String>> = scope_filter.and_then(|raw| {
        let sanitized = sanitize_raw_domain(raw);
        if sanitized.is_empty() || sanitized == "all" {
            None
        } else {
            Some(expand_domain_aliases(&sanitized))
        }
    });

    let mut matched: Vec<EvolveLesson> = store
        .lessons
        .into_iter()
        .filter(|lesson| include_inactive || lesson.is_eligible(now))
        .filter(|lesson| {
            filter_aliases.as_ref().is_none_or(|aliases| {
                let lesson_aliases = expand_domain_aliases(&lesson.scope_tag);
                lesson_aliases.iter().any(|tag| tag == "global")
                    || lesson_aliases.iter().any(|tag| aliases.contains(tag))
            })
        })
        .collect();

    matched.sort_by(|a, b| {
        b.effectiveness_score()
            .total_cmp(&a.effectiveness_score())
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.lesson_id.cmp(&b.lesson_id))
    });
    matched.truncate(limit.max(1));
    Ok(matched)
}

/// Render active, non-expired lessons into a bounded Markdown prompt block.
///
/// Returns `Ok(None)` when no eligible lessons exist so callers keep zero-overhead,
/// byte-identical prompts on fresh workspaces.
pub fn render_lesson_context(
    workspace_dir: &Path,
    query_tags: &[&str],
    max_lessons: usize,
    max_chars: usize,
) -> Result<Option<String>> {
    if !lessons_store_path(workspace_dir).is_file() {
        return Ok(None);
    }
    let store = load_store(workspace_dir)?;
    let now = Utc::now();
    let expanded_query_tags: Vec<String> = {
        let mut tags = Vec::new();
        for raw in query_tags {
            for alias in expand_domain_aliases(raw) {
                if !tags.contains(&alias) {
                    tags.push(alias);
                }
            }
        }
        tags
    };

    let mut eligible: Vec<EvolveLesson> = store
        .lessons
        .into_iter()
        .filter(|lesson| lesson.is_eligible(now))
        .filter(|lesson| {
            if expanded_query_tags.is_empty() {
                true
            } else {
                let lesson_aliases = expand_domain_aliases(&lesson.scope_tag);
                lesson_aliases.iter().any(|tag| tag == "global")
                    || lesson_aliases.iter().any(|tag| expanded_query_tags.contains(tag))
            }
        })
        .collect();

    if eligible.is_empty() {
        return Ok(None);
    }

    eligible.sort_by(|a, b| {
        let a_aliases = expand_domain_aliases(&a.scope_tag);
        let b_aliases = expand_domain_aliases(&b.scope_tag);
        let a_exact = i32::from(a_aliases.iter().any(|tag| expanded_query_tags.contains(tag)));
        let b_exact = i32::from(b_aliases.iter().any(|tag| expanded_query_tags.contains(tag)));
        b_exact
            .cmp(&a_exact)
            .then_with(|| b.effectiveness_score().total_cmp(&a.effectiveness_score()))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });

    let mut out = String::from(
        "## Learned Operational Lessons\n\n\
         Apply these empirically scored workspace lessons when relevant:\n",
    );
    let mut rendered = 0usize;
    let char_budget = max_chars.max(256);

    for lesson in eligible.into_iter().take(max_lessons.max(1)) {
        let score_pct = (lesson.effectiveness_score() * 100.0).round();
        let line = format!(
            "- [lesson:{}] [scope={} | score={:.0}% ({}/{})] When {}: {}\n",
            lesson.lesson_id,
            lesson.scope_tag,
            score_pct,
            lesson.success_after_use,
            lesson.use_count,
            lesson.trigger,
            lesson.guidance
        );
        if out.chars().count().saturating_add(line.chars().count()) > char_budget {
            break;
        }
        out.push_str(&line);
        rendered = rendered.saturating_add(1);
    }

    if rendered == 0 {
        return Ok(None);
    }
    Ok(Some(out))
}

/// Extract stable `[lesson:<lesson_id>]` markers from an assembled prompt or context block.
///
/// Preserves encounter order and deduplicates repeated mentions so turn-end outcome
/// attribution can prove which lessons were actually injected into the prompt.
#[must_use]
pub fn extract_injected_lesson_ids(prompt: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for segment in prompt.split("[lesson:").skip(1) {
        let Some((inside, _)) = segment.split_once(']') else {
            continue;
        };
        let candidate = inside
            .split('|')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim();
        if candidate.is_empty()
            || !candidate
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        {
            continue;
        }
        if !ids.iter().any(|existing| existing == candidate) {
            ids.push(candidate.to_owned());
        }
    }
    ids
}

fn compute_lesson_id(scope_tag: &str, trigger: &str, guidance: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"prx-evolve-lesson-v1\0");
    hasher.update(scope_tag.as_bytes());
    hasher.update(b"\0");
    hasher.update(trigger.to_ascii_lowercase().as_bytes());
    hasher.update(b"\0");
    hasher.update(guidance.to_ascii_lowercase().as_bytes());
    let digest = hex::encode(hasher.finalize());
    let prefix: String = digest.chars().take(16).collect();
    format!("les-{prefix}")
}

fn sanitize_raw_domain(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ':' | '/'))
        .take(64)
        .collect()
}

fn sanitize_field(raw: &str, max_chars: usize) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

fn prune_store(store: &mut LessonStoreFile, now: DateTime<Utc>) {
    if store.lessons.len() <= MAX_LESSONS {
        return;
    }
    store.lessons.sort_by(|a, b| {
        b.is_eligible(now)
            .cmp(&a.is_eligible(now))
            .then_with(|| b.effectiveness_score().total_cmp(&a.effectiveness_score()))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    store.lessons.truncate(MAX_LESSONS);
}

fn load_store(workspace_dir: &Path) -> Result<LessonStoreFile> {
    let path = lessons_store_path(workspace_dir);
    if !path.is_file() {
        return Ok(LessonStoreFile::default());
    }
    let raw = fs::read_to_string(&path).with_context(|| format!("failed reading lesson ledger {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("failed parsing lesson ledger {}", path.display()))
}

fn save_store(workspace_dir: &Path, store: &LessonStoreFile) -> Result<()> {
    let path = lessons_store_path(workspace_dir);
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let serialized = serde_json::to_vec_pretty(store).context("failed serializing lesson ledger")?;
    write_private_atomic(&path, &serialized)
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("failed creating private directory {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
            .with_context(|| format!("failed setting 0700 on {}", dir.display()))?;
    }
    Ok(())
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp_path = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut file = fs::File::create(&tmp_path)
        .with_context(|| format!("failed creating temp lesson file {}", tmp_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", tmp_path.display()))?;
    }
    file.write_all(bytes)
        .with_context(|| format!("failed writing temp lesson file {}", tmp_path.display()))?;
    file.write_all(b"\n")
        .with_context(|| format!("failed finishing temp lesson file {}", tmp_path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed syncing temp lesson file {}", tmp_path.display()))?;
    fs::rename(&tmp_path, path).with_context(|| {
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
    fn lessons_deduplicate_score_retire_and_render_bounded_context() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(
            render_lesson_context(dir.path(), &["rust"], 5, 2048)
                .expect("render empty")
                .is_none()
        );

        let first = record_lesson(
            dir.path(),
            &RecordLessonInput {
                scope_tag: "Rust".to_string(),
                source: LessonSource::UserCorrection,
                trigger: "editing production Rust modules".to_string(),
                guidance: "avoid unwrap() and indexing outside cfg(test)".to_string(),
                evidence_id: Some("ep-001".to_string()),
                ttl_days: Some(30),
            },
        )
        .expect("record first lesson");

        // Recording the same normalized lesson deduplicates and appends evidence.
        let reinforced = record_lesson(
            dir.path(),
            &RecordLessonInput {
                scope_tag: "rust".to_string(),
                source: LessonSource::RetryRecovery,
                trigger: "editing   production Rust modules".to_string(),
                guidance: "avoid unwrap() and indexing outside cfg(test)".to_string(),
                evidence_id: Some("ep-002".to_string()),
                ttl_days: Some(30),
            },
        )
        .expect("reinforce lesson");
        assert_eq!(first.lesson_id, reinforced.lesson_id);
        assert_eq!(reinforced.evidence_ids, vec!["ep-001", "ep-002"]);

        let scored = record_lesson_outcome(dir.path(), &first.lesson_id, true).expect("positive outcome");
        assert_eq!(scored.use_count, 1);
        assert_eq!(scored.success_after_use, 1);
        assert!(scored.effectiveness_score() > 0.60);

        let bad = record_lesson(
            dir.path(),
            &RecordLessonInput {
                scope_tag: "rust".to_string(),
                source: LessonSource::Episode,
                trigger: "failing build".to_string(),
                guidance: "delete Cargo.lock".to_string(),
                evidence_id: None,
                ttl_days: Some(30),
            },
        )
        .expect("record bad lesson");

        for _ in 0..5 {
            record_lesson_outcome(dir.path(), &bad.lesson_id, false).expect("negative outcome");
        }
        let active_list = list_lessons(dir.path(), Some("rust"), false, 10).expect("list active");
        assert_eq!(active_list.len(), 1);
        assert_eq!(
            active_list.first().expect("first active lesson").lesson_id,
            first.lesson_id
        );

        let block = render_lesson_context(dir.path(), &["rust"], 5, 2048)
            .expect("render context")
            .expect("non-empty lesson context");
        assert!(block.contains(&first.lesson_id));
        assert!(block.contains("avoid unwrap()"));
        assert!(!block.contains("delete Cargo.lock"));
    }

    #[test]
    fn taxonomy_canonicalizes_aliases_and_maps_negative_domains() {
        for alias in ["coding", "code", "rust", "s8", "s8_code_proposal", "dev", "programming"] {
            assert_eq!(canonicalize_evolution_domain(alias), "coding");
            assert_eq!(
                map_evolution_domain_to_negative(alias),
                NegativeDomain::S8CodeProposal,
                "alias `{alias}` must map to S8CodeProposal"
            );
            let expanded = expand_domain_aliases(alias);
            assert!(expanded.contains(&"coding".to_string()));
            assert!(expanded.contains(&"rust".to_string()));
            assert!(expanded.contains(&"s8".to_string()));
            assert!(!expanded.contains(&"runtime".to_string()));
        }

        for alias in ["runtime", "ops", "tool", "tools", "execution", "shell"] {
            assert_eq!(canonicalize_evolution_domain(alias), "runtime");
            assert_eq!(map_evolution_domain_to_negative(alias), NegativeDomain::L2Skill);
            let expanded = expand_domain_aliases(alias);
            assert!(expanded.contains(&"runtime".to_string()));
            assert!(!expanded.contains(&"coding".to_string()));
        }

        assert_eq!(canonicalize_evolution_domain(""), "global");
        assert_eq!(canonicalize_evolution_domain("all"), "global");
        assert_eq!(canonicalize_evolution_domain("global"), "global");
        assert_eq!(canonicalize_evolution_domain("billing"), "billing");
        assert_eq!(expand_domain_aliases("billing"), vec!["billing".to_string()]);
        assert_eq!(
            map_evolution_domain_to_negative("l1_calibration"),
            NegativeDomain::L1Calibration
        );
        assert_eq!(
            map_evolution_domain_to_negative("l3_executable"),
            NegativeDomain::L3Executable
        );
        assert_eq!(map_evolution_domain_to_negative("replay"), NegativeDomain::Replay);
    }

    #[test]
    fn legacy_coding_aliases_recall_bidirectionally_and_isolate_unrelated_and_expired_lessons() {
        let dir = tempfile::tempdir().expect("tempdir");
        let now = Utc::now();
        let future = Some(now + Duration::days(30));
        let past = Some(now - Duration::days(1));

        // Seed legacy persisted lessons directly on disk to simulate pre-taxonomy stores.
        let store = LessonStoreFile {
            schema_version: LESSONS_SCHEMA_VERSION,
            lessons: vec![
                EvolveLesson {
                    lesson_id: "les-legacy-coding".to_string(),
                    scope_tag: "coding".to_string(),
                    source: LessonSource::RetryRecovery,
                    trigger: "editing Cargo workspace".to_string(),
                    guidance: "legacy-coding-guidance".to_string(),
                    evidence_ids: vec!["ev-1".to_string()],
                    use_count: 1,
                    success_after_use: 1,
                    failure_after_use: 0,
                    active: true,
                    created_at: now,
                    updated_at: now,
                    expires_at: future,
                    error_class: None,
                    param_diff_summary: None,
                    recovery_evidence: None,
                    attributed_successes: 0,
                    attributed_failures: 0,
                    attributed_evidence_hashes: Vec::new(),
                },
                EvolveLesson {
                    lesson_id: "les-legacy-code".to_string(),
                    scope_tag: "code".to_string(),
                    source: LessonSource::RetryRecovery,
                    trigger: "refactoring helpers".to_string(),
                    guidance: "legacy-code-guidance".to_string(),
                    evidence_ids: vec![],
                    use_count: 0,
                    success_after_use: 0,
                    failure_after_use: 0,
                    active: true,
                    created_at: now,
                    updated_at: now,
                    expires_at: future,
                    error_class: None,
                    param_diff_summary: None,
                    recovery_evidence: None,
                    attributed_successes: 0,
                    attributed_failures: 0,
                    attributed_evidence_hashes: Vec::new(),
                },
                EvolveLesson {
                    lesson_id: "les-legacy-rust".to_string(),
                    scope_tag: "rust".to_string(),
                    source: LessonSource::UserCorrection,
                    trigger: "writing clippy-clean rust".to_string(),
                    guidance: "legacy-rust-guidance".to_string(),
                    evidence_ids: vec![],
                    use_count: 0,
                    success_after_use: 0,
                    failure_after_use: 0,
                    active: true,
                    created_at: now,
                    updated_at: now,
                    expires_at: future,
                    error_class: None,
                    param_diff_summary: None,
                    recovery_evidence: None,
                    attributed_successes: 0,
                    attributed_failures: 0,
                    attributed_evidence_hashes: Vec::new(),
                },
                EvolveLesson {
                    lesson_id: "les-legacy-s8".to_string(),
                    scope_tag: "s8".to_string(),
                    source: LessonSource::Episode,
                    trigger: "running s8 sandbox diff".to_string(),
                    guidance: "legacy-s8-guidance".to_string(),
                    evidence_ids: vec![],
                    use_count: 0,
                    success_after_use: 0,
                    failure_after_use: 0,
                    active: true,
                    created_at: now,
                    updated_at: now,
                    expires_at: future,
                    error_class: None,
                    param_diff_summary: None,
                    recovery_evidence: None,
                    attributed_successes: 0,
                    attributed_failures: 0,
                    attributed_evidence_hashes: Vec::new(),
                },
                EvolveLesson {
                    lesson_id: "les-runtime-only".to_string(),
                    scope_tag: "runtime".to_string(),
                    source: LessonSource::RetryRecovery,
                    trigger: "polling http endpoint".to_string(),
                    guidance: "runtime-only-guidance".to_string(),
                    evidence_ids: vec![],
                    use_count: 0,
                    success_after_use: 0,
                    failure_after_use: 0,
                    active: true,
                    created_at: now,
                    updated_at: now,
                    expires_at: future,
                    error_class: None,
                    param_diff_summary: None,
                    recovery_evidence: None,
                    attributed_successes: 0,
                    attributed_failures: 0,
                    attributed_evidence_hashes: Vec::new(),
                },
                EvolveLesson {
                    lesson_id: "les-billing-only".to_string(),
                    scope_tag: "billing".to_string(),
                    source: LessonSource::Manual,
                    trigger: "issuing invoice".to_string(),
                    guidance: "billing-only-guidance".to_string(),
                    evidence_ids: vec![],
                    use_count: 0,
                    success_after_use: 0,
                    failure_after_use: 0,
                    active: true,
                    created_at: now,
                    updated_at: now,
                    expires_at: future,
                    error_class: None,
                    param_diff_summary: None,
                    recovery_evidence: None,
                    attributed_successes: 0,
                    attributed_failures: 0,
                    attributed_evidence_hashes: Vec::new(),
                },
                EvolveLesson {
                    lesson_id: "les-expired-coding".to_string(),
                    scope_tag: "coding".to_string(),
                    source: LessonSource::RetryRecovery,
                    trigger: "expired build check".to_string(),
                    guidance: "expired-coding-guidance".to_string(),
                    evidence_ids: vec![],
                    use_count: 2,
                    success_after_use: 2,
                    failure_after_use: 0,
                    active: true,
                    created_at: now - Duration::days(100),
                    updated_at: now - Duration::days(100),
                    expires_at: past,
                    error_class: None,
                    param_diff_summary: None,
                    recovery_evidence: None,
                    attributed_successes: 0,
                    attributed_failures: 0,
                    attributed_evidence_hashes: Vec::new(),
                },
            ],
        };
        save_store(dir.path(), &store).expect("save legacy store");

        // S8 query (&["rust", "code", "s8"]) recalls all four coding-family legacy tags
        // without leaking runtime, billing, or expired lessons.
        let s8_block = render_lesson_context(dir.path(), &["rust", "code", "s8"], 10, 4096)
            .expect("render s8 context")
            .expect("s8 block must be non-empty");
        for expected in [
            "legacy-coding-guidance",
            "legacy-code-guidance",
            "legacy-rust-guidance",
            "legacy-s8-guidance",
        ] {
            assert!(s8_block.contains(expected), "S8 query must recall `{expected}`");
        }
        assert!(!s8_block.contains("runtime-only-guidance"));
        assert!(!s8_block.contains("billing-only-guidance"));
        assert!(!s8_block.contains("expired-coding-guidance"));

        // Canonical coding query (&["coding"]) matches the exact same coding family.
        let coding_block = render_lesson_context(dir.path(), &["coding"], 10, 4096)
            .expect("render coding context")
            .expect("coding block must be non-empty");
        for expected in [
            "legacy-coding-guidance",
            "legacy-code-guidance",
            "legacy-rust-guidance",
            "legacy-s8-guidance",
        ] {
            assert!(coding_block.contains(expected), "coding query must recall `{expected}`");
        }
        assert!(!coding_block.contains("runtime-only-guidance"));
        assert!(!coding_block.contains("billing-only-guidance"));
        assert!(!coding_block.contains("expired-coding-guidance"));

        // Runtime query recalls runtime-only guidance and never leaks coding or billing.
        let runtime_block = render_lesson_context(dir.path(), &["runtime"], 10, 4096)
            .expect("render runtime context")
            .expect("runtime block must be non-empty");
        assert!(runtime_block.contains("runtime-only-guidance"));
        assert!(!runtime_block.contains("legacy-coding-guidance"));
        assert!(!runtime_block.contains("billing-only-guidance"));
    }

    #[test]
    fn attributed_lesson_outcome_requires_injection_and_deduplicates_by_evidence_hash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lesson = record_lesson_with_details(
            dir.path(),
            &RecordLessonInput {
                scope_tag: "coding".to_string(),
                source: LessonSource::RetryRecovery,
                trigger: "editing rust module with stale target".to_string(),
                guidance: "For file_edit (edit_target_mismatch), adjust target context before retrying".to_string(),
                evidence_id: Some("neg-101".to_string()),
                ttl_days: Some(30),
            },
            &LessonRecoveryDetails {
                error_class: Some("edit_target_mismatch".to_string()),
                param_diff_summary: Some("old_text: 'old' -> 'exact_context'".to_string()),
                recovery_evidence: Some("file_edit succeeded: applied cleanly".to_string()),
            },
        )
        .expect("record lesson with details");
        assert_eq!(lesson.error_class.as_deref(), Some("edit_target_mismatch"));
        assert_eq!(
            lesson.param_diff_summary.as_deref(),
            Some("old_text: 'old' -> 'exact_context'")
        );
        assert_eq!(
            lesson.recovery_evidence.as_deref(),
            Some("file_edit succeeded: applied cleanly")
        );

        // Outcome attribution for a lesson NOT in injected_lesson_ids is rejected.
        let not_injected = record_attributed_lesson_outcome(
            dir.path(),
            &["les-other-lesson".to_string()],
            &lesson.lesson_id,
            true,
            "ev-hash-001",
        )
        .expect("reject uninjected outcome");
        assert!(!not_injected, "uninjected lesson_id must return Ok(false)");

        // Rendered prompt context emits [lesson:<id>] tags extracted cleanly.
        let rendered = render_lesson_context(dir.path(), &["coding"], 5, 2048)
            .expect("render context")
            .expect("non-empty context");
        let injected_ids = extract_injected_lesson_ids(&rendered);
        assert_eq!(injected_ids, vec![lesson.lesson_id.clone()]);

        // First attributed outcome with injected lesson_id updates counters.
        let first_ok =
            record_attributed_lesson_outcome(dir.path(), &injected_ids, &lesson.lesson_id, true, "ev-hash-001")
                .expect("first attributed outcome");
        assert!(first_ok, "injected lesson_id must update cleanly");

        // Duplicate report with the same evidence_hash does NOT double-count.
        let dup = record_attributed_lesson_outcome(dir.path(), &injected_ids, &lesson.lesson_id, true, "ev-hash-001")
            .expect("duplicate attributed outcome");
        assert!(!dup, "duplicate evidence_hash must return Ok(false)");

        // A new distinct evidence_hash updates cleanly.
        let second_fail =
            record_attributed_lesson_outcome(dir.path(), &injected_ids, &lesson.lesson_id, false, "ev-hash-002")
                .expect("second attributed outcome");
        assert!(second_fail, "distinct evidence_hash must update cleanly");

        let stored = list_lessons(dir.path(), Some("coding"), true, 10).expect("list lessons");
        assert_eq!(stored.len(), 1);
        let entry = stored.first().expect("single stored lesson");
        assert_eq!(entry.attributed_successes, 1);
        assert_eq!(entry.attributed_failures, 1);
        assert_eq!(entry.use_count, 2);
        assert_eq!(entry.success_after_use, 1);
        assert_eq!(entry.failure_after_use, 1);
    }

    #[test]
    fn compare_lesson_injected_vs_injection_disabled_turn_context() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lesson = record_lesson(
            dir.path(),
            &RecordLessonInput {
                scope_tag: "coding".to_string(),
                source: LessonSource::RetryRecovery,
                trigger: "running cargo check".to_string(),
                guidance: "pass --locked --all-targets".to_string(),
                evidence_id: None,
                ttl_days: Some(30),
            },
        )
        .expect("record lesson");

        let base_prompt = "You are a helpful coding assistant.\n";
        let injected_block = render_lesson_context(dir.path(), &["coding"], 5, 2048)
            .expect("render")
            .expect("lesson block");
        let injected_prompt = format!("{base_prompt}\n{injected_block}");

        // Lesson-injected turn context carries the explicit [lesson:<id>] marker.
        let ids_when_injected = extract_injected_lesson_ids(&injected_prompt);
        assert_eq!(ids_when_injected, vec![lesson.lesson_id.clone()]);
        assert!(
            record_attributed_lesson_outcome(dir.path(), &ids_when_injected, &lesson.lesson_id, true, "turn-injected")
                .expect("injected attribution")
        );

        // Injection-disabled turn context carries zero markers and cannot attribute outcomes.
        let ids_when_disabled = extract_injected_lesson_ids(base_prompt);
        assert_eq!(ids_when_disabled, Vec::<String>::new());
        assert!(
            !record_attributed_lesson_outcome(dir.path(), &ids_when_disabled, &lesson.lesson_id, true, "turn-disabled")
                .expect("disabled attribution")
        );

        let stored = list_lessons(dir.path(), Some("coding"), true, 10).expect("list");
        assert_eq!(stored.first().expect("lesson").attributed_successes, 1);
    }

    #[test]
    fn legacy_lessons_json_without_prx06_fields_deserializes_with_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = lessons_store_path(dir.path());
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        let legacy_json = r#"{
  "schema_version": 1,
  "lessons": [
    {
      "lesson_id": "les-legacy-0001",
      "scope_tag": "coding",
      "source": "retry_recovery",
      "trigger": "old trigger",
      "guidance": "old guidance",
      "evidence_ids": [],
      "use_count": 1,
      "success_after_use": 1,
      "failure_after_use": 0,
      "active": true,
      "created_at": "2026-12-01T00:00:00Z",
      "updated_at": "2026-12-01T00:00:00Z",
      "expires_at": null
    }
  ]
}"#;
        fs::write(&path, legacy_json).expect("write legacy json");
        let loaded = list_lessons(dir.path(), Some("coding"), true, 10).expect("load legacy");
        assert_eq!(loaded.len(), 1);
        let item = loaded.first().expect("legacy lesson");
        assert_eq!(item.error_class, None);
        assert_eq!(item.param_diff_summary, None);
        assert_eq!(item.recovery_evidence, None);
        assert_eq!(item.attributed_successes, 0);
        assert_eq!(item.attributed_failures, 0);
    }
}
