//! Comparative contract suite verifying `SqliteMemory` and `MarkdownMemory` behavioral parity and design trade-offs.

use anyhow::{Result, ensure};
use openprx::memory::MemoryCategory::{Conversation as ConvoCat, Core as CoreCat, Daily as DailyCat};
use openprx::memory::{Memory, MemoryCategory, markdown::MarkdownMemory, sqlite::SqliteMemory};
use std::time::Duration;
use tempfile::TempDir;

const MEMORY_SUITE_DEADLINE: Duration = Duration::from_secs(60);
const BULK_WRITE_COUNT: usize = 100;
const SCALE_RECALL_COUNT: usize = 200;

struct DualBackendSandbox {
    _sqlite_dir: TempDir,
    _markdown_dir: TempDir,
    sqlite: SqliteMemory,
    markdown: MarkdownMemory,
}

impl DualBackendSandbox {
    fn open() -> Result<Self> {
        let sq_dir = TempDir::new()?;
        let md_dir = TempDir::new()?;
        let sqlite = SqliteMemory::new(sq_dir.path())?;
        let markdown = MarkdownMemory::new(md_dir.path());
        Ok(Self {
            _sqlite_dir: sq_dir,
            _markdown_dir: md_dir,
            sqlite,
            markdown,
        })
    }

    async fn write_both(&self, key: &str, body: &str, cat: MemoryCategory) -> Result<()> {
        let sq_fut = self.sqlite.store(key, body, cat.clone(), None);
        sq_fut.await?;
        let md_fut = self.markdown.store(key, body, cat, None);
        md_fut.await
    }
}

