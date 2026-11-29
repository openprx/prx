//! Plain copies of verified inbound attachments in the agent's workspace.
//!
//! Every inbound attachment that was fetched and verified is also written as
//! a plain file the agent's file tools can read, at
//! `<workspace>/ramflux-inbox/<account>/<conversation>/<message>/<name>`:
//!
//! - `<account>`, `<conversation>` and `<message>` are the first 16 hex
//!   characters of the SHA-256 of the id (the source message of the turn);
//!   no id reaches the filesystem as written.
//! - `<name>` is the attachment name (else its object id) through the
//!   outbound wire-name function, made inert, never `.` or `..`, and given a
//!   ` (2)`-style suffix when an earlier attachment of the same message has
//!   the same name (compared case-insensitively).
//! - Directories are created `0700`, never through a symlink; the file is
//!   created new, `0600`, without following a symlink, and synced. A file of
//!   the same name left by an earlier run of the same message is replaced.
//! - The copy is recorded in the message's erase index before it exists, and
//!   a message whose erase has begun never gets one. A mismatched, failed or
//!   cancelled fetch leaves no file.
//!
//! The copy is plain text at rest by design: the tools must read it.

use super::Inner;
use super::storage::ChannelStore;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The inbox directory under the workspace.
const INBOX_DIR: &str = "ramflux-inbox";

/// Hex characters of each id hash in an inbox path.
const HASH_CHARS: usize = 16;

/// Longest file name, in bytes, as for an outbound name.
const MAX_NAME_BYTES: usize = 255;

/// The file name used when a name cannot be made safe.
const FALLBACK_NAME: &str = "attachment";

/// Prefix of the erase-index media id of a plain copy.
const MEDIA_ID_PREFIX: &str = "inbox:";

fn short_hash(id: &str) -> String {
    let mut hash = super::crypto::id_hash(id);
    hash.truncate(HASH_CHARS);
    hash
}

/// `<workspace>/ramflux-inbox`, from the channel store under the same
/// workspace (`<workspace>/ramflux`).
fn root(store: &ChannelStore) -> Option<PathBuf> {
    store.root().parent().map(|workspace| workspace.join(INBOX_DIR))
}

/// The inbox directory of one account.
pub(super) fn account_dir(store: &ChannelStore, account_id: &str) -> Option<PathBuf> {
    root(store).map(|root| root.join(short_hash(account_id)))
}

/// The inbox directory of one conversation.
pub(super) fn conversation_dir(store: &ChannelStore, account_id: &str, conversation_id: &str) -> Option<PathBuf> {
    account_dir(store, account_id).map(|dir| dir.join(short_hash(conversation_id)))
}

/// The inbox directory of one message.
pub(super) fn message_dir(
    store: &ChannelStore,
    account_id: &str,
    conversation_id: &str,
    message_id: &str,
) -> Option<PathBuf> {
    conversation_dir(store, account_id, conversation_id).map(|dir| dir.join(short_hash(message_id)))
}

/// The erase-index media id of the plain copy `name`, or the file name when
/// `media_id` is one.
pub(super) fn file_of_media_id(media_id: &str) -> Option<&str> {
    media_id
        .strip_prefix(MEDIA_ID_PREFIX)
        .filter(|name| super::object_ref::valid_name(name))
}

/// The file names of a message's attachments, in list order. The first
/// attachment with a name keeps it; a later one whose name is already taken
/// (ignoring case) gets ` (2)`, ` (3)`, … before its extension, the lowest
/// number not yet taken.
pub(super) fn file_names(attachments: &[crate::channels::rich::AttachmentRef]) -> Vec<String> {
    let mut taken = std::collections::HashSet::new();
    attachments
        .iter()
        .map(|attachment| {
            let base = safe_name(attachment.name.as_deref().unwrap_or(attachment.object_id.as_str()));
            let mut candidate = base.clone();
            let mut number: u32 = 2;
            while !taken.insert(candidate.to_lowercase()) {
                candidate = with_suffix(&base, number);
                number = number.saturating_add(1);
            }
            candidate
        })
        .collect()
}

