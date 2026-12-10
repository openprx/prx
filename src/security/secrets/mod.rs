//! ChaCha20-Poly1305 AEAD credential encryption (`enc2:`) and legacy `enc:` migration.

mod store;

pub use self::store::{SecretStore, mask_identifier};
