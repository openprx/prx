//! First-connect device pairing, SHA-256 bearer-token verification, and constant-time comparisons.

mod guard;

pub use self::guard::{PairingGuard, constant_time_eq, is_public_bind};
pub(crate) use self::guard::{hash_token, is_token_hash};
