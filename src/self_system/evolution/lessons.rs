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

const LESSONS_SCHEMA_VERSION: u32 = 1;
const MAX_LESSONS: usize = 200;
const MAX_EVIDENCE_IDS: usize = 16;
const DEFAULT_TTL_DAYS: i64 = 90;
const MIN_OUTCOMES_FOR_AUTO_RETIRE: u64 = 5;
const AUTO_RETIRE_EFFECTIVENESS_FLOOR: f64 = 0.25;
const MAX_FIELD_CHARS: usize = 512;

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
    let scope_tag = normalize_scope_tag(&input.scope_tag);
    let trigger = sanitize_field(&input.trigger, MAX_FIELD_CHARS);
    let guidance = sanitize_field(&input.guidance, MAX_FIELD_CHARS);
    if trigger.is_empty() {
        bail!("lesson trigger cannot be empty");
    }
    if guidance.is_empty() {
        bail!("lesson guidance cannot be empty");
    }

    let now = Utc::now();
    let ttl_days = input.ttl_days.unwrap_or(DEFAULT_TTL_DAYS).clamp(1, 3650);
    let expires_at = Some(now + Duration::days(ttl_days));
    let lesson_id = compute_lesson_id(&scope_tag, &trigger, &guidance);

    let mut store = load_store(workspace_dir)?;
    let entry = if let Some(existing) = store.lessons.iter_mut().find(|item| item.lesson_id == lesson_id) {
        existing.updated_at = now;
        existing.expires_at = expires_at;
        existing.active = true;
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

/// List lessons filtered by optional scope tag and active status, sorted by score descending.
pub fn list_lessons(
    workspace_dir: &Path,
    scope_filter: Option<&str>,
    include_inactive: bool,
    limit: usize,
) -> Result<Vec<EvolveLesson>> {
    let store = load_store(workspace_dir)?;
    let now = Utc::now();
    let normalized_scope = scope_filter
        .map(normalize_scope_tag)
        .filter(|tag| !tag.is_empty() && tag != "all");

    let mut matched: Vec<EvolveLesson> = store
        .lessons
        .into_iter()
        .filter(|lesson| include_inactive || lesson.is_eligible(now))
        .filter(|lesson| {
            normalized_scope
                .as_deref()
                .is_none_or(|scope| lesson.scope_tag == scope || lesson.scope_tag == "global")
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
    let normalized_tags: Vec<String> = query_tags
        .iter()
        .map(|tag| normalize_scope_tag(tag))
        .filter(|tag| !tag.is_empty())
        .collect();

    let mut eligible: Vec<EvolveLesson> = store
        .lessons
        .into_iter()
        .filter(|lesson| lesson.is_eligible(now))
        .filter(|lesson| {
            if normalized_tags.is_empty() {
                true
            } else {
                lesson.scope_tag == "global"
                    || normalized_tags.iter().any(|tag| {
                        lesson.scope_tag == *tag
                            || lesson.scope_tag.contains(tag.as_str())
                            || tag.contains(lesson.scope_tag.as_str())
                    })
            }
        })
        .collect();

    if eligible.is_empty() {
        return Ok(None);
    }

    eligible.sort_by(|a, b| {
        let a_exact = i32::from(normalized_tags.iter().any(|t| t == &a.scope_tag));
        let b_exact = i32::from(normalized_tags.iter().any(|t| t == &b.scope_tag));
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
            "- [{} | scope={} | score={:.0}% ({}/{})] When {}: {}\n",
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

fn normalize_scope_tag(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return "global".to_string();
    }
    let cleaned: String = trimmed
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ':' | '/'))
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "global".to_string()
    } else {
        cleaned
    }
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
}
