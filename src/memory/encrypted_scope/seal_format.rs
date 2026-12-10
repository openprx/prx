//! How the scope seals one record and opens it again: the record ids of
//! message rows, the sealed wrapper, and the shape check of sealed values.
//!
//! Every new seal writes format 2, `{"v":2,"kind":K,"id":R,"scope":S,"body":B}`:
//! the kind names the record class inside the authenticated plaintext, so a
//! value sealed for one class, record id or scope never opens as another. The
//! associated data and the record ids are those of format 1,
//! `{"id":R,"scope":S,"body":B}`, which readers still accept: always for
//! memories, memory events and drafts, and for message parts until the scope's
//! reseal pass has finished.

use super::EncryptedScope;
use crate::security::ramflux_aead::{CryptoError, id_hash};
use base64::Engine;
use std::sync::atomic::Ordering;

/// The record id sealed rows without an idempotency key carried before the
/// event id was part of it. Readers try it once, after the current id, for
/// such rows, so rows written before stay readable.
const LEGACY_EVENT_RECORD_ID: &str = "event";

/// The `v` of a format-2 record.
const FORMAT_V2: u64 = 2;

/// Memories, memory events and drafts are not resealed, so format 1 stays
/// readable for them.
pub(super) const STORED_V1_ACCEPTED: bool = true;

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

/// The class of a sealed record, written as `kind` inside format 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SealKind {
    /// Content (and `removed_content`) of a message row without a key.
    MsgKeylessContent,
    /// Payload (every shape, and `removed_payload`) of a row without a key.
    MsgKeylessPayload,
    /// Content (and `removed_content`) of a message row with a key.
    MsgKeyedContent,
    /// Payload (every shape, and `removed_payload`) of a row with a key.
    MsgKeyedPayload,
    /// A memory, a conversation-turn copy or the content of a draft.
    Memory,
    /// A memory event.
    MemoryEvent,
    /// The metadata of a draft.
    DraftMeta,
    /// The reject reason of a draft.
    DraftReject,
    /// The purpose, notes or tag list of a conversation profile.
    ChatProfile,
}

impl SealKind {
    /// The kind of one part of a message row; `keyed` is whether the row has
    /// an idempotency key.
    pub(super) const fn message(keyed: bool, part: EventPart) -> Self {
        match (keyed, part) {
            (false, EventPart::Content) => Self::MsgKeylessContent,
            (false, EventPart::Payload) => Self::MsgKeylessPayload,
            (true, EventPart::Content) => Self::MsgKeyedContent,
            (true, EventPart::Payload) => Self::MsgKeyedPayload,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::MsgKeylessContent => "msg.keyless.content",
            Self::MsgKeylessPayload => "msg.keyless.payload",
            Self::MsgKeyedContent => "msg.keyed.content",
            Self::MsgKeyedPayload => "msg.keyed.payload",
            Self::Memory => "memory",
            Self::MemoryEvent => "memory_event",
            Self::DraftMeta => "draft_meta",
            Self::DraftReject => "draft_reject",
            Self::ChatProfile => "chat_profile",
        }
    }
}

/// One sealed part of a message row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EventPart {
    /// The content, sealed under the row's record id.
    Content,
    /// The payload, sealed under `{record id}:payload`.
    Payload,
}

impl EventPart {
    pub(super) const fn suffix(self) -> &'static str {
        match self {
            Self::Content => "",
            Self::Payload => ":payload",
        }
    }
}

/// An opened plaintext, decoded and checked against this scope.
enum Decoded {
    /// Format 1: `{"id","scope","body"}` (no `v`).
    V1 { id: String, body: String },
    /// Format 2: `{"v":2,"kind","id","scope","body"}`.
    V2 { kind: String, id: String, body: String },
    /// A record with a `v` that is not a valid format-2 record of this scope.
    /// It is never read as format 1.
    Rejected,
}

/// What the reseal transform finds in one sealed part of a message row.
pub(super) enum PartFormat {
    /// Format 2 of the part's kind and record id: kept byte for byte.
    Current,
    /// Format 1 under the part's record id, or (row without a key) under the
    /// legacy id: the body to seal again.
    Legacy(String),
    /// Not a record of this part (another scope, damaged, refused, not
    /// sealed): kept as it is.
    Foreign,
}

/// The account key is not in memory, so a part could not be judged.
pub(super) struct KeyLocked;

