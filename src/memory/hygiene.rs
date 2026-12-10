//! Periodic workspace memory and session retention, archiving, and SQLite pruning.

use crate::config::MemoryConfig;
use anyhow::Result as AnyResult;
use chrono::{DateTime, Duration as ChronoDuration, Local, NaiveDate, Utc};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::fs as host_fs;
use std::path::{Path, PathBuf};
use std::time::{Duration as WallDuration, SystemTime};

const CADENCE_WINDOW_HOURS: i64 = 3 * 4;
const CADENCE_LEDGER_FILENAME: &str = "memory_hygiene_state.json";
const USEFUL_COUNT_RETENTION_THRESHOLD: u32 = 3;
const SECONDS_PER_DAY: u64 = 86_400;

type ActionCounter = u64;

mod models {
    use super::{ActionCounter, Deserialize, Serialize};

    /// Per-category counts of files moved/removed and SQLite rows pruned during one hygiene pass.
    #[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
    pub struct MaintenanceSummary {
        pub(super) archived_memory_files: ActionCounter,
        pub(super) archived_session_files: ActionCounter,
        pub(super) purged_memory_archives: ActionCounter,
        pub(super) purged_session_archives: ActionCounter,
        pub(super) pruned_conversation_rows: ActionCounter,
        pub(super) pruned_daily_rows: ActionCounter,
        #[serde(default = "Default::default")]
        pub(super) pruned_saved_sessions: ActionCounter,
        pub(super) closed_stale_topics: ActionCounter,
    }

    impl MaintenanceSummary {
        /// Sum of all file and database mutations performed during the pass.
        pub const fn total_actions(&self) -> ActionCounter {
            let file_ops = self
                .archived_memory_files
                .saturating_add(self.archived_session_files)
                .saturating_add(self.purged_memory_archives)
                .saturating_add(self.purged_session_archives);
            let db_ops = self
                .pruned_conversation_rows
                .saturating_add(self.pruned_daily_rows)
                .saturating_add(self.pruned_saved_sessions)
                .saturating_add(self.closed_stale_topics);
            file_ops.saturating_add(db_ops)
        }
    }

    /// Result of evaluating the periodic hygiene cadence gate.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum CadenceEvaluation {
        r#Skipped,
        r#Completed(MaintenanceSummary),
    }

    #[derive(Clone, Debug, Default, Deserialize, Serialize)]
    pub(super) struct PersistedCadenceRecord {
        pub(super) last_run_at: Option<String>,
        pub(super) last_report: MaintenanceSummary,
    }
}

pub use models::{CadenceEvaluation as HygieneRunOutcome, MaintenanceSummary as HygieneReport};

/// Executes a workspace hygiene pass when at least 12 hours have elapsed since the last recorded run.
pub fn run_if_due(mem_cfg: &MemoryConfig, workspace_root: &Path) -> AnyResult<HygieneRunOutcome> {
    if !cadence_window_elapsed(workspace_root)? {
        return Ok(HygieneRunOutcome::Skipped);
    }

    let archived_mem = relocate_aged_daily_markdown(workspace_root, mem_cfg.archive_after_days)?;
    let archived_sess = relocate_aged_session_logs(workspace_root, mem_cfg.archive_after_days)?;
    let purged_mem = delete_expired_markdown_archives(workspace_root, mem_cfg.purge_after_days)?;
    let purged_sess = delete_expired_session_archives(workspace_root, mem_cfg.purge_after_days)?;
    let pruned_conv = sweep_expired_conversation_records(workspace_root, mem_cfg.conversation_retention_days)?;
    let pruned_daily = sweep_expired_daily_records(workspace_root, mem_cfg.daily_retention_days)?;
    let pruned_saved = sweep_expired_saved_sessions(workspace_root, mem_cfg.saved_session_retention_days)?;
    let closed_topics = resolve_abandoned_open_topics(workspace_root)?;

    let summary = HygieneReport {
        archived_memory_files: archived_mem,
        archived_session_files: archived_sess,
        purged_memory_archives: purged_mem,
        purged_session_archives: purged_sess,
        pruned_conversation_rows: pruned_conv,
        pruned_daily_rows: pruned_daily,
        pruned_saved_sessions: pruned_saved,
        closed_stale_topics: closed_topics,
    };

    persist_cadence_record(workspace_root, &summary)?;

    let total_mutations: u64 = summary.total_actions();
    if total_mutations > 0 {
        tracing::info!(total_mutations, "workspace memory hygiene pass finished");
    }

    Ok(HygieneRunOutcome::Completed(summary))
}

