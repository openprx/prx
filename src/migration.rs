//! Schema migration inspection CLI and legacy OpenClaw workspace memory importer.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use crate::config::Config;
use crate::memory::{self, Memory, MemoryCategory};
use crate::schema_migration;
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
struct ImportedRecord {
    record_key: String,
    body: String,
    bucket: MemoryCategory,
}

#[derive(Default, Debug)]
struct ImportCounters {
    sqlite_candidates: usize,
    markdown_candidates: usize,
    stored: usize,
    unchanged: usize,
    renamed: usize,
}

/// Dispatch `prx migrate` subcommands against `cfg`.
pub async fn handle_command(subcommand: crate::MigrateCommands, cfg: &Config) -> Result<()> {
    match subcommand {
        crate::MigrateCommands::Status => show_schema_migration_status(cfg),
        crate::MigrateCommands::Verify => verify_schema_migrations(cfg),
        crate::MigrateCommands::DryRun => dry_run_schema_migrations(cfg),
        crate::MigrateCommands::Plan { target_version } => plan_schema_migrations(cfg, &target_version),
        crate::MigrateCommands::Baseline => baseline_schema_migrations(cfg),
        crate::MigrateCommands::Openclaw { source, dry_run } => import_openclaw_workspace(cfg, source, dry_run).await,
    }
}

fn show_schema_migration_status(config: &Config) -> Result<()> {
    let report = schema_migration::inspect_configured_backend(config)?;
    print_schema_migration_status(&report);
    Ok(())
}

fn verify_schema_migrations(config: &Config) -> Result<()> {
    let report = schema_migration::inspect_configured_backend(config)?;
    println!(
        "Schema migration ledger verified: backend={} target={} applied={} pending={}",
        report.backend,
        report.target,
        report.status.applied.len(),
        report.status.pending.len()
    );
    Ok(())
}

fn dry_run_schema_migrations(config: &Config) -> Result<()> {
    let report = schema_migration::inspect_configured_backend(config)?;
    println!(
        "Dry run: schema migrations for backend={} target={}",
        report.backend, report.target
    );
    if report.status.pending.is_empty() {
        println!("No pending migrations.");
    } else {
        println!("Would apply ({}):", report.status.pending.len());
        for pending in &report.status.pending {
            println!("  {}  {}", pending.version, pending.name);
        }
    }
    Ok(())
}

fn plan_schema_migrations(config: &Config, target_version: &str) -> Result<()> {
    let target_version = target_version.trim();
    if target_version.is_empty() {
        bail!("--target-version must not be empty");
    }

    let report = schema_migration::inspect_configured_backend(config)?;
    let target_version = schema_migration::known_target_version(&report, target_version)?;

    let planned: Vec<&schema_migration::PendingMigration> = report
        .status
        .pending
        .iter()
        .filter(|pending| pending.version <= target_version)
        .collect();
    let deferred = report.status.pending.len() - planned.len();

    println!("Migration plan for backend={} target={}", report.backend, report.target);
    println!("Target version: {target_version}");
    if planned.is_empty() {
        println!("No pending migrations at or below the target version.");
    } else {
        println!("Would apply ({}):", planned.len());
        for pending in &planned {
            println!("  {}  {}", pending.version, pending.name);
        }
        println!("This is a read-only plan; backend startup owns migration application.");
    }
    if deferred > 0 {
        println!("Deferred (above target): {deferred}");
    }
    Ok(())
}

fn baseline_schema_migrations(config: &Config) -> Result<()> {
    let _ = config;
    bail!(
        "`prx migrate baseline` is disabled: the legacy synthetic schema_migrations ledger is read-only compatibility evidence; backend startup owns the authoritative memory_schema_migrations ledger"
    )
}

