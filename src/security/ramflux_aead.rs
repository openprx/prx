//! Per-account data keys for ramflux channel bytes.
//!
//! Each account has a 32-byte DEK wrapped by [`super::SecretStore`]. The DEK
//! stays in memory, is zeroized on lock, and is never formatted into logs.
//! Ciphertext is ChaCha20-Poly1305. Associated data is the account, the
//! channel scope (`agent_account_id/conversation_id`), and the record id.
//!
//! Overwrite writes zeros in place and then removes the file. Copy-on-write
//! filesystems (APFS, btrfs) can keep the previous extent; destroying the DEK
//! is what makes a leftover ciphertext unreadable. The DEK is wrapped by the
//! secret-store file key, not by the OS keychain. That custody boundary is
//! recorded in `docs/rf-contract/bridge.md`.

use chacha20poly1305::aead::rand_core::RngCore;
use chacha20poly1305::aead::stream::{self, DecryptorBE32, EncryptorBE32};
use chacha20poly1305::aead::{Aead, KeyInit, OsRng, Payload};
use chacha20poly1305::{AeadCore, ChaCha20Poly1305, Key, Nonce};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const DEK_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const MAGIC: &[u8] = b"RF1";
const OVERWRITE_CHUNK: usize = 8192;
/// Header of a chunked file; distinct from [`MAGIC`] so a one-shot blob and a
/// chunked file are never taken for each other.
const STREAM_MAGIC: &[u8] = b"RF2";
/// Plaintext bytes per sealed chunk.
const STREAM_CHUNK: usize = 1 << 20;
/// Poly1305 tag appended to every sealed chunk.
const STREAM_TAG_LEN: usize = 16;

/// The 7-byte nonce prefix of `StreamBE32` over ChaCha20-Poly1305.
type StreamNonce = stream::Nonce<ChaCha20Poly1305, stream::StreamBE32<ChaCha20Poly1305>>;

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("ramflux data key is locked")]
    Locked,
    #[error("ramflux ciphertext was sealed for a different record")]
    AadMismatch,
    #[error("ramflux ciphertext is truncated")]
    Truncated,
    #[error("{0}")]
    Store(String),
}

/// Account data keys and the AEAD that uses them.
pub struct AccountCrypto {
    secrets_dir: PathBuf,
    key_dir: PathBuf,
    enabled: bool,
    deks: Mutex<HashMap<String, Zeroizing<[u8; DEK_LEN]>>>,
}

impl std::fmt::Debug for AccountCrypto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let dek_count = self.deks.lock().len();
        let deks = format!("[redacted; count={dek_count}]");
        f.debug_struct("AccountCrypto")
            .field("secrets_dir", &self.secrets_dir)
            .field("key_dir", &self.key_dir)
            .field("enabled", &self.enabled)
            .field("deks", &deks)
            .finish()
    }
}

impl AccountCrypto {
    /// Build a key manager. `secrets_dir` is the prx secret-store root.
    #[must_use]
    pub fn new(secrets_dir: impl Into<PathBuf>, data_dir: &Path, enabled: bool) -> Self {
        Self {
            secrets_dir: secrets_dir.into(),
            key_dir: data_dir.join("keys"),
            enabled,
            deks: Mutex::new(HashMap::new()),
        }
    }

    #[must_use]
    pub const fn encryption_enabled(&self) -> bool {
        self.enabled
    }

    /// Unwrap the account DEK into memory, creating one on first use.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError`] when the wrapped key cannot be read or unwrapped.
    pub fn unlock(&self, account_id: &str) -> Result<(), CryptoError> {
        if self.deks.lock().contains_key(account_id) {
            return Ok(());
        }
        let dek = match self.read_wrapped(account_id)? {
            Some(dek) => dek,
            None => {
                let dek = random_dek();
                self.write_wrapped(account_id, &dek)?;
                dek
            }
        };
        self.deks.lock().insert(account_id.to_string(), dek);
        Ok(())
    }

    /// Domain-separated keyed identifier; also used when content encryption is off.
    pub fn mac(&self, account_id: &str, domain: &str, value: &[u8]) -> Result<String, CryptoError> {
        use hmac::{Hmac, Mac};
        let deks = self.deks.lock();
        let dek = deks.get(account_id).ok_or(CryptoError::Locked)?;
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(dek.as_ref())
            .map_err(|error| CryptoError::Store(error.to_string()))?;
        mac.update(domain.as_bytes());
        mac.update(&[0]);
        mac.update(value);
        Ok(hex::encode(mac.finalize().into_bytes()))
    }