fn cadence_ledger_file(workspace_root: &Path) -> PathBuf {
    workspace_root.join("state").join(CADENCE_LEDGER_FILENAME)
}

fn cadence_window_elapsed(workspace_root: &Path) -> AnyResult<bool> {
    let ledger_path = cadence_ledger_file(workspace_root);
    if !ledger_path.is_file() {
        let due_now = true;
        return Ok(due_now);
    }

    let serialized = host_fs::read_to_string(&ledger_path)?;
    let due = serde_json::from_str::<models::PersistedCadenceRecord>(&serialized)
        .ok()
        .and_then(|rec| rec.last_run_at)
        .and_then(|iso| DateTime::parse_from_rfc3339(&iso).ok())
        .is_none_or(|stamp| {
            Utc::now().signed_duration_since(stamp.with_timezone(&Utc)) >= ChronoDuration::hours(CADENCE_WINDOW_HOURS)
        });
    Ok(due)
}

fn persist_cadence_record(workspace_root: &Path, summary: &HygieneReport) -> AnyResult<()> {
    let ledger_path = cadence_ledger_file(workspace_root);
    if let Some(state_dir) = ledger_path.parent() {
        crate::util::create_private_dir_all(state_dir)?;
    }

    let now_rfc3339 = Utc::now().to_rfc3339();
    let payload = models::PersistedCadenceRecord {
        last_run_at: Option::Some(now_rfc3339),
        last_report: summary.clone(),
    };
    let formatted_bytes = serde_json::to_vec_pretty(&payload)?;
    host_fs::write(ledger_path, formatted_bytes)?;
    Ok(())
}

fn relocate_aged_daily_markdown(workspace_root: &Path, threshold_days: u32) -> AnyResult<ActionCounter> {
    let zero_actions: ActionCounter = 0;
    let mem_folder = workspace_root.join("memory");
    if threshold_days == 0 || !mem_folder.is_dir() {
        return Ok(zero_actions);
    }

    let target_archive = mem_folder.join("archive");
    host_fs::create_dir_all(&target_archive)?;

    let boundary_day = Local::now().date_naive() - ChronoDuration::days(i64::from(threshold_days));
    let mut count = zero_actions;

    for dir_item in host_fs::read_dir(&mem_folder)? {
        let item_path = dir_item?.path();
        let eligible = item_path.is_file()
            && item_path.extension().and_then(|os| os.to_str()) == Some("md")
            && item_path
                .file_name()
                .and_then(|os| os.to_str())
                .and_then(parse_markdown_log_date)
                .is_some_and(|log_day| log_day < boundary_day);
        if eligible {
            relocate_file_with_collision_suffix(&item_path, &target_archive)?;
            count = count.saturating_add(1);
        }
    }

    Ok(count)
}

fn relocate_aged_session_logs(workspace_root: &Path, threshold_days: u32) -> AnyResult<ActionCounter> {
    let zero_actions: ActionCounter = 0;
    let sess_folder = workspace_root.join("sessions");
    if threshold_days == 0 || !sess_folder.is_dir() {
        return Ok(zero_actions);
    }

    let target_archive = sess_folder.join("archive");
    host_fs::create_dir_all(&target_archive)?;

    let (boundary_day, boundary_mtime) = compute_age_cutoffs(threshold_days);
    let mut count = zero_actions;

    for dir_item in host_fs::read_dir(&sess_folder)? {
        let item_path = dir_item?.path();
        let eligible = item_path.is_file()
            && item_path
                .file_name()
                .and_then(|os| os.to_str())
                .is_some_and(|base| session_file_predates_cutoff(&item_path, base, boundary_day, boundary_mtime));
        if eligible {
            relocate_file_with_collision_suffix(&item_path, &target_archive)?;
            count = count.saturating_add(1);
        }
    }

    Ok(count)
}