fn print_schema_migration_status(report: &schema_migration::MigrationReport) {
    println!("Backend: {}", report.backend);
    println!("Target: {}", report.target);
    println!("Authoritative applied ({}):", report.status.applied.len());
    if report.status.applied.is_empty() {
        println!("  <none>");
    } else {
        for record in &report.status.applied {
            println!(
                "  {}  {}  {}  checksum={}",
                record.version, record.name, record.applied_at, record.checksum
            );
        }
    }

    println!("Pending ({}):", report.status.pending.len());
    if report.status.pending.is_empty() {
        println!("  <none>");
    } else {
        for pending in &report.status.pending {
            println!("  {}  {}", pending.version, pending.name);
        }
    }

    if !report.status.legacy_applied.is_empty() {
        println!(
            "Legacy synthetic evidence (not authoritative) ({}):",
            report.status.legacy_applied.len()
        );
        for record in &report.status.legacy_applied {
            let duration = record
                .duration_ms
                .map(|duration_ms| format!("{duration_ms}ms"))
                .unwrap_or_else(|| "n/a".to_string());
            println!(
                "  {}  {}  {}  {}  {}  checksum={}",
                record.version, record.name, record.applied_at, record.applied_by, duration, record.checksum
            );
        }
    }
    if let Some(warning) = &report.status.legacy_warning {
        println!("Legacy synthetic evidence unreadable: {warning}");
    }
}

async fn import_openclaw_workspace(cfg: &Config, explicit_root: Option<PathBuf>, preview_only: bool) -> Result<()> {
    let origin_root = locate_openclaw_root(explicit_root)?;
    if !origin_root.exists() {
        return Err(anyhow!(
            "legacy OpenClaw workspace does not exist at {} (specify --source <dir>)",
            origin_root.display()
        ));
    }
    if refers_to_same_directory(&origin_root, &cfg.workspace_dir) {
        return Err(anyhow!(
            "refusing in-place migration when source and OpenPRX workspace resolve to the same directory"
        ));
    }

    let mut counters = ImportCounters::default();
    let records = load_legacy_records(&origin_root, &mut counters)?;
    if records.is_empty() {
        println!(
            "No legacy memory records discovered under {} (inspected memory/brain.db, MEMORY.md, and memory/*.md).",
            origin_root.display()
        );
    } else if preview_only {
        println!("OpenClaw import dry-run summary:");
        println!("  origin:    {}", origin_root.display());
        println!("  workspace: {}", cfg.workspace_dir.display());
        println!("  total:     {}", records.len());
        println!("  sqlite:    {}", counters.sqlite_candidates);
        println!("  markdown:  {}", counters.markdown_candidates);
    } else {
        if let Some(snapshot_dir) = backup_target_memory(&cfg.workspace_dir)? {
            println!("Pre-migration backup written to {}", snapshot_dir.display());
        }

        let store = open_destination_store(cfg)?;
        for (ordinal, item) in records.into_iter().enumerate() {
            let mut target_key = sanitize_record_key(&item.record_key, ordinal);
            let skip_store = if let Some(prior) = store.get(&target_key).await? {
                if prior.content.trim() == item.body.trim() {
                    counters.unchanged += 1;
                    true
                } else {
                    target_key = mint_disambiguated_key(store.as_ref(), &target_key).await?;
                    counters.renamed += 1;
                    false
                }
            } else {
                false
            };

            if !skip_store {
                store.store(&target_key, &item.body, item.bucket, None).await?;
                counters.stored += 1;
            }
        }

        println!("OpenClaw memory import finished:");
        println!("  origin:             {}", origin_root.display());
        println!("  workspace:          {}", cfg.workspace_dir.display());
        println!("  stored:             {}", counters.stored);
        println!("  unchanged_skipped:  {}", counters.unchanged);
        println!("  conflict_renames:   {}", counters.renamed);
        println!("  sqlite_candidates:  {}", counters.sqlite_candidates);
        println!("  markdown_candidates:{}", counters.markdown_candidates);
    }
    Ok(())
}

fn open_destination_store(cfg: &Config) -> Result<Box<dyn Memory>> {
    memory::create_memory_for_migration(&cfg.memory.backend, &cfg.workspace_dir)
}

fn load_legacy_records(origin_root: &Path, counters: &mut ImportCounters) -> Result<Vec<ImportedRecord>> {
    let legacy_db = origin_root.join("memory").join("brain.db");
    let db_rows = read_openclaw_sqlite_entries(&legacy_db)?;
    counters.sqlite_candidates = db_rows.len();

    let md_rows = collect_markdown_records(origin_root)?;
    counters.markdown_candidates = md_rows.len();

    let mut deduped = Vec::with_capacity(db_rows.len().saturating_add(md_rows.len()));
    let mut fingerprints = HashSet::new();
    for item in db_rows.into_iter().chain(md_rows) {
        let token = format!("{}\x1f{}\x1f{}", item.record_key, item.bucket, item.body);
        if fingerprints.insert(token) {
            deduped.push(item);
        }
    }
    Ok(deduped)
}

