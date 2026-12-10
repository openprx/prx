//! Durable per-channel polling watermark storage for Slack history cursors.

use anyhow::{Context, Result};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Convert an arbitrary channel identifier into a filesystem-safe stem.
pub(super) fn cursor_file_path(root_dir: &Path, channel_id: &str) -> PathBuf {
    let mut sanitized = String::with_capacity(channel_id.len());
    for ch in channel_id.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    root_dir.join(format!("slack_cursor_{sanitized}.txt"))
}

/// Load the last processed Slack timestamp for `channel_id`, returning an empty
/// string when no workspace root is configured or the cursor file does not yet exist.
pub(super) async fn read_watermark(root_dir: Option<&Path>, channel_id: &str) -> Result<String> {
    let Some(dir) = root_dir else {
        return Ok(String::new());
    };
    let target = cursor_file_path(dir, channel_id);
    match tokio::fs::read_to_string(&target).await {
        Ok(raw) => Ok(raw.trim().to_string()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err).with_context(|| format!("unable to read Slack watermark at {}", target.display())),
    }
}

/// Atomically persist the latest processed Slack timestamp for `channel_id`.
pub(super) async fn write_watermark(root_dir: Option<&Path>, channel_id: &str, watermark: &str) -> Result<()> {
    let trimmed = watermark.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let Some(dir) = root_dir else {
        return Ok(());
    };
    let target = cursor_file_path(dir, channel_id);
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("unable to create Slack watermark directory {}", parent.display()))?;
    }
    let staging = target.with_extension(format!("tmp.{}", std::process::id()));
    tokio::fs::write(&staging, format!("{trimmed}\n"))
        .await
        .with_context(|| format!("unable to stage Slack watermark at {}", staging.display()))?;
    tokio::fs::rename(&staging, &target)
        .await
        .with_context(|| format!("unable to commit Slack watermark to {}", target.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_file_path_replaces_unsafe_characters() {
        let base = PathBuf::from("/var/empty/prx-workspace");
        let resolved = cursor_file_path(&base, "C12/../bad channel");
        assert_eq!(
            resolved,
            base.join("slack_cursor_C12____bad_channel.txt"),
            "path traversal and whitespace must map to underscores"
        );
    }

    #[tokio::test]
    async fn watermark_persists_and_reads_back_atomically() {
        let dir = tempfile::tempdir().expect("test: create temp workspace");
        let initial = read_watermark(Some(dir.path()), "C9001")
            .await
            .expect("test: missing cursor returns empty");
        assert_eq!(initial, "", "uninitialized watermark should be empty");

        write_watermark(Some(dir.path()), "C9001", "1719000123.000400")
            .await
            .expect("test: write watermark");

        let loaded = read_watermark(Some(dir.path()), "C9001")
            .await
            .expect("test: read persisted watermark");
        assert_eq!(loaded, "1719000123.000400", "persisted timestamp must round-trip");

        let raw_on_disk =
            std::fs::read_to_string(dir.path().join("slack_cursor_C9001.txt")).expect("test: read raw cursor file");
        assert_eq!(
            raw_on_disk, "1719000123.000400\n",
            "cursor file should end with newline"
        );
    }

    #[tokio::test]
    async fn watermark_operations_are_noop_without_root() {
        write_watermark(None, "C9001", "1719000123.000400")
            .await
            .expect("test: write without root succeeds");
        let loaded = read_watermark(None, "C9001")
            .await
            .expect("test: read without root succeeds");
        assert_eq!(loaded, "", "stateless channel must return empty watermark");
    }

    #[tokio::test]
    async fn blank_watermark_is_not_written() {
        let dir = tempfile::tempdir().expect("test: create temp workspace");
        write_watermark(Some(dir.path()), "C9001", "   ")
            .await
            .expect("test: blank write ignored");
        assert!(
            !dir.path().join("slack_cursor_C9001.txt").exists(),
            "blank watermark must not create a cursor file"
        );
    }
}
