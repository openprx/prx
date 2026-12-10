//! Telegram Bot API channel module entry point, URL builder, and pairing allowlist persistence.

mod client;
mod inbound;
mod media;
mod outbound;
mod redact;

pub use self::client::TelegramChannel;

use crate::config::Config;
use anyhow::{Context, Result, bail};

impl client::TelegramChannel {
    pub(self) fn api_url(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.api_base, self.bot_token)
    }

    /// Reload `config.toml` from the active process config directory (without environment
    /// overlays), append `identity` to `[channels_config.telegram.allowed_users]`, and
    /// persist via `disk_cfg.save()`.
    pub(self) async fn store_paired_account(&self, identity: &str) -> Result<()> {
        let cleaned = Self::clean_handle(identity);
        if cleaned.is_empty() {
            bail!("refusing to persist empty Telegram account identity");
        }

        let cfg_dir = match crate::config::process_config_dir() {
            Some(dir) => dir,
            None => crate::config::default_openprx_dir().context("unable to locate OpenPRX config directory")?,
        };
        let toml_path = cfg_dir.join("config.toml");
        let raw_toml = tokio::fs::read_to_string(&toml_path)
            .await
            .with_context(|| format!("unable to read {}", toml_path.display()))?;

        let mut disk_cfg: Config =
            toml::from_str(&raw_toml).context("failed to parse config.toml while persisting Telegram pairing")?;
        disk_cfg.config_path = toml_path;
        disk_cfg.workspace_dir = cfg_dir.join("workspace");

        let Some(tg_section) = disk_cfg.channels_config.telegram.as_mut() else {
            bail!("config.toml has no [channels_config.telegram] section; run `prx init --channels-only` first");
        };

        if !tg_section.allowed_users.iter().any(|existing| existing == &cleaned) {
            tg_section.allowed_users.push(cleaned);
            disk_cfg
                .save()
                .await
                .context("failed to write updated Telegram allowlist to config.toml")?;
        }

        Ok(())
    }
}
