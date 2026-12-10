//! Plain-file Markdown memory backend (`MEMORY.md` and `memory/YYYY-MM-DD.md`).

use super::traits::{Memory, MemoryCategory, MemoryEntry, MemoryEntryOrigin, validate_memory_write_target};
use anyhow::Result as AnyResult;
use async_trait::async_trait as prx_async_trait;
use chrono::Local;
use serde_json::Value as JsonValue;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use tokio::fs as async_fs;

type EntryVec = Vec<MemoryEntry>;
type MaybeEntry = Option<MemoryEntry>;
type Flag = bool;

mod adapter {
    use std::path::PathBuf;

    /// File-backed append-only Markdown memory store rooted in a workspace directory.
    pub struct PlainMarkdownStore {
        pub(super) root_dir: PathBuf,
    }
}

pub use adapter::PlainMarkdownStore as MarkdownMemory;

impl adapter::PlainMarkdownStore {
    /// Creates a [`MarkdownMemory`] bound to `workspace_root`.
    pub fn new(workspace_root: &Path) -> Self {
        Self {
            root_dir: workspace_root.to_owned(),
        }
    }

    fn daily_logs_dir(&self) -> PathBuf {
        self.root_dir.join("memory")
    }

    fn core_document_path(&self) -> PathBuf {
        self.root_dir.join("MEMORY.md")
    }

    fn today_log_path(&self) -> PathBuf {
        let calendar_day = Local::now().format("%Y-%m-%d").to_string();
        self.daily_logs_dir().join(format!("{calendar_day}.md"))
    }

    async fn append_line_atomic(&self, destination: &Path, formatted_line: &str) -> AnyResult<()> {
        async_fs::create_dir_all(self.daily_logs_dir()).await?;

        let target_file = destination.to_path_buf();
        let writes_core_doc = destination == self.core_document_path();
        let line_payload = formatted_line.to_owned();

        crate::runtime::blocking::spawn_blocking(move || -> AnyResult<()> {
            use std::io::Write as _;

            let mut handle = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&target_file)?;

            let file_is_empty = handle.metadata().map(|meta| meta.len() == 0).unwrap_or(true);
            let buffer = if file_is_empty {
                let heading = if writes_core_doc {
                    String::from("# Long-Term Memory\n\n")
                } else {
                    let day_stamp = Local::now().format("%Y-%m-%d").to_string();
                    format!("# Daily Log — {day_stamp}\n\n")
                };
                format!("{heading}{line_payload}\n")
            } else {
                format!("\n{line_payload}\n")
            };

            handle.write_all(buffer.as_bytes())?;
            Ok(())
        })
        .await??;

        Ok(())
    }

    fn decode_markdown_records(file_path: &Path, raw_text: &str, bucket: &MemoryCategory) -> EntryVec {
        let stem = file_path.file_stem().and_then(|os| os.to_str()).unwrap_or("unknown");

        let mut out = EntryVec::new();
        let mut ordinal = 0_usize;
        for raw_line in raw_text.lines() {
            let stripped = raw_line.trim();
            if stripped.is_empty() || stripped.starts_with('#') {
                continue;
            }
            let body_without_bullet = stripped.strip_prefix("- ").unwrap_or(stripped);
            let synthetic_id = format!("{stem}:{ordinal}");
            let (entry_key, entry_body) = split_bold_key_value(body_without_bullet)
                .unwrap_or_else(|| (synthetic_id.clone(), body_without_bullet.to_owned()));
            let stamp = resolve_entry_timestamp(stem, &entry_body);
            out.push(MemoryEntry {
                origin: MemoryEntryOrigin::Stored,
                source_event_id: None,
                id: synthetic_id,
                key: entry_key,
                content: entry_body,
                category: bucket.clone(),
                timestamp: stamp,
                session_id: Option::None,
                score: Option::None,
                tags: None,
                access_count: None,
                useful_count: None,
                source: None,
                source_confidence: None,
                verification_status: None,
                lifecycle_state: None,
                compressed_from: None,
            });
            ordinal = ordinal.saturating_add(1);
        }
        out
    }

    async fn load_workspace_records(&self) -> AnyResult<EntryVec> {
        let mut collected = EntryVec::new();

        let core_doc = self.core_document_path();
        if core_doc.is_file() {
            let text = async_fs::read_to_string(&core_doc).await?;
            collected.extend(Self::decode_markdown_records(&core_doc, &text, &MemoryCategory::Core));
        }

        let logs_dir = self.daily_logs_dir();
        if logs_dir.is_dir() {
            let mut listing = async_fs::read_dir(&logs_dir).await?;
            while let Some(dir_entry) = listing.next_entry().await? {
                let candidate = dir_entry.path();
                if candidate.extension().and_then(|ext| ext.to_str()) == Some("md") {
                    let text = async_fs::read_to_string(&candidate).await?;
                    collected.extend(Self::decode_markdown_records(&candidate, &text, &MemoryCategory::Daily));
                }
            }
        }

        collected.sort_by(|lhs, rhs| rhs.timestamp.cmp(&lhs.timestamp));
        Ok(collected)
    }
}

