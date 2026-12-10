//! Hard delete for one message, one conversation, or a whole account.
//!
//! Files are overwritten with zeros before removal. Account erase also
//! destroys the wrapped data key. Conversation erase leaves the key in place.
//! Media lives at `media/{hash(account)}/{hash(object)}`, so removing one
//! account directory cannot match another account's hash. The plain inbox
//! copies of inbound attachments (see [`super::inbox`]) are removed the same
//! way, never through a symlink.

use super::crypto::{self, AccountCrypto};
use super::storage::{self, ChannelStore, StorageError};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EraseReport {
    pub memory_rows: usize,
    pub media_files: usize,
    pub tool_events: usize,
    pub drafts: usize,
    pub key_material: bool,
}

/// Erase one message blob and its draft sidecar.
///
/// # Errors
///
/// Returns [`StorageError`] when a file cannot be overwritten.
pub fn erase_message(
    store: &ChannelStore,
    account_id: &str,
    conversation_id: &str,
    message_id: &str,
) -> Result<EraseReport, StorageError> {
    let mut report = EraseReport::default();
    let message = store.message_path(account_id, conversation_id, message_id);
    if message.exists() {
        storage::secure_remove(&message)?;
        report.memory_rows = 1;
    }
    let draft = message.with_extension("draft");
    if draft.exists() {
        storage::secure_remove(&draft)?;
        report.drafts = 1;
    }
    crate::observability::awareness::AwarenessHub::global().purge_erased(&[
        crate::observability::awareness::ErasureTag::Message(message_id.into()),
        crate::observability::awareness::ErasureTag::rf_conversation(conversation_id),
    ]);
    Ok(report)
}

/// Erase one cached attachment. The object id is matched exactly via its hash.
///
/// # Errors
///
/// Returns [`StorageError`] when the file cannot be overwritten.
pub fn erase_media(
    store: &ChannelStore,
    account_id: &str,
    conversation_id: &str,
    object_id: &str,
) -> Result<bool, StorageError> {
    let path = store.media_path(account_id, conversation_id, object_id);
    if !path.exists() {
        return Ok(false);
    }
    storage::secure_remove(&path)?;
    Ok(true)
}

/// Erase one conversation's messages, tool events, and marker. The DEK stays.
///
/// # Errors
///
/// Returns [`StorageError`] when a directory cannot be removed.
pub fn erase_conversation(
    store: &ChannelStore,
    account_id: &str,
    conversation_id: &str,
) -> Result<EraseReport, StorageError> {
    let mut report = EraseReport::default();
    let message = store.message_path(account_id, conversation_id, "placeholder");
    let events = store.event_path(account_id, conversation_id, "placeholder");
    let message_dir = message
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| store.root().to_path_buf());
    let event_dir = events
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| store.root().to_path_buf());
    report.memory_rows = remove_tree_files(&message_dir)?;
    report.tool_events = remove_tree_files(&event_dir)?;
    let media = store.media_path(account_id, conversation_id, "placeholder");
    if let Some(media_dir) = media.parent() {
        report.media_files = remove_tree_files(media_dir)?;
    }
    let index = store.index_path(account_id, conversation_id, "placeholder");
    if let Some(index_dir) = index.parent() {
        remove_tree_files(index_dir)?;
    }
    if let Some(inbox) = super::inbox::conversation_dir(store, account_id, conversation_id) {
        report.media_files = report.media_files.saturating_add(remove_inbox_tree(&inbox)?);
    }
    // A content erase never restores authorization. Only agent_added clears
    // the independent conversation revocation marker.
    crate::observability::awareness::AwarenessHub::global().purge_erased(&[
        crate::observability::awareness::ErasureTag::rf_conversation(conversation_id),
    ]);
    Ok(report)
}

/// Erase every file for an account, including the wrapped data key.
///
/// # Errors
///
/// Returns [`StorageError`] when a directory cannot be removed.
pub fn erase_account(
    store: &ChannelStore,
    crypto: &AccountCrypto,
    account_id: &str,
) -> Result<EraseReport, StorageError> {
    let mut report = EraseReport::default();
    let account = crypto::id_hash(account_id);
    report.memory_rows = remove_tree_files(&store.root().join("mem").join(&account))?;
    report.tool_events = remove_tree_files(&store.root().join("events").join(&account))?;
    report.media_files = remove_tree_files(&store.root().join("media").join(&account))?;
    report.drafts = remove_tree_files(&store.root().join("markers").join(&account))?;
    remove_tree_files(&store.root().join("index").join(&account))?;
    if let Some(inbox) = super::inbox::account_dir(store, account_id) {
        report.media_files = report.media_files.saturating_add(remove_inbox_tree(&inbox)?);
    }
    crypto
        .destroy(account_id)
        .map_err(|error| StorageError::Io(error.to_string()))?;
    report.key_material = true;
    crate::observability::awareness::AwarenessHub::global()
        .purge_erased(&[crate::observability::awareness::ErasureTag::rf_account(account_id)]);
    Ok(report)
}

