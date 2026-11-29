use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::time::sleep;
use uuid::Uuid;

/// Resolve and validate a workspace-relative path, rejecting traversal and escape.
pub fn validate_path_in_workspace(workspace_root: &Path, target: &Path) -> Result<PathBuf> {
    if target.is_absolute() {
        bail!("absolute paths are not allowed: {}", target.display());
    }
    if target.components().any(|item| matches!(item, Component::ParentDir)) {
        bail!("parent traversal is not allowed: {}", target.display());
    }

    let canonical_root = workspace_root
        .canonicalize()
        .with_context(|| format!("failed to canonicalize workspace root: {}", workspace_root.display()))?;

    let joined = canonical_root.join(target);
    let canonical_target = canonicalize_for_workspace_target(&joined)?;
    if !canonical_target.starts_with(&canonical_root) {
        bail!("target path escapes workspace: {}", canonical_target.display());
    }

    Ok(canonical_target)
}

fn canonicalize_for_workspace_target(path: &Path) -> Result<PathBuf> {
    if let Ok(canonical) = path.canonicalize() {
        return Ok(canonical);
    }

    let mut cursor = path;
    let mut missing = Vec::new();
    while cursor.canonicalize().is_err() {
        let name = cursor
            .file_name()
            .map(|v| v.to_os_string())
            .context("target path has no canonicalizable ancestor")?;
        missing.push(name);
        cursor = cursor
            .parent()
            .context("target path has no parent for canonicalization")?;
    }

    let mut resolved = cursor
        .canonicalize()
        .with_context(|| format!("failed to canonicalize ancestor: {}", cursor.display()))?;
    while let Some(segment) = missing.pop() {
        resolved.push(segment);
    }
    Ok(resolved)
}

fn normalize_target_in_workspace(workspace_root: &Path, target: &Path) -> Result<(PathBuf, PathBuf)> {
    let canonical_root = workspace_root
        .canonicalize()
        .with_context(|| format!("failed to canonicalize workspace root: {}", workspace_root.display()))?;
    // Normalize before comparing prefixes.  On macOS, tempfile and callers can
    // spell the same directory through `/var/...` while `canonicalize` returns
    // `/private/var/...`; a lexical prefix check would reject a path that is
    // physically inside the workspace.  `canonicalize_for_workspace_target`
    // resolves only existing ancestors, so this remains valid for a target that
    // is about to be created and the later re-check still closes swap races.
    let requested = if target.is_absolute() {
        canonicalize_for_workspace_target(target)?
    } else {
        canonicalize_for_workspace_target(&canonical_root.join(target))?
    };
    let relative = requested.strip_prefix(&canonical_root).with_context(|| {
        format!(
            "target path is outside workspace: target={}, workspace={}",
            requested.display(),
            canonical_root.display()
        )
    })?;
    let canonical_target = validate_path_in_workspace(&canonical_root, relative)?;
    Ok((canonical_root, canonical_target))
}

/// Resolve a relative path, or an absolute path physically inside the
/// workspace, to its canonical workspace-owned target. This is the shared
/// entry point for evolution components that receive paths from persisted
/// proposals or rollback metadata.
pub(crate) fn resolve_path_in_workspace(workspace_root: &Path, target: &Path) -> Result<PathBuf> {
    normalize_target_in_workspace(workspace_root, target).map(|(_, target)| target)
}

async fn ensure_atomic_tmp_dir(canonical_root: &Path) -> Result<PathBuf> {
    let tmp_dir = validate_path_in_workspace(canonical_root, Path::new(".evolution/.atomic_tmp"))?;
    fs::create_dir_all(&tmp_dir).await?;
    let canonical_tmp = tmp_dir
        .canonicalize()
        .with_context(|| format!("failed to canonicalize atomic tmp dir: {}", tmp_dir.display()))?;
    if canonical_tmp != tmp_dir {
        bail!(
            "atomic tmp dir resolved through symlink: expected={}, actual={}",
            tmp_dir.display(),
            canonical_tmp.display()
        );
    }
    if !canonical_tmp.starts_with(canonical_root) {
        bail!(
            "atomic tmp dir escapes workspace root: tmp={}, workspace={}",
            canonical_tmp.display(),
            canonical_root.display()
        );
    }
    Ok(tmp_dir)
}