fn delete_expired_markdown_archives(workspace_root: &Path, max_age_days: u32) -> AnyResult<ActionCounter> {
    let zero_actions: ActionCounter = 0;
    let archive_folder = workspace_root.join("memory/archive");
    if max_age_days == 0 || !archive_folder.is_dir() {
        return Ok(zero_actions);
    }

    let boundary_day = Local::now().date_naive() - ChronoDuration::days(i64::from(max_age_days));
    let mut deleted = zero_actions;

    for dir_item in host_fs::read_dir(&archive_folder)? {
        let item_path = dir_item?.path();
        let expired = item_path.is_file()
            && item_path
                .file_name()
                .and_then(|os| os.to_str())
                .and_then(parse_markdown_log_date)
                .is_some_and(|log_day| log_day < boundary_day);
        if expired {
            host_fs::remove_file(&item_path)?;
            deleted = deleted.saturating_add(1);
        }
    }

    Ok(deleted)
}

fn delete_expired_session_archives(workspace_root: &Path, max_age_days: u32) -> AnyResult<ActionCounter> {
    let zero_actions: ActionCounter = 0;
    let archive_folder = workspace_root.join("sessions/archive");
    if max_age_days == 0 || !archive_folder.is_dir() {
        return Ok(zero_actions);
    }

    let (boundary_day, boundary_mtime) = compute_age_cutoffs(max_age_days);
    let mut deleted = zero_actions;

    for dir_item in host_fs::read_dir(&archive_folder)? {
        let item_path = dir_item?.path();
        let expired = item_path.is_file()
            && item_path
                .file_name()
                .and_then(|os| os.to_str())
                .is_some_and(|base| session_file_predates_cutoff(&item_path, base, boundary_day, boundary_mtime));
        if expired {
            host_fs::remove_file(&item_path)?;
            deleted = deleted.saturating_add(1);
        }
    }

    Ok(deleted)
}

fn open_hygiene_sqlite_if_present(workspace_root: &Path) -> AnyResult<Option<Connection>> {
    let database_file = workspace_root.join("memory/brain.db");
    if !database_file.is_file() {
        return Ok(None);
    }
    let sqlite_handle = Connection::open(database_file)?;
    sqlite_handle.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
    Ok(Some(sqlite_handle))
}

fn sweep_expired_conversation_records(workspace_root: &Path, max_age_days: u32) -> AnyResult<ActionCounter> {
    let zero_actions: ActionCounter = 0;
    if max_age_days == 0 {
        return Ok(zero_actions);
    }
    let sqlite_handle: Connection = match open_hygiene_sqlite_if_present(workspace_root)? {
        Some(db) => db,
        None => return Ok(zero_actions),
    };
    let iso_cutoff = (Local::now() - ChronoDuration::days(i64::from(max_age_days))).to_rfc3339();
    let sql_stmt = "DELETE FROM memories
         WHERE category = 'conversation'
           AND substr(key, 1, 13) <> 'chat_session:'
           AND updated_at < ?1
           AND COALESCE(useful_count, 0) < ?2";
    let rows_deleted = sqlite_handle.execute(sql_stmt, params![iso_cutoff, USEFUL_COUNT_RETENTION_THRESHOLD])?;
    Ok(u64::try_from(rows_deleted).unwrap_or(zero_actions))
}

fn sweep_expired_saved_sessions(workspace_root: &Path, max_age_days: u32) -> AnyResult<ActionCounter> {
    if max_age_days == 0 {
        return Ok(0);
    }
    let sqlite_handle: Connection = match open_hygiene_sqlite_if_present(workspace_root)? {
        Some(db) => db,
        None => return Ok(0),
    };
    let iso_cutoff = (Local::now() - ChronoDuration::days(i64::from(max_age_days))).to_rfc3339();
    let rows_deleted = sqlite_handle.execute(
        "DELETE FROM memories WHERE substr(key, 1, 13) = 'chat_session:' AND updated_at < ?1",
        params![iso_cutoff],
    )?;
    Ok(u64::try_from(rows_deleted).unwrap_or(0))
}

