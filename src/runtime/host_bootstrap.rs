//! Headless host bootstrap using the existing configuration and credential owners.
use crate::config::{
    Config,
    manage::{ApplyOptions, ConfigActor, ConfigChange, ConfigTransactions},
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::IpAddr,
    path::{Path, PathBuf},
    sync::LazyLock,
};

#[derive(Debug, thiserror::Error)]
pub enum BootstrapError {
    #[error("input_missing: {0}")]
    Missing(&'static str),
    #[error("input_invalid: {0}")]
    Invalid(&'static str),
    #[error("output_exists: token output already exists")]
    OutputExists,
}

pub fn runtime_path(config: &Config) -> Result<PathBuf> {
    Ok(config
        .config_path
        .parent()
        .context("state_directory_missing")?
        .join("runtime.json"))
}

pub fn awareness_token_path(config: &Config) -> Result<PathBuf> {
    Ok(config
        .config_path
        .parent()
        .context("state_directory_missing")?
        .join("awareness.token"))
}

struct LiveAwarenessToken {
    token: zeroize::Zeroizing<String>,
    owner_id: String,
}

static LIVE_AWARENESS_TOKENS: LazyLock<parking_lot::RwLock<HashMap<PathBuf, LiveAwarenessToken>>> =
    LazyLock::new(Default::default);

/// Verify a per-boot loopback `awareness.token` candidate (`AWARE-07`).
///
/// Strictly refuses non-loopback peer IPs (`127.0.0.0/8` or `::1` only) and compares
/// the 64-hex-character token in constant time against the live in-process [`RuntimeFile`] guard.
#[must_use]
pub(crate) fn verify_live_awareness_token(config: &Config, peer_ip: IpAddr, candidate: &str) -> Option<String> {
    if !peer_ip.is_loopback() {
        return None;
    }
    let trimmed = candidate.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let path = awareness_token_path(config).ok()?;
    let guard = LIVE_AWARENESS_TOKENS.read();
    let live = guard.get(&path)?;
    if crate::security::pairing::constant_time_eq(trimmed, live.token.as_str()) {
        Some(live.owner_id.clone())
    } else {
        None
    }
}

fn private_temp(parent: &Path) -> Result<tempfile::NamedTempFile> {
    anyhow::ensure!(parent.is_dir(), "output_parent_missing");
    let file = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// Print no credential; the caller may show only this path and owner id.
pub async fn issue_token(config: Config, out: &Path, force: bool) -> Result<String> {
    anyhow::ensure!(
        config.gateway.require_pairing,
        "pairing_disabled: enable pairing before issuing an owner bearer"
    );
    if !force {
        match std::fs::symlink_metadata(out) {
            Ok(_) => return Err(BootstrapError::OutputExists.into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    let parent = out
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = private_temp(parent)?;
    let owner = crate::security::install_owner::load_or_create(&config.workspace_dir)?;
    let token = zeroize::Zeroizing::new(format!("prx_{}", hex::encode(rand::random::<[u8; 32]>())));
    file.write_all(token.as_bytes())?;
    file.as_file().sync_all()?;
    let hash = crate::security::pairing::hash_token(&token);
    let mut updated = config.clone();
    updated.gateway.paired_tokens.push(hash);
    let tx = ConfigTransactions::new(crate::config::new_shared(config)).deferring_activation();
    let plan = tx.plan(ConfigChange::Structured(Box::new(updated))).await?;
    let revision = plan.planned_revision().map(str::to_owned);
    tx.apply(
        plan,
        ConfigActor::Cli,
        ApplyOptions {
            expected_revision: revision.as_deref(),
            confirm_high_risk: true,
            confirmed_revision: revision.as_deref(),
        },
    )
    .await?;
    if force {
        file.persist(out).map_err(|error| error.error)?;
    } else {
        file.persist_noclobber(out).map_err(|error| {
            if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                anyhow::Error::from(BootstrapError::OutputExists)
            } else {
                error.error.into()
            }
        })?;
    }
    Ok(owner.to_string())
}

/// Bounded provider-key input shared with `prx init --from-stdin`.
pub fn provider_key(stdin: &mut dyn Read) -> Result<zeroize::Zeroizing<String>> {
    const MAX_CREDENTIAL_BYTES: u64 = 64 * 1024;
    let mut secret = zeroize::Zeroizing::new(String::new());
    stdin.take(MAX_CREDENTIAL_BYTES + 1).read_to_string(&mut secret)?;
    if secret.len() as u64 > MAX_CREDENTIAL_BYTES {
        return Err(BootstrapError::Invalid("provider key too large").into());
    }
    let trimmed_len = secret.trim_end_matches(['\r', '\n']).len();
    secret.truncate(trimmed_len);
    if secret.trim().is_empty() {
        return Err(BootstrapError::Missing("provider key on stdin").into());
    }
    Ok(secret)
}

/// Whether `provider` names a bring-your-own endpoint (`custom:<url>` or
/// `anthropic-custom:<url>`), which has no catalog identity and so no
/// default-named `cred-<name>` reference.
#[must_use]
pub fn is_endpoint_provider(provider: &str) -> bool {
    use crate::providers::{ProviderId, ProviderNamespace};
    matches!(
        ProviderId::of(provider).namespace(),
        ProviderNamespace::Custom | ProviderNamespace::AnthropicCustom
    )
}

/// Persist only through an approved encrypted store: the provider-reference
/// store for a catalog provider, and the encrypted root connection `api_key`
/// for a bring-your-own endpoint (the connection the resolver releases to the
/// configured default provider; there is no catalog name to build a
/// reference from). Neither path writes the key in plaintext.
pub async fn store_provider_key(config: Config, secret: &str) -> Result<Config> {
    let provider = crate::providers::selection::default_provider(&config).to_owned();
    anyhow::ensure!(config.secrets.encrypt, "credential_encryption_required");
    if is_endpoint_provider(&provider) {
        let mut updated = config.clone();
        updated.api_key = Some(secret.to_owned());
        let tx = ConfigTransactions::new(crate::config::new_shared(config.clone())).deferring_activation();
        let plan = tx
            .plan(ConfigChange::Structured(Box::new(updated)))
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let revision = plan.planned_revision().map(str::to_owned);
        tx.apply(
            plan,
            ConfigActor::Cli,
            ApplyOptions {
                expected_revision: revision.as_deref(),
                confirm_high_risk: true,
                confirmed_revision: revision.as_deref(),
            },
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
        return Config::load_from_path(&config.config_path, config.workspace_dir);
    }
    let name = crate::providers::ProviderId::of(&provider)
        .catalog_name()
        .context(BootstrapError::Invalid("provider requires a catalog identity"))?
        .to_owned();
    crate::config::manage::service::ManagementService::deferred(crate::config::new_shared(config.clone()))
        .set_credential(provider, name, secret.to_owned(), ConfigActor::Cli)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    Config::load_from_path(&config.config_path, config.workspace_dir)
}

/// The gateway binding owns this file and its companion per-boot `0600` loopback
/// `awareness.token`, including when supervised by the daemon.
pub(crate) struct RuntimeFile {
    path: PathBuf,
    awareness_token_path: PathBuf,
    awareness_token: zeroize::Zeroizing<String>,
    started_at: String,
}
impl RuntimeFile {
    pub(crate) fn write(config: &Config, port: u16, owner: &str) -> Result<Self> {
        let path = runtime_path(config)?;
        let token_path = awareness_token_path(config)?;
        let parent = path.parent().context("state_directory_missing")?;

        let awareness_token = zeroize::Zeroizing::new(hex::encode(rand::random::<[u8; 32]>()));
        let mut token_temp = private_temp(parent)?;
        token_temp.write_all(awareness_token.as_bytes())?;
        token_temp.as_file().sync_all()?;

        let mut file = private_temp(parent)?;
        let started_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        let api_base = format!("http://127.0.0.1:{port}");
        serde_json::to_writer(
            &mut file,
            &serde_json::json!({"prx_version":env!("CARGO_PKG_VERSION"),"api_base":api_base,"pid":std::process::id(),"owner_id":owner,"started_at":started_at,"capabilities_url":format!("{api_base}/api/capabilities")}),
        )?;
        file.as_file().sync_all()?;

        token_temp.persist(&token_path).map_err(|error| error.error)?;
        if let Err(persist_err) = file.persist(&path) {
            let _ = std::fs::remove_file(&token_path);
            return Err(persist_err.error.into());
        }

        LIVE_AWARENESS_TOKENS.write().insert(
            token_path.clone(),
            LiveAwarenessToken {
                token: awareness_token.clone(),
                owner_id: owner.to_owned(),
            },
        );

        Ok(Self {
            path,
            awareness_token_path: token_path,
            awareness_token,
            started_at,
        })
    }
}
impl Drop for RuntimeFile {
    fn drop(&mut self) {
        {
            let mut guard = LIVE_AWARENESS_TOKENS.write();
            let matches_live = guard
                .get(&self.awareness_token_path)
                .is_some_and(|live| crate::security::pairing::constant_time_eq(&live.token, &self.awareness_token));
            if matches_live {
                guard.remove(&self.awareness_token_path);
            }
        }

        let token_cleanup = (|| -> Result<()> {
            let mut on_disk = zeroize::Zeroizing::new(String::new());
            std::fs::File::open(&self.awareness_token_path)?
                .take(129)
                .read_to_string(&mut on_disk)?;
            if crate::security::pairing::constant_time_eq(on_disk.trim(), &self.awareness_token) {
                std::fs::remove_file(&self.awareness_token_path)?;
            }
            Ok(())
        })();
        if let Err(error) = token_cleanup
            && error
                .downcast_ref::<std::io::Error>()
                .is_none_or(|io| io.kind() != std::io::ErrorKind::NotFound)
        {
            tracing::warn!(%error, "awareness token cleanup failed");
        }

        let result = (|| -> Result<()> {
            let mut data = String::new();
            std::fs::File::open(&self.path)?.take(8193).read_to_string(&mut data)?;
            anyhow::ensure!(data.len() <= 8192, "runtime_file_invalid");
            let value: serde_json::Value = serde_json::from_str(&data)?;
            if value.get("pid").and_then(serde_json::Value::as_u64) == Some(u64::from(std::process::id()))
                && value.get("started_at").and_then(serde_json::Value::as_str) == Some(&self.started_at)
            {
                std::fs::remove_file(&self.path)?;
            }
            Ok(())
        })();
        // A file already gone leaves nothing to clean up.
        if let Err(error) = result
            && error
                .downcast_ref::<std::io::Error>()
                .is_none_or(|io| io.kind() != std::io::ErrorKind::NotFound)
        {
            tracing::warn!(%error, "runtime discovery cleanup failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn runtime_file_creates_0600_awareness_token_and_unlinks_on_drop() -> Result<()> {
        let temp = tempfile::TempDir::new()?;
        let config_path = temp.path().join("config.toml");
        std::fs::write(&config_path, "# untouched\n")?;
        let config = Config {
            config_path: config_path.clone(),
            workspace_dir: temp.path().join("workspace"),
            ..Config::default()
        };

        let rt_path = runtime_path(&config)?;
        let tok_path = awareness_token_path(&config)?;
        let guard = RuntimeFile::write(&config, 42999, "api:install:testowner")?;

        assert!(rt_path.is_file());
        assert!(tok_path.is_file());
        assert_eq!(std::fs::read_to_string(&config_path)?, "# untouched\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::symlink_metadata(&tok_path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "awareness.token must be 0600");
        }

        let token = std::fs::read_to_string(&tok_path)?;
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));

        // Loopback IPv4 & IPv6 succeed; non-loopback & wrong token return None.
        assert_eq!(
            verify_live_awareness_token(&config, IpAddr::V4(Ipv4Addr::LOCALHOST), &token).as_deref(),
            Some("api:install:testowner")
        );
        assert_eq!(
            verify_live_awareness_token(&config, IpAddr::V6(Ipv6Addr::LOCALHOST), &token).as_deref(),
            Some("api:install:testowner")
        );
        assert!(
            verify_live_awareness_token(&config, IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)), &token).is_none(),
            "non-loopback IP must never authenticate with awareness.token"
        );
        assert!(
            verify_live_awareness_token(&config, IpAddr::V4(Ipv4Addr::LOCALHOST), &"0".repeat(64)).is_none(),
            "wrong token must fail constant-time comparison"
        );

        drop(guard);
        assert!(!tok_path.exists(), "awareness.token must be unlinked on drop");
        assert!(!rt_path.exists(), "runtime.json must be unlinked on drop");
        assert!(
            verify_live_awareness_token(&config, IpAddr::V4(Ipv4Addr::LOCALHOST), &token).is_none(),
            "dropped RuntimeFile token must no longer authenticate"
        );
        Ok(())
    }
}
