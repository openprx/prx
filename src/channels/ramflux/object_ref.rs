//! Attachments as local object files (`bridge_object_ref_v1`).
//!
//! The host names a directory in `bridge.hello` (`object_dir`); attachments
//! then travel as files in it instead of base64 inside a frame. Host and prx
//! run on one machine as one user. Every check here is an integrity check:
//!
//! - The directory is absolute, a real directory (not a symlink), owned by
//!   prx's effective uid and closed to group and others (mode `0700`). It is
//!   checked at hello and again before each use.
//! - A file name is one normal path component: no separator, not `.`/`..`,
//!   no NUL. Outbound names are attachment UUIDs minted by prx; inbound
//!   names come from the host and are checked the same way.
//! - Outbound files are created new, owner-only, never through a symlink,
//!   and are synced before their frame is written.
//! - Inbound files are opened without following a symlink (and without
//!   blocking on a FIFO); the opened handle must be a regular file owned by
//!   prx's uid.
//!
//! Bytes are streamed in both directions, never held whole in memory.

use super::Inner;
use super::protocol::AttachmentRefusedCode;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The host's wire limit for an inline attachment (its frames are at most
/// 72 MiB per line): a connection without `object_dir` carries at most this
/// many plain bytes in `bytes_b64`. Inbound, it is also the most prx reads
/// into memory to render an attachment for the model.
pub(super) const INLINE_MAX_BYTES: u64 = 52_428_800;

/// Check `raw` as a connection's `object_dir`.
///
/// # Errors
///
/// Returns the reason the directory is refused.
pub(super) fn validate_dir(raw: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err("object_dir is not an absolute path".to_owned());
    }
    check_dir(&path)?;
    Ok(path)
}

#[cfg(unix)]
fn check_dir(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = std::fs::symlink_metadata(path).map_err(|error| format!("object_dir cannot be read: {error}"))?;
    if meta.file_type().is_symlink() {
        return Err("object_dir is a symlink".to_owned());
    }
    if !meta.is_dir() {
        return Err("object_dir is not a directory".to_owned());
    }
    if meta.uid() != own_uid() {
        return Err("object_dir is not owned by the prx user".to_owned());
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err("object_dir is open to group or others (mode must be 0700)".to_owned());
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_dir(_path: &Path) -> Result<(), String> {
    Err("object_dir is supported on unix only".to_owned())
}

#[cfg(unix)]
fn own_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Whether `name` is exactly one normal path component.
pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
        && matches!(
            Path::new(name).components().collect::<Vec<_>>().as_slice(),
            [std::path::Component::Normal(component)] if *component == std::ffi::OsStr::new(name)
        )
}

/// `dir/name` after both are checked.
fn object_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    if !valid_name(name) {
        return Err("object name is not a single file name".to_owned());
    }
    check_dir(dir)?;
    Ok(dir.join(name))
}

/// Write a new object file `dir/name` from `fill`, flushed and synced before
/// this returns. A partial file is removed on error. Returns what `fill`
/// returned; `fill` answering `None` (nothing to write) removes the file.
///
/// # Errors
///
/// Returns an error when the name or directory is refused, the file exists,
/// or writing fails.
pub(super) fn write_object<T>(
    dir: &Path,
    name: &str,
    fill: impl FnOnce(&mut dyn Write) -> anyhow::Result<Option<T>>,
) -> anyhow::Result<Option<T>> {
    let path = object_path(dir, name).map_err(anyhow::Error::msg)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path)?;
    let mut writer = std::io::BufWriter::new(file);
    let written = fill(&mut writer).and_then(|filled| {
        let file = writer
            .into_inner()
            .map_err(|error| anyhow::anyhow!("{}", error.error()))?;
        file.sync_all()?;
        Ok(filled)
    });
    if !matches!(written, Ok(Some(_))) {
        remove_object(dir, name);
    }
    written
}