/// One file name from host data: the outbound wire name (separators and
/// control characters become `_`, at most 255 bytes, the extension kept),
/// with any media marker made inert, so the name the model is shown is the
/// name on disk.
fn safe_name(raw: &str) -> String {
    let name = super::outbound::wire_name(raw);
    let name = crate::multimodal::make_media_markers_inert(&name).into_owned();
    let name = if name.len() > MAX_NAME_BYTES {
        super::outbound::wire_name(&name)
    } else {
        name
    };
    let inert = matches!(
        crate::multimodal::make_media_markers_inert(&name),
        std::borrow::Cow::Borrowed(_)
    );
    if inert && super::object_ref::valid_name(&name) {
        name
    } else {
        FALLBACK_NAME.to_owned()
    }
}

/// `base` with ` (number)` before its extension, cut to 255 bytes.
fn with_suffix(base: &str, number: u32) -> String {
    let suffix = format!(" ({number})");
    let (stem, extension) = base
        .rfind('.')
        .filter(|&dot| dot > 0)
        .and_then(|dot| Some((base.get(..dot)?, base.get(dot..)?)))
        .filter(|(_, extension)| extension.len() < MAX_NAME_BYTES / 2)
        .unwrap_or((base, ""));
    let budget = MAX_NAME_BYTES.saturating_sub(suffix.len().saturating_add(extension.len()));
    let mut end = budget.min(stem.len());
    while !stem.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    format!("{}{suffix}{extension}", stem.get(..end).unwrap_or(""))
}

/// Whether the erase of `message_id` has begun (or cannot be ruled out).
fn fenced(store: &ChannelStore, account_id: &str, conversation_id: &str, message_id: &str) -> bool {
    let backend = match store.backend() {
        Ok(backend) => backend,
        Err(error) => {
            tracing::warn!(%error, "ramflux inbox copy skipped: no erase store");
            return true;
        }
    };
    let origin = crate::memory::erasure::ErasureOrigin::new(account_id, conversation_id, message_id);
    backend.is_deleted(&origin).unwrap_or_else(|error| {
        tracing::warn!(%error, "ramflux inbox copy skipped: erase state unknown");
        true
    })
}

/// Create `path` as an owner-only directory, or accept the plain directory
/// already there; a symlink or another kind of file is refused.
fn ensure_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(std::io::Error::other("ramflux inbox path is not a plain directory"));
    }
    Ok(())
}

/// The message directory, each level created as needed.
fn ensure_message_dir(
    store: &ChannelStore,
    account_id: &str,
    conversation_id: &str,
    message_id: &str,
) -> std::io::Result<PathBuf> {
    let root = root(store).ok_or_else(|| std::io::Error::other("ramflux store has no workspace"))?;
    let account = root.join(short_hash(account_id));
    let conversation = account.join(short_hash(conversation_id));
    let message = conversation.join(short_hash(message_id));
    for dir in [&root, &account, &conversation, &message] {
        ensure_dir(dir)?;
    }
    Ok(message)
}

/// One plain copy being written. Dropped without [`Self::commit`], it is
/// removed.
pub(super) struct PlainFile {
    path: PathBuf,
    relative: String,
    writer: Option<std::io::BufWriter<std::fs::File>>,
    settled: bool,
    /// Cancelled when the fetch this copy belongs to was given up.
    abandoned: Option<tokio_util::sync::CancellationToken>,
}

impl PlainFile {
    /// Start the copy `name` of a message's attachment: nothing when the
    /// message's erase has begun; otherwise the erase index entry, then the
    /// new file. Failures are logged and give no copy.
    pub(super) fn create(
        inner: &Inner,
        account_id: &str,
        conversation_id: &str,
        message_id: &str,
        name: &str,
    ) -> Option<Self> {
        if !super::object_ref::valid_name(name) || fenced(&inner.store, account_id, conversation_id, message_id) {
            return None;
        }
        // The erase index entry exists before the file does.
        super::erase_index::note(
            &inner.store,
            &inner.crypto,
            account_id,
            conversation_id,
            message_id,
            None,
            Some(&format!("{MEDIA_ID_PREFIX}{name}")),
            None,
        );
        match Self::open(&inner.store, account_id, conversation_id, message_id, name) {
            Ok(file) => Some(file),
            Err(error) => {
                tracing::warn!(%error, "ramflux inbox copy was not created");
                None
            }
        }
    }

