//! Path-independent workspace identity stored in `<workspace_dir>/memory/workspace-id`.
//!
//! A workspace's rows across SQLite tables (`agent_incarnations`, `memories`,
//! `message_events`, `recovery_attestations`, cron, Xin, and related ledgers)
//! are scoped by `workspace_id`. Storing that identifier inside the state
//! directory instead of deriving it from the filesystem path allows moving,
//! copying, or restoring a state directory without breaking ownership checks or
//! integrity chains.

use std::collections::{BTreeSet, HashMap};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

/// Filename inside `<workspace_dir>/memory/`.
pub const WORKSPACE_ID_FILENAME: &str = "workspace-id";

const MAX_WORKSPACE_ID_BYTES: usize = 512;
const MAX_WORKSPACE_ID_FILE_BYTES: usize = MAX_WORKSPACE_ID_BYTES + 2;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

static LOGGED_READ_ONLY_MINT: AtomicBool = AtomicBool::new(false);

/// Controls whether identity resolution may create the identity file on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    /// Persist an adopted or newly minted identity atomically when the file is absent.
    Write,
    /// Never write to disk; adopt from the store or mint an ephemeral in-memory value.
    ReadOnly,
}

/// Errors produced while resolving, persisting, or cross-checking a workspace identity.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceIdentityError {
    #[error("invalid workspace identity file {}: {reason}", path.display())]
    InvalidFile { path: PathBuf, reason: &'static str },

    #[error(
        "workspace identity is ambiguous: candidates {}; write the one to keep into {}",
        candidates.join(", "),
        file.display()
    )]
    Ambiguous { candidates: Vec<String>, file: PathBuf },

    #[error(
        "store belongs to workspace identity {expected}, but {} says {found}; write {expected} into {} to continue this store",
        file.display(),
        file.display()
    )]
    StoreMismatch {
        expected: String,
        file: PathBuf,
        found: String,
    },

    #[error(
        "store belongs to workspace identities {}, but {} says {found}; write one of them into {} to continue this store",
        expected.join(", "),
        file.display(),
        file.display()
    )]
    StoreMismatchMultiple {
        expected: Vec<String>,
        file: PathBuf,
        found: String,
    },

    #[error("failed to access workspace identity path {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to inspect memory store {}: {source}", path.display())]
    Sqlite {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
}

/// Return `<workspace_dir>/memory/workspace-id`.
#[must_use]
pub fn identity_file_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("memory").join(WORKSPACE_ID_FILENAME)
}

/// Return `<workspace_dir>/memory/brain.db`.
#[must_use]
pub fn brain_db_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("memory").join("brain.db")
}

/// Mint a fresh workspace identifier (`ws-` + lowercase hyphenated UUID v4).
#[must_use]
pub fn mint_workspace_id() -> String {
    format!("ws-{}", uuid::Uuid::new_v4())
}

/// Resolve the workspace identity for `workspace_dir`.
///
/// Resolution order:
/// 1. Existing valid `<workspace_dir>/memory/workspace-id`.
/// 2. Adoption from existing `<workspace_dir>/memory/brain.db`.
/// 3. Freshly minted `ws-<uuid-v4>`.
///
/// In [`ResolveMode::Write`], an adopted or minted value is persisted once via
/// [`write_once`]; concurrent first starts converge on the winning file. In
/// [`ResolveMode::ReadOnly`], nothing is written and a minted value is logged
/// once at INFO.
pub fn resolve(workspace_dir: &Path, mode: ResolveMode) -> Result<String, WorkspaceIdentityError> {
    let id_path = identity_file_path(workspace_dir);
    if let Some(existing) = read_existing_file(&id_path)? {
        return Ok(existing);
    }

    let db_path = brain_db_path(workspace_dir);
    let (candidate, minted) =
        adopt_from_store(&db_path)?.map_or_else(|| (mint_workspace_id(), true), |adopted| (adopted, false));

    match mode {
        ResolveMode::Write => write_once(&id_path, &candidate),
        ResolveMode::ReadOnly => {
            if minted && !LOGGED_READ_ONLY_MINT.swap(true, Ordering::Relaxed) {
                tracing::info!("workspace identity not stored yet (read-only load)");
            }
            Ok(candidate)
        }
    }
}

