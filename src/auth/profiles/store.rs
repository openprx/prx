//! File-locked, encrypted persistence for `auth-profiles.json`.

use super::model::{AuthProfile, AuthProfileKind, AuthProfilesData, SCHEMA_VERSION_V1, TokenSet};
use crate::security::SecretStore;
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const STORE_FILE_NAME: &str = "auth-profiles.json";
const LOCK_FILE_NAME: &str = "auth-profiles.lock";
const LOCK_POLL_INTERVAL_MS: u64 = 50;
const LOCK_MAX_WAIT_MS: u64 = 10_000;

/// Persistent manager for `auth-profiles.json` backed by [`SecretStore`] encryption
/// and an exclusive lockfile (`auth-profiles.lock`).
#[derive(Debug, Clone)]
pub struct AuthProfilesStore {
    store_file: PathBuf,
    lock_file: PathBuf,
    cipher: SecretStore,
}

impl AuthProfilesStore {
    /// Point a store handle at `state_dir/auth-profiles.json`.
    pub fn new(state_dir: &Path, encrypt_secrets: bool) -> Self {
        Self {
            store_file: state_dir.join(STORE_FILE_NAME),
            lock_file: state_dir.join(LOCK_FILE_NAME),
            cipher: SecretStore::new(state_dir, encrypt_secrets),
        }
    }

    /// Filesystem location of `auth-profiles.json`.
    pub fn path(&self) -> &Path {
        &self.store_file
    }

    /// Load all profiles under the lock, migrating any legacy `enc:` ciphertexts to `enc2:` on disk.
    pub fn load(&self) -> Result<AuthProfilesData> {
        let _guard = self.lock_exclusive()?;
        self.decode_store_under_lock(true)
    }

    /// Read all profiles without mutating the filesystem (D-080 / D-083 C-4 / D-084 E-3).
    ///
    /// When the store file does not yet exist, returns an empty snapshot without
    /// creating `state_dir` or `auth-profiles.lock`. Legacy `enc:` fields are
    /// decrypted in memory without rewriting `auth-profiles.json`.
    pub fn load_read_only(&self) -> Result<AuthProfilesData> {
        if !self.store_file.try_exists()? {
            return Ok(AuthProfilesData::default());
        }
        let _guard = self.lock_exclusive()?;
        self.decode_store_under_lock(false)
    }

    /// Insert or overwrite `profile`, optionally marking it active for `profile.provider`.
    pub fn upsert_profile(&self, mut profile: AuthProfile, set_active: bool) -> Result<()> {
        let _guard = self.lock_exclusive()?;
        let mut snapshot = self.decode_store_under_lock(true)?;

        let stamp = Utc::now();
        profile.updated_at = stamp;
        if let Some(prior) = snapshot.profiles.get(&profile.id) {
            profile.created_at = prior.created_at;
        }
        if set_active {
            snapshot
                .active_profiles
                .insert(profile.provider.clone(), profile.id.clone());
        }

        snapshot.profiles.insert(profile.id.clone(), profile);
        snapshot.updated_at = stamp;
        self.encode_store_under_lock(&snapshot)
    }

    /// Conditionally insert or replace `profile` atomically under the store lock
    /// when `predicate` approves the currently stored entry (`None` if absent).
    /// Never modifies `active_profiles`.
    pub fn upsert_profile_checked(
        &self,
        mut profile: AuthProfile,
        predicate: impl FnOnce(Option<&AuthProfile>) -> bool,
    ) -> Result<bool> {
        let _guard = self.lock_exclusive()?;
        let mut snapshot = self.decode_store_under_lock(true)?;
        let current = snapshot.profiles.get(&profile.id);
        if !predicate(current) {
            return Ok(false);
        }

        let stamp = Utc::now();
        profile.updated_at = stamp;
        if let Some(prior) = current {
            profile.created_at = prior.created_at;
        }

        snapshot.profiles.insert(profile.id.clone(), profile);
        snapshot.updated_at = stamp;
        self.encode_store_under_lock(&snapshot)?;
        Ok(true)
    }