fn split_bold_key_value(line_body: &str) -> Option<(String, String)> {
    let after_open = line_body.strip_prefix("**")?;
    let close_pos = after_open.find("**:")?;
    let parsed_key = after_open.get(..close_pos)?.trim();
    if parsed_key.is_empty() {
        return None;
    }
    let parsed_val = after_open
        .get(close_pos.saturating_add(3)..)
        .unwrap_or_default()
        .trim_start();
    Some((parsed_key.to_owned(), parsed_val.to_owned()))
}

fn resolve_entry_timestamp(file_stem: &str, body: &str) -> String {
    if let Ok(parsed_json) = serde_json::from_str::<JsonValue>(body) {
        for key_name in ["logged_at", "timestamp", "created_at", "updated_at"] {
            if let Some(iso_str) = parsed_json.get(key_name).and_then(JsonValue::as_str) {
                return iso_str.to_owned();
            }
        }
    }

    if file_stem.len() == 10 && file_stem.as_bytes().get(4) == Some(&b'-') && file_stem.as_bytes().get(7) == Some(&b'-')
    {
        return format!("{file_stem}T00:00:00Z");
    }

    file_stem.to_owned()
}

const MARKDOWN_BACKEND_ID: &str = "markdown";

#[prx_async_trait]
impl Memory for adapter::PlainMarkdownStore {
    fn stores_into_shared_prompt_files(&self) -> Flag {
        true
    }

    fn name(&self) -> &'_ str {
        MARKDOWN_BACKEND_ID
    }

    fn supports_document_ingest(&self) -> Flag {
        false
    }

    async fn store(&self, k: &str, v: &str, b: MemoryCategory, s: Option<&str>) -> AnyResult<()> {
        validate_memory_write_target(k, s)?;
        let single_line_key = k.replace(['\r', '\n'], " ");
        let single_line_body = v.replace(['\r', '\n'], " ");
        let markdown_bullet = format!("- **{single_line_key}**: {single_line_body}");
        let destination = if matches!(b, MemoryCategory::Core) {
            self.core_document_path()
        } else {
            self.today_log_path()
        };
        self.append_line_atomic(&destination, &markdown_bullet).await
    }

    #[allow(clippy::cast_precision_loss, clippy::module_name_repetitions)]
    async fn recall(&self, search_query: &str, max_items: usize, _scope_session: Option<&str>) -> AnyResult<EntryVec> {
        let records = self.load_workspace_records().await?;
        let lowered_query = search_query.to_lowercase();
        let terms: Vec<&str> = lowered_query.split_whitespace().collect();
        if terms.is_empty() || max_items == 0 {
            return Ok(EntryVec::new());
        }

        let term_total = terms.len() as f64;
        let mut matches = EntryVec::new();
        for mut record in records {
            let hay = record.content.to_lowercase();
            let hit_count = terms.iter().filter(|term| hay.contains(**term)).count();
            if hit_count > 0 {
                record.score = Some((hit_count as f64) / term_total);
                matches.push(record);
            }
        }

        matches.sort_by(|lhs, rhs| rhs.score.partial_cmp(&lhs.score).unwrap_or(Ordering::Equal));
        matches.truncate(max_items);
        Ok(matches)
    }

    async fn get(&self, lookup_key: &str) -> AnyResult<MaybeEntry> {
        let records = self.load_workspace_records().await?;
        Ok(records
            .into_iter()
            .find(|item| item.key == lookup_key || item.content.contains(lookup_key)))
    }

    async fn list(&self, bucket_filter: Option<&MemoryCategory>, _scope_session: Option<&str>) -> AnyResult<EntryVec> {
        let records = self.load_workspace_records().await?;
        if let Some(target_bucket) = bucket_filter {
            Ok(records
                .into_iter()
                .filter(|item| &item.category == target_bucket)
                .collect())
        } else {
            Ok(records)
        }
    }

    async fn forget(&self, _lookup_key: &str) -> AnyResult<Flag> {
        let removed = false;
        Ok(removed)
    }

    async fn count(&self) -> AnyResult<usize> {
        let total = self.load_workspace_records().await?.len();
        Ok(total)
    }

    async fn increment_useful_count(&self, _record_id: &str) -> AnyResult<()> {
        Ok(())
    }

    async fn health_check(&self) -> Flag {
        self.root_dir.is_dir()
    }
}