/// Erase the plain inbox copies of one message: the files its erase index
/// names, then its whole inbox directory. Emptied parent directories are
/// removed too.
///
/// # Errors
///
/// Returns [`StorageError`] when a file cannot be overwritten or removed.
pub fn erase_inbox_message(
    store: &ChannelStore,
    account_id: &str,
    conversation_id: &str,
    message_id: &str,
    names: &[&str],
) -> Result<usize, StorageError> {
    let Some(dir) = super::inbox::message_dir(store, account_id, conversation_id, message_id) else {
        return Ok(0);
    };
    for name in names {
        remove_inbox_entry(&dir.join(name)).map_err(|error| StorageError::Io(error.to_string()))?;
    }
    let count = remove_inbox_tree(&dir)?;
    // Only empty directories go; a failure means another message's copies.
    for parent in dir.ancestors().skip(1).take(2) {
        if std::fs::remove_dir(parent).is_err() {
            break;
        }
    }
    Ok(count)
}

/// Remove one inbox entry without following a symlink: a regular file is
/// overwritten with zeros and unlinked, a symlink or any other non-directory
/// is unlinked. A missing entry is success; a directory is an error.
///
/// # Errors
///
/// Returns the IO error of the overwrite or unlink.
pub fn remove_inbox_entry(path: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if meta.is_dir() {
        return Err(std::io::Error::other("ramflux inbox entry is a directory"));
    }
    if meta.file_type().is_file() {
        return crypto::overwrite_and_remove(path);
    }
    std::fs::remove_file(path)
}

/// Remove an inbox directory tree, never following a symlink: every file is
/// removed by [`remove_inbox_entry`], then the directories, deepest first.
fn remove_inbox_tree(dir: &Path) -> Result<usize, StorageError> {
    let io = |error: std::io::Error| StorageError::Io(error.to_string());
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            remove_inbox_entry(dir).map_err(io)?;
            return Ok(1);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(io(error)),
    }
    let mut count = 0usize;
    let mut dirs = vec![dir.to_path_buf()];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        for entry in std::fs::read_dir(&path).map_err(io)? {
            let child = entry.map_err(io)?.path();
            let meta = std::fs::symlink_metadata(&child).map_err(io)?;
            if meta.is_dir() {
                dirs.push(child.clone());
                stack.push(child);
            } else {
                remove_inbox_entry(&child).map_err(io)?;
                count = count.saturating_add(1);
            }
        }
    }
    for path in dirs.iter().rev() {
        std::fs::remove_dir(path).map_err(io)?;
    }
    Ok(count)
}

/// True when `needle` occurs in any regular file under `root`.
#[cfg(test)]
#[must_use]
pub fn dir_contains(root: &Path, needle: &[u8]) -> bool {
    if needle.is_empty() || !root.exists() {
        return false;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let entries = match std::fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let child = entry.path();
            if child.is_dir() {
                stack.push(child);
                continue;
            }
            if let Ok(bytes) = std::fs::read(&child) {
                if bytes.windows(needle.len()).any(|window| window == needle) {
                    return true;
                }
            }
        }
    }
    false
}

fn remove_tree_files(dir: &Path) -> Result<usize, StorageError> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut count = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    let mut files = Vec::new();
    while let Some(path) = stack.pop() {
        let entries = match std::fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(error) => return Err(StorageError::Io(error.to_string())),
        };
        for entry in entries {
            let entry = entry.map_err(|error| StorageError::Io(error.to_string()))?;
            let child = entry.path();
            if child.is_dir() {
                stack.push(child);
            } else {
                files.push(child);
            }
        }
    }
    for file in &files {
        storage::secure_remove(file)?;
        count = count.saturating_add(1);
    }
    let _ = std::fs::remove_dir_all(dir);
    Ok(count)
}