fn read_openclaw_sqlite_entries(db_path: &Path) -> Result<Vec<ImportedRecord>> {
    let mut collected = Vec::new();
    if !db_path.is_file() {
        return Ok(collected);
    }

    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("unable to open legacy SQLite store at {}", db_path.display()))?;

    let mut table_probe =
        conn.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'memories' LIMIT 1")?;
    let has_memories_table = table_probe
        .query_row([], |row| row.get::<_, i64>(0))
        .optional()?
        .is_some();
    if !has_memories_table {
        return Ok(collected);
    }

    let schema_cols = query_memories_columns(&conn)?;
    let key_projection = first_matching_column(&schema_cols, &["key", "id", "name"]).unwrap_or("CAST(rowid AS TEXT)");
    let Some(body_projection) = first_matching_column(&schema_cols, &["content", "value", "text", "memory"]) else {
        return Err(anyhow!(
            "legacy memories table lacks a recognized text column (content/value/text/memory)"
        ));
    };
    let kind_projection = first_matching_column(&schema_cols, &["category", "kind", "type"]).unwrap_or("'core'");

    let query = format!("SELECT {key_projection}, {body_projection}, {kind_projection} FROM memories");
    let mut statement = conn.prepare(&query)?;
    let mut cursor = statement.query([])?;

    let mut serial = 0usize;
    while let Some(row) = cursor.next()? {
        let raw_body = row.get::<_, String>(1).unwrap_or_default();
        let trimmed_body = raw_body.trim();
        if !trimmed_body.is_empty() {
            let raw_key = row
                .get::<_, String>(0)
                .unwrap_or_else(|_| format!("openclaw_sqlite_{serial}"));
            let raw_kind = row.get::<_, String>(2).unwrap_or_else(|_| "core".to_owned());

            collected.push(ImportedRecord {
                record_key: sanitize_record_key(&raw_key, serial),
                body: trimmed_body.to_owned(),
                bucket: classify_category(&raw_kind),
            });
            serial += 1;
        }
    }
    Ok(collected)
}

fn query_memories_columns(conn: &rusqlite::Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("PRAGMA table_info(memories)")?;
    let mapped = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let mut names = Vec::new();
    for item in mapped {
        names.push(item?.to_ascii_lowercase());
    }
    Ok(names)
}

fn first_matching_column<'a>(present: &[String], preferred: &[&'a str]) -> Option<&'a str> {
    preferred
        .iter()
        .copied()
        .find(|candidate| present.iter().any(|col| col == candidate))
}

fn collect_markdown_records(origin_root: &Path) -> Result<Vec<ImportedRecord>> {
    let mut out = Vec::new();

    let root_notes = origin_root.join("MEMORY.md");
    if root_notes.is_file() {
        let raw = fs::read_to_string(&root_notes)?;
        out.extend(scan_markdown_lines(&raw, &MemoryCategory::Core, "openclaw_core"));
    }

    let notes_subdir = origin_root.join("memory");
    if notes_subdir.is_dir() {
        let mut md_paths: Vec<PathBuf> = Vec::new();
        for dir_entry in fs::read_dir(&notes_subdir)? {
            let candidate = dir_entry?.path();
            if candidate.extension().and_then(|os| os.to_str()) == Some("md") {
                md_paths.push(candidate);
            }
        }
        md_paths.sort();
        for md_path in md_paths {
            let raw = fs::read_to_string(&md_path)?;
            let prefix = md_path
                .file_stem()
                .and_then(|os| os.to_str())
                .unwrap_or("openclaw_daily");
            out.extend(scan_markdown_lines(&raw, &MemoryCategory::Daily, prefix));
        }
    }

    Ok(out)
}

