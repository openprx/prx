//! Gateway and channel pairing guard with per-client lockout and live-config token synchronization.

use crate::security::install_owner::InstallOwnerId;
use chacha20poly1305::aead::{OsRng, rand_core::RngCore as _};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

const ATTEMPT_BUDGET: u32 = 5;
const LOCKOUT_WINDOW_SECS: u64 = 300;
const CLIENT_TABLE_CAP: usize = 1024;
const TOKEN_RANDOM_BYTES: usize = 32;
const SHA256_HEX_CHARS: usize = 64;
const SIX_DIGIT_MODULUS: u32 = 1_000_000;
const SIX_DIGIT_UNBIASED_CEIL: u32 = (u32::MAX / SIX_DIGIT_MODULUS) * SIX_DIGIT_MODULUS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenPersistence {
    /// Newly minted via `/pair` or loaded statically; not yet written to `config.toml`.
    PendingSave,
    /// Persisted to `config.toml` when `successful_reload_count()` stood at `reload_epoch`.
    /// Once a subsequent reload advances past `reload_epoch` without carrying the hash,
    /// the operator has revoked it and the guard drops it.
    WrittenAt { reload_epoch: u64 },
}

#[derive(Debug, Clone, Copy)]
struct ClientAttemptRecord {
    failures: u32,
    locked_since: Option<Instant>,
}

/// First-connect pairing authenticator and SHA-256 bearer-token registry.
#[derive(Debug, Clone)]
pub struct PairingGuard {
    enforced: bool,
    active_code: Arc<Mutex<Option<String>>>,
    issued_hashes: Arc<Mutex<HashMap<String, TokenPersistence>>>,
    client_failures: Arc<Mutex<HashMap<String, ClientAttemptRecord>>>,
    owner_identity: Option<InstallOwnerId>,
    shared_config: Option<crate::config::SharedConfig>,
}

impl PairingGuard {
    /// Initialize a [`PairingGuard`], normalizing `seed_tokens` to 64-char SHA-256 hex digests
    /// and minting a one-time 6-digit pairing code when `require_pairing` is on and no tokens exist.
    pub fn new(require_pairing: bool, seed_tokens: &[String]) -> Self {
        let initial_map: HashMap<String, TokenPersistence> = seed_tokens
            .iter()
            .map(|raw| (normalize_to_sha256_hex(raw), TokenPersistence::PendingSave))
            .collect();

        let one_time_code = (require_pairing && initial_map.is_empty()).then(mint_six_digit_code);

        Self {
            enforced: require_pairing,
            active_code: Arc::new(Mutex::new(one_time_code)),
            issued_hashes: Arc::new(Mutex::new(initial_map)),
            client_failures: Arc::new(Mutex::new(HashMap::new())),
            owner_identity: None,
            shared_config: None,
        }
    }

    /// Bind this guard to a live [`crate::config::SharedConfig`] so token additions and
    /// revocations in `gateway.paired_tokens` take effect immediately on reload.
    #[must_use]
    pub fn with_live_tokens(mut self, live_cfg: crate::config::SharedConfig) -> Self {
        self.issued_hashes.lock().clear();
        self.shared_config = Some(live_cfg);
        self
    }

    /// Remove in-memory issued hashes once they appear in the reloaded live configuration.
    pub(crate) fn forget_issued(&self, candidate_hashes: &[String]) {
        let Some(configured) = self.configured_token_hashes() else {
            return;
        };
        let mut issued = self.issued_hashes.lock();
        for digest in candidate_hashes {
            if configured.contains(digest) {
                issued.remove(digest);
            }
        }
    }

    /// Attach the [`InstallOwnerId`] represented by paired bearer credentials (HOST-1a).
    #[must_use]
    pub fn with_install_owner(mut self, owner: InstallOwnerId) -> Self {
        self.owner_identity = Some(owner);
        self
    }

    /// Read the bound [`InstallOwnerId`], if configured.
    pub const fn install_owner(&self) -> Option<&InstallOwnerId> {
        self.owner_identity.as_ref()
    }

    /// Return the current one-time pairing code when the guard is still unpaired.
    pub fn pairing_code(&self) -> Option<String> {
        self.active_code.lock().clone()
    }

    /// Whether bearer-token authentication is enforced by this guard.
    pub const fn require_pairing(&self) -> bool {
        self.enforced
    }

    /// Validate `submitted_code` on behalf of `client_key`.
    ///
    /// Returns `Ok(Some(bearer_token))` on first-time match, `Ok(None)` on mismatch,
    /// or `Err(remaining_lockout_secs)` when `client_key` has exhausted its attempt budget.
    pub async fn try_pair(&self, submitted_code: &str, client_key: &str) -> Result<Option<String>, u64> {
        let guard_clone = self.clone();
        let code_owned = submitted_code.to_owned();
        let client_owned = client_key.to_owned();

        let join = crate::runtime::blocking::spawn_blocking(move || {
            guard_clone.evaluate_pair_attempt(&code_owned, &client_owned)
        });

        match join.await {
            Ok(outcome) => outcome,
            Err(join_err) => {
                tracing::error!("pairing verification worker failed: {join_err}");
                Err(0)
            }
        }
    }

