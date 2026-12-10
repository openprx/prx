//! High-level provider credential coordinator (`AuthService`), profile selection, and OAuth token refresh.

use crate::auth::openai_oauth;
use crate::auth::profiles::{AuthProfile, AuthProfileKind, AuthProfilesData, AuthProfilesStore, TokenSet, profile_id};
use crate::auth::xai_oauth;
use crate::config::Config;
use anyhow::{Result, bail};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const PROVIDER_OPENAI_CODEX: &str = "openai-codex";
const PROVIDER_ANTHROPIC: &str = "anthropic";
const PROVIDER_XAI: &str = "xai";
const FALLBACK_PROFILE_NAME: &str = "default";
const OPENAI_EXPIRY_MARGIN_SECS: u64 = 90;
const REFRESH_COOLDOWN_SECS: u64 = 10;

type AsyncProfileLockMap = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;
type BackoffDeadlineMap = Mutex<HashMap<String, Instant>>;

static PROFILE_REFRESH_GATES: OnceLock<AsyncProfileLockMap> = OnceLock::new();
static PROFILE_REFRESH_COOLDOWNS: OnceLock<BackoffDeadlineMap> = OnceLock::new();

/// High-level facade over [`AuthProfilesStore`] providing profile selection
/// and single-flight OAuth token refresh for OpenAI Codex and xAI.
#[derive(Clone)]
pub struct AuthService {
    profiles_store: AuthProfilesStore,
    http_client: reqwest::Client,
    #[cfg(test)]
    xai_refresh_url_override: Option<String>,
}

impl AuthService {
    /// Construct an [`AuthService`] rooted at `config.config_path`'s parent directory.
    pub fn from_config(config: &Config) -> Self {
        let dir = state_dir_from_config(config);
        Self::new(&dir, config.secrets.encrypt)
    }

    /// Construct an [`AuthService`] rooted at `state_dir`.
    pub fn new(state_dir: &Path, encrypt_secrets: bool) -> Self {
        Self {
            profiles_store: AuthProfilesStore::new(state_dir, encrypt_secrets),
            http_client: crate::prx_http_client(),
            #[cfg(test)]
            xai_refresh_url_override: None,
        }
    }

