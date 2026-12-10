//! File-keyed ChaCha20-Poly1305 secret encryption (`enc2:`) with read-compatible legacy XOR (`enc:`) decoding.

use anyhow::{Context, Result, bail, ensure};
use chacha20poly1305::aead::{Aead, KeyInit, OsRng};
use chacha20poly1305::{AeadCore, ChaCha20Poly1305, Key, Nonce};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

const AEAD_KEY_BYTES: usize = 32;
const AEAD_NONCE_BYTES: usize = 12;
const KEY_FILENAME: &str = ".secret_key";
const PREFIX_AEAD_V2: &str = "enc2:";
const PREFIX_LEGACY_V1: &str = "enc:";

/// Mask a sensitive identifier for diagnostic output, retaining at most 4 leading scalar values.
pub fn mask_identifier(raw: &str) -> String {
    let mut iter = raw.chars();
    let mut prefix = String::with_capacity(7);
    for _ in 0..4 {
        let Some(ch) = iter.next() else {
            return "***".to_owned();
        };
        prefix.push(ch);
    }
    if iter.next().is_none() {
        "***".to_owned()
    } else {
        prefix.push_str("***");
        prefix
    }
}

/// At-rest credential sealer backed by a 256-bit key stored in `<state_dir>/.secret_key`.
#[derive(Debug, Clone)]
pub struct SecretStore {
    key_file: PathBuf,
    active: bool,
    initialize_key_on_write: bool,
}

impl SecretStore {
    /// Construct a [`SecretStore`] rooted at `state_dir`, creating `.secret_key` on first write when `enabled`.
    pub fn new(state_dir: &Path, enabled: bool) -> Self {
        Self {
            key_file: state_dir.join(KEY_FILENAME),
            active: enabled,
            initialize_key_on_write: true,
        }
    }

    /// Construct a read-only [`SecretStore`] that refuses to generate a new `.secret_key`
    /// when reading a configuration owned by another process (`prx-node`, webhook readers).
    pub fn with_existing_key(state_dir: &Path) -> Self {
        Self {
            key_file: state_dir.join(KEY_FILENAME),
            active: true,
            initialize_key_on_write: false,
        }
    }

    /// Seal `plaintext` into `enc2:<hex(12B_nonce || ciphertext || 16B_poly1305_tag)>`.
    /// Returns `plaintext` unmodified when encryption is disabled or `plaintext` is empty.
    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        if !self.active || plaintext.is_empty() {
            return Ok(plaintext.to_owned());
        }

        let raw_key = self.ensure_key_material()?;
        let cipher = build_aead_cipher(&raw_key)?;
        let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
        let sealed = cipher
            .encrypt(&nonce, plaintext.as_bytes())
            .map_err(|err| anyhow::anyhow!("ChaCha20-Poly1305 encryption failed: {err}"))?;

