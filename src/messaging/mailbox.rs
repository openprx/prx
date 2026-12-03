//! Dormant mailbox contracts. Authority is runtime input, never deserialized
//! from a model/tool request. SQLite owns all durable mutations.

mod authorization;
pub(crate) use authorization::{UnauthorizedReason, unauthorized};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{CausalChain, DeliveryState, MessageAuth, MessageOrigin, PrxMessage, RemotePeerAttr, SessionAddr};
use crate::config::agent_name::AgentName;

pub const REPLAY_SECONDS: i64 = 604_800;
pub const GAP_SECONDS: i64 = 30;
pub const MAX_HOLES: usize = 1024;

/// The fixed opening of a sub-agent completion notice, up to the outcome.
/// The announcer writes it (`tools/sessions_spawn/mailbox_announce.rs`) and the
/// rf delete matches it to find the notice of an erased run, so both build it here.
#[must_use]
pub(crate) fn completion_notice_head(run_id: &str) -> String {
    format!("Sub-agent `{run_id}` has finished (")
}

/// The text the adoption row of a delivered message stores for `text`, the
/// message as the woken turn receives it: masked by the rule of a typed chat
/// input (`persisted_input` of the interactive surface: secrets redacted, then
/// cut at the user-message cap). The woken turn's model request carries
/// `text` itself; history, export, recall and the sync stream read this form.
/// Deterministic and idempotent, so a re-adoption writes the same row and a
/// check of a woken turn's `text` against the row compares this form.
#[must_use]
pub(crate) fn stored_text(text: &str) -> String {
    crate::chat::sanitize::sanitize_user_message_for_persistence(text)
}

/// Stable refusals, shared by store, IPC and dormant send adapters.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MailboxError {
    #[error("{0}")]
    PublicationRefused(String),
    #[error("peer_unknown")]
    PeerUnknown,
    #[error("peer_not_allowed")]
    PeerNotAllowed,
    #[error("owner_mismatch")]
    OwnerMismatch,
    /// The peer did not answer; the transport reason when one is known.
    #[error("peer_unavailable")]
    PeerUnavailable(Option<String>),
    /// The peer could not be reached for a reason other than a refused
    /// connection, a timeout or an unreachable network (for example a denied
    /// local network permission or an unreachable host).
    #[error("peer_unreachable")]
    PeerUnreachable(String),
    #[error("remote_not_enabled")]
    RemoteNotEnabled,
    #[error("invalid_address")]
    InvalidAddress,
    #[error("stream_id_required")]
    StreamIdRequired,
    #[error("invalid_metadata")]
    InvalidMetadata,
    #[error("invalid_mime")]
    InvalidMime,
    #[error("natural_key_collision")]
    NaturalKeyCollision,
    #[error("idempotency_conflict")]
    IdempotencyConflict,
    #[error("id_reuse")]
    IdReuse,
    #[error("seq_conflict")]
    SeqConflict,
    #[error("seq_gap")]
    SeqAlreadyConsumed,
    #[error("seq_stream_retired")]
    SeqStreamRetired,
    #[error("stale_incarnation")]
    StaleIncarnation,
    #[error("pin_invalid")]
    PinExpired,
    #[error("pin_invalid")]
    InvalidPin,
    #[error("recipient_pin_required")]
    PinRequired,
    #[error("scope_erasing")]
    ScopeErasing,
    #[error("history_pending")]
    Fenced,
    #[error("stale_run")]
    StaleRun,
    #[error("unknown_parent")]
    UnknownParent,
    #[error("chain_too_deep")]
    ChainDepth,
    /// Integrity bounds of an ordered stream only (`quota_seq`): open sequence
    /// holes above the consume cursor, or an exhausted sequence counter.
    #[error("quota_{0}")]
    Quota(&'static str),
    #[error("remote_tree_closed")]
    RemoteTreeClosed,
    #[error("remote_tree_resource_exhausted: send")]
    RemoteSendExhausted,
    #[error("mailbox_role_busy")]
    RoleBusy,
    #[error("mailbox_receipt_expired")]
    ReceiptExpired,
    #[error("mailbox_corrupt_state")]
    CorruptState,
    #[error("mailbox_storage_error")]
    Storage,
    #[error("mailbox_unauthorized")]
    Unauthorized,
    #[error("mailbox_identity_immutable")]
    IdentityImmutable,
}