    /// Override the xAI OAuth token refresh endpoint in unit tests.
    #[cfg(test)]
    pub fn with_xai_token_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.xai_refresh_url_override = Some(endpoint.into());
        self
    }

    /// Return a read-only snapshot of stored profiles without rewriting legacy files (D-084 E-3).
    pub fn load_profiles(&self) -> Result<AuthProfilesData> {
        self.profiles_store.load_read_only()
    }

    /// Persist an `openai-codex` OAuth token bundle.
    pub fn store_openai_tokens(
        &self,
        profile_name: &str,
        tokens: TokenSet,
        account_id: Option<String>,
        make_active: bool,
    ) -> Result<AuthProfile> {
        let mut entry = AuthProfile::new_oauth(PROVIDER_OPENAI_CODEX, profile_name, tokens);
        entry.account_id = account_id;
        self.profiles_store.upsert_profile(entry.clone(), make_active)?;
        Ok(entry)
    }

    /// Persist Sign-in-with-ChatGPT OAuth tokens together with the issued `oaiapp_` client ID.
    pub fn store_openai_siwc_tokens(
        &self,
        profile_name: &str,
        tokens: TokenSet,
        account_id: Option<String>,
        issued_client_id: &str,
        make_active: bool,
    ) -> Result<AuthProfile> {
        let mut entry = AuthProfile::new_oauth(PROVIDER_OPENAI_CODEX, profile_name, tokens);
        entry.account_id = account_id;
        entry.metadata.insert(
            openai_oauth::OPENAI_CLIENT_ID_METADATA.to_owned(),
            issued_client_id.to_owned(),
        );
        self.profiles_store.upsert_profile(entry.clone(), make_active)?;
        Ok(entry)
    }

    /// Persist an `xai` Grok subscription OAuth token bundle.
    pub fn store_xai_tokens(&self, profile_name: &str, tokens: TokenSet, make_active: bool) -> Result<AuthProfile> {
        let entry = AuthProfile::new_oauth(PROVIDER_XAI, profile_name, tokens);
        self.profiles_store.upsert_profile(entry.clone(), make_active)?;
        Ok(entry)
    }

    /// Persist a static token or API key profile for `provider`.
    pub fn store_provider_token(
        &self,
        provider: &str,
        profile_name: &str,
        secret: &str,
        extra_metadata: HashMap<String, String>,
        make_active: bool,
    ) -> Result<AuthProfile> {
        let mut entry = AuthProfile::new_token(provider, profile_name, secret.to_owned());
        entry.metadata.extend(extra_metadata);
        self.profiles_store.upsert_profile(entry.clone(), make_active)?;
        Ok(entry)
    }

    /// Switch the active profile pointer for `provider` to `requested_profile`.
    pub fn set_active_profile(&self, provider: &str, requested_profile: &str) -> Result<String> {
        let canonical_provider = normalize_provider(provider)?;
        let snapshot = self.profiles_store.load()?;
        let target_id = expand_profile_selector(&canonical_provider, requested_profile);

        let existing = snapshot
            .profiles
            .get(&target_id)
            .ok_or_else(|| anyhow::anyhow!("Auth profile not found: {target_id}"))?;

        if existing.provider != canonical_provider {
            bail!(
                "Profile {target_id} belongs to provider {}, not {canonical_provider}",
                existing.provider
            );
        }

        self.profiles_store
            .set_active_profile(&canonical_provider, &target_id)?;
        Ok(target_id)
    }

    /// Delete `requested_profile` under `provider`.
    pub fn remove_profile(&self, provider: &str, requested_profile: &str) -> Result<bool> {
        let canonical_provider = normalize_provider(provider)?;
        let target_id = expand_profile_selector(&canonical_provider, requested_profile);
        self.profiles_store.remove_profile(&target_id)
    }

    /// Look up the effective profile for `provider` without mutating `auth-profiles.json`.
    pub fn get_profile(&self, provider: &str, override_selector: Option<&str>) -> Result<Option<AuthProfile>> {
        let canonical_provider = normalize_provider(provider)?;
        let snapshot = self.profiles_store.load_read_only()?;
        let Some(chosen_id) = select_profile_id(&snapshot, &canonical_provider, override_selector) else {
            return Ok(None);
        };
        Ok(snapshot.profiles.get(&chosen_id).cloned())
    }

    /// Return the static token or OAuth access token for `provider`, ignoring blank values.
    pub fn get_provider_bearer_token(&self, provider: &str, override_selector: Option<&str>) -> Result<Option<String>> {
        let Some(entry) = self.get_profile(provider, override_selector)? else {
            return Ok(None);
        };

        let raw_secret = match entry.kind {
            AuthProfileKind::Token => entry.token,
            AuthProfileKind::OAuth => entry.token_set.map(|bundle| bundle.access_token),
        };
        Ok(raw_secret.filter(|val| !val.trim().is_empty()))
    }

    /// Resolve a non-expired `openai-codex` access token, performing a single-flight
    /// OAuth refresh when the stored token expires within 90 seconds.
    pub async fn get_valid_openai_access_token(&self, override_selector: Option<&str>) -> Result<Option<String>> {
        let initial_snapshot = self.blocking_load_store().await?;
        let Some(chosen_id) = select_profile_id(&initial_snapshot, PROVIDER_OPENAI_CODEX, override_selector) else {
            return Ok(None);
        };
        let Some(entry) = initial_snapshot.profiles.get(&chosen_id) else {
            return Ok(None);
        };
        let Some(bundle) = entry.token_set.as_ref() else {
            bail!("OpenAI Codex auth profile is not OAuth-based: {chosen_id}");
        };

        let skew = Duration::from_secs(OPENAI_EXPIRY_MARGIN_SECS);
        if !bundle.is_expiring_within(skew) {
            return Ok(Some(bundle.access_token.clone()));
        }
        let Some(initial_refresh) = bundle.refresh_token.clone() else {
            return Ok(Some(bundle.access_token.clone()));
        };

        let mutex = profile_refresh_gate(&chosen_id);
        let _single_flight = mutex.lock().await;

        let reloaded = self.blocking_load_store().await?;
        let Some(current_entry) = reloaded.profiles.get(&chosen_id) else {
            return Ok(None);
        };
        let Some(current_bundle) = current_entry.token_set.as_ref() else {
            bail!("OpenAI Codex auth profile is missing token set: {chosen_id}");
        };
        if !current_bundle.is_expiring_within(skew) {
            return Ok(Some(current_bundle.access_token.clone()));
        }

        if let Some(wait_secs) = active_cooldown_secs(&chosen_id) {
            bail!("OpenAI token refresh is in backoff for {wait_secs}s due to previous failures");
        }

        let issued_client_id = current_entry
            .metadata
            .get(openai_oauth::OPENAI_CLIENT_ID_METADATA)
            .map(|val| val.trim())
            .filter(|val| val.starts_with("oaiapp_"))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "This OpenAI profile has no Sign in with ChatGPT client id. Run `prx auth login --provider openai-codex`. Codex CLI client ids are not used for refresh."
                )
            })?;

        let refresh_secret = current_bundle.refresh_token.clone().unwrap_or(initial_refresh);
        let mut fresh_tokens =
            match openai_oauth::refresh_access_token(&self.http_client, &refresh_secret, issued_client_id).await {
                Ok(bundle) => {
                    reset_cooldown(&chosen_id);
                    bundle
                }
                Err(err) => {
                    record_cooldown(&chosen_id, Duration::from_secs(REFRESH_COOLDOWN_SECS));
                    return Err(err);
                }
            };

        if fresh_tokens.refresh_token.is_none() {
            fresh_tokens.refresh_token.clone_from(&current_bundle.refresh_token);
        }

        let next_account =
            openai_oauth::extract_account_id(&fresh_tokens.access_token, fresh_tokens.id_token.as_deref())
                .or_else(|| current_entry.account_id.clone());

        let persisted = crate::runtime::blocking::spawn_blocking({
            let store = self.profiles_store.clone();
            let id_key = chosen_id.clone();
            let tokens_to_save = fresh_tokens;
            move || {
                store.update_profile(&id_key, |rec| {
                    rec.kind = AuthProfileKind::OAuth;
                    rec.token_set = Some(tokens_to_save.clone());
                    rec.account_id.clone_from(&next_account);
                    Ok(())
                })
            }
        })
        .await
        .map_err(|join_err| anyhow::anyhow!("Auth profile update task failed: {join_err}"))??;

        Ok(persisted.token_set.map(|ts| ts.access_token))
    }

    /// Resolve a non-expired `xai` access token, rotating and persisting refresh tokens
    /// when expiration is imminent.
    pub async fn get_valid_xai_access_token(&self, override_selector: Option<&str>) -> Result<Option<String>> {
        let ro_snapshot = self.profiles_store.load_read_only()?;
        let Some(chosen_id) = select_profile_id(&ro_snapshot, PROVIDER_XAI, override_selector) else {
            return Ok(None);
        };
        let Some(entry) = ro_snapshot.profiles.get(&chosen_id) else {
            return Ok(None);
        };
        if entry.kind != AuthProfileKind::OAuth {
            return Ok(entry.token.clone().filter(|s| !s.trim().is_empty()));
        }
        let Some(bundle) = entry.token_set.clone() else {
            bail!("xAI auth profile is missing its token set: {chosen_id}");
        };
        if !xai_oauth::access_needs_refresh(&bundle) {
            return Ok(Some(bundle.access_token));
        }
        let Some(initial_refresh) = bundle.refresh_token.clone() else {
            return Ok(Some(bundle.access_token).filter(|s| !s.trim().is_empty()));
        };

        let mutex = profile_refresh_gate(&chosen_id);
        let _single_flight = mutex.lock().await;

        let reloaded = self.profiles_store.load()?;
        let Some(current_entry) = reloaded.profiles.get(&chosen_id) else {
            return Ok(None);
        };
        let Some(current_bundle) = current_entry.token_set.clone() else {
            bail!("xAI auth profile is missing its token set: {chosen_id}");
        };
        if !xai_oauth::access_needs_refresh(&current_bundle) {
            return Ok(Some(current_bundle.access_token));
        }

        if let Some(wait_secs) = active_cooldown_secs(&chosen_id) {
            bail!("xAI token refresh is in backoff for {wait_secs}s due to previous failures");
        }

        let refresh_secret = current_bundle.refresh_token.clone().unwrap_or(initial_refresh);
        let endpoint = self.effective_xai_refresh_endpoint();
        let mut fresh_tokens =
            match xai_oauth::refresh_access_token_at(&self.http_client, &endpoint, &refresh_secret).await {
                Ok(tokens) => {
                    reset_cooldown(&chosen_id);
                    tokens
                }
                Err(err) => {
                    record_cooldown(&chosen_id, Duration::from_secs(REFRESH_COOLDOWN_SECS));
                    return Err(err);
                }
            };

        if fresh_tokens.refresh_token.is_none() {
            fresh_tokens.refresh_token.clone_from(&current_bundle.refresh_token);
        }

        let persisted = crate::runtime::blocking::spawn_blocking({
            let store = self.profiles_store.clone();
            let id_key = chosen_id.clone();
            let tokens_to_save = fresh_tokens;
            move || {
                store.update_profile(&id_key, |rec| {
                    rec.kind = AuthProfileKind::OAuth;
                    rec.token_set = Some(tokens_to_save.clone());
                    Ok(())
                })
            }
        })
        .await
        .map_err(|join_err| anyhow::anyhow!("Auth profile update task failed: {join_err}"))??;

        Ok(persisted.token_set.map(|ts| ts.access_token))
    }

    async fn blocking_load_store(&self) -> Result<AuthProfilesData> {
        let store = self.profiles_store.clone();
        crate::runtime::blocking::spawn_blocking(move || store.load())
            .await
            .map_err(|join_err| anyhow::anyhow!("Auth profile load task failed: {join_err}"))?
    }

    fn effective_xai_refresh_endpoint(&self) -> String {
        #[cfg(test)]
        if let Some(custom_url) = &self.xai_refresh_url_override {
            return custom_url.clone();
        }
        xai_oauth::production_token_url()
    }
}