/// Whether `dir/name` is a regular file of `size` bytes owned by prx, as the
/// host would find it.
pub(super) fn object_present(dir: &Path, name: &str, size: u64) -> bool {
    let Ok(path) = object_path(dir, name) else {
        return false;
    };
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file() && meta.len() == size && owned(&meta))
}

#[cfg(unix)]
fn owned(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.uid() == own_uid()
}

#[cfg(not(unix))]
const fn owned(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Unlink `dir/name`. A missing file is success; other failures are logged.
pub(super) fn remove_object(dir: &Path, name: &str) {
    let Ok(path) = object_path(dir, name) else {
        return;
    };
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "ramflux object file was not removed");
    }
}

/// An inbound object file refused by its name or file checks, with the code
/// `attachment.refused` reports. The model reads it as a failed fetch.
#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub(super) struct ObjectRefused {
    pub code: AttachmentRefusedCode,
    reason: String,
}

fn refused(code: AttachmentRefusedCode, reason: impl Into<String>) -> anyhow::Error {
    ObjectRefused {
        code,
        reason: reason.into(),
    }
    .into()
}

/// Whether opening without following a symlink failed because the last
/// component is one (`ELOOP` under `O_NOFOLLOW`; the directory itself is
/// checked not to be a symlink).
#[cfg(unix)]
fn is_symlink_refusal(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(not(unix))]
const fn is_symlink_refusal(_error: &std::io::Error) -> bool {
    false
}

/// Open the host's object file `dir/name` for reading.
///
/// # Errors
///
/// Returns the reason the file is refused: a bad name or directory, a
/// symlink, not a regular file, or another owner. A bad name is an
/// [`ObjectRefused`] `attachment_name_invalid`; a symlink, a file that is not
/// regular or one of another owner is an [`ObjectRefused`]
/// `attachment_file_refused`.
pub(super) fn open_object(dir: &Path, name: &str) -> anyhow::Result<std::fs::File> {
    if !valid_name(name) {
        return Err(refused(
            AttachmentRefusedCode::NameInvalid,
            "object name is not a single file name",
        ));
    }
    let path = object_path(dir, name).map_err(anyhow::Error::msg)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // No symlink as the last component; a FIFO does not block the open.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(&path).map_err(|error| {
        let reason = format!("object file cannot be opened: {error}");
        if is_symlink_refusal(&error) {
            refused(AttachmentRefusedCode::FileRefused, reason)
        } else {
            anyhow::Error::msg(reason)
        }
    })?;
    let meta = file
        .metadata()
        .map_err(|error| anyhow::anyhow!("object file cannot be read: {error}"))?;
    if !meta.file_type().is_file() {
        return Err(refused(
            AttachmentRefusedCode::FileRefused,
            "object file is not a regular file",
        ));
    }
    if !owned(&meta) {
        return Err(refused(
            AttachmentRefusedCode::FileRefused,
            "object file is not owned by the prx user",
        ));
    }
    Ok(file)
}

/// A reader that counts and hashes what passes through it and, while the
/// total stays within `keep`, keeps a copy.
pub(super) struct DigestReader<R> {
    inner: R,
    hasher: Sha256,
    count: u64,
    keep: u64,
    kept: Option<Vec<u8>>,
}

impl<R: Read> DigestReader<R> {
    /// Hash `inner`; keep a copy of up to `keep` bytes (0 keeps none).
    pub(super) fn new(inner: R, keep: u64) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            count: 0,
            keep,
            kept: (keep > 0).then(Vec::new),
        }
    }

    /// Bytes read, their lowercase hex SHA-256, and the kept copy when the
    /// total stayed within the limit.
    pub(super) fn finish(self) -> (u64, String, Option<Vec<u8>>) {
        (self.count, hex::encode(self.hasher.finalize()), self.kept)
    }
}