    /// Delete `profile_id` and clear any active-profile pointer referencing it.
    pub fn remove_profile(&self, profile_id: &str) -> Result<bool> {
        let _guard = self.lock_exclusive()?;
        let mut snapshot = self.decode_store_under_lock(true)?;

        if snapshot.profiles.remove(profile_id).is_none() {
            return Ok(false);
        }

        snapshot
            .active_profiles
            .retain(|_provider, selected_id| selected_id != profile_id);
        snapshot.updated_at = Utc::now();
        self.encode_store_under_lock(&snapshot)?;
        Ok(true)
    }

    /// Mark an existing `profile_id` as the active profile for `provider`.
    pub fn set_active_profile(&self, provider: &str, profile_id: &str) -> Result<()> {
        let _guard = self.lock_exclusive()?;
        let mut snapshot = self.decode_store_under_lock(true)?;

        if !snapshot.profiles.contains_key(profile_id) {
            bail!("Auth profile not found: {profile_id}");
        }

        snapshot
            .active_profiles
            .insert(provider.to_owned(), profile_id.to_owned());
        snapshot.updated_at = Utc::now();
        self.encode_store_under_lock(&snapshot)
    }

    /// Remove any active-profile selection recorded for `provider`.
    pub fn clear_active_profile(&self, provider: &str) -> Result<()> {
        let _guard = self.lock_exclusive()?;
        let mut snapshot = self.decode_store_under_lock(true)?;
        snapshot.active_profiles.remove(provider);
        snapshot.updated_at = Utc::now();
        self.encode_store_under_lock(&snapshot)
    }

    /// Mutate an existing profile in place under the exclusive lock and persist the result.
    pub fn update_profile<F>(&self, profile_id: &str, mut mutate: F) -> Result<AuthProfile>
    where
        F: FnMut(&mut AuthProfile) -> Result<()>,
    {
        let _guard = self.lock_exclusive()?;
        let mut snapshot = self.decode_store_under_lock(true)?;

        let entry = snapshot
            .profiles
            .get_mut(profile_id)
            .ok_or_else(|| anyhow::anyhow!("Auth profile not found: {profile_id}"))?;

        mutate(entry)?;
        let now = Utc::now();
        entry.updated_at = now;
        let cloned = entry.clone();
        snapshot.updated_at = now;
        self.encode_store_under_lock(&snapshot)?;
        Ok(cloned)
    }

    fn decode_store_under_lock(&self, write_back_migrations: bool) -> Result<AuthProfilesData> {
        let mut disk_doc = self.read_disk_document()?;
        let mut dirty_migration = false;
        let mut decoded_profiles = BTreeMap::new();

        for (entry_id, wire) in &mut disk_doc.profiles {
            let access = self.unseal_field(&mut wire.access_token, &mut dirty_migration)?;
            let refresh = self.unseal_field(&mut wire.refresh_token, &mut dirty_migration)?;
            let oidc_id = self.unseal_field(&mut wire.id_token, &mut dirty_migration)?;
            let bearer = self.unseal_field(&mut wire.token, &mut dirty_migration)?;

            let kind = AuthProfileKind::from_wire_tag(&wire.kind)?;
            let oauth_bundle = match kind {
                AuthProfileKind::OAuth => {
                    let access_token =
                        access.ok_or_else(|| anyhow::anyhow!("OAuth profile missing access_token: {entry_id}"))?;
                    let expires_at = wire.expires_at.as_deref().map(parse_rfc3339_utc).transpose()?;
                    Some(TokenSet {
                        access_token,
                        refresh_token: refresh,
                        id_token: oidc_id,
                        expires_at,
                        token_type: wire.token_type.clone(),
                        scope: wire.scope.clone(),
                    })
                }
                AuthProfileKind::Token => None,
            };

            decoded_profiles.insert(
                entry_id.clone(),
                AuthProfile {
                    id: entry_id.clone(),
                    provider: wire.provider.clone(),
                    profile_name: wire.profile_name.clone(),
                    kind,
                    account_id: wire.account_id.clone(),
                    workspace_id: wire.workspace_id.clone(),
                    token_set: oauth_bundle,
                    token: bearer,
                    metadata: wire.metadata.clone(),
                    created_at: parse_rfc3339_or_now(&wire.created_at),
                    updated_at: parse_rfc3339_or_now(&wire.updated_at),
                },
            );
        }

        if dirty_migration && write_back_migrations {
            self.write_disk_document(&disk_doc)?;
        }

        Ok(AuthProfilesData {
            schema_version: disk_doc.schema_version,
            updated_at: parse_rfc3339_or_now(&disk_doc.updated_at),
            active_profiles: disk_doc.active_profiles,
            profiles: decoded_profiles,
        })
    }