        let mut frame = Vec::with_capacity(AEAD_NONCE_BYTES + sealed.len());
        frame.extend_from_slice(&nonce);
        frame.extend_from_slice(&sealed);
        Ok(format!("{PREFIX_AEAD_V2}{}", encode_hex_bytes(&frame)))
    }

    /// Unseal a stored value:
    /// - `enc2:...` is authenticated and decrypted with ChaCha20-Poly1305,
    /// - `enc:...` is decoded with the legacy repeating-key XOR routine,
    /// - any unprefixed string is returned verbatim.
    pub fn decrypt(&self, stored: &str) -> Result<String> {
        if let Some(payload_hex) = stored.strip_prefix(PREFIX_AEAD_V2) {
            return self.open_aead_v2(payload_hex);
        }
        if let Some(legacy_hex) = stored.strip_prefix(PREFIX_LEGACY_V1) {
            return self.open_legacy_v1(legacy_hex);
        }
        Ok(stored.to_owned())
    }

    /// Decrypt `stored` and, when it carried the legacy `enc:` format, also return a freshly
    /// sealed `enc2:` replacement so the caller can upgrade on-disk state.
    pub fn decrypt_and_migrate(&self, stored: &str) -> Result<(String, Option<String>)> {
        if let Some(payload_hex) = stored.strip_prefix(PREFIX_AEAD_V2) {
            let clear = self.open_aead_v2(payload_hex)?;
            return Ok((clear, None));
        }
        if let Some(legacy_hex) = stored.strip_prefix(PREFIX_LEGACY_V1) {
            tracing::warn!("Decrypted legacy enc: XOR secret; re-encrypting to authenticated enc2: ChaCha20-Poly1305");
            let clear = self.open_legacy_v1(legacy_hex)?;
            let upgraded = self.encrypt(&clear)?;
            return Ok((clear, Some(upgraded)));
        }
        Ok((stored.to_owned(), None))
    }

    /// Return `true` when `stored` uses the legacy `enc:` XOR representation.
    pub fn needs_migration(stored: &str) -> bool {
        stored.starts_with(PREFIX_LEGACY_V1)
    }

    /// Return `true` when `stored` carries either `enc2:` or legacy `enc:` ciphertext framing.
    pub fn is_encrypted(stored: &str) -> bool {
        stored.starts_with(PREFIX_AEAD_V2) || stored.starts_with(PREFIX_LEGACY_V1)
    }

    /// Return `true` when `stored` carries authenticated `enc2:` ChaCha20-Poly1305 framing.
    pub fn is_secure_encrypted(stored: &str) -> bool {
        stored.starts_with(PREFIX_AEAD_V2)
    }

    /// Test helper: produce a legacy `enc:` XOR ciphertext using this store's key.
    #[cfg(test)]
    pub(crate) fn legacy_xor_value(&self, plaintext: &str) -> Result<String> {
        let raw_key = self.ensure_key_material()?;
        let masked = apply_repeating_xor(plaintext.as_bytes(), &raw_key);
        Ok(format!("{PREFIX_LEGACY_V1}{}", encode_hex_bytes(&masked)))
    }

    fn open_aead_v2(&self, payload_hex: &str) -> Result<String> {
        let frame = decode_hex_bytes(payload_hex).context("Corrupt hex encoding in enc2: secret")?;
        ensure!(
            frame.len() > AEAD_NONCE_BYTES,
            "Truncated enc2: secret payload (shorter than 12-byte nonce)"
        );

        let (nonce_slice, ciphertext_and_tag) = frame.split_at(AEAD_NONCE_BYTES);
        let raw_key = self.read_persisted_key()?;
        let cipher = build_aead_cipher(&raw_key)?;
        let clear_bytes = cipher
            .decrypt(Nonce::from_slice(nonce_slice), ciphertext_and_tag)
            .map_err(|_| anyhow::anyhow!("Secret decryption failed: wrong key or tampered ciphertext"))?;

        String::from_utf8(clear_bytes).context("Decrypted secret bytes are not valid UTF-8")
    }

    fn open_legacy_v1(&self, legacy_hex: &str) -> Result<String> {
        let masked = decode_hex_bytes(legacy_hex).context("Corrupt hex encoding in legacy enc: secret")?;
        let raw_key = self.read_persisted_key()?;
        let clear_bytes = apply_repeating_xor(&masked, &raw_key);
        String::from_utf8(clear_bytes).context("Decrypted legacy secret bytes are not valid UTF-8")
    }

    fn read_persisted_key(&self) -> Result<Vec<u8>> {
        if !self.key_file.exists() {
            bail!(
                "Missing secret key file at {}: encrypted credentials require the key that sealed them",
                self.key_file.display()
            );
        }
        let encoded = fs::read_to_string(&self.key_file)
            .with_context(|| format!("Unable to read secret key file {}", self.key_file.display()))?;
        decode_hex_bytes(encoded.trim()).context("Corrupt hex material in secret key file")
    }

    fn ensure_key_material(&self) -> Result<Vec<u8>> {
        if self.key_file.exists() || !self.initialize_key_on_write {
            return self.read_persisted_key();
        }

        let generated = ChaCha20Poly1305::generate_key(&mut OsRng).to_vec();
        if let Some(dir) = self.key_file.parent() {
            crate::util::create_secret_dir_all(dir)?;
        }
        fs::write(&self.key_file, encode_hex_bytes(&generated))
            .with_context(|| format!("Unable to write secret key file {}", self.key_file.display()))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&self.key_file, fs::Permissions::from_mode(0o600))
                .context("Unable to set 0o600 permissions on secret key file")?;
        }

        #[cfg(windows)]
        {
            let win_user = std::env::var("USERNAME").unwrap_or_default();
            let Some(acl_spec) = format_icacls_user_grant(&win_user) else {
                let _ = fs::remove_file(&self.key_file);
                bail!("Cannot restrict secret key ACL on Windows: USERNAME environment variable is unset");
            };

            match std::process::Command::new("icacls")
                .arg(&self.key_file)
                .args(["/inheritance:r", "/grant:r"])
                .arg(acl_spec)
                .output()
            {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    let _ = fs::remove_file(&self.key_file);
                    bail!(
                        "icacls failed restricting secret key permissions (status {:?}); removed key file",
                        out.status.code()
                    );
                }
                Err(io_err) => {
                    let _ = fs::remove_file(&self.key_file);
                    bail!("Unable to invoke icacls for secret key permissions ({io_err}); removed key file");
                }
            }
        }

        Ok(generated)
    }
}