#[cfg(all(test, not(doc)))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
    use super::*;
    use tempfile::TempDir;

    fn make_store() -> (TempDir, MarkdownMemory) {
        let dir = TempDir::new().expect("test: create temp workspace");
        let store = MarkdownMemory::new(dir.path());
        (dir, store)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn empty_store_metadata_health_and_zero_counts() {
        let (_dir, store) = make_store();
        assert_eq!(store.name(), "markdown");
        assert!(store.stores_into_shared_prompt_files());
        assert!(!store.supports_document_ingest());
        assert!(store.health_check().await);
        assert_eq!(store.count().await.expect("test: empty count"), 0);
        let empty_hits = store.recall("unmatched", 5, None).await.expect("test: empty recall");
        assert!(empty_hits.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn core_and_daily_writes_persist_filter_recall_and_resist_deletion() {
        let (_dir, store) = make_store();
        let w1 = store.store("lang", "PRXAgent prefers Rust tooling", MemoryCategory::Core, None);
        w1.await.expect("test: store core");
        let w2 = store.store("alt", "Python scripts run separately", MemoryCategory::Core, None);
        w2.await.expect("test: store second core");
        let w3 = store.store("log", "Rust lint suite finished cleanly", MemoryCategory::Daily, None);
        w3.await.expect("test: store daily");

        let core_fut = async_fs::read_to_string(store.core_document_path());
        let core_body = core_fut.await.expect("test: read MEMORY.md");
        assert!(core_body.contains("PRXAgent prefers Rust tooling"));

        let daily_fut = async_fs::read_to_string(store.today_log_path());
        let daily_body = daily_fut.await.expect("test: read daily md");
        assert!(daily_body.contains("Rust lint suite finished cleanly"));

        assert_eq!(store.count().await.expect("test: count"), 3);

        let hits = store.recall("Rust", 10, None).await.expect("test: recall Rust");
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|item| item.content.to_lowercase().contains("rust")));

        let misses = store.recall("golang", 10, None).await.expect("test: recall miss");
        assert!(misses.is_empty());

        let list_core_fut = store.list(Some(&MemoryCategory::Core), None);
        let only_core = list_core_fut.await.expect("test: list core");
        assert_eq!(only_core.len(), 2);
        assert!(only_core.iter().all(|item| item.category == MemoryCategory::Core));

        let list_daily_fut = store.list(Some(&MemoryCategory::Daily), None);
        let only_daily = list_daily_fut.await.expect("test: list daily");
        assert_eq!(only_daily.len(), 1);
        assert!(only_daily.iter().all(|item| item.category == MemoryCategory::Daily));

        assert!(
            !store.forget("lang").await.expect("test: forget"),
            "append-only markdown backend never deletes records"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn markdown_restores_structured_key_and_content() {
        let (_dir, store) = make_store();
        store
            .store(
                "self/decisions/2026-03-10/proposal_1",
                r#"{"score":0.9,"note":"legacy"}"#,
                MemoryCategory::Core,
                Some(crate::self_system::SELF_SYSTEM_SESSION_ID),
            )
            .await
            .unwrap();

        let entries = store.list(Some(&MemoryCategory::Core), None).await.unwrap();
        let entry = entries
            .into_iter()
            .find(|entry| entry.key == "self/decisions/2026-03-10/proposal_1")
            .expect("structured entry");

        assert_eq!(entry.content, r#"{"score":0.9,"note":"legacy"}"#);
        assert!(
            store
                .get("self/decisions/2026-03-10/proposal_1")
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn markdown_rejects_fitness_telemetry_without_creating_projection() {
        let (_dir, store) = make_store();
        let error = store
            .store(
                "self/fitness/daily/2026-03-10",
                r#"{"score":0.9}"#,
                MemoryCategory::Core,
                Some(crate::self_system::SELF_SYSTEM_SESSION_ID),
            )
            .await
            .unwrap_err();

        assert!(error.to_string().contains("use FitnessStore"));
        assert!(!store.core_document_path().exists());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn markdown_normalizes_structured_timestamps() {
        let (_dir, store) = make_store();
        store
            .store(
                "self/decisions/2026-03-10/proposal_1",
                r#"{"logged_at":"2026-03-10T12:34:56Z","key":"router"}"#,
                MemoryCategory::Core,
                Some(crate::self_system::SELF_SYSTEM_SESSION_ID),
            )
            .await
            .unwrap();

        let entry = store
            .get("self/decisions/2026-03-10/proposal_1")
            .await
            .unwrap()
            .expect("decision entry");
        assert_eq!(entry.timestamp, "2026-03-10T12:34:56Z");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn markdown_multiline_autosave_is_one_entry() {
        let (_dir, store) = make_store();
        let key = "user_msg:prx_run";
        let content = "Remember PRX123 tomorrow\nRemember PRX123 tomorrow";
        store
            .store(key, content, MemoryCategory::Conversation, None)
            .await
            .unwrap();
        let entries = store.list(None, None).await.unwrap();
        assert_eq!(entries.len(), 1, "one stored value must read back as one entry");
        let entry = entries.first().expect("one entry");
        assert_eq!(entry.key, key);
        assert_eq!(entry.content, "Remember PRX123 tomorrow Remember PRX123 tomorrow");
    }
}