    fn encode_store_under_lock(&self, data: &AuthProfilesData) -> Result<()> {
        let mut wire_profiles = BTreeMap::new();

        for (entry_id, item) in &data.profiles {
            let (access_token, refresh_token, id_token, expires_at, token_type, scope) =
                if let (AuthProfileKind::OAuth, Some(bundle)) = (item.kind, item.token_set.as_ref()) {
                    (
                        self.seal_field(Some(bundle.access_token.as_str()))?,
                        self.seal_field(bundle.refresh_token.as_deref())?,
                        self.seal_field(bundle.id_token.as_deref())?,
                        bundle.expires_at.as_ref().map(DateTime::to_rfc3339),
                        bundle.token_type.clone(),
                        bundle.scope.clone(),
                    )
                } else {
                    (None, None, None, None, None, None)
                };

            let sealed_token = self.seal_field(item.token.as_deref())?;

            wire_profiles.insert(
                entry_id.clone(),
                WireProfileEntry {
                    provider: item.provider.clone(),
                    profile_name: item.profile_name.clone(),
                    kind: item.kind.wire_tag().to_owned(),
                    account_id: item.account_id.clone(),
                    workspace_id: item.workspace_id.clone(),
                    access_token,
                    refresh_token,
                    id_token,
                    token: sealed_token,
                    expires_at,
                    token_type,
                    scope,
                    created_at: item.created_at.to_rfc3339(),
                    updated_at: item.updated_at.to_rfc3339(),
                    metadata: item.metadata.clone(),
                },
            );
        }

        let doc = WireProfilesDocument {
            schema_version: SCHEMA_VERSION_V1,
            updated_at: data.updated_at.to_rfc3339(),
            active_profiles: data.active_profiles.clone(),
            profiles: wire_profiles,
        };
        self.write_disk_document(&doc)
    }

    fn read_disk_document(&self) -> Result<WireProfilesDocument> {
        if !self.store_file.exists() {
            return Ok(WireProfilesDocument::default());
        }

        let raw = fs::read(&self.store_file)
            .with_context(|| format!("Unable to read auth profile store {}", self.store_file.display()))?;
        if raw.is_empty() {
            return Ok(WireProfilesDocument::default());
        }

        let mut doc: WireProfilesDocument = serde_json::from_slice(&raw)
            .with_context(|| format!("Malformed JSON in auth profile store {}", self.store_file.display()))?;

        if doc.schema_version == 0 {
            doc.schema_version = SCHEMA_VERSION_V1;
        }
        if doc.schema_version > SCHEMA_VERSION_V1 {
            bail!(
                "Unsupported auth profile schema version {} (max supported: {})",
                doc.schema_version,
                SCHEMA_VERSION_V1
            );
        }
        Ok(doc)
    }