impl MailboxError {
    /// The transport reason of an unavailable or unreachable peer.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::PeerUnavailable(reason) => reason.as_deref(),
            Self::PeerUnreachable(reason) => Some(reason),
            _ => None,
        }
    }

    /// The form a process child receives through the worker pipe: the code,
    /// then the reason after a line break when there is one.
    #[must_use]
    pub(crate) fn to_wire(&self) -> String {
        self.reason()
            .map_or_else(|| self.to_string(), |reason| format!("{self}\n{reason}"))
    }

    /// The inverse of [`Self::to_wire`] in a process child.
    #[must_use]
    pub(crate) fn from_wire(text: String) -> Self {
        match text.split_once('\n') {
            Some(("peer_unavailable", reason)) => Self::PeerUnavailable(Some(reason.to_owned())),
            Some(("peer_unreachable", reason)) => Self::PeerUnreachable(reason.to_owned()),
            _ => Self::PublicationRefused(text),
        }
    }
}

pub type MailboxResult<T> = Result<T, MailboxError>;

/// Injected clock. Tests advance it; they do not wait for retention/gap timers.
pub trait MailboxClock: Send + Sync {
    fn now(&self) -> i64;
}

pub struct SystemMailboxClock;
impl MailboxClock for SystemMailboxClock {
    fn now(&self) -> i64 {
        chrono::Utc::now().timestamp()
    }
}

/// Immutable scope snapshot. A snapshot is not authority until the store
/// checks its exact registry row, agent, current incarnation and fence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxScope {
    pub workspace_id: String,
    pub owner_id: String,
    pub scope_id: Uuid,
    pub incarnation: Uuid,
    pub generation: i64,
}

/// Verified runtime sender and one authorized destination. No Deserialize.
#[derive(Clone)]
pub struct MailboxAuthority {
    pub(crate) workspace_id: String,
    pub(crate) source: SessionAddr,
    pub(crate) destination: SessionAddr,
    pub(crate) origin: MessageOrigin,
    pub(crate) auth: Option<MessageAuth>,
    pub(crate) remote: Option<RemotePeerAttr>,
}

impl MailboxAuthority {
    /// Local runtime caller. Cross-instance/owner delivery requires the
    /// authenticated peer path, which is registered only by activation.
    pub fn local(workspace_id: String, source: SessionAddr, destination: SessionAddr) -> MailboxResult<Self> {
        validate_address(&source)?;
        validate_address(&destination)?;
        bounded(&workspace_id, 4096)?;
        if source.instance != destination.instance {
            return Err(unauthorized(UnauthorizedReason::LocalInstanceMismatch));
        }
        if source.owner != destination.owner {
            return Err(unauthorized(UnauthorizedReason::LocalOwnerMismatch));
        }
        Ok(Self {
            workspace_id,
            source,
            destination,
            origin: MessageOrigin::LocalModel,
            auth: None,
            remote: None,
        })
    }

    /// The caller must already have verified peer key possession and the
    /// grant for this exact recipient. This is not a wire parsing API.
    pub fn verified_peer(
        workspace_id: String,
        source: SessionAddr,
        destination: SessionAddr,
        auth: MessageAuth,
    ) -> MailboxResult<Self> {
        bounded(&workspace_id, 4096)?;
        validate_address(&source)?;
        validate_address(&destination)?;
        if auth.method != "mtls" {
            return Err(unauthorized(UnauthorizedReason::PeerAuthenticationMethod));
        }
        Ok(Self {
            workspace_id,
            source,
            destination,
            origin: MessageOrigin::RemotePeer,
            auth: Some(auth),
            remote: None,
        })
    }

    /// Outgoing authority is constructed by the local runtime after its send
    /// policy/peer resolver authorized this destination; never from tool JSON.
    pub fn outbound(workspace_id: String, source: SessionAddr, destination: SessionAddr) -> MailboxResult<Self> {
        bounded(&workspace_id, 4096)?;
        validate_address(&source)?;
        validate_address(&destination)?;
        if source.instance == destination.instance && source.owner != destination.owner {
            return Err(unauthorized(UnauthorizedReason::LocalOwnerMismatch));
        }
        Ok(Self {
            workspace_id,
            source,
            destination,
            origin: MessageOrigin::LocalModel,
            auth: None,
            remote: None,
        })
    }

