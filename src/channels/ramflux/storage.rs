//! Indexed content objects and encrypted recovery metadata.
//!
//! Production content uses the transactional database store and ciphertext
//! from [`super::crypto`]. Legacy file names use collision-resistant hashed ids.
//! A first open deletes any pre-existing plaintext left in this directory.

use super::crypto::{self, AccountCrypto, CryptoError};
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error("{0}")]
    Io(String),
}

/// One opened waiting turn. `conversation` and `key` are the stored hashes.
pub struct WaitingRow {
    conversation: String,
    key: String,
    pub plaintext: Vec<u8>,
}

/// Channel files under `<workspace>/ramflux`.
pub struct ChannelStore {
    root: PathBuf,
    backend: parking_lot::Mutex<Option<crate::memory::erasure::SharedErasureStore>>,
}

impl ChannelStore {
    /// Open the store and delete leftover plaintext from before encryption.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] when the directory cannot be created.
    pub fn open(workspace: &Path) -> Result<Self, StorageError> {
        let root = workspace.join("ramflux");
        create_root(workspace, &root).map_err(|error| StorageError::Io(error.to_string()))?;
        delete_legacy_plaintext(&root);
        Ok(Self {
            root,
            backend: parking_lot::Mutex::new(None),
        })
    }

    pub fn attach(&self, backend: crate::memory::erasure::SharedErasureStore) {
        *self.backend.lock() = Some(backend);
    }

    pub fn detach(&self) {
        self.backend.lock().take();
    }

    pub fn backend(&self) -> anyhow::Result<crate::memory::erasure::SharedErasureStore> {
        self.backend
            .lock()
            .clone()
            .ok_or_else(|| crate::memory::erasure::Unsupported("transactional erasure").into())
    }

    fn put_content(
        &self,
        origin: crate::memory::erasure::ErasureOrigin,
        kind: &str,
        key: &str,
        path: &Path,
        bytes: &[u8],
    ) -> Result<(), StorageError> {
        let backend = self.backend.lock().clone();
        backend.map_or_else(
            || write_file(path, bytes),
            |backend| {
                backend
                    .put_blob(&origin, kind, &name(key), bytes)
                    .map_err(|error| StorageError::Io(error.to_string()))
            },
        )
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Write one memory or message blob.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] when sealing or the write fails.
    #[cfg(test)]
    pub fn put_message(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        message_id: &str,
        plaintext: &[u8],
    ) -> Result<PathBuf, StorageError> {
        let blob = crypto.seal(account_id, conversation_id, message_id, plaintext)?;
        let path = self.message_path(account_id, conversation_id, message_id);
        self.put_content(
            crate::memory::erasure::ErasureOrigin::new(account_id, conversation_id, message_id),
            "message",
            message_id,
            &path,
            &blob,
        )?;
        Ok(path)
    }