#[cfg(test)]
struct AtomicWriteTestHook {
    target: PathBuf,
    callback: Box<dyn Fn() + Send + Sync>,
}

#[cfg(test)]
struct AtomicWriteTestHookGuard;

#[cfg(test)]
impl Drop for AtomicWriteTestHookGuard {
    fn drop(&mut self) {
        clear_atomic_write_test_hook();
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn atomic_write_test_hook_cell() -> &'static std::sync::Mutex<Option<AtomicWriteTestHook>> {
    use std::sync::{Mutex, OnceLock};
    static HOOK: OnceLock<Mutex<Option<AtomicWriteTestHook>>> = OnceLock::new();
    HOOK.get_or_init(|| Mutex::new(None))
}

#[cfg(test)]
fn run_atomic_write_test_hook(target: &Path) {
    let hook = {
        let mut guard = atomic_write_test_hook_cell().lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|hook| hook.target == target) {
            guard.take()
        } else {
            None
        }
    };

    if let Some(hook) = hook {
        (hook.callback)();
    }
}

#[cfg(test)]
fn set_atomic_write_test_hook(target: PathBuf, callback: Box<dyn Fn() + Send + Sync>) -> AtomicWriteTestHookGuard {
    *atomic_write_test_hook_cell().lock().unwrap_or_else(|e| e.into_inner()) =
        Some(AtomicWriteTestHook { target, callback });
    AtomicWriteTestHookGuard
}

#[cfg(test)]
fn clear_atomic_write_test_hook() {
    *atomic_write_test_hook_cell().lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(not(test))]
const fn run_atomic_write_test_hook(_target: &Path) {}

/// Atomically write content to target within workspace boundary.
pub async fn atomic_write(workspace_root: &Path, path: &Path, content: &[u8]) -> Result<()> {
    let (canonical_root, mut canonical_target) = normalize_target_in_workspace(workspace_root, path)?;
    let parent = canonical_target
        .parent()
        .context("atomic_write target has no parent directory")?;
    fs::create_dir_all(parent).await?;

    let tmp_dir = ensure_atomic_tmp_dir(&canonical_root).await?;
    let tmp_path = tmp_dir.join(format!(
        ".{}.{}.tmp",
        canonical_target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("atomic"),
        Uuid::now_v7()
    ));

    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(&tmp_path).await?;
    file.write_all(content).await?;
    file.flush().await?;
    file.sync_all().await?;
    drop(file);

    run_atomic_write_test_hook(&canonical_target);

    let (_, latest_target) = normalize_target_in_workspace(&canonical_root, path)?;
    canonical_target = latest_target;
    if let Some(parent) = canonical_target.parent() {
        fs::create_dir_all(parent).await?;
    }
    fs::rename(&tmp_path, &canonical_target).await?;

    #[cfg(unix)]
    if let Some(parent) = canonical_target.parent() {
        std::fs::File::open(parent)
            .with_context(|| format!("failed to open parent dir: {}", parent.display()))?
            .sync_all()
            .with_context(|| format!("failed to sync parent dir: {}", parent.display()))?;
    }
    Ok(())
}

/// Compute SHA-256 hex digest for an input string.
pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Check whether raw debug logging is enabled for evolution internals.
///
/// The `enabled` flag should come from `config.self_system.evolution_debug_raw`.
pub const fn is_raw_debug_enabled(enabled: bool) -> bool {
    enabled
}

/// RAII lock-file guard used by JSONL mutation paths.
#[derive(Debug)]
pub struct FileLockGuard {
    _file: std::fs::File,
}

/// How long [`acquire_file_lock`] waits before it gives up.
const FILE_LOCK_BOUND: Duration = Duration::from_secs(5);

/// Acquire an exclusive lock-file beside `path`, waiting at most five seconds.
///
/// For start-up recovery and background passes, where a lock held by a live
/// process must not stall the caller for good. A caller reached from a tool
/// call, the gateway or a running session uses [`acquire_file_lock_waiting`].
pub async fn acquire_file_lock(path: &Path) -> Result<FileLockGuard> {
    acquire_lock(path, None).await
}