impl<R: Read> Read for DigestReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        let chunk = buf.get(..read).unwrap_or_default();
        self.hasher.update(chunk);
        self.count = self.count.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        if self.count > self.keep {
            self.kept = None;
        } else if let Some(kept) = self.kept.as_mut() {
            kept.extend_from_slice(chunk);
        }
        Ok(read)
    }
}

/// The connection's object directory, checked again now.
pub(super) fn current_dir(inner: &Inner) -> Option<PathBuf> {
    let dir = inner.object_dir.lock().clone()?;
    match check_dir(&dir) {
        Ok(()) => Some(dir),
        Err(reason) => {
            tracing::warn!(reason, "ramflux object_dir no longer passes its checks");
            None
        }
    }
}

/// Before replay on a new hello: put every unacknowledged `reply.attachment`
/// of the account into the new connection's `object_dir`, from its sealed
/// copy. A file already there with the right size is kept. A frame whose
/// copy is gone (erased) loses its stored row, so a later process does not
/// replay it.
pub(super) async fn restore_pending(inner: &std::sync::Arc<Inner>) {
    let Some(dir) = current_dir(inner) else {
        return;
    };
    let Some(account) = inner.account_id.lock().clone() else {
        return;
    };
    let worker = std::sync::Arc::clone(inner);
    let restored = crate::runtime::blocking::spawn_blocking(move || {
        let pending = match worker.pending_attachments(&account) {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(%error, "ramflux pending attachments were not listed");
                return;
            }
        };
        for attachment in pending {
            restore_one(&worker, &account, &dir, &attachment);
        }
    })
    .await;
    if let Err(error) = restored {
        tracing::warn!(%error, "ramflux pending attachments were not restored");
    }
}

fn restore_one(inner: &Inner, account: &str, dir: &Path, attachment: &super::outbox::PendingAttachment) {
    let name = attachment.attachment_id.as_str();
    if object_present(dir, name, attachment.size) {
        return;
    }
    // Not there, or not as the host would take it: write it afresh.
    remove_object(dir, name);
    let key = super::storage::reply_output_key(&attachment.turn, name);
    let written = write_object(dir, name, |output| {
        Ok(inner
            .store
            .open_reply_output(&inner.crypto, account, &attachment.conversation_id, &key, output)?)
    });
    match written {
        Ok(Some(_)) => {}
        Ok(None) => {
            tracing::warn!("ramflux pending attachment has no stored copy; its frame is dropped");
            super::outbox::FrameLog::forget(inner, &attachment.row);
        }
        Err(error) => tracing::warn!(%error, "ramflux pending attachment was not restored"),
    }
}

/// Read the host's answer `object_name` to an `attachment.fetch`: stream it
/// through SHA-256 and a size count into the media cache (sealed), check it
/// against `declared`, then unlink it. Its bytes come back only when it is
/// within [`INLINE_MAX_BYTES`]. With `save_as`, the same pass also writes the
/// plain workspace copy of that name (see [`super::inbox`]), kept only when
/// the file matched; its path relative to the workspace comes back.
///
/// # Errors
///
/// Returns an error when the connection has no `object_dir` or the file is
/// refused, a [`super::hooks::NotUsed`] error on a size or digest mismatch
/// (nothing stays cached or copied then), or an error when caching fails.
pub(super) async fn read_fetched(
    inner: &std::sync::Arc<Inner>,
    conversation_id: &str,
    object_id: &str,
    name: &str,
    declared: Option<&crate::channels::rich::AttachmentRef>,
    save_as: Option<&str>,
) -> anyhow::Result<(super::FetchedAttachment, Option<String>)> {
    let dir = current_dir(inner)
        .ok_or_else(|| anyhow::anyhow!("attachment fetch answered a file, but this connection has no object_dir"))?;
    let owner = media_owner(inner);
    let worker = std::sync::Arc::clone(inner);
    let conversation = conversation_id.to_owned();
    let object = object_id.to_owned();
    let name = name.to_owned();
    // Dropping this future (a cancelled turn) cancels the token; the blocking
    // read goes on, but its copy is then never kept.
    let abandoned = tokio_util::sync::CancellationToken::new();
    let _abandon_on_drop = abandoned.clone().drop_guard();
    let save_as = save_as.map(|file_name| (file_name.to_owned(), abandoned));
    let expected = declared.map(|declared| (declared.size, declared.sha256.trim().to_owned()));
    crate::runtime::blocking::spawn_blocking(move || {
        let read = read_object(
            &worker,
            &dir,
            &name,
            &conversation,
            &object,
            owner.as_ref(),
            expected.as_ref(),
            save_as.as_ref(),
        );
        remove_object(&dir, &name);
        read
    })
    .await
    .map_err(|error| anyhow::anyhow!("attachment file read did not finish: {error}"))?
}

