//! Encrypted on-disk authentication profile store (`auth-profiles.json`) and profile data models.

mod model;
mod store;

pub use self::model::{AuthProfile, AuthProfileKind, AuthProfilesData, TokenSet, profile_id};
pub use self::store::AuthProfilesStore;
#[cfg(test)]
pub(crate) use self::store::write_legacy_token_profile;