    fn open(
        store: &ChannelStore,
        account_id: &str,
        conversation_id: &str,
        message_id: &str,
        name: &str,
    ) -> std::io::Result<Self> {
        let dir = ensure_message_dir(store, account_id, conversation_id, message_id)?;
        let path = dir.join(name);
        super::erase::remove_inbox_entry(&path)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(&path)?;
        let relative = format!(
            "{INBOX_DIR}/{}/{}/{}/{name}",
            short_hash(account_id),
            short_hash(conversation_id),
            short_hash(message_id)
        );
        Ok(Self {
            path,
            relative,
            writer: Some(std::io::BufWriter::new(file)),
            settled: false,
            abandoned: None,
        })
    }

    /// Never keep this copy once `token` is cancelled (its fetch was given
    /// up, e.g. by a cancelled turn, while the blocking read went on).
    pub(super) fn abandoned_by(mut self, token: tokio_util::sync::CancellationToken) -> Self {
        self.abandoned = Some(token);
        self
    }

    /// Append `chunk`. A write error is logged and ends the copy, which
    /// [`Self::commit`] then removes.
    fn write(&mut self, chunk: &[u8]) {
        if let Some(writer) = self.writer.as_mut()
            && let Err(error) = writer.write_all(chunk)
        {
            tracing::warn!(%error, "ramflux inbox copy was not written");
            self.writer = None;
        }
    }

    /// Flush and sync the copy and return its path relative to the
    /// workspace. When writing failed, or the message's erase began while
    /// it was written, the copy is removed instead.
    pub(super) fn commit(
        mut self,
        store: &ChannelStore,
        account_id: &str,
        conversation_id: &str,
        message_id: &str,
    ) -> Option<String> {
        let synced = self.writer.take().is_some_and(|writer| {
            writer
                .into_inner()
                .map_err(std::io::IntoInnerError::into_error)
                .and_then(|file| file.sync_all())
                .map_err(|error| tracing::warn!(%error, "ramflux inbox copy was not synced"))
                .is_ok()
        });
        let abandoned = self
            .abandoned
            .as_ref()
            .is_some_and(tokio_util::sync::CancellationToken::is_cancelled);
        if !synced || abandoned || fenced(store, account_id, conversation_id, message_id) {
            return None;
        }
        self.settled = true;
        Some(std::mem::take(&mut self.relative))
    }
}

impl Drop for PlainFile {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        self.writer = None;
        if let Err(error) = super::erase::remove_inbox_entry(&self.path) {
            tracing::warn!(%error, "ramflux unfinished inbox copy was not removed");
        }
    }
}

/// A reader that also writes what passes through it into a plain copy.
pub(super) struct Tee<R> {
    inner: R,
    plain: Option<PlainFile>,
}

impl<R> Tee<R> {
    pub(super) const fn new(inner: R, plain: Option<PlainFile>) -> Self {
        Self { inner, plain }
    }

    pub(super) fn into_parts(self) -> (R, Option<PlainFile>) {
        (self.inner, self.plain)
    }
}

impl<R: Read> Read for Tee<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        if let Some(plain) = self.plain.as_mut() {
            plain.write(buf.get(..read).unwrap_or_default());
        }
        Ok(read)
    }
}

/// Write the plain copy `name` of verified bytes already in memory; its
/// path relative to the workspace, or `None` when no copy was made.
pub(super) fn save_bytes(
    inner: &Inner,
    account_id: &str,
    conversation_id: &str,
    message_id: &str,
    name: &str,
    bytes: &[u8],
) -> Option<String> {
    let mut plain = PlainFile::create(inner, account_id, conversation_id, message_id, name)?;
    plain.write(bytes);
    plain.commit(&inner.store, account_id, conversation_id, message_id)
}

/// Remove the copy `name` of the active turn's message, if an earlier run
/// left one: an attachment whose fetch failed this time has no file.
pub(super) fn forget(inner: &Inner, conversation_id: &str, name: &str) {
    let Some((account, message)) = super::object_ref::media_owner(inner) else {
        return;
    };
    if !super::object_ref::valid_name(name) {
        return;
    }
    let Some(dir) = message_dir(&inner.store, &account, conversation_id, &message) else {
        return;
    };
    if let Err(error) = super::erase::remove_inbox_entry(&dir.join(name)) {
        tracing::warn!(%error, "ramflux stale inbox copy was not removed");
    }
}