    /// Drop the in-memory DEK. Wrapped key material on disk stays.
    pub fn lock(&self, account_id: &str) {
        self.deks.lock().remove(account_id);
    }

    /// Drop every in-memory DEK.
    pub fn lock_all(&self) {
        self.deks.lock().clear();
    }

    /// Delete the wrapped key and the in-memory copy.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError`] when the key file cannot be overwritten.
    pub fn destroy(&self, account_id: &str) -> Result<(), CryptoError> {
        self.lock(account_id);
        let path = self.key_path(account_id);
        if path.exists() {
            overwrite_and_remove(&path).map_err(|error| CryptoError::Store(error.to_string()))?;
        }
        Ok(())
    }

    /// Seal `plaintext` for one record inside `scope`.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::Locked`] when the account DEK is not in memory.
    pub fn seal(
        &self,
        account_id: &str,
        scope: &str,
        record_id: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        if !self.enabled {
            return Ok(plaintext.to_vec());
        }
        let deks = self.deks.lock();
        let dek = deks.get(account_id).ok_or(CryptoError::Locked)?;
        let cipher = ChaCha20Poly1305::new(Key::from_slice(dek.as_ref()));
        let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
        let aad = associated_data(account_id, scope, record_id);
        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| CryptoError::AadMismatch)?;
        let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + ciphertext.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    /// Open a blob sealed by [`Self::seal`] for the same record.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::Locked`] or [`CryptoError::AadMismatch`].
    pub fn open(&self, account_id: &str, scope: &str, record_id: &str, blob: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if !self.enabled {
            return Ok(blob.to_vec());
        }
        let rest = blob.strip_prefix(MAGIC).ok_or(CryptoError::Truncated)?;
        if rest.len() < NONCE_LEN {
            return Err(CryptoError::Truncated);
        }
        let (nonce_bytes, ciphertext) = rest.split_at_checked(NONCE_LEN).ok_or(CryptoError::Truncated)?;
        let deks = self.deks.lock();
        let dek = deks.get(account_id).ok_or(CryptoError::Locked)?;
        let cipher = ChaCha20Poly1305::new(Key::from_slice(dek.as_ref()));
        let nonce = Nonce::from_slice(nonce_bytes);
        let aad = associated_data(account_id, scope, record_id);
        cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| CryptoError::AadMismatch)
    }

    /// Seal everything `input` yields for one record inside `scope` and write
    /// it to `output`, one [`STREAM_CHUNK`] at a time. Returns the number of
    /// plaintext bytes sealed.
    ///
    /// Layout: [`STREAM_MAGIC`], a fresh random 7-byte nonce prefix, then the
    /// chunks of the library STREAM construction (`EncryptorBE32` over
    /// ChaCha20-Poly1305, the account DEK, the record's associated data on
    /// every chunk). The final chunk is sealed with `encrypt_last`, so a cut
    /// at a chunk boundary does not open. With encryption off the bytes are
    /// copied unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::Locked`] when the account DEK is not in memory
    /// and [`CryptoError::Store`] when reading or writing fails.
    pub fn seal_stream(
        &self,
        account_id: &str,
        scope: &str,
        record_id: &str,
        input: &mut dyn Read,
        output: &mut dyn Write,
    ) -> Result<u64, CryptoError> {
        if !self.enabled {
            return std::io::copy(input, output).map_err(store_error);
        }
        let cipher = {
            let deks = self.deks.lock();
            let dek = deks.get(account_id).ok_or(CryptoError::Locked)?;
            ChaCha20Poly1305::new(Key::from_slice(dek.as_ref()))
        };
        let mut prefix = StreamNonce::default();
        OsRng.fill_bytes(prefix.as_mut_slice());
        output.write_all(STREAM_MAGIC).map_err(store_error)?;
        output.write_all(prefix.as_slice()).map_err(store_error)?;
        let aad = associated_data(account_id, scope, record_id);
        let mut encryptor = EncryptorBE32::from_aead(cipher, &prefix);
        let mut current = vec![0u8; STREAM_CHUNK];
        let mut next = vec![0u8; STREAM_CHUNK];
        let mut filled = read_full(input, &mut current)?;
        let mut total = 0u64;
        loop {
            // A full chunk may be the last one: look ahead before sealing it.
            let more = if filled == STREAM_CHUNK {
                read_full(input, &mut next)?
            } else {
                0
            };
            let msg = current.get(..filled).ok_or(CryptoError::Truncated)?;
            total = total.saturating_add(u64::try_from(filled).unwrap_or(u64::MAX));
            let payload = Payload { msg, aad: &aad };
            if more == 0 {
                let sealed = encryptor.encrypt_last(payload).map_err(|_| CryptoError::AadMismatch)?;
                output.write_all(&sealed).map_err(store_error)?;
                return Ok(total);
            }
            let sealed = encryptor.encrypt_next(payload).map_err(|_| CryptoError::AadMismatch)?;
            output.write_all(&sealed).map_err(store_error)?;
            std::mem::swap(&mut current, &mut next);
            filled = more;
        }
    }

    /// Open what [`Self::seal_stream`] wrote for the same record and write
    /// the plaintext to `output`, one chunk at a time. Returns the number of
    /// plaintext bytes written.
    ///
    /// Chunks are written as each one opens; on an error the caller discards
    /// everything written so far. A one-shot [`MAGIC`] blob is refused.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::Truncated`] for a wrong header,
    /// [`CryptoError::AadMismatch`] for a chunk that does not open (another
    /// record, tampering, a missing or extra chunk), [`CryptoError::Locked`],
    /// or [`CryptoError::Store`] when reading or writing fails.
    pub fn open_stream(
        &self,
        account_id: &str,
        scope: &str,
        record_id: &str,
        input: &mut dyn Read,
        output: &mut dyn Write,
    ) -> Result<u64, CryptoError> {
        if !self.enabled {
            return std::io::copy(input, output).map_err(store_error);
        }
        let mut magic = [0u8; 3];
        input.read_exact(&mut magic).map_err(|_| CryptoError::Truncated)?;
        if magic.as_slice() != STREAM_MAGIC {
            return Err(CryptoError::Truncated);
        }
        let mut prefix = StreamNonce::default();
        input
            .read_exact(prefix.as_mut_slice())
            .map_err(|_| CryptoError::Truncated)?;
        let cipher = {
            let deks = self.deks.lock();
            let dek = deks.get(account_id).ok_or(CryptoError::Locked)?;
            ChaCha20Poly1305::new(Key::from_slice(dek.as_ref()))
        };
        let aad = associated_data(account_id, scope, record_id);
        let mut decryptor = DecryptorBE32::from_aead(cipher, &prefix);
        let sealed_len = STREAM_CHUNK.saturating_add(STREAM_TAG_LEN);
        let mut current = vec![0u8; sealed_len];
        let mut next = vec![0u8; sealed_len];
        let mut filled = read_full(input, &mut current)?;
        let mut total = 0u64;
        loop {
            let more = if filled == sealed_len {
                read_full(input, &mut next)?
            } else {
                0
            };
            let msg = current.get(..filled).ok_or(CryptoError::Truncated)?;
            let payload = Payload { msg, aad: &aad };
            if more == 0 {
                let plain = decryptor.decrypt_last(payload).map_err(|_| CryptoError::AadMismatch)?;
                output.write_all(&plain).map_err(store_error)?;
                return Ok(total.saturating_add(u64::try_from(plain.len()).unwrap_or(u64::MAX)));
            }
            let plain = decryptor.decrypt_next(payload).map_err(|_| CryptoError::AadMismatch)?;
            output.write_all(&plain).map_err(store_error)?;
            total = total.saturating_add(u64::try_from(plain.len()).unwrap_or(u64::MAX));
            std::mem::swap(&mut current, &mut next);
            filled = more;
        }
    }

    fn key_path(&self, account_id: &str) -> PathBuf {
        self.key_dir.join(format!("{}.dek", id_hash(account_id)))
    }

    fn read_wrapped(&self, account_id: &str) -> Result<Option<Zeroizing<[u8; DEK_LEN]>>, CryptoError> {
        let path = self.key_path(account_id);
        if !path.exists() {
            return Ok(None);
        }
        let wrapped = std::fs::read_to_string(&path).map_err(|error| CryptoError::Store(error.to_string()))?;
        let store = crate::security::SecretStore::new(&self.secrets_dir, true);
        let hex_dek = store
            .decrypt(wrapped.trim())
            .map_err(|error| CryptoError::Store(error.to_string()))?;
        let bytes = hex::decode(hex_dek.trim()).map_err(|error| CryptoError::Store(error.to_string()))?;
        if bytes.len() != DEK_LEN {
            return Err(CryptoError::Store("wrapped data key has the wrong length".to_string()));
        }
        let mut dek = Zeroizing::new([0u8; DEK_LEN]);
        dek.copy_from_slice(&bytes);
        Ok(Some(dek))
    }

    fn write_wrapped(&self, account_id: &str, dek: &Zeroizing<[u8; DEK_LEN]>) -> Result<(), CryptoError> {
        crate::util::create_secret_dir_all(&self.key_dir).map_err(|error| CryptoError::Store(error.to_string()))?;
        let store = crate::security::SecretStore::new(&self.secrets_dir, true);
        let wrapped = store
            .encrypt(&hex::encode(dek.as_ref()))
            .map_err(|error| CryptoError::Store(error.to_string()))?;
        let path = self.key_path(account_id);
        std::fs::write(&path, wrapped).map_err(|error| CryptoError::Store(error.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .map_err(|error| CryptoError::Store(error.to_string()))?;
        }
        Ok(())
    }
}