fn sweep_expired_daily_records(workspace_root: &Path, max_age_days: u32) -> AnyResult<ActionCounter> {
    if max_age_days == 0 {
        return Ok(0);
    }
    let sqlite_handle: Connection = match open_hygiene_sqlite_if_present(workspace_root)? {
        Some(db) => db,
        None => return Ok(0),
    };
    let iso_cutoff = (Local::now() - ChronoDuration::days(i64::from(max_age_days))).to_rfc3339();
    let rows_deleted = sqlite_handle.execute(
        "DELETE FROM memories
         WHERE category = 'daily'
           AND updated_at < ?1
           AND COALESCE(useful_count, 0) < ?2",
        params![iso_cutoff, USEFUL_COUNT_RETENTION_THRESHOLD],
    )?;
    Ok(u64::try_from(rows_deleted).unwrap_or(0))
}

fn resolve_abandoned_open_topics(workspace_root: &Path) -> AnyResult<ActionCounter> {
    let sqlite_handle: Connection = match open_hygiene_sqlite_if_present(workspace_root)? {
        Some(db) => db,
        None => return Ok(0),
    };
    let has_project_id = sqlite_handle
        .prepare("PRAGMA table_info(topics)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(std::result::Result::ok)
        .any(|col| col == "project_id");
    let resolved_stamp = Local::now().to_rfc3339();
    let stale_cutoff = (Local::now() - ChronoDuration::hours(24)).to_rfc3339();
    let statement = if has_project_id {
        "UPDATE topics
         SET status = 'closed', resolved_at = ?1
         WHERE status = 'open'
           AND updated_at < ?2
           AND (project IS NULL OR project = '' OR project = '_global')
           AND (project_id IS NULL OR project_id = '')"
    } else {
        "UPDATE topics
         SET status = 'closed', resolved_at = ?1
         WHERE status = 'open'
           AND updated_at < ?2
           AND (project IS NULL OR project = '' OR project = '_global')"
    };
    let updated_rows = sqlite_handle.execute(statement, params![resolved_stamp, stale_cutoff])?;
    Ok(u64::try_from(updated_rows).unwrap_or(0))
}

fn compute_age_cutoffs(days: u32) -> (NaiveDate, SystemTime) {
    let day_limit = Local::now().date_naive() - ChronoDuration::days(i64::from(days));
    let span = WallDuration::from_secs(u64::from(days).saturating_mul(SECONDS_PER_DAY));
    let time_limit = SystemTime::now().checked_sub(span).unwrap_or(SystemTime::UNIX_EPOCH);
    (day_limit, time_limit)
}

fn session_file_predates_cutoff(
    file_path: &Path,
    base_name: &str,
    boundary_day: NaiveDate,
    boundary_mtime: SystemTime,
) -> bool {
    if let Some(parsed_day) = parse_leading_iso_date(base_name) {
        return parsed_day < boundary_day;
    }
    if let Ok(stat) = host_fs::metadata(file_path)
        && let Ok(mtime) = stat.modified()
    {
        return mtime < boundary_mtime;
    }
    false
}

fn parse_markdown_log_date(base_name: &str) -> Option<NaiveDate> {
    let without_md = base_name.strip_suffix(".md")?;
    let leading_date = without_md.split('_').next().unwrap_or(without_md);
    NaiveDate::parse_from_str(leading_date, "%Y-%m-%d").ok()
}

fn parse_leading_iso_date(base_name: &str) -> Option<NaiveDate> {
    let prefix = base_name.get(..10)?;
    NaiveDate::parse_from_str(prefix, "%Y-%m-%d").ok()
}

fn relocate_file_with_collision_suffix(origin_file: &Path, dest_folder: &Path) -> AnyResult<()> {
    if let Some(base_name) = origin_file.file_name().and_then(|os| os.to_str()) {
        let dest_path = choose_available_archive_slot(dest_folder, base_name);
        host_fs::rename(origin_file, dest_path)?;
    }
    Ok(())
}

fn choose_available_archive_slot(dest_folder: &Path, base_name: &str) -> PathBuf {
    let primary = dest_folder.join(base_name);
    if !primary.exists() {
        return primary;
    }

    let (prefix, suffix) = base_name.rsplit_once('.').unwrap_or((base_name, ""));
    for seq in 1_u32..10_000_u32 {
        let candidate_name = if suffix.is_empty() {
            format!("{prefix}_{seq}")
        } else {
            format!("{prefix}_{seq}.{suffix}")
        };
        let candidate_path = dest_folder.join(candidate_name);
        if !candidate_path.exists() {
            return candidate_path;
        }
    }
    primary
}

#[cfg(all(test, not(doc)))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
    use super::*;
    use crate::memory::{Memory, MemoryCategory, SqliteMemory};
    use tempfile::TempDir;

    fn open_hygiene_fixture_db(workspace_root: &Path) -> Connection {
        Connection::open(workspace_root.join("memory/brain.db")).expect("test: open fixture brain.db")
    }

    fn day_string_days_ago(days: i64) -> String {
        let target_day = Local::now().date_naive() - ChronoDuration::days(days);
        target_day.to_string()
    }

    #[core::prelude::v1::test]
    fn daily_markdown_and_session_files_archive_purge_and_throttle_on_cadence() {
        let sandbox = TempDir::new().expect("test: tempdir");
        let ws = sandbox.path();
        let mem_dir = ws.join("memory");
        let mem_archive = mem_dir.join("archive");
        let sess_dir = ws.join("sessions");
        host_fs::create_dir_all(&mem_archive).expect("test: create memory/archive");
        host_fs::create_dir_all(&sess_dir).expect("test: create sessions");

        let ten_days_ago = day_string_days_ago(10);
        let forty_days_ago = day_string_days_ago(40);
        let five_days_ago = day_string_days_ago(5);
        let today_str = day_string_days_ago(0);

        let aged_md = mem_dir.join(format!("{ten_days_ago}.md"));
        let fresh_md = mem_dir.join(format!("{today_str}.md"));
        let expired_archived_md = mem_archive.join(format!("{forty_days_ago}.md"));
        let recent_archived_md = mem_archive.join(format!("{five_days_ago}.md"));
        let aged_sess_name = format!("{ten_days_ago}-worker.log");
        let aged_sess = sess_dir.join(&aged_sess_name);

        host_fs::write(&aged_md, "aged daily log").expect("test: write aged md");
        host_fs::write(&fresh_md, "current daily log").expect("test: write fresh md");
        host_fs::write(&expired_archived_md, "ancient archive").expect("test: write ancient archive");
        host_fs::write(&recent_archived_md, "recent archive").expect("test: write recent archive");
        host_fs::write(&aged_sess, "aged session transcript").expect("test: write aged session");

        let cfg = MemoryConfig::default();
        let first_pass = run_if_due(&cfg, ws).expect("test: first hygiene run");
        assert!(matches!(first_pass, HygieneRunOutcome::Completed(_)));

        assert!(!aged_md.exists(), "aged daily markdown must move to archive");
        assert!(mem_archive.join(format!("{ten_days_ago}.md")).is_file());
        assert!(fresh_md.is_file(), "today's daily markdown must stay in place");
        assert!(!expired_archived_md.exists(), "expired archive must be deleted");
        assert!(recent_archived_md.is_file(), "recent archive must survive purge");
        assert!(!aged_sess.exists(), "aged session log must move to sessions/archive");
        assert!(sess_dir.join("archive").join(&aged_sess_name).is_file());

        let nine_days_ago = day_string_days_ago(9);
        let late_arrival = mem_dir.join(format!("{nine_days_ago}.md"));
        host_fs::write(&late_arrival, "arrived inside cadence window").expect("test: write late arrival");

        let second_pass = run_if_due(&cfg, ws).expect("test: second hygiene run");
        assert_eq!(second_pass, HygieneRunOutcome::Skipped);
        assert!(late_arrival.is_file(), "throttled run must leave new files untouched");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sqlite_conversation_and_daily_pruning_honours_retention_and_usefulness() {
        let sandbox = TempDir::new().expect("test: tempdir");
        let ws = sandbox.path();

        let store = SqliteMemory::new(ws).expect("test: open sqlite store");
        for (k, v, cat) in [
            ("conv_stale", "ephemeral chat", MemoryCategory::Conversation),
            ("conv_valued", "pinned chat insight", MemoryCategory::Conversation),
            ("daily_stale", "ephemeral digest", MemoryCategory::Daily),
            ("daily_valued", "pinned daily digest", MemoryCategory::Daily),
            ("core_permanent", "durable core fact", MemoryCategory::Core),
        ] {
            store.store(k, v, cat, None).await.expect("test: seed row");
        }
        drop(store);

        let sixty_days_ago = (Local::now() - ChronoDuration::days(60)).to_rfc3339();
        let db = open_hygiene_fixture_db(ws);
        db.execute(
            "UPDATE memories SET created_at = ?1, updated_at = ?1 WHERE key IN ('conv_stale', 'daily_stale')",
            params![sixty_days_ago],
        )
        .expect("test: backdate stale rows");
        db.execute(
            "UPDATE memories SET created_at = ?1, updated_at = ?1, useful_count = ?2 WHERE key IN ('conv_valued', 'daily_valued')",
            params![sixty_days_ago, USEFUL_COUNT_RETENTION_THRESHOLD],
        )
        .expect("test: backdate high-usefulness rows");
        drop(db);

        let cfg = MemoryConfig {
            archive_after_days: 0,
            purge_after_days: 0,
            conversation_retention_days: 30,
            daily_retention_days: 7,
            ..MemoryConfig::default()
        };

        run_if_due(&cfg, ws).expect("test: run sqlite pruning pass");

        let reopened = SqliteMemory::new(ws).expect("test: reopen sqlite store");
        assert!(reopened.get("conv_stale").await.expect("test: get").is_none());
        assert!(reopened.get("daily_stale").await.expect("test: get").is_none());
        assert!(reopened.get("conv_valued").await.expect("test: get").is_some());
        assert!(reopened.get("daily_valued").await.expect("test: get").is_some());
        assert!(reopened.get("core_permanent").await.expect("test: get").is_some());
    }

    #[core::prelude::v1::test]
    fn abandoned_global_open_topics_close_while_recent_topics_stay_open() {
        let sandbox = TempDir::new().expect("test: tempdir");
        let ws = sandbox.path();
        let _init = SqliteMemory::new(ws).expect("test: initialize schema");

        let two_days_ago = (Local::now() - ChronoDuration::hours(48)).to_rfc3339();
        let one_hour_ago = (Local::now() - ChronoDuration::hours(1)).to_rfc3339();
        let db = open_hygiene_fixture_db(ws);
        db.execute(
            "INSERT INTO topics (id, title, status, created_at, updated_at) VALUES ('t_aged', 'Aged', 'open', ?1, ?1)",
            params![two_days_ago],
        )
        .expect("test: insert aged topic");
        db.execute(
            "INSERT INTO topics (id, title, status, created_at, updated_at) VALUES ('t_recent', 'Recent', 'open', ?1, ?1)",
            params![one_hour_ago],
        )
        .expect("test: insert recent topic");
        drop(db);

        assert_eq!(resolve_abandoned_open_topics(ws).expect("test: close stale topics"), 1);

        let verify_db = open_hygiene_fixture_db(ws);
        let (aged_state, aged_resolved): (String, Option<String>) = verify_db
            .query_row("SELECT status, resolved_at FROM topics WHERE id = 't_aged'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .expect("test: read aged topic");
        let recent_state: String = verify_db
            .query_row("SELECT status FROM topics WHERE id = 't_recent'", [], |r| r.get(0))
            .expect("test: read recent topic");

        assert_eq!(aged_state, "closed");
        assert!(aged_resolved.is_some());
        assert_eq!(recent_state, "open");
    }
}