/// Fold a user-supplied provider spelling to its canonical auth-profile storage key
/// while preserving regional endpoints (`qwen-us`, `minimax-cn`, etc.) and
/// case-sensitive URL/plugin namespaces (`custom:`, `anthropic-custom:`, `wasm:`).
pub fn normalize_provider(raw_provider: &str) -> Result<String> {
    let trimmed = raw_provider.trim();
    if trimmed.is_empty() {
        bail!("Provider name cannot be empty");
    }

    let ascii_lower = trimmed.to_ascii_lowercase();
    if ascii_lower == "claude" {
        return Ok(PROVIDER_ANTHROPIC.to_owned());
    }

    let provider_id = crate::providers::ProviderId::of(trimmed);
    match provider_id.namespace() {
        crate::providers::ProviderNamespace::Custom
        | crate::providers::ProviderNamespace::AnthropicCustom
        | crate::providers::ProviderNamespace::Wasm
        | crate::providers::ProviderNamespace::DecisionService => {
            return Ok(provider_id.as_str().to_owned());
        }
        crate::providers::ProviderNamespace::Catalog | crate::providers::ProviderNamespace::Unknown => {}
    }

    let canonical = crate::providers::canonical_auth_profile_provider(&ascii_lower);
    if crate::providers::ProviderId::of(&canonical) == provider_id {
        Ok(canonical)
    } else {
        Ok(ascii_lower)
    }
}