/// Hex SHA-256 of `id`. File names use this so distinct ids cannot collide.
#[must_use]
pub fn id_hash(id: &str) -> String {
    hex::encode(Sha256::digest(id.as_bytes()))
}

fn store_error(error: std::io::Error) -> CryptoError {
    CryptoError::Store(error.to_string())
}

/// Fill `buf` from `input` until it is full or the input ends; returns the
/// bytes read.
fn read_full(input: &mut dyn Read, buf: &mut [u8]) -> Result<usize, CryptoError> {
    let mut filled = 0usize;
    while let Some(rest) = buf.get_mut(filled..) {
        if rest.is_empty() {
            break;
        }
        match input.read(rest) {
            Ok(0) => break,
            Ok(read) => filled = filled.saturating_add(read),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(store_error(error)),
        }
    }
    Ok(filled)
}

fn random_dek() -> Zeroizing<[u8; DEK_LEN]> {
    let mut dek = Zeroizing::new([0u8; DEK_LEN]);
    OsRng.fill_bytes(dek.as_mut());
    dek
}

fn associated_data(account_id: &str, scope: &str, record_id: &str) -> Vec<u8> {
    let mut out = Vec::new();
    push_len(&mut out, account_id.as_bytes());
    push_len(&mut out, scope.as_bytes());
    push_len(&mut out, record_id.as_bytes());
    out
}