    fn write_disk_document(&self, doc: &WireProfilesDocument) -> Result<()> {
        if let Some(dir) = self.store_file.parent() {
            crate::util::create_secret_dir_all(dir)
                .with_context(|| format!("Unable to create auth profile directory {}", dir.display()))?;
        }

        let payload = serde_json::to_vec_pretty(doc).context("Unable to serialize auth profiles JSON")?;
        let nonce_ns = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        let staging_name = format!("{STORE_FILE_NAME}.tmp.{}.{nonce_ns}", std::process::id());
        let staging_path = self.store_file.with_file_name(staging_name);

        // PMM-D-6: stage exclusively with owner-only permissions (0600), fsync before rename,
        // and clean up the staging artifact on any failure.
        let replace_outcome = Self::create_owner_only_file(&staging_path, &payload).and_then(|()| {
            fs::rename(&staging_path, &self.store_file)
                .with_context(|| format!("Unable to atomically replace {}", self.store_file.display()))
        });

        if let Err(err) = replace_outcome {
            if let Err(unlink_err) = fs::remove_file(&staging_path)
                && unlink_err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(
                    path = %staging_path.display(),
                    error = %unlink_err,
                    "failed cleaning up staging auth profile file"
                );
            }
            return Err(err);
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&self.store_file, fs::Permissions::from_mode(0o600))
                .with_context(|| format!("Unable to set 0o600 permissions on {}", self.store_file.display()))?;
        }

        if let Some(dir) = self.store_file.parent() {
            fs::File::open(dir)
                .and_then(|handle| handle.sync_all())
                .with_context(|| format!("Unable to fsync directory {}", dir.display()))?;
        }

        Ok(())
    }

    fn create_owner_only_file(target: &Path, contents: &[u8]) -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }

        let mut handle = opts
            .open(target)
            .with_context(|| format!("Unable to open exclusive staging file {}", target.display()))?;
        handle
            .write_all(contents)
            .with_context(|| format!("Unable to write staging file {}", target.display()))?;
        handle
            .sync_all()
            .with_context(|| format!("Unable to flush staging file {}", target.display()))
    }

    fn seal_field(&self, plain: Option<&str>) -> Result<Option<String>> {
        match plain {
            Some(non_empty) if !non_empty.is_empty() => self.cipher.encrypt(non_empty).map(Some),
            _ => Ok(None),
        }
    }

    fn unseal_field(&self, slot: &mut Option<String>, migrated_flag: &mut bool) -> Result<Option<String>> {
        let Some(raw) = slot.as_deref() else {
            return Ok(None);
        };
        if raw.is_empty() {
            return Ok(None);
        }
        let (decrypted, upgraded_ciphertext) = self.cipher.decrypt_and_migrate(raw)?;
        if let Some(reencrypted) = upgraded_ciphertext {
            *slot = Some(reencrypted);
            *migrated_flag = true;
        }
        Ok(Some(decrypted))
    }

    fn lock_exclusive(&self) -> Result<ExclusiveFileLock> {
        if let Some(dir) = self.lock_file.parent() {
            crate::util::create_secret_dir_all(dir)
                .with_context(|| format!("Unable to prepare lock directory {}", dir.display()))?;
        }

        let mut elapsed_ms = 0_u64;
        loop {
            match OpenOptions::new().create_new(true).write(true).open(&self.lock_file) {
                Ok(mut handle) => {
                    let _ = writeln!(handle, "pid={}", std::process::id());
                    return Ok(ExclusiveFileLock {
                        file: self.lock_file.clone(),
                    });
                }
                Err(io_err) if io_err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if elapsed_ms >= LOCK_MAX_WAIT_MS {
                        bail!("Timed out acquiring auth profile lock {}", self.lock_file.display());
                    }
                    thread::sleep(Duration::from_millis(LOCK_POLL_INTERVAL_MS));
                    elapsed_ms = elapsed_ms.saturating_add(LOCK_POLL_INTERVAL_MS);
                }
                Err(io_err) => {
                    return Err(io_err)
                        .with_context(|| format!("Unable to create auth profile lock {}", self.lock_file.display()));
                }
            }
        }
    }
}

struct ExclusiveFileLock {
    file: PathBuf,
}

impl Drop for ExclusiveFileLock {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_file(&self.file)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(path = %self.file.display(), "ignoring lock cleanup error: {err}");
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WireProfilesDocument {
    #[serde(default = "schema_v1")]
    schema_version: u32,
    #[serde(default = "now_rfc3339_string")]
    updated_at: String,
    #[serde(default)]
    active_profiles: BTreeMap<String, String>,
    #[serde(default)]
    profiles: BTreeMap<String, WireProfileEntry>,
}

impl Default for WireProfilesDocument {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION_V1,
            updated_at: now_rfc3339_string(),
            active_profiles: BTreeMap::new(),
            profiles: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct WireProfileEntry {
    provider: String,
    profile_name: String,
    kind: String,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default = "now_rfc3339_string")]
    created_at: String,
    #[serde(default = "now_rfc3339_string")]
    updated_at: String,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
}