fn build_aead_cipher(raw_key: &[u8]) -> Result<ChaCha20Poly1305> {
    if raw_key.len() != AEAD_KEY_BYTES {
        bail!(
            "Invalid secret key size ({} bytes, expected {AEAD_KEY_BYTES})",
            raw_key.len()
        );
    }
    Ok(ChaCha20Poly1305::new(Key::from_slice(raw_key)))
}

fn apply_repeating_xor(input: &[u8], mask: &[u8]) -> Vec<u8> {
    if mask.is_empty() {
        return input.to_vec();
    }
    input
        .iter()
        .zip(mask.iter().cycle())
        .map(|(&lhs, &rhs)| lhs ^ rhs)
        .collect()
}

fn encode_hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn decode_hex_bytes(hex_text: &str) -> Result<Vec<u8>> {
    let raw = hex_text.as_bytes();
    let (pairs, remainder) = raw.as_chunks::<2>();
    if !remainder.is_empty() {
        bail!("Hex string has odd length ({})", raw.len());
    }

    let mut out = Vec::with_capacity(pairs.len());
    for (idx, &[hi, lo]) in pairs.iter().enumerate() {
        let high_nibble = char::from(hi)
            .to_digit(16)
            .ok_or_else(|| anyhow::anyhow!("Invalid hex character at byte {}", idx * 2))?;
        let low_nibble = char::from(lo)
            .to_digit(16)
            .ok_or_else(|| anyhow::anyhow!("Invalid hex character at byte {}", idx * 2 + 1))?;
        let combined = u8::try_from(high_nibble * 16 + low_nibble)
            .map_err(|_| anyhow::anyhow!("Hex byte overflow at index {idx}"))?;
        out.push(combined);
    }
    Ok(out)
}