fn scan_markdown_lines(markdown: &str, category: &MemoryCategory, key_stem: &str) -> Vec<ImportedRecord> {
    let mut items = Vec::new();
    for (line_no, raw_line) in markdown.lines().enumerate() {
        let clean = raw_line.trim();
        if !clean.is_empty() && !clean.starts_with('#') {
            let unbulleted = clean.strip_prefix("- ").unwrap_or(clean).trim();
            if !unbulleted.is_empty() {
                let (record_key, body) = match split_bold_kv(unbulleted) {
                    Some((label, val)) => (sanitize_record_key(label, line_no), val.to_owned()),
                    None => (format!("openclaw_{key_stem}_{}", line_no + 1), unbulleted.to_owned()),
                };
                items.push(ImportedRecord {
                    record_key,
                    body,
                    bucket: category.clone(),
                });
            }
        }
    }
    items
}

fn split_bold_kv(text: &str) -> Option<(&str, &str)> {
    let after_open = text.strip_prefix("**")?;
    let (raw_key, raw_val) = after_open.split_once("**:")?;
    let key = raw_key.trim();
    let val = raw_val.trim();
    if key.is_empty() || val.is_empty() {
        None
    } else {
        Some((key, val))
    }
}

fn classify_category(label: &str) -> MemoryCategory {
    let normalized = label.trim();
    if normalized.is_empty() || normalized.eq_ignore_ascii_case("core") {
        MemoryCategory::Core
    } else if normalized.eq_ignore_ascii_case("daily") {
        MemoryCategory::Daily
    } else if normalized.eq_ignore_ascii_case("conversation") {
        MemoryCategory::Conversation
    } else {
        MemoryCategory::Custom(normalized.to_ascii_lowercase())
    }
}

fn sanitize_record_key(raw: &str, ordinal: usize) -> String {
    let clean = raw.trim();
    if clean.is_empty() {
        format!("openclaw_{ordinal}")
    } else {
        clean.to_owned()
    }
}

async fn mint_disambiguated_key(store: &dyn Memory, stem: &str) -> Result<String> {
    for suffix in 1..=10_000_u32 {
        let disambiguated = format!("{stem}__openclaw_{suffix}");
        if store.get(&disambiguated).await?.is_none() {
            return Ok(disambiguated);
        }
    }
    Err(anyhow!("exhausted conflict suffix space while importing key '{stem}'"))
}

fn locate_openclaw_root(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        return Ok(dir);
    }
    let home_dir = crate::config::user_home_dir().context("unable to resolve user home directory")?;
    Ok(home_dir.join(".openclaw/workspace"))
}

fn refers_to_same_directory(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(canon_l), Ok(canon_r)) => canon_l == canon_r,
        _ => left == right,
    }
}

pub(crate) fn backup_target_memory(workspace_dir: &Path) -> Result<Option<PathBuf>> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let archive_dir = workspace_dir
        .join("memory/migrations")
        .join(format!("openclaw-{stamp}"));

    let database = workspace_dir.join("memory").join("brain.db");
    if database.exists() {
        memory::SqliteMemory::backup_file_with(&database, &archive_dir.join("brain.db"), &|staging| {
            copy_notes(workspace_dir, staging).map(drop)
        })?;
        return Ok(Some(archive_dir));
    }

    fs::create_dir_all(&archive_dir)?;
    if copy_notes(workspace_dir, &archive_dir)? {
        return Ok(Some(archive_dir));
    }
    let _ = fs::remove_dir_all(&archive_dir);
    Ok(None)
}

/// Copy `MEMORY.md` and the daily notes into `destination`, each fsynced.
fn copy_notes(workspace_dir: &Path, destination: &Path) -> Result<bool> {
    let copy = |source: &Path, target: PathBuf| -> Result<()> {
        fs::copy(source, &target)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        }
        fs::File::open(&target)?.sync_all()?;
        Ok(())
    };

    let mut wrote_files = false;
    let root_md = workspace_dir.join("MEMORY.md");
    if root_md.is_file() {
        copy(&root_md, destination.join("MEMORY.md"))?;
        wrote_files = true;
    }

    let mem_subdir = workspace_dir.join("memory");
    if mem_subdir.is_dir() {
        let daily_dest = destination.join("daily");
        for entry in fs::read_dir(&mem_subdir)? {
            let item_path = entry?.path();
            if item_path.extension().and_then(|os| os.to_str()) == Some("md")
                && let Some(filename) = item_path.file_name()
            {
                fs::create_dir_all(&daily_dest)?;
                copy(&item_path, daily_dest.join(filename))?;
                wrote_files = true;
            }
        }
        if daily_dest.exists() {
            fs::File::open(&daily_dest)?.sync_all()?;
        }
    }
    Ok(wrote_files)
}