    /// Verify a presented bearer `token` in constant time across all active and newly issued hashes.
    pub fn is_authenticated(&self, token: &str) -> bool {
        if !self.enforced {
            return true;
        }

        let candidate_digest = hash_token(token);
        let configured = self.configured_token_hashes();
        let current_epoch = self.shared_config.as_ref().map(|cfg| cfg.successful_reload_count());

        let mut issued = self.issued_hashes.lock();
        if let Some(live_set) = configured.as_ref() {
            issued.retain(|digest, status| {
                if live_set.contains(digest) {
                    return false;
                }
                match (*status, current_epoch) {
                    (TokenPersistence::WrittenAt { reload_epoch }, Some(epoch_now)) => epoch_now == reload_epoch,
                    _ => true,
                }
            });
        }

        let mut matched = false;
        for valid_digest in configured.iter().flatten().chain(issued.keys()) {
            matched |= constant_time_eq(&candidate_digest, valid_digest);
        }
        matched
    }

    /// Return `true` when at least one paired bearer token is registered.
    pub fn is_paired(&self) -> bool {
        if self.configured_token_hashes().is_some_and(|set| !set.is_empty()) {
            return true;
        }
        !self.issued_hashes.lock().is_empty()
    }

    /// Collect SHA-256 token digests that still need to be persisted to `config.toml`.
    pub fn tokens(&self) -> Vec<String> {
        self.issued_hashes
            .lock()
            .iter()
            .filter(|(_digest, status)| **status == TokenPersistence::PendingSave)
            .map(|(digest, _)| digest.clone())
            .collect()
    }

    /// Mark `persisted_hashes` as written to disk prior to reload `reload_epoch`.
    pub(crate) fn mark_saved(&self, persisted_hashes: &[String], reload_epoch: u64) {
        let mut issued = self.issued_hashes.lock();
        for digest in persisted_hashes {
            if let Some(slot) = issued.get_mut(digest) {
                *slot = TokenPersistence::WrittenAt { reload_epoch };
            }
        }
    }

    fn configured_token_hashes(&self) -> Option<HashSet<String>> {
        let cfg = self.shared_config.as_ref()?.load_full();
        Some(
            cfg.gateway
                .paired_tokens
                .iter()
                .map(|entry| normalize_to_sha256_hex(entry))
                .collect(),
        )
    }

    fn evaluate_pair_attempt(&self, submitted_code: &str, client_key: &str) -> Result<Option<String>, u64> {
        {
            let failures = self.client_failures.lock();
            if let Some(rec) = failures.get(client_key)
                && rec.failures >= ATTEMPT_BUDGET
                && let Some(since) = rec.locked_since
            {
                let elapsed = since.elapsed().as_secs();
                if elapsed < LOCKOUT_WINDOW_SECS {
                    return Err(LOCKOUT_WINDOW_SECS - elapsed);
                }
            }
        }

        {
            let mut code_slot = self.active_code.lock();
            if self.configured_token_hashes().is_some_and(|set| !set.is_empty()) {
                *code_slot = None;
            }
            if let Some(expected_code) = code_slot.as_deref()
                && constant_time_eq(submitted_code.trim(), expected_code.trim())
            {
                self.client_failures.lock().remove(client_key);
                let fresh_bearer = mint_bearer_token();
                self.issued_hashes
                    .lock()
                    .insert(hash_token(&fresh_bearer), TokenPersistence::PendingSave);
                *code_slot = None;
                return Ok(Some(fresh_bearer));
            }
        }

        {
            let mut failures = self.client_failures.lock();
            if failures.len() >= CLIENT_TABLE_CAP {
                failures.retain(|_client, rec| {
                    rec.locked_since
                        .is_none_or(|since| since.elapsed().as_secs() < LOCKOUT_WINDOW_SECS)
                });
            }

            let entry = failures.entry(client_key.to_owned()).or_insert(ClientAttemptRecord {
                failures: 0,
                locked_since: None,
            });
            if entry
                .locked_since
                .is_some_and(|since| since.elapsed().as_secs() >= LOCKOUT_WINDOW_SECS)
            {
                entry.failures = 0;
                entry.locked_since = None;
            }
            entry.failures = entry.failures.saturating_add(1);
            if entry.failures >= ATTEMPT_BUDGET {
                entry.locked_since = Some(Instant::now());
            }
        }

        Ok(None)
    }
}

fn normalize_to_sha256_hex(entry: &str) -> String {
    if is_token_hash(entry) {
        entry.to_owned()
    } else {
        hash_token(entry)
    }
}

