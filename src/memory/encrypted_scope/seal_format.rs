//! How the scope seals one record and opens it again: the record ids of
//! message rows, the sealed wrapper, and the shape check of sealed values.

use super::EncryptedScope;
use crate::security::ramflux_aead::{CryptoError, id_hash};
use base64::Engine;

/// The record id sealed rows without an idempotency key carried before the
/// event id was part of it. Readers try it once, after the current id, for
/// such rows, so rows written before stay readable.
const LEGACY_EVENT_RECORD_ID: &str = "event";

/// The record id a message event is sealed under: its idempotency key, else
/// `event:{event_id}`, so no two rows without a key share an id. This id is
/// bound into the seal.
pub(super) fn record_id_of(idempotency_key: Option<&str>, event_id: &str) -> String {
    idempotency_key.map_or_else(|| format!("{LEGACY_EVENT_RECORD_ID}:{event_id}"), str::to_owned)
}

/// [`record_id_of`] for an event about to be written. A row without a key has
/// its event id set by `seal_event_content` before any seal.
pub(super) fn input_record_id(input: &crate::memory::MessageEventInput) -> anyhow::Result<String> {
    let event_id = input.event_id.as_deref().unwrap_or_default();
    anyhow::ensure!(
        input.idempotency_key.is_some() || !event_id.is_empty(),
        "event id missing before seal"
    );
    Ok(record_id_of(input.idempotency_key.as_deref(), event_id))
}

impl EncryptedScope {
    pub(super) fn seal(&self, record_id: &str, content: &str) -> Result<String, CryptoError> {
        let wrapped = serde_json::json!({ "id": record_id, "scope": self.scope, "body": content }).to_string();
        let blob = self
            .crypto
            .seal(&self.account_id, &self.scope, &id_hash(record_id), wrapped.as_bytes())?;
        if self.crypto.encryption_enabled() {
            Ok(base64::engine::general_purpose::STANDARD.encode(blob))
        } else {
            Ok(String::from_utf8(blob).unwrap_or_default())
        }
    }

    pub(super) fn open_record(&self, record_id: &str, stored: &str) -> Option<String> {
        let plain = self.open_aad(&id_hash(record_id), stored)?;
        let value: serde_json::Value = serde_json::from_str(&plain).ok()?;
        if value
            .get("scope")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|scope| scope != self.scope)
            || (value.get("scope").is_none() && !self.crypto.encryption_enabled())
            || value.get("id")?.as_str()? != record_id
        {
            return None;
        }
        value.get("body").and_then(|item| item.as_str()).map(str::to_string)
    }

    /// Open one sealed part of a message event (`suffix` is empty for the
    /// content, `:payload` for the payload). The current record id is tried
    /// first; a row without an idempotency key is then tried once under the
    /// legacy id it was sealed with before the event id became part of it.
    pub(super) fn open_event_part(
        &self,
        idempotency_key: Option<&str>,
        event_id: &str,
        suffix: &str,
        stored: &str,
    ) -> Option<String> {
        let current = format!("{}{suffix}", record_id_of(idempotency_key, event_id));
        self.open_record(&current, stored).or_else(|| {
            idempotency_key
                .is_none()
                .then(|| self.open_record(&format!("{LEGACY_EVENT_RECORD_ID}{suffix}"), stored))
                .flatten()
        })
    }

    pub(super) fn open_stored(&self, stored_key: &str, stored: &str) -> Option<(String, String)> {
        if !stored_key.starts_with(&self.prefix()) {
            return None;
        }
        let aad = stored_key.rsplit(':').next()?;
        let plain = self.open_aad(aad, stored)?;
        let value: serde_json::Value = serde_json::from_str(&plain).ok()?;
        if value
            .get("scope")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|scope| scope != self.scope)
            || (value.get("scope").is_none() && !self.crypto.encryption_enabled())
        {
            return None;
        }
        let id = value.get("id").and_then(|item| item.as_str())?;
        let body = value.get("body").and_then(|item| item.as_str())?;
        Some((id.to_string(), body.to_string()))
    }

    pub(super) fn open_aad(&self, record_hash: &str, stored: &str) -> Option<String> {
        if !self.crypto.encryption_enabled() {
            return Some(stored.to_string());
        }
        let blob = base64::engine::general_purpose::STANDARD
            .decode(stored.as_bytes())
            .ok()?;
        if !blob.starts_with(b"RF1") {
            return None;
        }
        let plain = self
            .crypto
            .open(&self.account_id, &self.scope, record_hash, &blob)
            .ok()?;
        String::from_utf8(plain).ok()
    }

    /// Whether `stored` is a scope record as `seal` writes it in either mode:
    /// RF1 ciphertext (encryption on) or the JSON wrapper with a `scope` key
    /// (encryption off). Both forms are checked whatever the current mode, so a
    /// record written by another scope before the mode changed is never taken
    /// for a plaintext row. Plaintext rows never pass this check.
    pub(super) fn looks_sealed(&self, stored: &str) -> bool {
        let ciphertext = base64::engine::general_purpose::STANDARD
            .decode(stored.as_bytes())
            .is_ok_and(|blob| blob.starts_with(b"RF1"));
        ciphertext || serde_json::from_str::<serde_json::Value>(stored).is_ok_and(|value| value.get("scope").is_some())
    }
}
