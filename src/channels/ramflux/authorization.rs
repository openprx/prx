//! Effective autonomy for the ramflux channel.
//!
//! The effective mode is the lower of the configured `authorization_mode`
//! (default `full`) and the `authorization` the agent-host declares in
//! `bridge.hello` (default `full` when the field is absent). Before a hello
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
/// that lowered it (`supervised (config)` or `supervised (host)`).
#[must_use]
pub fn doctor_label(mode: RamfluxAuthorizationMode, hello: Option<HelloAuthorization>) -> String {
    match (mode, hello) {
        (RamfluxAuthorizationMode::Supervised, _) => "supervised (config)".to_owned(),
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
    hello: Mutex<Option<HelloAuthorization>>,
}

impl Authority {
    #[must_use]
    pub fn from_config(config: &RamfluxConfig) -> Arc<Self> {
        Arc::new(Self {
            mode: config.authorization_mode,
            hello: Mutex::new(None),
        })
    }

    #[must_use]
    pub const fn mode(&self) -> RamfluxAuthorizationMode {
        self.mode
    }

    pub fn set_hello(&self, hello: HelloAuthorization) {
        *self.hello.lock() = Some(hello);
    }

    /// Forget the host's authorization. Only the configured mode applies until the next hello.
    pub fn clear_hello(&self) {
        *self.hello.lock() = None;
    }

    #[must_use]
    pub fn hello(&self) -> Option<HelloAuthorization> {
        *self.hello.lock()
    }

    #[must_use]
    pub fn effective(&self) -> EffectiveAutonomy {
        resolve(self.mode, self.hello())
    }

    #[must_use]
    pub fn label(&self) -> String {
        doctor_label(self.mode(), self.hello())
    }
}