/// Acquire an exclusive lock-file beside `path`, waiting until it is free.
///
/// There is no deadline. After five seconds a warning naming `lock` is logged,
/// then at most one every thirty seconds. Dropping the future ends the wait.
pub async fn acquire_file_lock_waiting(path: &Path, lock: &'static str) -> Result<FileLockGuard> {
    acquire_lock(path, Some(lock)).await
}

async fn acquire_lock(path: &Path, unbounded: Option<&'static str>) -> Result<FileLockGuard> {
    let parent = path.parent().context("lock target has no parent directory")?;
    fs::create_dir_all(parent).await?;
    let lock_path = path.with_extension(format!(
        "{}.lock",
        path.extension().and_then(|v| v.to_str()).unwrap_or("file")
    ));
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("failed to open file lock: {}", lock_path.display()))?;

    let start = Instant::now();
    let mut notice = unbounded.map(crate::util::LockWaitNotice::new);
    loop {
        match lock_file.try_lock() {
            Ok(()) => return Ok(FileLockGuard { _file: lock_file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                match notice.as_mut() {
                    Some(notice) => notice.tick(),
                    None if start.elapsed() > FILE_LOCK_BOUND => {
                        bail!("timed out waiting for file lock: {}", path.display());
                    }
                    None => {}
                }
                sleep(Duration::from_millis(20)).await;
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("failed to acquire file lock: {}", lock_path.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::print_stdout,
        clippy::print_stderr,
        clippy::disallowed_types,
        clippy::disallowed_methods,
        clippy::needless_collect,
        clippy::unreadable_literal
    )]
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn validate_path_rejects_parent_dir() {
        let dir = tempdir().unwrap();
        let err = validate_path_in_workspace(dir.path(), Path::new("../escape.txt")).unwrap_err();
        assert!(err.to_string().contains("parent traversal"));
    }

    #[tokio::test]
    async fn validate_path_rejects_absolute_path() {
        let dir = tempdir().unwrap();
        let abs = dir.path().join("x.txt").to_string_lossy().to_string();
        let err = validate_path_in_workspace(dir.path(), Path::new(&abs)).unwrap_err();
        assert!(err.to_string().contains("absolute paths"));
    }

    #[tokio::test]
    async fn atomic_write_replaces_content() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("a.txt");
        atomic_write(dir.path(), &path, b"v1").await.unwrap();
        atomic_write(dir.path(), &path, b"v2").await.unwrap();
        assert_eq!(tokio::fs::read_to_string(path).await.unwrap(), "v2");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn atomic_write_rejects_symlink_swap_race() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let target = dir.path().join("nested").join("victim.txt");
        fs::create_dir_all(target.parent().unwrap()).await.unwrap();

        let nested = target.parent().unwrap().to_path_buf();
        let outside_link = outside.path().join("escaped");
        let _hook = set_atomic_write_test_hook(
            canonicalize_for_workspace_target(&target).unwrap(),
            Box::new(move || {
                let _ = std::fs::remove_dir_all(&nested);
                let _ = symlink(&outside_link, &nested);
            }),
        );

        let err = atomic_write(dir.path(), &target, b"nope").await.unwrap_err();
        assert!(!err.to_string().is_empty(), "expected a non-empty value");
        assert!(!outside.path().join("escaped").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn atomic_write_rejects_symlinked_atomic_tmp_dir() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let evolution_dir = dir.path().join(".evolution");
        symlink(outside.path(), &evolution_dir).unwrap();

        let target = dir.path().join("safe.txt");
        let err = atomic_write(dir.path(), &target, b"payload").await.unwrap_err();
        let err_msg = err.to_string();
        assert!(
            err_msg.contains("outside workspace")
                || err_msg.contains("atomic tmp dir")
                || err_msg.contains("escapes workspace"),
            "unexpected error: {err_msg}"
        );
        assert!(!outside.path().join(".atomic_tmp").exists());
    }
}
