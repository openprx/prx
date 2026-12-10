//! Exclusive `fs2`-locked atomic file write/edit with SHA-256 compare-and-swap
//! and bounded `.md` snapshot history (`<workspace_dir>/state/md-history/`).

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fs2::FileExt;
use sha2::{Digest, Sha256};

/// Maximum number of `.md` pre-write backup snapshots retained per workspace.
pub const MAX_MD_HISTORY_SNAPSHOTS: usize = 20;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Compute lowercase hex SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Outcome of an atomic CAS file mutation.
#[derive(Debug, Clone)]
pub struct AtomicCasOutcome<T> {
    pub old_contents: Option<String>,
    pub new_contents: String,
    pub sha256: String,
    pub archived_snapshot: Option<PathBuf>,
    pub extra: T,
}

fn normalize_expected_sha256(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("sha256="))
        .unwrap_or(&trimmed)
        .trim()
        .to_string()
}

fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

fn open_exclusive_cas_lock(workspace_root: &Path, target: &Path) -> Result<fs::File, String> {
    let canonical_target = target.canonicalize().unwrap_or_else(|_| {
        target
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .and_then(|p| target.file_name().map(|name| p.join(name)))
            .unwrap_or_else(|| target.to_path_buf())
    });
    let lock_key = sha256_hex(canonical_target.to_string_lossy().as_bytes());
    let temp_lock_dir = std::env::temp_dir().join("prx-cas-locks");
    let lock_path = if fs::create_dir_all(&temp_lock_dir).is_ok() {
        temp_lock_dir.join(format!("{lock_key}.lock"))
    } else {
        let lock_dir = workspace_root.join("state").join("cas-locks");
        if fs::create_dir_all(&lock_dir).is_ok() {
            lock_dir.join(format!("{lock_key}.lock"))
        } else {
            let fallback_parent = target.parent().unwrap_or_else(|| Path::new("."));
            let short = lock_key.get(..16).unwrap_or(&lock_key);
            fallback_parent.join(format!(".prx-cas-{short}.lock"))
        }
    };
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("Failed to open CAS lock file {}: {e}", lock_path.display()))?;
    file.lock_exclusive()
        .map_err(|e| format!("Failed to acquire exclusive CAS lock for {}: {e}", target.display()))?;
    Ok(file)
}

fn archive_markdown_snapshot(
    workspace_root: &Path,
    target: &Path,
    old_bytes: &[u8],
    old_sha256: &str,
) -> Option<PathBuf> {
    let history_dir = workspace_root.join("state").join("md-history");
    if fs::create_dir_all(&history_dir).is_err() {
        return None;
    }
    let stem: String = target
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("doc")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let ts_ms = chrono::Utc::now().timestamp_millis();
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let sha_short = old_sha256.get(..12).unwrap_or(old_sha256);
    let file_name = format!("{ts_ms:015}-{seq:06}-{stem}-{sha_short}.md");
    let snapshot_path = history_dir.join(&file_name);
    let tmp_path = history_dir.join(format!(".{file_name}.tmp.{}", std::process::id()));

    let write_ok = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp_path)?;
        f.write_all(old_bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp_path, &snapshot_path)?;
        Ok(())
    })();
    if write_ok.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return None;
    }

    prune_md_history(&history_dir);
    Some(snapshot_path)
}

fn prune_md_history(history_dir: &Path) {
    let Ok(entries) = fs::read_dir(history_dir) else {
        return;
    };
    let mut snapshots: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') && is_markdown_path(&path) && path.is_file() {
                Some((name, path))
            } else {
                None
            }
        })
        .collect();
    if snapshots.len() <= MAX_MD_HISTORY_SNAPSHOTS {
        return;
    }
    snapshots.sort_by(|a, b| a.0.cmp(&b.0));
    let excess = snapshots.len().saturating_sub(MAX_MD_HISTORY_SNAPSHOTS);
    for (_, old_path) in snapshots.into_iter().take(excess) {
        let _ = fs::remove_file(old_path);
    }
}