#[cfg(any(windows, test))]
fn format_icacls_user_grant(username: &str) -> Option<String> {
    let clean = username.trim();
    (!clean.is_empty()).then(|| format!("{clean}:F"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn identifier_masking_preserves_short_bounds_and_unicode_boundaries() {
        assert_eq!(mask_identifier("abcdefgh"), "abcd***");
        assert_eq!(mask_identifier("12345"), "1234***");
        assert_eq!(mask_identifier("1234"), "***");
        assert_eq!(mask_identifier("ab"), "***");
        assert_eq!(mask_identifier(""), "***");
        assert_eq!(mask_identifier("🦀🦀🦀🦀🦀"), "🦀🦀🦀🦀***");
    }

    #[test]
    fn aead_encrypt_decrypt_roundtrip_and_nonce_randomness() {
        let dir = TempDir::new().expect("test: temp dir");
        let store = SecretStore::new(dir.path(), true);
        let secret = "sk-test-credential-\u{41f}\u{440}\u{43e}\u{431}\u{430}-🦀";

        let c1 = store.encrypt(secret).expect("test: encrypt 1");
        let c2 = store.encrypt(secret).expect("test: encrypt 2");
        assert!(SecretStore::is_secure_encrypted(&c1), "must emit enc2: prefix");
        assert_ne!(c1, c2, "fresh random nonces must yield distinct ciphertexts");
        assert_eq!(store.decrypt(&c1).expect("test: decrypt 1"), secret);
        assert_eq!(store.decrypt(&c2).expect("test: decrypt 2"), secret);
    }

    #[test]
    fn empty_disabled_and_plaintext_values_pass_through() {
        let dir = TempDir::new().expect("test: temp dir");
        let active_store = SecretStore::new(dir.path(), true);
        assert_eq!(active_store.encrypt("").expect("test: empty"), "");
        assert_eq!(
            active_store.decrypt("plain-api-key").expect("test: passthrough"),
            "plain-api-key"
        );

        let off_store = SecretStore::new(dir.path(), false);
        assert_eq!(off_store.encrypt("raw-secret").expect("test: disabled"), "raw-secret");
    }

    #[test]
    fn tampered_ciphertext_and_foreign_keys_are_rejected() {
        let dir_a = TempDir::new().expect("test: dir a");
        let dir_b = TempDir::new().expect("test: dir b");
        let store_a = SecretStore::new(dir_a.path(), true);
        let store_b = SecretStore::new(dir_b.path(), true);

        let sealed = store_a.encrypt("protected-payload").expect("test: seal");
        let hex_body = sealed.strip_prefix(PREFIX_AEAD_V2).expect("test: enc2 prefix");
        let mut raw = decode_hex_bytes(hex_body).expect("test: decode hex");
        if let Some(byte) = raw.get_mut(AEAD_NONCE_BYTES) {
            *byte ^= 0xFF;
        }
        let forged = format!("{PREFIX_AEAD_V2}{}", encode_hex_bytes(&raw));
        assert!(store_a.decrypt(&forged).is_err(), "Poly1305 tag must reject bit flip");
        assert!(store_b.decrypt(&sealed).is_err(), "missing/different key must fail");
    }

    #[test]
    fn legacy_xor_decrypts_and_upgrades_to_aead_enc2() {
        let dir = TempDir::new().expect("test: temp dir");
        let store = SecretStore::new(dir.path(), true);
        let clear = "sk-legacy-migration-value";

        let legacy = store.legacy_xor_value(clear).expect("test: legacy xor");
        assert!(SecretStore::needs_migration(&legacy));
        assert!(SecretStore::is_encrypted(&legacy));
        assert!(!SecretStore::is_secure_encrypted(&legacy));
        assert_eq!(store.decrypt(&legacy).expect("test: legacy decrypt"), clear);

        let (restored, upgraded) = store.decrypt_and_migrate(&legacy).expect("test: migrate");
        assert_eq!(restored, clear);
        let upgraded_ct = upgraded.expect("test: must produce enc2 upgrade");
        assert!(SecretStore::is_secure_encrypted(&upgraded_ct));
        assert!(!SecretStore::needs_migration(&upgraded_ct));
        assert_eq!(store.decrypt(&upgraded_ct).expect("test: decrypt upgraded"), clear);
    }

    #[cfg(unix)]
    #[test]
    fn generated_key_file_enforces_0600_mode_and_32_byte_hex_length() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new().expect("test: temp dir");
        let store = SecretStore::new(dir.path(), true);
        store.encrypt("initialize-key").expect("test: write key");

        let key_hex = fs::read_to_string(&store.key_file).expect("test: read key");
        assert_eq!(key_hex.len(), AEAD_KEY_BYTES * 2, "key file must store 64 hex chars");

        let mode = fs::metadata(&store.key_file)
            .expect("test: key metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, ".secret_key must be owner-only 0o600");
    }

    #[test]
    fn windows_icacls_grant_formatter_trims_and_rejects_blank_names() {
        assert_eq!(format_icacls_user_grant(""), None);
        assert_eq!(format_icacls_user_grant("  \t "), None);
        assert_eq!(format_icacls_user_grant(" prx_user "), Some("prx_user:F".into()));
    }
}