/// The result of opening one value for one kind and record id.
enum Opened {
    /// A format-2 record of that kind and id.
    V2(String),
    /// A format-1 record of that id.
    V1(String),
    /// A format-2 envelope (or an unknown version) that does not match: the
    /// value is refused and no other interpretation of it is tried.
    Refused,
    /// Not a record of this scope under that id.
    Unopened,
}

impl EncryptedScope {
    /// Whether this scope's reseal pass has finished on this database in this
    /// process, after which message parts are read in format 2 only. A scope
    /// whose backend has no reseal store never finishes one.
    pub(super) fn reseal_done(&self) -> bool {
        self.reseal
            .state()
            .is_some_and(|state| state.done.load(Ordering::Acquire))
    }

    pub(super) fn seal(&self, kind: SealKind, record_id: &str, content: &str) -> Result<String, CryptoError> {
        let wrapped = serde_json::json!({
            "v": FORMAT_V2,
            "kind": kind.as_str(),
            "id": record_id,
            "scope": self.scope,
            "body": content,
        })
        .to_string();
        let blob = self
            .crypto
            .seal(&self.account_id, &self.scope, &id_hash(record_id), wrapped.as_bytes())?;
        if self.crypto.encryption_enabled() {
            Ok(base64::engine::general_purpose::STANDARD.encode(blob))
        } else {
            Ok(String::from_utf8(blob).unwrap_or_default())
        }
    }

    /// Decode an opened plaintext in either format. The scope checks of
    /// format 1 are kept as they were: a `scope` that is a string must equal
    /// this scope, and without encryption a record with no `scope` is not
    /// one. Format 2 needs `kind`, `id`, `scope` (equal to this scope) and
    /// `body` as strings. `None` when the plaintext is not a record of this
    /// scope in format 1.
    fn decode(&self, plain: &str) -> Option<Decoded> {
        let value: serde_json::Value = serde_json::from_str(plain).ok()?;
        let text = |field: &str| value.get(field).and_then(serde_json::Value::as_str);
        if let Some(version) = value.get("v") {
            if version.as_u64() != Some(FORMAT_V2) || text("scope") != Some(self.scope.as_str()) {
                return Some(Decoded::Rejected);
            }
            let (Some(kind), Some(id), Some(body)) = (text("kind"), text("id"), text("body")) else {
                return Some(Decoded::Rejected);
            };
            return Some(Decoded::V2 {
                kind: kind.to_owned(),
                id: id.to_owned(),
                body: body.to_owned(),
            });
        }
        if text("scope").is_some_and(|scope| scope != self.scope)
            || (value.get("scope").is_none() && !self.crypto.encryption_enabled())
        {
            return None;
        }
        Some(Decoded::V1 {
            id: text("id")?.to_owned(),
            body: text("body")?.to_owned(),
        })
    }

    /// Open `stored` as a record of `kind` sealed under `record_id`. A locked
    /// key reads as not opened, as for every reader.
    fn open_as(&self, kind: SealKind, record_id: &str, stored: &str) -> Opened {
        self.open_checked(kind, record_id, stored).unwrap_or(Opened::Unopened)
    }

    /// [`Self::open_as`] that reports a locked key instead of hiding it.
    fn open_checked(&self, kind: SealKind, record_id: &str, stored: &str) -> Result<Opened, KeyLocked> {
        let Some(plain) = self.open_aad_checked(&id_hash(record_id), stored)? else {
            return Ok(Opened::Unopened);
        };
        Ok(match self.decode(&plain) {
            Some(Decoded::V2 {
                kind: sealed_kind,
                id,
                body,
            }) if sealed_kind == kind.as_str() && id == record_id => Opened::V2(body),
            Some(Decoded::V2 { .. } | Decoded::Rejected) => Opened::Refused,
            Some(Decoded::V1 { id, body }) if id == record_id => Opened::V1(body),
            Some(Decoded::V1 { .. }) | None => Opened::Unopened,
        })
    }

    /// Open a record of `kind` sealed under `record_id`: format 2 of that
    /// kind and id, or format 1 of that id when `accept_v1`.
    pub(super) fn open_record(&self, kind: SealKind, record_id: &str, stored: &str, accept_v1: bool) -> Option<String> {
        match self.open_as(kind, record_id, stored) {
            Opened::V2(body) => Some(body),
            Opened::V1(body) if accept_v1 => Some(body),
            Opened::V1(_) | Opened::Refused | Opened::Unopened => None,
        }
    }