    /// Read one message blob. Tests use this to prove a round trip; erase does not.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] when the file is missing or cannot be opened.
    #[cfg(test)]
    pub fn get_message(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<Vec<u8>, StorageError> {
        let path = self.message_path(account_id, conversation_id, message_id);
        let backend = self.backend.lock().clone();
        let blob = if let Some(backend) = backend {
            let origin = crate::memory::erasure::ErasureOrigin::new(account_id, conversation_id, message_id);
            backend
                .get_blob(&origin.account, &origin.conversation, "message", &name(message_id))
                .map_err(|error| StorageError::Io(error.to_string()))?
                .ok_or_else(|| StorageError::Io("message missing".to_string()))?
        } else {
            std::fs::read(&path).map_err(|error| StorageError::Io(error.to_string()))?
        };
        Ok(crypto.open(account_id, conversation_id, message_id, &blob)?)
    }

    pub fn put_tool_event(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        event_id: &str,
        message_id: &str,
        plaintext: &[u8],
    ) -> Result<PathBuf, StorageError> {
        let blob = crypto.seal(account_id, conversation_id, event_id, plaintext)?;
        let path = self.event_path(account_id, conversation_id, event_id);
        self.put_content(
            crate::memory::erasure::ErasureOrigin::new(account_id, conversation_id, message_id),
            "event",
            event_id,
            &path,
            &blob,
        )?;
        Ok(path)
    }

    pub fn put_media(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        object_id: &str,
        message_id: &str,
        plaintext: &[u8],
    ) -> Result<PathBuf, StorageError> {
        let blob = crypto.seal(account_id, conversation_id, object_id, plaintext)?;
        let path = self.media_path(account_id, conversation_id, object_id);
        let backend = self.backend.lock().clone();
        let Some(backend) = backend else {
            write_file(&path, &blob)?;
            return Ok(path);
        };
        // The first message that cached the object owns it; a later message
        // carrying the same object never moves ownership.
        let origin = crate::memory::erasure::ErasureOrigin::new(account_id, conversation_id, message_id);
        let inserted = backend
            .put_blob_if_absent(&origin, "media", &name(object_id), &blob)
            .map_err(|error| StorageError::Io(error.to_string()))?;
        if !inserted {
            tracing::debug!("ramflux attachment already cached; owner unchanged");
        }
        Ok(path)
    }

    /// Seal and store one waiting turn under the erase index of its host
    /// message. Scope and record of the seal are the stored hashes, so a
    /// resume opens a row knowing only the account.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] without the transactional store, or when
    /// sealing or the write fails.
    pub fn put_waiting(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        source_message_id: &str,
        message_id: &str,
        payload: &[u8],
    ) -> Result<(), StorageError> {
        let backend = self.backend().map_err(|error| StorageError::Io(error.to_string()))?;
        let origin = crate::memory::erasure::ErasureOrigin::new(account_id, conversation_id, source_message_id);
        let key = waiting_key(message_id);
        let blob = crypto.seal(account_id, &origin.conversation, &key, payload)?;
        backend
            .put_blob(&origin, WAITING_KIND, &key, &blob)
            .map_err(|error| StorageError::Io(error.to_string()))
    }

    /// Open one waiting turn. `None` when its row is gone (bound or erased).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] when the read fails or the row does not open.
    pub fn load_waiting(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        let backend = self.backend().map_err(|error| StorageError::Io(error.to_string()))?;
        let account = name(account_id);
        let conversation = name(conversation_id);
        let key = waiting_key(message_id);
        let Some(blob) = backend
            .get_blob(&account, &conversation, WAITING_KIND, &key)
            .map_err(|error| StorageError::Io(error.to_string()))?
        else {
            return Ok(None);
        };
        Ok(Some(crypto.open(account_id, &conversation, &key, &blob)?))
    }

    /// Remove one waiting turn. A missing row is success.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] without the transactional store or when the
    /// delete fails.
    pub fn remove_waiting(
        &self,
        account_id: &str,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<(), StorageError> {
        let backend = self.backend().map_err(|error| StorageError::Io(error.to_string()))?;
        backend
            .remove_blob(
                &name(account_id),
                &name(conversation_id),
                WAITING_KIND,
                &waiting_key(message_id),
            )
            .map_err(|error| StorageError::Io(error.to_string()))
    }

    /// Open every waiting turn of the account, oldest first. A row that does
    /// not open under the account key is removed.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] when the listing fails or the account key is
    /// not available; no row is removed then.
    pub fn list_waiting(&self, crypto: &AccountCrypto, account_id: &str) -> Result<Vec<WaitingRow>, StorageError> {
        let backend = self.backend().map_err(|error| StorageError::Io(error.to_string()))?;
        let account = name(account_id);
        let rows = backend
            .list_blobs_of_kind(&account, WAITING_KIND)
            .map_err(|error| StorageError::Io(error.to_string()))?;
        let mut opened = Vec::with_capacity(rows.len());
        for (conversation, key, blob) in rows {
            match crypto.open(account_id, &conversation, &key, &blob) {
                Ok(plaintext) => opened.push(WaitingRow {
                    conversation,
                    key,
                    plaintext,
                }),
                Err(CryptoError::AadMismatch | CryptoError::Truncated) => {
                    tracing::warn!("ramflux waiting row does not open; removed");
                    if let Err(error) = backend.remove_blob(&account, &conversation, WAITING_KIND, &key) {
                        tracing::warn!(%error, "ramflux waiting row was not removed");
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(opened)
    }

    /// Remove one listed waiting turn. Failures are logged.
    pub fn remove_waiting_row(&self, account_id: &str, row: &WaitingRow) {
        let removed = self
            .backend()
            .and_then(|backend| backend.remove_blob(&name(account_id), &row.conversation, WAITING_KIND, &row.key));
        if let Err(error) = removed {
            tracing::warn!(%error, "ramflux waiting row was not removed");
        }
    }

    pub fn put_index(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        message_id: &str,
        plaintext: &[u8],
    ) -> Result<PathBuf, StorageError> {
        let record = name(message_id);
        let blob = crypto.seal(account_id, conversation_id, &record, plaintext)?;
        let path = self.index_path(account_id, conversation_id, message_id);
        write_file(&path, &blob)?;
        Ok(path)
    }

    pub fn read_index(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<Vec<u8>, StorageError> {
        let path = self.index_path(account_id, conversation_id, message_id);
        self.read_index_file(crypto, account_id, conversation_id, &path)
    }

    pub fn read_index_file(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        path: &Path,
    ) -> Result<Vec<u8>, StorageError> {
        let record = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let blob = std::fs::read(path).map_err(|error| StorageError::Io(error.to_string()))?;
        Ok(crypto.open(account_id, conversation_id, &record, &blob)?)
    }

    #[must_use]
    pub fn message_path(&self, account_id: &str, conversation_id: &str, message_id: &str) -> PathBuf {
        self.root
            .join("mem")
            .join(name(account_id))
            .join(name(conversation_id))
            .join(name(message_id))
    }

    #[must_use]
    pub fn event_path(&self, account_id: &str, conversation_id: &str, event_id: &str) -> PathBuf {
        self.root
            .join("events")
            .join(name(account_id))
            .join(name(conversation_id))
            .join(name(event_id))
    }

    #[must_use]
    pub fn media_path(&self, account_id: &str, conversation_id: &str, object_id: &str) -> PathBuf {
        self.root
            .join("media")
            .join(name(account_id))
            .join(name(conversation_id))
            .join(name(object_id))
    }

    #[must_use]
    pub fn index_path(&self, account_id: &str, conversation_id: &str, message_id: &str) -> PathBuf {
        self.root
            .join("index")
            .join(name(account_id))
            .join(name(conversation_id))
            .join(name(message_id))
    }

    /// Message ids are the file names, which are hashes. Callers that need the
    /// original id read the sealed entry. This lists the hashed file stems so
    /// a conversation erase can open each one.
    #[must_use]
    pub fn marker_path(&self, account_id: &str, conversation_id: &str) -> PathBuf {
        self.root
            .join("markers")
            .join(name(account_id))
            .join(name(conversation_id))
    }
}

/// Create `root` (`<workspace>/ramflux`) at mode 0700 when it is missing; the
/// workspace keeps the mode it has (created with the default when missing).
fn create_root(workspace: &Path, root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(workspace)?;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(root)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| StorageError::Io(error.to_string()))?;
    }
    std::fs::write(path, bytes).map_err(|error| StorageError::Io(error.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| StorageError::Io(error.to_string()))?;
    }
    Ok(())
}

fn name(value: &str) -> String {
    crypto::id_hash(value)
}

/// Blob kind of a sealed waiting turn.
const WAITING_KIND: &str = "inbound";

/// Blob kind and fixed key of a group conversation's durable `/new` epoch.
const GROUP_EPOCH_KIND: &str = "group_epoch";
const GROUP_EPOCH_KEY: &str = "epoch";

fn waiting_key(message_id: &str) -> String {
    name(&format!("inbound:{message_id}"))
}

fn delete_legacy_plaintext(root: &Path) {
    let legacy = root.join("plaintext");
    if !legacy.exists() {
        return;
    }
    tracing::warn!(
        path = %legacy.display(),
        "deleted pre-existing plaintext ramflux channel data"
    );
    let _ = std::fs::remove_dir_all(legacy);
}

/// Overwrite a file with zeros and remove it. Missing files are success.
pub fn secure_remove(path: &Path) -> Result<(), StorageError> {
    if !path.exists() {
        return Ok(());
    }
    crypto::overwrite_and_remove(path).map_err(|error| StorageError::Io(error.to_string()))
}

/// Blob kind of a reply attachment's marker row, kept until its turn ends.
/// The row holds no bytes: it places the attachment under the erase index of
/// its source message and lists it for the leftover sweep. The sealed copy
/// itself is a chunked file at [`ChannelStore::reply_output_path`].
const REPLY_OUTPUT_KIND: &str = "reply_output";

/// Erase-index media id of one reply attachment of a turn. Its sealed copy
/// lives at the media path of this id, so the media erase of a message, a
/// conversation or an account removes it.
#[must_use]
pub fn reply_output_object(turn_id: &str, attachment_id: &str) -> String {
    format!("reply_output:{turn_id}:{attachment_id}")
}

/// Stored key of one reply attachment of a turn.
#[must_use]
pub fn reply_output_key(turn_id: &str, attachment_id: &str) -> String {
    name(&reply_output_object(turn_id, attachment_id))
}

/// Create `path` for writing: new, owner-only, never through a symlink.
fn create_private(path: &Path) -> Result<std::fs::File, StorageError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| StorageError::Io(error.to_string()))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path).map_err(|error| StorageError::Io(error.to_string()))
}

/// Open `path` for reading, never through a symlink.
fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

/// Seal everything `input` yields into a new file at `path`, flushed and
/// synced. A partial file is removed on error. Returns the plaintext length.
fn write_sealed(
    crypto: &AccountCrypto,
    account_id: &str,
    scope: &str,
    record_id: &str,
    path: &Path,
    input: &mut dyn std::io::Read,
) -> Result<u64, StorageError> {
    let file = create_private(path)?;
    let mut writer = std::io::BufWriter::new(file);
    let written = crypto
        .seal_stream(account_id, scope, record_id, input, &mut writer)
        .map_err(StorageError::from)
        .and_then(|length| {
            let file = writer
                .into_inner()
                .map_err(|error| StorageError::Io(error.error().to_string()))?;
            file.sync_all().map_err(|error| StorageError::Io(error.to_string()))?;
            Ok(length)
        });
    if written.is_err() {
        if let Err(error) = secure_remove(path) {
            tracing::warn!(%error, "ramflux partial sealed file was not removed");
        }
    }
    written
}

impl ChannelStore {
    /// Where the sealed copy of one reply attachment lives, from the stored
    /// (hashed) account and conversation and the attachment's key. Equal to
    /// [`Self::media_path`] of [`reply_output_object`].
    fn reply_output_file(&self, account: &str, conversation: &str, key: &str) -> PathBuf {
        self.root.join("media").join(account).join(conversation).join(key)
    }

    /// Store one reply attachment under the erase index of its turn's source
    /// message, so deleting that message, the conversation or the account
    /// removes it: the marker row first, then the sealed copy, streamed from
    /// `input` (never whole in memory). Returns the plaintext length.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] without the transactional store, when the
    /// account key is locked, when the source message was erased, or when the
    /// write fails; nothing stays stored then.
    pub fn put_reply_output(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        source_message_id: &str,
        key: &str,
        input: &mut dyn std::io::Read,
    ) -> Result<u64, StorageError> {
        let backend = self.backend().map_err(|error| StorageError::Io(error.to_string()))?;
        let origin = crate::memory::erasure::ErasureOrigin::new(account_id, conversation_id, source_message_id);
        backend
            .put_blob(&origin, REPLY_OUTPUT_KIND, key, &[])
            .map_err(|error| StorageError::Io(error.to_string()))?;
        let path = self.reply_output_file(&origin.account, &origin.conversation, key);
        let written = write_sealed(crypto, account_id, &origin.conversation, key, &path, input);
        if written.is_err() {
            if let Err(error) = backend.remove_blob(&origin.account, &origin.conversation, REPLY_OUTPUT_KIND, key) {
                tracing::warn!(%error, "ramflux reply attachment marker was not removed");
            }
        }
        written
    }

    /// Open one reply attachment into `output`, one chunk at a time. `None`
    /// when it is gone (sent or erased); on an error the caller discards
    /// what was written.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] when the read fails or the copy does not open.
    pub fn open_reply_output(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        key: &str,
        output: &mut dyn std::io::Write,
    ) -> Result<Option<u64>, StorageError> {
        let backend = self.backend().map_err(|error| StorageError::Io(error.to_string()))?;
        let account = name(account_id);
        let conversation = name(conversation_id);
        if backend
            .get_blob(&account, &conversation, REPLY_OUTPUT_KIND, key)
            .map_err(|error| StorageError::Io(error.to_string()))?
            .is_none()
        {
            return Ok(None);
        }
        let path = self.reply_output_file(&account, &conversation, key);
        let file = match open_private(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(StorageError::Io(error.to_string())),
        };
        let mut reader = std::io::BufReader::new(file);
        Ok(Some(crypto.open_stream(
            account_id,
            &conversation,
            key,
            &mut reader,
            output,
        )?))
    }

    /// Remove one reply attachment: its sealed copy, then its marker row. A
    /// missing copy or row is success.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] without the transactional store or when a
    /// delete fails.
    pub fn remove_reply_output(&self, account_id: &str, conversation_id: &str, key: &str) -> Result<(), StorageError> {
        self.remove_reply_output_hashed(&name(account_id), &name(conversation_id), key)
    }

    fn remove_reply_output_hashed(&self, account: &str, conversation: &str, key: &str) -> Result<(), StorageError> {
        let backend = self.backend().map_err(|error| StorageError::Io(error.to_string()))?;
        secure_remove(&self.reply_output_file(account, conversation, key))?;
        backend
            .remove_blob(account, conversation, REPLY_OUTPUT_KIND, key)
            .map_err(|error| StorageError::Io(error.to_string()))
    }

    /// Remove every reply attachment of the account whose key `live` does not
    /// claim: the outputs an earlier process left when it stopped mid-turn.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] when the listing or a delete fails.
    pub fn sweep_reply_outputs(&self, account_id: &str, live: impl Fn(&str) -> bool) -> Result<(), StorageError> {
        let backend = self.backend().map_err(|error| StorageError::Io(error.to_string()))?;
        let account = name(account_id);
        let rows = backend
            .list_blobs_of_kind(&account, REPLY_OUTPUT_KIND)
            .map_err(|error| StorageError::Io(error.to_string()))?;
        for (conversation, key, _) in rows {
            if !live(&key) {
                self.remove_reply_output_hashed(&account, &conversation, &key)?;
            }
        }
        Ok(())
    }

    /// Store the group conversation's durable history epoch (advanced by `/new`).
    /// Owned by the conversation, so a single-message delete leaves it alone and
    /// `agent_revoked`, `agent_removed`, or account purge erases it.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] without the transactional store or when the
    /// write fails.
    pub fn put_group_epoch(&self, account_id: &str, conversation_id: &str, epoch: u64) -> Result<(), StorageError> {
        let backend = self.backend().map_err(|error| StorageError::Io(error.to_string()))?;
        let origin = crate::memory::erasure::ErasureOrigin::new(account_id, conversation_id, "").conversation_owner();
        backend
            .put_blob(&origin, GROUP_EPOCH_KIND, GROUP_EPOCH_KEY, &epoch.to_le_bytes())
            .map_err(|error| StorageError::Io(error.to_string()))
    }

    /// Load the group conversation's durable history epoch, or `None` when unset.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] without the transactional store or when the
    /// read fails.
    pub fn load_group_epoch(&self, account_id: &str, conversation_id: &str) -> Result<Option<u64>, StorageError> {
        let backend = self.backend().map_err(|error| StorageError::Io(error.to_string()))?;
        let Some(bytes) = backend
            .get_blob(
                &name(account_id),
                &name(conversation_id),
                GROUP_EPOCH_KIND,
                GROUP_EPOCH_KEY,
            )
            .map_err(|error| StorageError::Io(error.to_string()))?
        else {
            return Ok(None);
        };
        let Ok(raw) = <[u8; 8]>::try_from(bytes.as_slice()) else {
            return Ok(None);
        };
        Ok(Some(u64::from_le_bytes(raw)))
    }

    /// Cache one inbound attachment as a sealed chunked file at its media
    /// path, streamed from `input`. An earlier copy of the same object is
    /// replaced. Returns the plaintext length.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] when the account key is locked or the write
    /// fails; no partial file stays then.
    pub fn put_media_stream(
        &self,
        crypto: &AccountCrypto,
        account_id: &str,
        conversation_id: &str,
        object_id: &str,
        input: &mut dyn std::io::Read,
    ) -> Result<u64, StorageError> {
        let path = self.media_path(account_id, conversation_id, object_id);
        secure_remove(&path)?;
        write_sealed(crypto, account_id, conversation_id, object_id, &path, input)
    }
}