/// Resolve the runtime state directory containing `config.toml` and `auth-profiles.json`.
pub fn state_dir_from_config(config: &Config) -> PathBuf {
    config
        .config_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// Canonical `<provider>:default` profile identifier.
pub fn default_profile_id(provider: &str) -> String {
    profile_id(provider, FALLBACK_PROFILE_NAME)
}

fn expand_profile_selector(provider: &str, selector: &str) -> String {
    if selector.contains(':') {
        selector.to_owned()
    } else {
        profile_id(provider, selector)
    }
}

/// Pick the profile ID to use for `provider` in precedence order:
/// 1. Explicit `profile_override` (must exist)
/// 2. `active_profiles[provider]` (when present in `profiles`)
/// 3. `<provider>:default`
/// 4. First non-reference (`!id.starts_with("cred-")`) profile belonging to `provider` (PMM-D-6).
pub fn select_profile_id(
    snapshot: &AuthProfilesData,
    provider: &str,
    profile_override: Option<&str>,
) -> Option<String> {
    if let Some(explicit) = profile_override {
        let candidate = expand_profile_selector(provider, explicit);
        return snapshot.profiles.contains_key(&candidate).then_some(candidate);
    }

    if let Some(selected_active) = snapshot.active_profiles.get(provider)
        && snapshot.profiles.contains_key(selected_active)
    {
        return Some(selected_active.clone());
    }

    let fallback_default = default_profile_id(provider);
    if snapshot.profiles.contains_key(&fallback_default) {
        return Some(fallback_default);
    }

    let cred_prefix = crate::config::manage::credentials::REFERENCE_PREFIX;
    snapshot
        .profiles
        .iter()
        .find(|(key, entry)| entry.provider == provider && !key.starts_with(cred_prefix))
        .map(|(key, _)| key.clone())
}

fn profile_refresh_gate(id_key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let registry = PROFILE_REFRESH_GATES.get_or_init(|| Mutex::new(HashMap::new()));
    Arc::clone(
        registry
            .lock()
            .entry(id_key.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

fn active_cooldown_secs(id_key: &str) -> Option<u64> {
    let registry = PROFILE_REFRESH_COOLDOWNS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut table = registry.lock();
    let until = table.get(id_key).copied()?;
    let now = Instant::now();
    if until <= now {
        table.remove(id_key);
        return None;
    }
    Some(until.duration_since(now).as_secs().max(1))
}

fn record_cooldown(id_key: &str, window: Duration) {
    let registry = PROFILE_REFRESH_COOLDOWNS.get_or_init(|| Mutex::new(HashMap::new()));
    registry.lock().insert(id_key.to_owned(), Instant::now() + window);
}

fn reset_cooldown(id_key: &str) {
    let registry = PROFILE_REFRESH_COOLDOWNS.get_or_init(|| Mutex::new(HashMap::new()));
    registry.lock().remove(id_key);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn provider_aliases_fold_to_canonical_storage_keys() {
        assert_eq!(
            normalize_provider("codex").expect("test: codex"),
            "openai-codex",
            "codex alias must map to openai-codex"
        );
        assert_eq!(
            normalize_provider("claude").expect("test: claude"),
            "anthropic",
            "claude CLI alias must map to anthropic"
        );
        assert_eq!(
            normalize_provider("openai").expect("test: openai"),
            "openai",
            "canonical openai name stays unchanged"
        );
    }

    #[test]
    fn profile_selection_respects_override_active_and_default_order() {
        let mut snapshot = AuthProfilesData::default();
        let default_entry = AuthProfile::new_token("openai-codex", "default", "tok-default".into());
        let work_entry = AuthProfile::new_token("openai-codex", "work", "tok-work".into());
        let default_key = default_entry.id.clone();
        let work_key = work_entry.id.clone();

        snapshot.profiles.insert(default_key.clone(), default_entry);
        snapshot.profiles.insert(work_key.clone(), work_entry);
        snapshot.active_profiles.insert("openai-codex".into(), work_key.clone());

        assert_eq!(
            select_profile_id(&snapshot, "openai-codex", Some("default")),
            Some(default_key),
            "explicit override must win over active profile"
        );
        assert_eq!(
            select_profile_id(&snapshot, "openai-codex", None),
            Some(work_key),
            "active profile must win when no override is supplied"
        );
    }

    #[tokio::test]
    async fn valid_openai_siwc_profile_returns_stored_access_token_and_account() {
        let dir = TempDir::new().expect("test: temp dir");
        let svc = AuthService::new(dir.path(), false);
        svc.store_openai_siwc_tokens(
            "default",
            TokenSet {
                access_token: "local-access".into(),
                refresh_token: Some("local-refresh".into()),
                id_token: Some("local-id".into()),
                expires_at: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
                token_type: Some("Bearer".into()),
                scope: None,
            },
            Some("acct_local".into()),
            "oaiapp_test",
            true,
        )
        .expect("test: store siwc tokens");

        let resolved = svc
            .get_valid_openai_access_token(None)
            .await
            .expect("test: resolve openai token");
        assert_eq!(
            resolved.as_deref(),
            Some("local-access"),
            "fresh token must be returned"
        );

        let saved = svc
            .get_profile("openai-codex", None)
            .expect("test: read profile")
            .expect("test: profile present");
        assert_eq!(
            saved.account_id.as_deref(),
            Some("acct_local"),
            "account_id must be preserved"
        );
    }

    #[test]
    fn credential_reference_entries_are_excluded_from_implicit_provider_fallback() {
        let mut snapshot = AuthProfilesData::default();
        let mut ref_profile = AuthProfile::new_token("openai", "route-key", "pmmd6-ref-sentinel".into());
        ref_profile.id = "cred-route-key".into();
        snapshot.profiles.insert(ref_profile.id.clone(), ref_profile);

        assert_eq!(
            select_profile_id(&snapshot, "openai", None),
            None,
            "cred-* reference entries must never become implicit provider credentials"
        );
    }

    #[test]
    fn read_only_service_queries_never_mutate_legacy_profiles_file() {
        let dir = TempDir::new().expect("test: temp dir");
        let file = crate::auth::profiles::write_legacy_token_profile(dir.path(), "moonshot", "sentinel-moonshot");
        let initial_json = std::fs::read_to_string(&file).expect("test: read initial json");
        let svc = AuthService::new(dir.path(), true);

        let all = svc.load_profiles().expect("test: load_profiles");
        let one = svc.get_profile("moonshot", None).expect("test: get_profile");
        let bearer = svc
            .get_provider_bearer_token("moonshot", None)
            .expect("test: get_provider_bearer_token");

        assert_eq!(all.profiles.len(), 1, "one profile must be listed");
        assert_eq!(
            one.and_then(|p| p.token).as_deref(),
            Some("sentinel-moonshot"),
            "get_profile must decrypt legacy secret"
        );
        assert_eq!(
            bearer.as_deref(),
            Some("sentinel-moonshot"),
            "bearer lookup must decrypt legacy secret"
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("test: read json after queries"),
            initial_json,
            "read-only AuthService queries must never rewrite auth-profiles.json"
        );
    }
}
