//! Integration tests for `SqliteMemory` restart durability, key deduplication, session isolation, and concurrent writes.

use anyhow::{Result, ensure};
use openprx::memory::sqlite::SqliteMemory;
use openprx::memory::traits::MemoryCategory::{Conversation as ConvoCat, Core as CoreCat, Daily as DailyCat};
use openprx::memory::traits::{Memory, MemoryCategory};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

const RESTART_SUITE_DEADLINE: Duration = Duration::from_secs(30);
const CONCURRENT_WRITERS: usize = 6;

async fn put_record(db: &SqliteMemory, key: &str, body: &str, cat: MemoryCategory, sess: Option<&str>) -> Result<()> {
    let write_op = db.store(key, body, cat, sess);
    write_op.await
}

#[tokio::test(flavor = "current_thread")]
async fn key_upsert_overwrites_in_place_while_distinct_keys_accumulate() -> Result<()> {
    tokio::time::timeout(RESTART_SUITE_DEADLINE, async {
        let sandbox = tempfile::TempDir::new()?;
        let store = SqliteMemory::new(sandbox.path())?;

        put_record(&store, "runtime_banner", "initial draft", CoreCat, None).await?;
        put_record(&store, "runtime_banner", "finalized release", CoreCat, None).await?;

        ensure!(
            store.count().await? == 1,
            "writing identical key twice must upsert without duplicating rows"
        );
        let record = store
            .get("runtime_banner")
            .await?
            .ok_or_else(|| anyhow::anyhow!("expected runtime_banner record"))?;
        ensure!(record.content == "finalized release");

        put_record(&store, "secondary_banner", "independent value", CoreCat, None).await?;
        ensure!(store.count().await? == 2, "distinct keys must occupy separate rows");
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn cold_reopen_retains_records_and_idempotently_absorbs_replayed_writes() -> Result<()> {
    tokio::time::timeout(RESTART_SUITE_DEADLINE, async {
        let sandbox = tempfile::TempDir::new()?;

        {
            let first_boot = SqliteMemory::new(sandbox.path())?;
            put_record(&first_boot, "boot_marker_a", "persisted across restart", CoreCat, None).await?;
            put_record(&first_boot, "boot_marker_b", "second durable item", CoreCat, None).await?;
        }

        let second_boot = SqliteMemory::new(sandbox.path())?;
        let recovered = second_boot
            .get("boot_marker_a")
            .await?
            .ok_or_else(|| anyhow::anyhow!("boot_marker_a missing after cold reopen"))?;
        ensure!(recovered.content == "persisted across restart");

        put_record(&second_boot, "boot_marker_a", "persisted across restart", CoreCat, None).await?;
        put_record(&second_boot, "boot_marker_b", "second durable item", CoreCat, None).await?;
        ensure!(
            second_boot.count().await? == 2,
            "replaying existing keys after restart must remain idempotent"
        );
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn session_scoped_listings_isolate_conversations_while_global_count_aggregates() -> Result<()> {
    tokio::time::timeout(RESTART_SUITE_DEADLINE, async {
        let sandbox = tempfile::TempDir::new()?;
        let store = SqliteMemory::new(sandbox.path())?;

        put_record(
            &store,
            "turn_alpha",
            "isolated payload for alpha session",
            ConvoCat,
            Some("sess_alpha"),
        )
        .await?;
        put_record(
            &store,
            "turn_beta",
            "isolated payload for beta session",
            ConvoCat,
            Some("sess_beta"),
        )
        .await?;

        let alpha_only = store.list(Some(&ConvoCat), Some("sess_alpha")).await?;
        ensure!(alpha_only.len() == 1, "expected strictly 1 entry for sess_alpha");
        let first_alpha = alpha_only
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing sess_alpha entry"))?;
        ensure!(first_alpha.content == "isolated payload for alpha session");

        ensure!(
            store.count().await? == 2,
            "global count() must reflect entries across all session scopes"
        );
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn recall_ranks_relevant_matches_enforces_result_cap_and_rejects_blank_query() -> Result<()> {
    tokio::time::timeout(RESTART_SUITE_DEADLINE, async {
        let sandbox = tempfile::TempDir::new()?;
        let store = SqliteMemory::new(sandbox.path())?;

        let sys_desc = "Asynchronous Rust Tokio runtime tuning";
        put_record(&store, "sys_topic", sys_desc, CoreCat, None).await?;
        put_record(&store, "misc_topic", "Office plant watering schedule", CoreCat, None).await?;

        let matched = store.recall("Rust Tokio", 10, None).await?;
        ensure!(
            matched.iter().any(|item| item.content.contains("Rust")),
            "recall must surface matching technical entry"
        );

        let blank_hits = store.recall("", 10, None).await?;
        ensure!(blank_hits.is_empty(), "empty query string must yield zero recall hits");

        for slot in 0..12 {
            let k = format!("capped_{slot}");
            let v = format!("shared benchmark token sequence {slot}");
            put_record(&store, &k, &v, CoreCat, None).await?;
        }

        let capped = store.recall("shared benchmark token", 3, None).await?;
        ensure!(capped.len() <= 3, "recall result length exceeded requested cap of 3");
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn forget_health_category_partition_and_concurrent_writers_behave_deterministically() -> Result<()> {
    tokio::time::timeout(RESTART_SUITE_DEADLINE, async {
        let sandbox = tempfile::TempDir::new()?;
        let store = Arc::new(SqliteMemory::new(sandbox.path())?);
        ensure!(
            store.health_check().await,
            "healthy SqliteMemory must pass health_check()"
        );

        put_record(&store, "ephemeral_item", "to be erased", CoreCat, None).await?;
        ensure!(
            store.forget("ephemeral_item").await?,
            "forget must report true for present key"
        );
        ensure!(
            !store.forget("absent_key_xyz").await?,
            "forget must report false for absent key"
        );
        ensure!(store.count().await? == 0);

        let mut tasks = JoinSet::new();
        for worker_id in 0..CONCURRENT_WRITERS {
            let handle = Arc::clone(&store);
            tasks.spawn(async move {
                let k = format!("parallel_slot_{worker_id}");
                let v = format!("concurrent payload {worker_id}");
                put_record(&handle, &k, &v, CoreCat, None).await
            });
        }
        while let Some(joined) = tasks.join_next().await {
            joined??;
        }
        ensure!(
            store.count().await? == CONCURRENT_WRITERS,
            "all concurrent SQLite stores must commit without data loss"
        );

        put_record(&store, "daily_entry", "standup summary", DailyCat, None).await?;
        put_record(&store, "dialog_entry", "operator question", ConvoCat, None).await?;

        let core_rows = store.list(Some(&CoreCat), None).await?;
        let daily_rows = store.list(Some(&DailyCat), None).await?;
        let dialog_rows = store.list(Some(&ConvoCat), None).await?;
        ensure!(core_rows.len() == CONCURRENT_WRITERS);
        ensure!(daily_rows.len() == 1 && daily_rows.first().is_some_and(|r| r.key == "daily_entry"));
        ensure!(dialog_rows.len() == 1 && dialog_rows.first().is_some_and(|r| r.key == "dialog_entry"));
        Ok(())
    })
    .await?
}
