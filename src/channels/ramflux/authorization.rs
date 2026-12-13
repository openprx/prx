//! Effective autonomy for the ramflux channel.
//!
//! The effective mode is the lowest of the configured `authorization_mode`
//! (default `full`), the bound agent record's `autonomy` (unset: the main
//! agent's level) and the `authorization` the agent-host declares in
//! `bridge.hello` (deprecated, optional; default `full` when absent). Before a hello
//! only the configured mode applies.

use super::protocol::HelloAuthorization;
use crate::config::{RamfluxAuthorizationMode, RamfluxConfig};
use parking_lot::Mutex;
use std::sync::Arc;

/// Autonomy the tool loop actually runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveAutonomy {
    Full,
    Supervised,
}

impl EffectiveAutonomy {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Supervised => "supervised",
        }
    }
}

/// Combine the operator's mode with the latest hello: the lower of the two.
#[must_use]
pub const fn resolve(mode: RamfluxAuthorizationMode, hello: Option<HelloAuthorization>) -> EffectiveAutonomy {
    match (mode, hello) {
        (RamfluxAuthorizationMode::Supervised, _) | (_, Some(HelloAuthorization::Supervised)) => {
            EffectiveAutonomy::Supervised
        }
        (RamfluxAuthorizationMode::Full, Some(HelloAuthorization::Full) | None) => EffectiveAutonomy::Full,
    }
}

/// Label shown by `prx channel doctor`: `full`, or `supervised` with the side
/// that lowered it (`supervised (config)`, `supervised (agent)` or
/// `supervised (host)`).
#[must_use]
pub fn doctor_label(
    mode: RamfluxAuthorizationMode,
    agent_supervised: bool,
    hello: Option<HelloAuthorization>,
) -> String {
    match (mode, hello) {
        (RamfluxAuthorizationMode::Supervised, _) => "supervised (config)".to_owned(),
        _ if agent_supervised => "supervised (agent)".to_owned(),
        (RamfluxAuthorizationMode::Full, Some(HelloAuthorization::Supervised)) => "supervised (host)".to_owned(),
        (RamfluxAuthorizationMode::Full, Some(HelloAuthorization::Full) | None) => {
            EffectiveAutonomy::Full.as_str().to_owned()
        }
    }
}

/// Atomic view of the configured mode and the latest handshake.
#[derive(Debug)]
pub struct Authority {
    mode: RamfluxAuthorizationMode,
    /// The bound agent record's level is below full (supervised or read-only).
    agent_supervised: bool,
    hello: Mutex<Option<HelloAuthorization>>,
    /// The latest hello listed `turn_status_provider_waiting_v1`.
    provider_waiting: std::sync::atomic::AtomicBool,
    /// The latest hello listed `bridge_attachment_refused_v1`.
    attachment_refused: std::sync::atomic::AtomicBool,
    /// The latest hello of this process listed `bridge_unsolicited_turn_v1`.
    /// Unlike the other flags it is kept across a disconnect, until the next
    /// hello replaces it: a turn started while no host is connected is queued
    /// for replay as any reply is. Whether its queued frames go out is decided
    /// by the next hello alone: they are dropped when it does not list the
    /// token.
    unsolicited_turn: std::sync::atomic::AtomicBool,
    /// The latest hello listed `bridge_group_roster_v1`.
    supports_group_roster: std::sync::atomic::AtomicBool,
    /// The latest hello listed `bridge_reply_mentions_v1`.
    supports_reply_mentions: std::sync::atomic::AtomicBool,
}

impl Authority {
    /// The configured mode together with the bound agent record's level: the
    /// effective mode is the lowest of the channel mode, the agent and the hello.
    #[must_use]
    pub fn for_agent(config: &RamfluxConfig, agent_supervised: bool) -> Arc<Self> {
        Arc::new(Self {
            mode: config.authorization_mode,
            agent_supervised,
            hello: Mutex::new(None),
            provider_waiting: std::sync::atomic::AtomicBool::new(false),
            attachment_refused: std::sync::atomic::AtomicBool::new(false),
            unsolicited_turn: std::sync::atomic::AtomicBool::new(false),
            supports_group_roster: std::sync::atomic::AtomicBool::new(false),
            supports_reply_mentions: std::sync::atomic::AtomicBool::new(false),
        })
    }

    #[must_use]
    pub const fn mode(&self) -> RamfluxAuthorizationMode {
        self.mode
    }

    pub fn set_hello(&self, hello: HelloAuthorization) {
        *self.hello.lock() = Some(hello);
    }

    /// Record whether the hello of this connection listed
    /// `turn_status_provider_waiting_v1`.
    pub fn set_provider_waiting(&self, listed: bool) {
        self.provider_waiting
            .store(listed, std::sync::atomic::Ordering::Release);
    }

    /// Whether the connected host shows `provider_waiting` turn states.
    #[must_use]
    pub fn provider_waiting(&self) -> bool {
        self.provider_waiting.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Record whether the hello of this connection listed
    /// `bridge_attachment_refused_v1`.
    pub fn set_attachment_refused(&self, listed: bool) {
        self.attachment_refused
            .store(listed, std::sync::atomic::Ordering::Release);
    }

    /// Whether the connected host takes `attachment.refused` frames.
    #[must_use]
    pub fn attachment_refused(&self) -> bool {
        self.attachment_refused.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Record whether the hello of this connection listed
    /// `bridge_unsolicited_turn_v1`.
    pub fn set_unsolicited_turn(&self, listed: bool) {
        self.unsolicited_turn
            .store(listed, std::sync::atomic::Ordering::Release);
    }

    /// Whether the latest hello of this process takes unsolicited turns. A
    /// disconnect keeps the answer; the next hello replaces it.
    #[must_use]
    pub fn unsolicited_turn(&self) -> bool {
        self.unsolicited_turn.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Record whether the hello of this connection listed
    /// `bridge_group_roster_v1`.
    pub fn set_group_roster(&self, listed: bool) {
        self.supports_group_roster
            .store(listed, std::sync::atomic::Ordering::Release);
    }

    /// Whether the connected host supports `group.peers`.
    #[must_use]
    pub fn supports_group_roster(&self) -> bool {
        self.supports_group_roster.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Record whether the hello of this connection listed
    /// `bridge_reply_mentions_v1`.
    pub fn set_reply_mentions(&self, listed: bool) {
        self.supports_reply_mentions
            .store(listed, std::sync::atomic::Ordering::Release);
    }

    /// Whether the connected host accepts `mentions` on group `reply.text` frames.
    #[must_use]
    pub fn supports_reply_mentions(&self) -> bool {
        self.supports_reply_mentions.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Forget the host's authorization and capabilities, except
    /// `bridge_unsolicited_turn_v1` (see [`Self::unsolicited_turn`]). Only the configured
    /// mode applies until the next hello.
    pub fn clear_hello(&self) {
        *self.hello.lock() = None;
        self.set_provider_waiting(false);
        self.set_attachment_refused(false);
        self.set_group_roster(false);
        self.set_reply_mentions(false);
    }

    #[must_use]
    pub fn hello(&self) -> Option<HelloAuthorization> {
        *self.hello.lock()
    }

    #[must_use]
    pub fn effective(&self) -> EffectiveAutonomy {
        if self.agent_supervised {
            return EffectiveAutonomy::Supervised;
        }
        resolve(self.mode, self.hello())
    }

    #[must_use]
    pub fn label(&self) -> String {
        doctor_label(self.mode(), self.agent_supervised, self.hello())
    }
}