/// Inspect `db` read-only and adopt an existing workspace identity when present.
///
/// Candidates are the union of distinct non-NULL `workspace_id` values from
/// `agent_incarnations WHERE agent_key = 'm'` and `memories` (missing tables
/// contribute an empty set). When multiple candidates exist, the one with the
/// most rows in `memories` wins; a tie fails with
/// [`WorkspaceIdentityError::Ambiguous`].
pub fn adopt_from_store(db: &Path) -> Result<Option<String>, WorkspaceIdentityError> {
    let Some(conn) = open_store_read_only(db)? else {
        return Ok(None);
    };

    let mut candidates = query_distinct_workspace_ids(
        &conn,
        "SELECT DISTINCT workspace_id FROM agent_incarnations WHERE agent_key = 'm' AND workspace_id IS NOT NULL",
        db,
    )?;
    candidates.extend(query_distinct_workspace_ids(
        &conn,
        "SELECT DISTINCT workspace_id FROM memories WHERE workspace_id IS NOT NULL",
        db,
    )?);

    if candidates.is_empty() {
        return Ok(None);
    }
    if candidates.len() == 1 {
        return Ok(candidates.into_iter().next());
    }

    let counts = query_memory_counts(&conn, db)?;
    let max_count = candidates
        .iter()
        .map(|candidate| counts.get(candidate).copied().unwrap_or(0))
        .max()
        .unwrap_or(0);
    let tied: Vec<String> = candidates
        .into_iter()
        .filter(|candidate| counts.get(candidate).copied().unwrap_or(0) == max_count)
        .collect();

    if tied.len() == 1 {
        return Ok(tied.into_iter().next());
    }

    Err(WorkspaceIdentityError::Ambiguous {
        candidates: tied,
        file: identity_file_beside_db(db),
    })
}