fn push_len(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    let take = usize::try_from(len).unwrap_or(bytes.len());
    let take = take.min(bytes.len());
    if let Some(prefix) = bytes.get(..take) {
        out.extend_from_slice(prefix);
    }
}

/// Overwrite `path` with zeros without truncating, sync, then remove it.
///
/// Missing files are an error from `remove`. Copy-on-write filesystems may
/// retain the old extent; see the module docs.
///
/// # Errors
///
/// Returns an error when the file cannot be opened, written, synced, or removed.
pub fn overwrite_and_remove(path: &Path) -> std::io::Result<()> {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
        let mut remaining = meta.len();
        let zeros = [0u8; OVERWRITE_CHUNK];
        while remaining > 0 {
            let chunk = usize::try_from(remaining.min(u64::try_from(OVERWRITE_CHUNK).unwrap_or(u64::MAX)))
                .unwrap_or(OVERWRITE_CHUNK);
            let chunk = chunk.min(OVERWRITE_CHUNK);
            let Some(buf) = zeros.get(..chunk) else {
                break;
            };
            let written = file.write(buf)?;
            if written == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "ramflux overwrite wrote no bytes",
                ));
            }
            remaining = remaining.saturating_sub(u64::try_from(written).unwrap_or(0));
        }
        file.sync_all()?;
    }
    std::fs::remove_file(path)
}