/// Execute an exclusive `fs2`-locked read -> optional `expected_sha256` verify ->
/// transform -> `.md` snapshot archive -> temp-file `sync_all()` -> atomic `rename`.
pub fn mutate_file_atomic_cas<T, F>(
    workspace_root: &Path,
    target: &Path,
    expected_sha256: Option<&str>,
    require_existing: bool,
    read_byte_limit: Option<u64>,
    symlink_verb: &str,
    transform: F,
) -> Result<AtomicCasOutcome<T>, String>
where
    F: FnOnce(Option<&str>) -> Result<(String, T), String>,
{
    let lock_file = open_exclusive_cas_lock(workspace_root, target)?;

    let result = (|| -> Result<AtomicCasOutcome<T>, String> {
        let existing_meta = match fs::symlink_metadata(target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "Refusing to {symlink_verb} through symlink: {}",
                        target.display()
                    ));
                }
                Some(meta)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if require_existing {
                    return Err(format!("File not found: {}", target.display()));
                }
                None
            }
            Err(err) => {
                return Err(format!("Failed to inspect file {}: {err}", target.display()));
            }
        };

        let existing_contents = if let Some(ref meta) = existing_meta {
            if let Some(limit) = read_byte_limit
                && meta.len() > limit
            {
                return Err("experiment edit input exceeds scratch allowance".to_string());
            }
            let mut opts = OpenOptions::new();
            opts.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.custom_flags(libc::O_NOFOLLOW);
            }
            let mut file = opts.open(target).map_err(|e| {
                #[cfg(unix)]
                if e.raw_os_error() == Some(libc::ELOOP) {
                    return format!("Refusing to {symlink_verb} through symlink: {}", target.display());
                }
                if e.kind() == std::io::ErrorKind::NotFound {
                    return format!("File not found: {}", target.display());
                }
                format!("Failed to read file: {e}")
            })?;
            let mut text = String::new();
            if let Some(limit) = read_byte_limit {
                (&mut file)
                    .take(limit.saturating_add(1))
                    .read_to_string(&mut text)
                    .map_err(|e| e.to_string())?;
                if u64::try_from(text.len()).unwrap_or(u64::MAX) > limit {
                    return Err("experiment edit input exceeds scratch allowance".to_string());
                }
            } else {
                file.read_to_string(&mut text)
                    .map_err(|e| format!("Failed to read file: {e}"))?;
            }
            Some(text)
        } else {
            None
        };

        let old_sha256 = existing_contents.as_ref().map(|s| sha256_hex(s.as_bytes()));
        if let Some(raw_expected) = expected_sha256.map(str::trim).filter(|s| !s.is_empty()) {
            let expected = normalize_expected_sha256(raw_expected);
            match old_sha256.as_deref() {
                Some(actual) if actual == expected => {}
                Some(actual) => {
                    return Err(format!(
                        "revision_conflict: expected sha256={expected}, found sha256={actual} for {}",
                        target.display()
                    ));
                }
                None if expected == "none" || expected == "null" => {}
                None => {
                    return Err(format!(
                        "revision_conflict: expected sha256={expected}, found missing file for {}",
                        target.display()
                    ));
                }
            }
        }

        let (new_contents, extra) = transform(existing_contents.as_deref())?;
        let new_sha256 = sha256_hex(new_contents.as_bytes());

        let archived_snapshot = if read_byte_limit.is_none()
            && is_markdown_path(target)
            && let (Some(old_text), Some(old_hash)) = (existing_contents.as_deref(), old_sha256.as_deref())
            && old_text != new_contents
        {
            archive_markdown_snapshot(workspace_root, target, old_text.as_bytes(), old_hash)
        } else {
            None
        };

        let parent = target
            .parent()
            .ok_or_else(|| format!("Target file has no parent directory: {}", target.display()))?;
        let base_name = target.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{base_name}.prx-cas-tmp.{}.{seq}", std::process::id()));

        let write_res = (|| -> Result<(), String> {
            let mut tmp_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
                .map_err(|e| format!("Failed to write file: {e}"))?;
            tmp_file
                .write_all(new_contents.as_bytes())
                .map_err(|e| format!("Failed to write file: {e}"))?;
            tmp_file.sync_all().map_err(|e| format!("Failed to sync file: {e}"))?;
            drop(tmp_file);

            if let Some(ref meta) = existing_meta {
                let _ = fs::set_permissions(&tmp_path, meta.permissions());
            }
            if let Ok(recheck) = fs::symlink_metadata(target)
                && recheck.file_type().is_symlink()
            {
                return Err(format!(
                    "Refusing to {symlink_verb} through symlink: {}",
                    target.display()
                ));
            }
            fs::rename(&tmp_path, target).map_err(|e| format!("Failed to commit atomic file rename: {e}"))?;
            Ok(())
        })();

        if write_res.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_res?;

        Ok(AtomicCasOutcome {
            old_contents: existing_contents,
            new_contents,
            sha256: new_sha256,
            archived_snapshot,
            extra,
        })
    })();

    let _ = lock_file.unlock();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn cas_detects_stale_sha256_and_archives_markdown_bounded_to_20() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();
        let md_path = ws.join("NOTES.md");

        let first = mutate_file_atomic_cas(ws, &md_path, None, false, None, "write", |_| {
            Ok(("# Notes\nv1\n".to_string(), ()))
        })
        .unwrap();
        assert!(first.old_contents.is_none());
        assert_eq!(first.sha256.len(), 64);

        let stale = mutate_file_atomic_cas(
            ws,
            &md_path,
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            true,
            None,
            "edit",
            |_| Ok(("# Notes\nstale\n".to_string(), ())),
        );
        let err = stale.unwrap_err();
        assert!(
            err.contains("revision_conflict"),
            "expected revision_conflict, got: {err}"
        );
        assert_eq!(fs::read_to_string(&md_path).unwrap(), "# Notes\nv1\n");

        let mut current_hash = first.sha256;
        for step in 2..=25 {
            let next_text = format!("# Notes\nv{step}\n");
            let outcome = mutate_file_atomic_cas(ws, &md_path, Some(&current_hash), true, None, "edit", move |_| {
                Ok((next_text, ()))
            })
            .unwrap();
            assert!(outcome.archived_snapshot.is_some());
            current_hash = outcome.sha256;
        }

        let history_dir = ws.join("state").join("md-history");
        let snapshots: Vec<_> = fs::read_dir(&history_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md"))
            .collect();
        assert_eq!(
            snapshots.len(),
            MAX_MD_HISTORY_SNAPSHOTS,
            "md-history must retain at most 20 snapshots"
        );
    }
}