/// Persist `value` into `path` atomically without overwriting an existing file.
///
/// Writes to a `0600` temp file in the same directory, fsyncs it, and links it
/// into place with `hard_link`. If another process created `path` first
/// (`AlreadyExists`), reads and returns the existing file's value so concurrent
/// first starts converge on one identity.
pub fn write_once(path: &Path, value: &str) -> Result<String, WorkspaceIdentityError> {
    let validated = validate_value(value).map_err(|reason| WorkspaceIdentityError::InvalidFile {
        path: path.to_path_buf(),
        reason,
    })?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    reject_symlink(parent)?;
    reject_symlink(path)?;
    crate::util::create_private_dir_all(parent).map_err(|source| WorkspaceIdentityError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    reject_symlink(parent)?;
    reject_symlink(path)?;

    let tmp_name = format!(
        ".{WORKSPACE_ID_FILENAME}.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    );
    let tmp_path = parent.join(tmp_name);

    let write_result = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp_path)?;
        file.write_all(validated.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(source) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(WorkspaceIdentityError::Io { path: tmp_path, source });
    }

    let link_result = std::fs::hard_link(&tmp_path, path);
    let _ = std::fs::remove_file(&tmp_path);

    match link_result {
        Ok(()) => {
            #[cfg(unix)]
            if let Ok(dir_file) = std::fs::File::open(parent) {
                let _ = dir_file.sync_all();
            }
            Ok(validated)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            read_existing_file(path)?.ok_or_else(|| WorkspaceIdentityError::InvalidFile {
                path: path.to_path_buf(),
                reason: "file disappeared after concurrent creation",
            })
        }
        Err(source) => Err(WorkspaceIdentityError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Integrity check run once per start in write mode: when `db` already holds
/// Main incarnations (`agent_key = 'm'`), at least one must carry `value`.
pub fn cross_check(db: &Path, value: &str) -> Result<(), WorkspaceIdentityError> {
    let Some(conn) = open_store_read_only(db)? else {
        return Ok(());
    };
    let main_ids = query_distinct_workspace_ids(
        &conn,
        "SELECT DISTINCT workspace_id FROM agent_incarnations WHERE agent_key = 'm' AND workspace_id IS NOT NULL",
        db,
    )?;
    if main_ids.is_empty() || main_ids.contains(value) {
        return Ok(());
    }

    let file = identity_file_beside_db(db);
    if main_ids.len() == 1 {
        let expected = main_ids.into_iter().next().unwrap_or_default();
        return Err(WorkspaceIdentityError::StoreMismatch {
            expected,
            file,
            found: value.to_owned(),
        });
    }

    Err(WorkspaceIdentityError::StoreMismatchMultiple {
        expected: main_ids.into_iter().collect(),
        file,
        found: value.to_owned(),
    })
}

fn identity_file_beside_db(db: &Path) -> PathBuf {
    db.parent().map_or_else(
        || PathBuf::from(WORKSPACE_ID_FILENAME),
        |dir| dir.join(WORKSPACE_ID_FILENAME),
    )
}

fn validate_value(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("value is empty");
    }
    if trimmed.len() > MAX_WORKSPACE_ID_BYTES {
        return Err("value exceeds 512 bytes");
    }
    if trimmed.contains('\0') {
        return Err("value contains NUL byte");
    }
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return Err("value contains newline");
    }
    Ok(trimmed.to_owned())
}

fn reject_symlink(path: &Path) -> Result<(), WorkspaceIdentityError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(WorkspaceIdentityError::InvalidFile {
            path: path.to_path_buf(),
            reason: "symlink is not permitted",
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(WorkspaceIdentityError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn read_existing_file(path: &Path) -> Result<Option<String>, WorkspaceIdentityError> {
    if let Some(parent) = path.parent() {
        reject_symlink(parent)?;
    }
    reject_symlink(path)?;

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
            return Err(WorkspaceIdentityError::InvalidFile {
                path: path.to_path_buf(),
                reason: "symlink is not permitted",
            });
        }
        Err(source) => {
            return Err(WorkspaceIdentityError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let metadata = file.metadata().map_err(|source| WorkspaceIdentityError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(WorkspaceIdentityError::InvalidFile {
            path: path.to_path_buf(),
            reason: "not a regular file",
        });
    }

    let read_limit = u64::try_from(MAX_WORKSPACE_ID_FILE_BYTES.saturating_add(1)).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|source| WorkspaceIdentityError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if bytes.len() > MAX_WORKSPACE_ID_FILE_BYTES {
        return Err(WorkspaceIdentityError::InvalidFile {
            path: path.to_path_buf(),
            reason: "file exceeds maximum size",
        });
    }

    let text = String::from_utf8(bytes).map_err(|_| WorkspaceIdentityError::InvalidFile {
        path: path.to_path_buf(),
        reason: "file is not valid UTF-8",
    })?;
    let validated = validate_value(&text).map_err(|reason| WorkspaceIdentityError::InvalidFile {
        path: path.to_path_buf(),
        reason,
    })?;
    Ok(Some(validated))
}

fn open_store_read_only(db: &Path) -> Result<Option<Connection>, WorkspaceIdentityError> {
    if !db.is_file() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|source| {
        WorkspaceIdentityError::Sqlite {
            path: db.to_path_buf(),
            source,
        }
    })?;
    conn.busy_timeout(SQLITE_BUSY_TIMEOUT)
        .map_err(|source| WorkspaceIdentityError::Sqlite {
            path: db.to_path_buf(),
            source,
        })?;
    Ok(Some(conn))
}

fn is_missing_table(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(_, Some(message)) if message.contains("no such table")
    )
}

fn query_distinct_workspace_ids(
    conn: &Connection,
    sql: &str,
    db: &Path,
) -> Result<BTreeSet<String>, WorkspaceIdentityError> {
    let mut stmt = match conn.prepare(sql) {
        Ok(stmt) => stmt,
        Err(err) if is_missing_table(&err) => return Ok(BTreeSet::new()),
        Err(source) => {
            return Err(WorkspaceIdentityError::Sqlite {
                path: db.to_path_buf(),
                source,
            });
        }
    };
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|source| WorkspaceIdentityError::Sqlite {
            path: db.to_path_buf(),
            source,
        })?;

    let mut ids = BTreeSet::new();
    for row in rows {
        let value = row.map_err(|source| WorkspaceIdentityError::Sqlite {
            path: db.to_path_buf(),
            source,
        })?;
        if let Ok(valid) = validate_value(&value) {
            ids.insert(valid);
        }
    }
    Ok(ids)
}

fn query_memory_counts(conn: &Connection, db: &Path) -> Result<HashMap<String, i64>, WorkspaceIdentityError> {
    let mut stmt = match conn
        .prepare("SELECT workspace_id, COUNT(*) FROM memories WHERE workspace_id IS NOT NULL GROUP BY workspace_id")
    {
        Ok(stmt) => stmt,
        Err(err) if is_missing_table(&err) => return Ok(HashMap::new()),
        Err(source) => {
            return Err(WorkspaceIdentityError::Sqlite {
                path: db.to_path_buf(),
                source,
            });
        }
    };
    let rows = stmt
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
        .map_err(|source| WorkspaceIdentityError::Sqlite {
            path: db.to_path_buf(),
            source,
        })?;

    let mut counts = HashMap::new();
    for row in rows {
        let (workspace_id, count) = row.map_err(|source| WorkspaceIdentityError::Sqlite {
            path: db.to_path_buf(),
            source,
        })?;
        if let Ok(valid) = validate_value(&workspace_id) {
            *counts.entry(valid).or_insert(0) += count;
        }
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_store(workspace: &Path) -> Connection {
        let db = brain_db_path(workspace);
        if let Some(parent) = db.parent() {
            std::fs::create_dir_all(parent).expect("test: create memory dir");
        }
        let conn = Connection::open(&db).expect("test: open brain.db");
        conn.execute_batch(
            "CREATE TABLE agent_incarnations (
                workspace_id TEXT NOT NULL,
                owner_id TEXT NOT NULL,
                agent_key TEXT NOT NULL,
                incarnation TEXT NOT NULL,
                state TEXT NOT NULL,
                config_revision TEXT NOT NULL
            );
            CREATE TABLE memories (
                id TEXT PRIMARY KEY,
                workspace_id TEXT
            );",
        )
        .expect("test: create tables");
        conn
    }

    #[test]
    fn fresh_write_mints_uuid_and_sets_mode_0600() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let id = resolve(dir.path(), ResolveMode::Write).expect("test: resolve");
        assert!(id.starts_with("ws-"));
        assert!(uuid::Uuid::parse_str(id.trim_start_matches("ws-")).is_ok());

        let file = identity_file_path(dir.path());
        assert_eq!(std::fs::read_to_string(&file).expect("test: read").trim(), id);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&file).expect("test: meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Subsequent resolves return the exact same stored value.
        let again = resolve(dir.path(), ResolveMode::Write).expect("test: resolve again");
        assert_eq!(again, id);
    }

    #[test]
    fn read_only_never_creates_file_or_memory_dir() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let id = resolve(dir.path(), ResolveMode::ReadOnly).expect("test: read-only resolve");
        assert!(id.starts_with("ws-"));
        assert!(!identity_file_path(dir.path()).exists());
        assert!(!dir.path().join("memory").exists());
    }

    #[test]
    fn adopts_single_candidate_from_existing_store() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let conn = create_store(dir.path());
        conn.execute(
            "INSERT INTO agent_incarnations VALUES ('/old/path/workspace', 'owner:x', 'm', 'inc-1', 'active', 'rev')",
            [],
        )
        .expect("test: insert incarnation");
        drop(conn);

        let id = resolve(dir.path(), ResolveMode::Write).expect("test: adopt");
        assert_eq!(id, "/old/path/workspace");
        assert_eq!(
            std::fs::read_to_string(identity_file_path(dir.path()))
                .expect("test: read")
                .trim(),
            "/old/path/workspace"
        );
    }

    #[test]
    fn adopts_candidate_with_most_memories_on_multi_candidate_store() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let conn = create_store(dir.path());
        conn.execute(
            "INSERT INTO agent_incarnations VALUES ('/origin/ws', 'o1', 'm', 'i1', 'active', 'r')",
            [],
        )
        .expect("test: insert origin");
        conn.execute(
            "INSERT INTO agent_incarnations VALUES ('/copy/ws', 'o2', 'm', 'i2', 'active', 'r')",
            [],
        )
        .expect("test: insert copy");
        conn.execute("INSERT INTO memories VALUES ('m1', '/origin/ws')", [])
            .expect("test: m1");
        conn.execute("INSERT INTO memories VALUES ('m2', '/origin/ws')", [])
            .expect("test: m2");
        conn.execute("INSERT INTO memories VALUES ('m3', '/copy/ws')", [])
            .expect("test: m3");
        drop(conn);

        let id = resolve(dir.path(), ResolveMode::Write).expect("test: adopt majority");
        assert_eq!(id, "/origin/ws");
    }

    #[test]
    fn ambiguous_tie_fails_without_writing_file() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let conn = create_store(dir.path());
        conn.execute(
            "INSERT INTO agent_incarnations VALUES ('/ws-a', 'o1', 'm', 'i1', 'active', 'r')",
            [],
        )
        .expect("test: insert a");
        conn.execute(
            "INSERT INTO agent_incarnations VALUES ('/ws-b', 'o2', 'm', 'i2', 'active', 'r')",
            [],
        )
        .expect("test: insert b");
        conn.execute("INSERT INTO memories VALUES ('m1', '/ws-a')", [])
            .expect("test: m1");
        conn.execute("INSERT INTO memories VALUES ('m2', '/ws-b')", [])
            .expect("test: m2");
        drop(conn);

        let err = resolve(dir.path(), ResolveMode::Write).expect_err("test: tie must fail");
        let msg = err.to_string();
        assert!(msg.contains("workspace identity is ambiguous: candidates /ws-a, /ws-b; write the one to keep into"));
        assert!(!identity_file_path(dir.path()).exists());
    }

    #[test]
    fn cross_check_rejects_mismatched_file_and_names_stored_identity() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let conn = create_store(dir.path());
        conn.execute(
            "INSERT INTO agent_incarnations VALUES ('ws-stored', 'o1', 'm', 'i1', 'active', 'r')",
            [],
        )
        .expect("test: insert");
        drop(conn);

        let id_path = identity_file_path(dir.path());
        std::fs::write(&id_path, "ws-wrong\n").expect("test: write wrong id");

        let err = cross_check(&brain_db_path(dir.path()), "ws-wrong").expect_err("test: mismatch");
        let msg = err.to_string();
        assert!(msg.contains("store belongs to workspace identity ws-stored"));
        assert!(msg.contains("says ws-wrong"));
        assert!(msg.contains("write ws-stored into"));
    }

    #[test]
    fn write_once_converges_when_file_already_exists() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let id_path = identity_file_path(dir.path());
        let first = write_once(&id_path, "ws-winner").expect("test: first write");
        let second = write_once(&id_path, "ws-loser").expect("test: second write");
        assert_eq!(first, "ws-winner");
        assert_eq!(second, "ws-winner");
    }

    #[test]
    fn invalid_file_is_refused() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let id_path = identity_file_path(dir.path());
        std::fs::create_dir_all(id_path.parent().expect("test: parent")).expect("test: mkdir");
        std::fs::write(&id_path, "line1\nline2\n").expect("test: write invalid");

        let err = resolve(dir.path(), ResolveMode::Write).expect_err("test: multiline rejected");
        assert!(err.to_string().contains("contains newline"));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_workspace_id_file_is_refused_on_read_and_write() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let workspace = dir.path().join("workspace");
        let memory_dir = workspace.join("memory");
        std::fs::create_dir_all(&memory_dir).expect("test: mkdir memory");

        let outside = dir.path().join("outside-id");
        std::fs::write(&outside, "ws-outside\n").expect("test: write outside");
        let id_path = identity_file_path(&workspace);
        std::os::unix::fs::symlink(&outside, &id_path).expect("test: symlink file");

        let read_err = resolve(&workspace, ResolveMode::ReadOnly).expect_err("test: read symlink refused");
        assert!(read_err.to_string().contains("symlink"), "{read_err}");

        let write_err = resolve(&workspace, ResolveMode::Write).expect_err("test: write symlink refused");
        assert!(write_err.to_string().contains("symlink"), "{write_err}");

        let direct_err = write_once(&id_path, "ws-new").expect_err("test: write_once symlink refused");
        assert!(direct_err.to_string().contains("symlink"), "{direct_err}");

        assert_eq!(
            std::fs::read_to_string(&outside).expect("test: read outside"),
            "ws-outside\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_memory_dir_is_refused_on_read_and_write() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let workspace = dir.path().join("workspace");
        let outside_dir = dir.path().join("outside-memory");
        std::fs::create_dir_all(&workspace).expect("test: mkdir workspace");
        std::fs::create_dir_all(&outside_dir).expect("test: mkdir outside");
        std::fs::write(outside_dir.join(WORKSPACE_ID_FILENAME), "ws-outside\n").expect("test: write outside id");
        std::os::unix::fs::symlink(&outside_dir, workspace.join("memory")).expect("test: symlink memory dir");

        let read_err = resolve(&workspace, ResolveMode::ReadOnly).expect_err("test: read symlink dir refused");
        assert!(read_err.to_string().contains("symlink"), "{read_err}");

        let write_err = resolve(&workspace, ResolveMode::Write).expect_err("test: write symlink dir refused");
        assert!(write_err.to_string().contains("symlink"), "{write_err}");

        let direct_err =
            write_once(&identity_file_path(&workspace), "ws-new").expect_err("test: write_once symlink dir refused");
        assert!(direct_err.to_string().contains("symlink"), "{direct_err}");
    }

    #[test]
    fn oversized_workspace_id_file_is_refused() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let id_path = identity_file_path(dir.path());
        std::fs::create_dir_all(id_path.parent().expect("test: parent")).expect("test: mkdir");
        let padded = format!("{}ws-1\n", " ".repeat(10 * 1024));
        std::fs::write(&id_path, padded).expect("test: write padded");

        let err = resolve(dir.path(), ResolveMode::ReadOnly).expect_err("test: oversized file refused");
        assert!(err.to_string().contains("exceeds maximum size"), "{err}");
    }
}