#[tokio::test(flavor = "current_thread")]
async fn bulk_ingestion_populates_both_storage_engines() -> Result<()> {
    tokio::time::timeout(MEMORY_SUITE_DEADLINE, async {
        let pair = DualBackendSandbox::open()?;

        for idx in 0..BULK_WRITE_COUNT {
            let record_key = format!("bulk_slot_{idx}");
            let record_body = format!("Systems engineering note #{idx} covering async Rust execution");
            pair.write_both(&record_key, &record_body, CoreCat).await?;
        }

        let sq_total = pair.sqlite.count().await?;
        let md_total = pair.markdown.count().await?;
        ensure!(
            sq_total == BULK_WRITE_COUNT,
            "SqliteMemory must track exact key count ({BULK_WRITE_COUNT}), got {sq_total}"
        );
        ensure!(
            md_total >= BULK_WRITE_COUNT,
            "MarkdownMemory line count ({md_total}) must be at least {BULK_WRITE_COUNT}"
        );
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn seeded_corpus_recall_and_large_batch_search_return_matching_records() -> Result<()> {
    tokio::time::timeout(MEMORY_SUITE_DEADLINE, async {
        let pair = DualBackendSandbox::open()?;
        let corpus = [
            ("toolchain", "Primary runtime written in Rust 2024", CoreCat),
            ("ide_setup", "Editor configured with rust-analyzer LSP", CoreCat),
            ("schedule", "Operations window runs in UTC+4 timezone", CoreCat),
            ("active_work", "Building OpenPRX autonomous agent runtime", DailyCat),
            ("legacy_script", "Archived analytics job written in Python", DailyCat),
            (
                "container_ops",
                "Container images built with Docker multi-stage",
                CoreCat,
            ),
            (
                "binary_goal",
                "Strict binary size and cold-start latency targets",
                CoreCat,
            ),
        ];

        for (k, text, category) in &corpus {
            pair.write_both(k, text, category.clone()).await?;
        }

        for term in ["Rust", "Python", "Docker", "binary size"] {
            let sq_hits = pair.sqlite.recall(term, 10, None).await?;
            let md_hits = pair.markdown.recall(term, 10, None).await?;
            ensure!(!sq_hits.is_empty(), "SqliteMemory should recall records for '{term}'");
            ensure!(!md_hits.is_empty(), "MarkdownMemory should recall records for '{term}'");
        }

        let scale_pair = DualBackendSandbox::open()?;
        for idx in 0..SCALE_RECALL_COUNT {
            let body = match idx % 3 {
                0 => format!("Rust zero-cost abstractions record {idx}"),
                1 => format!("SQLite WAL transactional durability record {idx}"),
                _ => format!("WebAssembly sandbox isolation record {idx}"),
            };
            let key = format!("rec_{idx}");
            scale_pair.sqlite.store(&key, &body, CoreCat, None).await?;
            scale_pair.markdown.store(&key, &body, DailyCat, None).await?;
        }

        let sq_ranked = scale_pair.sqlite.recall("Rust abstractions", 10, None).await?;
        let md_ranked = scale_pair.markdown.recall("Rust abstractions", 10, None).await?;
        ensure!(!sq_ranked.is_empty() && sq_ranked.len() <= 10);
        ensure!(!md_ranked.is_empty() && md_ranked.len() <= 10);
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn reopen_durability_upsert_forget_and_category_filtering_contracts() -> Result<()> {
    tokio::time::timeout(MEMORY_SUITE_DEADLINE, async {
        let sq_dir = TempDir::new()?;
        let md_dir = TempDir::new()?;

        {
            let sq_first = SqliteMemory::new(sq_dir.path())?;
            let md_first = MarkdownMemory::new(md_dir.path());
            sq_first
                .store("durable_key", "survives handle drop", CoreCat, None)
                .await?;
            md_first
                .store("durable_key", "survives handle drop", CoreCat, None)
                .await?;
        }

        let sq_reopened = SqliteMemory::new(sq_dir.path())?;
        let md_reopened = MarkdownMemory::new(md_dir.path());
        let sq_fetched = sq_reopened
            .get("durable_key")
            .await?
            .ok_or_else(|| anyhow::anyhow!("SqliteMemory lost durable_key across reopen"))?;
        ensure!(sq_fetched.content == "survives handle drop");
        ensure!(
            md_reopened.get("durable_key").await?.is_some(),
            "MarkdownMemory lost durable_key across reopen"
        );

        let pair = DualBackendSandbox::open()?;
        pair.write_both("mutable_slot", "revision_one", CoreCat).await?;
        pair.write_both("mutable_slot", "revision_two", CoreCat).await?;

        ensure!(
            pair.sqlite.count().await? == 1,
            "SqliteMemory upsert must replace in place"
        );
        let latest_sq = pair
            .sqlite
            .get("mutable_slot")
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing mutable_slot"))?;
        ensure!(latest_sq.content == "revision_two");
        ensure!(
            pair.markdown.count().await? >= 2,
            "MarkdownMemory append log must preserve history"
        );
        ensure!(!pair.markdown.recall("revision_two", 5, None).await?.is_empty());

        let sq_deleted = pair.sqlite.forget("mutable_slot").await?;
        let md_deleted = pair.markdown.forget("mutable_slot").await?;
        ensure!(
            sq_deleted && pair.sqlite.count().await? == 0,
            "SqliteMemory must delete forgotten key"
        );
        ensure!(!md_deleted, "append-only MarkdownMemory must decline forget()");

        let cat_pair = DualBackendSandbox::open()?;
        cat_pair.write_both("c1", "core alpha", CoreCat).await?;
        cat_pair.sqlite.store("c2", "core beta", CoreCat, None).await?;
        cat_pair.write_both("d1", "daily entry", DailyCat).await?;
        cat_pair.sqlite.store("v1", "chat turn", ConvoCat, None).await?;

        ensure!(cat_pair.sqlite.list(Some(&CoreCat), None).await?.len() == 2);
        ensure!(cat_pair.sqlite.list(Some(&DailyCat), None).await?.len() == 1);
        ensure!(cat_pair.sqlite.list(Some(&ConvoCat), None).await?.len() == 1);
        ensure!(cat_pair.sqlite.list(None, None).await?.len() == 4);
        ensure!(!cat_pair.markdown.list(Some(&CoreCat), None).await?.is_empty());
        ensure!(!cat_pair.markdown.list(None, None).await?.is_empty());
        Ok(())
    })
    .await?
}