const fn schema_v1() -> u32 {
    SCHEMA_VERSION_V1
}

fn now_rfc3339_string() -> String {
    Utc::now().to_rfc3339()
}

fn parse_rfc3339_utc(text: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .map(|parsed| parsed.with_timezone(&Utc))
        .with_context(|| format!("Invalid RFC3339 timestamp: {text}"))
}

fn parse_rfc3339_or_now(text: &str) -> DateTime<Utc> {
    parse_rfc3339_utc(text).unwrap_or_else(|_| Utc::now())
}

/// Test fixture helper: create an `auth-profiles.json` inside `dir` containing one
/// static token profile encrypted with the legacy `enc:` XOR cipher.
#[cfg(test)]
pub(crate) fn write_legacy_token_profile(dir: &Path, provider: &str, secret: &str) -> PathBuf {
    let handle = AuthProfilesStore::new(dir, true);
    handle
        .upsert_profile(AuthProfile::new_token(provider, "default", secret.to_owned()), true)
        .expect("test: initial profile write");
    let legacy_cipher = SecretStore::new(dir, true)
        .legacy_xor_value(secret)
        .expect("test: legacy xor ciphertext");
    let mut parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(handle.path()).expect("test: read profiles json"))
            .expect("test: parse profiles json");
    let map = parsed
        .get_mut("profiles")
        .and_then(serde_json::Value::as_object_mut)
        .expect("test: profiles map");
    for entry in map.values_mut() {
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("token".into(), serde_json::json!(legacy_cipher));
        }
    }
    fs::write(
        handle.path(),
        serde_json::to_vec_pretty(&parsed).expect("test: encode legacy json"),
    )
    .expect("test: overwrite legacy profiles json");
    handle.path().to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn encrypted_oauth_profile_roundtrips_cleanly() {
        let dir = TempDir::new().expect("test: temp dir");
        let store = AuthProfilesStore::new(dir.path(), true);

        let mut entry = AuthProfile::new_oauth(
            "openai-codex",
            "default",
            TokenSet {
                access_token: "access-123".into(),
                refresh_token: Some("refresh-123".into()),
                id_token: None,
                expires_at: Some(Utc::now() + chrono::Duration::hours(1)),
                token_type: Some("Bearer".into()),
                scope: Some("openid offline_access".into()),
            },
        );
        entry.account_id = Some("acct_123".into());

        store
            .upsert_profile(entry.clone(), true)
            .expect("test: upsert encrypted oauth");

        let snapshot = store.load().expect("test: load encrypted oauth");
        let restored = snapshot.profiles.get(&entry.id).expect("test: stored profile");
        assert_eq!(restored.provider, "openai-codex", "provider must match");
        assert_eq!(restored.profile_name, "default", "profile_name must match");
        assert_eq!(
            restored.account_id.as_deref(),
            Some("acct_123"),
            "account_id must roundtrip"
        );
        assert_eq!(
            restored.token_set.as_ref().and_then(|ts| ts.refresh_token.as_deref()),
            Some("refresh-123"),
            "refresh_token must decrypt"
        );

        let on_disk = tokio::fs::read_to_string(store.path())
            .await
            .expect("test: read raw json");
        assert!(on_disk.contains("enc2:"), "secrets must be AEAD-encrypted at rest");
        assert!(
            !on_disk.contains("refresh-123"),
            "refresh token must not appear in plaintext"
        );
        assert!(
            !on_disk.contains("access-123"),
            "access token must not appear in plaintext"
        );
    }

    #[tokio::test]
    async fn encrypted_static_token_roundtrips_without_leaking_ciphertext_prefix() {
        let dir = TempDir::new().expect("test: temp dir");
        let store = AuthProfilesStore::new(dir.path(), true);
        let entry = AuthProfile::new_token("moonshot", "default", "moonshot-token-123".into());

        store.upsert_profile(entry.clone(), true).expect("test: upsert token");

        let on_disk = tokio::fs::read_to_string(store.path())
            .await
            .expect("test: read raw json");
        assert!(on_disk.contains("enc2:"), "token must be encrypted on disk");
        assert!(
            !on_disk.contains("moonshot-token-123"),
            "plaintext token must not appear"
        );

        let snapshot = store.load().expect("test: load token");
        let restored = snapshot.profiles.get(&entry.id).expect("test: entry exists");
        assert_eq!(
            restored.token.as_deref(),
            Some("moonshot-token-123"),
            "decrypted token must match original secret"
        );
    }

    #[test]
    fn read_only_load_on_missing_directory_leaves_filesystem_untouched() {
        let dir = TempDir::new().expect("test: temp dir");
        let uncreated = dir.path().join("prx_state_absent");
        let store = AuthProfilesStore::new(&uncreated, true);

        let snapshot = store.load_read_only().expect("test: read-only missing store");
        assert!(snapshot.profiles.is_empty(), "missing store yields zero profiles");
        assert!(
            snapshot.active_profiles.is_empty(),
            "missing store yields zero active pointers"
        );
        assert!(!uncreated.exists(), "read-only load must not create state directory");
        assert!(!store.path().exists(), "read-only load must not create store file");
        assert!(!store.lock_file.exists(), "read-only load must not leave a lockfile");
    }

    #[test]
    fn read_only_load_decrypts_legacy_ciphertext_without_rewriting_file() {
        let dir = TempDir::new().expect("test: temp dir");
        let json_path = write_legacy_token_profile(dir.path(), "moonshot", "moonshot-token-123");
        let original_bytes = fs::read(&json_path).expect("test: snapshot before read-only load");
        let store = AuthProfilesStore::new(dir.path(), true);

        let ro_snapshot = store.load_read_only().expect("test: read-only legacy load");
        assert!(
            ro_snapshot
                .profiles
                .values()
                .all(|p| p.token.as_deref() == Some("moonshot-token-123")),
            "legacy enc: token must decrypt in memory"
        );
        assert_eq!(
            fs::read(&json_path).expect("test: read after read-only load"),
            original_bytes,
            "read-only load must never rewrite auth-profiles.json"
        );

        store.load().expect("test: migrating load");
        let upgraded_json = fs::read_to_string(&json_path).expect("test: read migrated json");
        assert!(
            upgraded_json.contains("enc2:") && !upgraded_json.contains("\"enc:"),
            "mutating load must upgrade legacy enc: ciphertext to enc2:"
        );
    }

    #[cfg(unix)]
    #[test]
    fn staging_and_final_store_files_enforce_0600_owner_only_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new().expect("test: temp dir");
        let probe_file = dir.path().join("auth-profiles.json.tmp.probe");
        AuthProfilesStore::create_owner_only_file(&probe_file, b"{}").expect("test: create owner-only file");

        let probe_mode = fs::metadata(&probe_file)
            .expect("test: probe metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(probe_mode, 0o600, "staging file must be created 0o600");
        assert!(
            AuthProfilesStore::create_owner_only_file(&probe_file, b"{}").is_err(),
            "create_owner_only_file must refuse existing paths"
        );

        let store = AuthProfilesStore::new(dir.path(), false);
        store
            .upsert_profile(
                AuthProfile::new_token("openai", "default", "pmmd6-sentinel".into()),
                true,
            )
            .expect("test: store write");

        let stray_tmps = fs::read_dir(dir.path())
            .expect("test: read dir")
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.contains(".tmp.") && name != "auth-profiles.json.tmp.probe"
            })
            .count();
        assert_eq!(stray_tmps, 0, "atomic rename must leave zero staging files behind");

        let final_mode = fs::metadata(store.path())
            .expect("test: store metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(final_mode, 0o600, "auth-profiles.json must retain 0o600 mode");
    }
}