    /// Open one sealed part of a message event. Format 2 under the current
    /// record id is always read. Until the scope's reseal pass has finished,
    /// format 1 under the current record id is read too, and a row without an
    /// idempotency key is then tried once in format 1 under the legacy id it
    /// was sealed with before the event id became part of it. A format-2
    /// value that does not match ends the attempt: it is never read as
    /// format 1 or under the legacy id.
    pub(super) fn open_event_part(
        &self,
        idempotency_key: Option<&str>,
        event_id: &str,
        part: EventPart,
        stored: &str,
    ) -> Option<String> {
        let kind = SealKind::message(idempotency_key.is_some(), part);
        let accept_v1 = !self.reseal_done();
        let current = format!("{}{}", record_id_of(idempotency_key, event_id), part.suffix());
        match self.open_as(kind, &current, stored) {
            Opened::V2(body) => Some(body),
            Opened::V1(body) if accept_v1 => Some(body),
            Opened::V1(_) | Opened::Refused => None,
            Opened::Unopened if accept_v1 && idempotency_key.is_none() => {
                let legacy = format!("{LEGACY_EVENT_RECORD_ID}{}", part.suffix());
                match self.open_as(kind, &legacy, stored) {
                    Opened::V1(body) => Some(body),
                    Opened::V2(_) | Opened::Refused | Opened::Unopened => None,
                }
            }
            Opened::Unopened => None,
        }
    }

    /// Judge one sealed part of a message row for the reseal pass, the way
    /// [`Self::open_event_part`] opens it before the pass has finished (both
    /// formats, and the legacy id for a row without a key), whatever the
    /// scope's state. A locked key is reported, never taken for a part that
    /// does not open.
    pub(super) fn judge_event_part(
        &self,
        idempotency_key: Option<&str>,
        event_id: &str,
        part: EventPart,
        stored: &str,
    ) -> Result<PartFormat, KeyLocked> {
        let kind = SealKind::message(idempotency_key.is_some(), part);
        let current = format!("{}{}", record_id_of(idempotency_key, event_id), part.suffix());
        Ok(match self.open_checked(kind, &current, stored)? {
            Opened::V2(_) => PartFormat::Current,
            Opened::V1(body) => PartFormat::Legacy(body),
            Opened::Refused => PartFormat::Foreign,
            Opened::Unopened if idempotency_key.is_none() => {
                let legacy = format!("{LEGACY_EVENT_RECORD_ID}{}", part.suffix());
                match self.open_checked(kind, &legacy, stored)? {
                    Opened::V1(body) => PartFormat::Legacy(body),
                    Opened::V2(_) | Opened::Refused | Opened::Unopened => PartFormat::Foreign,
                }
            }
            Opened::Unopened => PartFormat::Foreign,
        })
    }

    /// Open a memory or the content of a draft by its stored key (the record
    /// id hash is the stored key's last segment): format 2 of kind `memory`,
    /// or format 1. Returns the record id and the body.
    pub(super) fn open_stored(&self, stored_key: &str, stored: &str) -> Option<(String, String)> {
        if !stored_key.starts_with(&self.prefix()) {
            return None;
        }
        let aad = stored_key.rsplit(':').next()?;
        let plain = self.open_aad(aad, stored)?;
        match self.decode(&plain)? {
            Decoded::V2 { kind, id, body } if kind == SealKind::Memory.as_str() => Some((id, body)),
            Decoded::V1 { id, body } => Some((id, body)),
            Decoded::V2 { .. } | Decoded::Rejected => None,
        }
    }

    /// Open `stored` under the record id hash `record_hash`. A locked key
    /// reads as not opened (readers drop such a row).
    pub(super) fn open_aad(&self, record_hash: &str, stored: &str) -> Option<String> {
        self.open_aad_checked(record_hash, stored).ok().flatten()
    }

    /// [`Self::open_aad`] that reports a locked key: `Ok(None)` when the value
    /// is not a sealed record that opens under `record_hash`.
    fn open_aad_checked(&self, record_hash: &str, stored: &str) -> Result<Option<String>, KeyLocked> {
        if !self.crypto.encryption_enabled() {
            return Ok(Some(stored.to_string()));
        }
        let Ok(blob) = base64::engine::general_purpose::STANDARD.decode(stored.as_bytes()) else {
            return Ok(None);
        };
        if !blob.starts_with(b"RF1") {
            return Ok(None);
        }
        match self.crypto.open(&self.account_id, &self.scope, record_hash, &blob) {
            Ok(plain) => Ok(String::from_utf8(plain).ok()),
            Err(CryptoError::Locked) => Err(KeyLocked),
            Err(CryptoError::AadMismatch | CryptoError::Truncated | CryptoError::Store(_)) => Ok(None),
        }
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