fn mint_six_digit_code() -> String {
    loop {
        let mut buf = [0_u8; 4];
        OsRng.fill_bytes(&mut buf);
        let sample = u32::from_le_bytes(buf);
        if sample < SIX_DIGIT_UNBIASED_CEIL {
            return format!("{:06}", sample % SIX_DIGIT_MODULUS);
        }
    }
}

fn mint_bearer_token() -> String {
    let mut secret_bytes = [0_u8; TOKEN_RANDOM_BYTES];
    OsRng.fill_bytes(&mut secret_bytes);
    format!("prx_{}", hex::encode(secret_bytes))
}

/// Compute the lowercase 64-character SHA-256 hex digest of a bearer token.
pub(crate) fn hash_token(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

/// Return `true` when `value` is already a 64-character ASCII hexadecimal SHA-256 digest.
pub(crate) fn is_token_hash(value: &str) -> bool {
    value.len() == SHA256_HEX_CHARS && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Compare two UTF-8 strings without short-circuiting on byte differences or length mismatches.
#[allow(clippy::needless_bitwise_bool)]
pub fn constant_time_eq(lhs: &str, rhs: &str) -> bool {
    let left = lhs.as_bytes();
    let right = rhs.as_bytes();
    let len_mismatch = left.len() ^ right.len();
    let span = left.len().max(right.len());

    let mut acc = 0_u8;
    for idx in 0..span {
        let l_byte = left.get(idx).copied().unwrap_or(0);
        let r_byte = right.get(idx).copied().unwrap_or(0);
        acc |= l_byte ^ r_byte;
    }
    (len_mismatch == 0) & (acc == 0)
}

/// Return `true` when `bind_host` is exposed beyond local loopback interfaces.
pub fn is_public_bind(bind_host: &str) -> bool {
    !matches!(
        bind_host,
        "127.0.0.1" | "localhost" | "::1" | "[::1]" | "0:0:0:0:0:0:0:1"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unpaired_guard_mints_one_time_code_and_authenticates_issued_token() {
        let guard = PairingGuard::new(true, &[]);
        assert!(!guard.is_paired());
        let code = guard.pairing_code().expect("test: initial pairing code");
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));

        let issued = guard
            .try_pair(&code, "client-1")
            .await
            .expect("test: pair attempt ok")
            .expect("test: pair code accepted");
        assert!(issued.starts_with("prx_"));
        assert!(guard.is_paired());
        assert!(guard.pairing_code().is_none(), "one-time code must be consumed");
        assert!(guard.is_authenticated(&issued));
        assert!(!guard.is_authenticated("prx_wrong"));
    }

    #[test]
    fn seeded_and_disabled_guards_behave_as_expected() {
        let seeded = PairingGuard::new(true, &["prx_existing".into()]);
        assert!(seeded.pairing_code().is_none());
        assert!(seeded.is_paired());
        assert!(seeded.is_authenticated("prx_existing"));
        assert!(!seeded.is_authenticated("prx_other"));
        for stored in seeded.tokens() {
            assert!(is_token_hash(&stored), "stored token must be SHA-256 hex");
        }

        let prehashed = PairingGuard::new(true, &[hash_token("prx_prehashed")]);
        assert!(prehashed.is_authenticated("prx_prehashed"));

        let open = PairingGuard::new(false, &[]);
        assert!(open.pairing_code().is_none());
        assert!(open.is_authenticated(""));
        assert!(open.is_authenticated("any-token"));
    }

    #[tokio::test]
    async fn brute_force_lockout_isolates_offending_client_only() {
        let guard = PairingGuard::new(true, &[]);
        for n in 0..ATTEMPT_BUDGET {
            let res = guard.try_pair(&format!("bad-{n}"), "peer-bad").await;
            assert!(res.is_ok(), "attempt {n} before budget exhaustion must not lock");
        }

        let remaining = guard
            .try_pair("bad-again", "peer-bad")
            .await
            .expect_err("test: client exceeding budget must be locked out");
        assert!(
            remaining > 0 && remaining <= LOCKOUT_WINDOW_SECS,
            "lockout seconds must fall within (0, {LOCKOUT_WINDOW_SECS}]"
        );

        assert!(
            guard.try_pair("bad-other", "peer-good").await.is_ok(),
            "independent client must not be affected by attacker lockout"
        );
    }

    #[test]
    fn constant_time_eq_and_public_bind_helpers_hold() {
        assert!(constant_time_eq("", ""));
        assert!(constant_time_eq("token-123", "token-123"));
        assert!(!constant_time_eq("token-123", "token-124"));
        assert!(!constant_time_eq("token-123", "token-12"));

        for loopback in ["127.0.0.1", "localhost", "::1", "[::1]", "0:0:0:0:0:0:0:1"] {
            assert!(!is_public_bind(loopback), "{loopback} must classify as loopback");
        }
        for exposed in ["0.0.0.0", "192.168.1.10", "10.0.0.5"] {
            assert!(is_public_bind(exposed), "{exposed} must classify as public bind");
        }
    }
}