#[cfg(test)] // unit-test module
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::memory::SqliteMemory;
    use rusqlite::params;
    use tempfile::TempDir;

    fn sqlite_workspace_config(root: &Path) -> Config {
        let mut cfg = Config::default();
        cfg.workspace_dir = root.to_path_buf();
        cfg.config_path = root.join("config.toml");
        cfg.memory.backend = "sqlite".to_owned();
        cfg
    }

    fn seed_sqlite_memories(conn: &rusqlite::Connection, ddl: &str, rows: &[(&str, &str, &str)]) {
        conn.execute_batch(ddl).expect("test: initialize legacy memories table");
        let col_list = ddl
            .split_once('(')
            .and_then(|(_, tail)| tail.split_once(')'))
            .map(|(inside, _)| {
                inside
                    .split(',')
                    .filter_map(|part| part.split_whitespace().next())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .expect("test: extract column names");
        let insert_sql = format!("INSERT INTO memories ({col_list}) VALUES (?1, ?2, ?3)");
        for &(c0, c1, c2) in rows {
            conn.execute(&insert_sql, params![c0, c1, c2])
                .expect("test: seed legacy row");
        }
    }

    #[cfg_attr(test, test)]
    fn markdown_scanner_handles_structured_and_plain_lines() {
        assert_eq!(
            split_bold_kv("**editor_mode**: helix"),
            Some(("editor_mode", "helix")),
            "bold key-value line should split cleanly"
        );
        assert!(split_bold_kv("****:val").is_none(), "empty bold key must be rejected");
        assert!(
            split_bold_kv("**key**:   ").is_none(),
            "empty bold value must be rejected"
        );
        assert!(
            split_bold_kv("key: val").is_none(),
            "unbolded line must fall back to plain text"
        );

        let parsed = scan_markdown_lines("# Heading\n\n- unstructured note\n", &MemoryCategory::Core, "core");
        assert_eq!(parsed.len(), 1, "only non-heading bullet line should import");
        assert!(
            parsed[0].record_key.starts_with("openclaw_core_"),
            "generated key must carry stem prefix"
        );
        assert_eq!(parsed[0].body, "unstructured note");
    }

    #[cfg_attr(test, test)]
    fn category_and_key_normalization_cover_edge_cases() {
        assert_eq!(classify_category(""), MemoryCategory::Core);
        assert_eq!(classify_category("CORE"), MemoryCategory::Core);
        assert_eq!(classify_category("Daily"), MemoryCategory::Daily);
        assert_eq!(classify_category("CONVERSATION"), MemoryCategory::Conversation);
        let expected_custom = MemoryCategory::Custom("domain_tag".to_owned());
        assert_eq!(classify_category("domain_tag"), expected_custom);

        assert_eq!(sanitize_record_key("   ", 7), "openclaw_7");
        assert_eq!(sanitize_record_key("  topic_a ", 0), "topic_a");
    }

    #[cfg_attr(test, test)]
    pub(super) fn sqlite_reader_supports_legacy_value_column() {
        let tmp = TempDir::new().expect("test: temp dir");
        let db_path = tmp.path().join("brain.db");
        let conn = Connection::open(&db_path).unwrap();
        seed_sqlite_memories(
            &conn,
            "CREATE TABLE memories (key TEXT, value TEXT, type TEXT);",
            &[("k_legacy", "v_legacy", "daily")],
        );

        let imported = read_openclaw_sqlite_entries(&db_path).expect("test: read legacy sqlite");
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].record_key, "k_legacy");
        assert_eq!(imported[0].body, "v_legacy");
        assert_eq!(imported[0].bucket, MemoryCategory::Daily);
    }

    #[cfg_attr(test, tokio::test)]
    pub(super) async fn migration_skips_empty_content() {
        let tmp = TempDir::new().expect("test: temp dir");
        let db_path = tmp.path().join("brain.db");
        let conn = Connection::open(&db_path).unwrap();
        seed_sqlite_memories(
            &conn,
            "CREATE TABLE memories (key TEXT, content TEXT, category TEXT);",
            &[("blank", "   \n\t ", "core")],
        );

        let imported = read_openclaw_sqlite_entries(&db_path).expect("test: read sqlite");
        assert!(imported.is_empty(), "whitespace-only rows must not import");
    }

    #[cfg_attr(test, tokio::test)]
    pub(super) async fn migration_renames_conflicting_key() {
        let origin = TempDir::new().expect("test: origin dir");
        let dest = TempDir::new().expect("test: dest dir");

        let dest_store = SqliteMemory::new(dest.path()).expect("test: open dest sqlite");
        let seed_fut = dest_store.store("shared_key", "current_prx_payload", MemoryCategory::Core, None);
        seed_fut.await.expect("test: seed dest key");

        let origin_mem = origin.path().join("memory");
        fs::create_dir_all(&origin_mem).expect("test: create origin memory dir");
        let source_db = origin_mem.join("brain.db");
        let conn = Connection::open(&source_db).unwrap();
        seed_sqlite_memories(
            &conn,
            "CREATE TABLE memories (key TEXT, content TEXT, category TEXT);",
            &[("shared_key", "legacy_openclaw_payload", "core")],
        );

        let cfg = sqlite_workspace_config(dest.path());
        let run_fut = import_openclaw_workspace(&cfg, Some(origin.path().to_path_buf()), false);
        run_fut.await.expect("test: run migration");

        let stored = dest_store.list(None, None).await.expect("test: list dest");
        let has_current = stored
            .iter()
            .any(|e| e.key == "shared_key" && e.content == "current_prx_payload");
        let has_renamed = stored
            .iter()
            .any(|e| e.key.starts_with("shared_key__openclaw_") && e.content == "legacy_openclaw_payload");
        let both_present = has_current && has_renamed;
        assert!(both_present, "existing and disambiguated keys required");
    }

    #[cfg_attr(test, tokio::test)]
    pub(super) async fn dry_run_does_not_write() {
        let origin = TempDir::new().expect("test: origin dir");
        let dest = TempDir::new().expect("test: dest dir");
        let origin_mem = origin.path().join("memory");
        fs::create_dir_all(&origin_mem).expect("test: create origin memory dir");

        let source_db = origin_mem.join("brain.db");
        let conn = Connection::open(&source_db).unwrap();
        seed_sqlite_memories(
            &conn,
            "CREATE TABLE memories (key TEXT, content TEXT, category TEXT);",
            &[("preview_key", "preview_body", "core")],
        );

        let cfg = sqlite_workspace_config(dest.path());
        let run_fut = import_openclaw_workspace(&cfg, Some(origin.path().to_path_buf()), true);
        run_fut.await.expect("test: dry-run migration");

        let dest_store = SqliteMemory::new(dest.path()).expect("test: open dest sqlite");
        let row_total = dest_store.count().await.expect("test: count dest");
        assert!(row_total == 0, "dry-run must leave destination database empty");
    }

    #[cfg_attr(test, test)]
    fn destination_store_rejects_disabled_persistence_and_backup_handles_empty_workspace() {
        let tmp = TempDir::new().expect("test: temp dir");
        let empty_backup = backup_target_memory(tmp.path()).expect("test: backup empty");
        assert!(empty_backup.is_none(), "empty workspace has nothing to archive");

        let mut cfg = sqlite_workspace_config(tmp.path());
        cfg.memory.backend = "none".to_owned();
        let err_msg = match open_destination_store(&cfg) {
            Ok(_) => panic!("test: backend=none must be refused"),
            Err(err) => err.to_string(),
        };
        let refuses_none = err_msg.contains("disables persistence");
        assert!(refuses_none, "none backend must be refused: {err_msg}");

        let _seeded = SqliteMemory::new(tmp.path()).expect("test: seed brain.db");
        let archive = backup_target_memory(tmp.path())
            .expect("test: backup seeded workspace")
            .expect("test: archive path returned");
        assert!(archive.is_dir() && archive.to_string_lossy().contains("openclaw-"));
    }
}