/// Account and source message the active turn caches media under.
pub(super) fn media_owner(inner: &Inner) -> Option<(String, String)> {
    let account = inner.account_id.lock().clone()?;
    let active = crate::channels::rich_turn::active_turn()?;
    let source = inner.slot_turns.lock().get(&active.turn_id)?.source.clone();
    Some((account, source))
}

fn read_object(
    inner: &Inner,
    dir: &Path,
    name: &str,
    conversation_id: &str,
    object_id: &str,
    owner: Option<&(String, String)>,
    expected: Option<&(u64, String)>,
    save_as: Option<&(String, tokio_util::sync::CancellationToken)>,
) -> anyhow::Result<(super::FetchedAttachment, Option<String>)> {
    let file = open_object(dir, name)?;
    let digest = DigestReader::new(std::io::BufReader::new(file), INLINE_MAX_BYTES);
    // The plain copy is written in the same pass as the cache and dropped
    // (removed) unless the file matched.
    let plain = owner
        .zip(save_as)
        .and_then(|((account, source), (file_name, abandoned))| {
            super::inbox::PlainFile::create(inner, account, conversation_id, source, file_name)
                .map(|plain| plain.abandoned_by(abandoned.clone()))
        });
    let mut reader = super::inbox::Tee::new(digest, plain);
    let cached = match owner {
        Some((account, source)) => {
            // The erase index entry exists before the file does.
            super::erase_index::note(
                &inner.store,
                &inner.crypto,
                account,
                conversation_id,
                source,
                None,
                Some(object_id),
                None,
            );
            match inner
                .store
                .put_media_stream(&inner.crypto, account, conversation_id, object_id, &mut reader)
            {
                Ok(_) => Some(account.as_str()),
                Err(error) => anyhow::bail!("attachment was not cached: {error}"),
            }
        }
        None => {
            std::io::copy(&mut reader, &mut std::io::sink())?;
            None
        }
    };
    let (digest, plain) = reader.into_parts();
    let (size, sha256, kept) = digest.finish();
    if let Some((declared_size, declared_sha)) = expected {
        let code = if size != *declared_size {
            Some(AttachmentRefusedCode::SizeMismatch)
        } else if !declared_sha.is_empty() && !declared_sha.eq_ignore_ascii_case(&sha256) {
            Some(AttachmentRefusedCode::DigestMismatch)
        } else {
            None
        };
        if let Some(code) = code {
            drop(plain);
            if let Some(account) = cached
                && let Err(error) = super::erase::erase_media(&inner.store, account, conversation_id, object_id)
            {
                tracing::warn!(%error, "ramflux mismatched attachment was not removed from the cache");
            }
            return Err(super::hooks::NotUsed(code).into());
        }
    }
    let saved = plain
        .zip(owner)
        .and_then(|(plain, (account, source))| plain.commit(&inner.store, account, conversation_id, source));
    let fetched = match kept {
        Some(bytes) => super::FetchedAttachment::Bytes(bytes),
        None => super::FetchedAttachment::Stored { size, sha256 },
    };
    Ok((fetched, saved))
}