    /// Local descendants inherit attribution only from sealed runtime input.
    #[must_use]
    pub fn inherit_remote(mut self, inherited: &super::InheritedProvenance) -> Self {
        if self.origin != MessageOrigin::RemotePeer {
            self.remote = Some(inherited.remote.clone());
        }
        self
    }

    pub(crate) fn authorize(&self, message: &PrxMessage) -> MailboxResult<()> {
        if message.to != self.destination {
            return Err(unauthorized(UnauthorizedReason::DestinationMismatch));
        }
        Ok(())
    }
}

/// Durable accept/adopt result; the wire UUID is distinct from SQLite rowids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxReceipt {
    pub row_id: i64,
    pub message_id: Uuid,
    pub stream_id: Uuid,
    pub seq: u64,
    pub state: DeliveryState,
    pub chain: CausalChain,
    pub remote: Option<RemotePeerAttr>,
    pub adopted_turn_id: Option<i64>,
    pub adopted_message_event_id: Option<Uuid>,
}

/// Publishing returns status only. Payloads leave the store exclusively
/// through scoped pending-outbox leases, never through a status replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailboxPublished {
    pub row_id: i64,
    pub message_id: Uuid,
    pub stream_id: Uuid,
    pub seq: u64,
    pub state: MailboxSendState,
    pub ack_state: Option<DeliveryState>,
    pub error: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MailboxSendState {
    Pending,
    Sent,
    Acked,
    Failed,
}

pub(crate) fn bounded(value: &str, max: usize) -> MailboxResult<()> {
    if value.is_empty() || value.len() > max || value.contains('\0') {
        return Err(MailboxError::InvalidAddress);
    }
    Ok(())
}

pub(crate) fn agent_key(agent: &str) -> MailboxResult<String> {
    AgentName::parse(agent).map_err(|_| MailboxError::InvalidAddress)?;
    Ok(if agent == "main" {
        "m".to_owned()
    } else {
        format!("n:{agent}")
    })
}

pub(crate) fn validate_address(address: &SessionAddr) -> MailboxResult<()> {
    for field in [&address.instance, &address.owner, &address.session] {
        bounded(field, 512)?;
    }
    agent_key(&address.agent)?;
    Ok(())
}

/// MIME checks only: a body has no size cap on the mailbox path. A remote
/// peer's request is bounded by the a2a listener's own network read.
pub(crate) fn validate_body(mime: &str) -> MailboxResult<()> {
    if mime.is_empty() || mime.len() > 255 || !mime.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
        return Err(MailboxError::InvalidMime);
    }
    Ok(())
}

pub(crate) fn natural_key(domain: &[u8], fields: &[&str]) -> MailboxResult<Vec<u8>> {
    let mut hash = Sha256::new();
    hash.update(domain);
    for value in fields {
        let length = u64::try_from(value.len()).map_err(|_| MailboxError::InvalidMetadata)?;
        hash.update(length.to_be_bytes());
        hash.update(value.as_bytes());
    }
    Ok(hash.finalize().to_vec())
}

pub(crate) fn ledger_key(workspace: &str, message: &PrxMessage) -> MailboxResult<Vec<u8>> {
    natural_key(
        b"prx-mailbox-ledger-v1",
        &[
            workspace,
            &message.to.owner,
            &message.to.session,
            &message.to.agent,
            &message.from.instance,
            message.idempotency.as_str(),
        ],
    )
}

pub(crate) fn outbox_key(workspace: &str, message: &PrxMessage) -> MailboxResult<Vec<u8>> {
    natural_key(
        b"prx-mailbox-outbox-v1",
        &[
            workspace,
            &message.from.owner,
            &message.from.session,
            &message.from.agent,
            &message.to.instance,
            message.idempotency.as_str(),
        ],
    )
}

/// Runtime cache owners release erased payloads before the durable erase joins.
pub trait MailboxCacheDrainer: Send + Sync {
    fn drain(&self, scope: Uuid);
}
