//! Configuration contract and secret-redacted formatting for the Email channel.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

const DEFAULT_TLS_IMAP_PORT: u16 = 993;
const DEFAULT_TLS_SMTP_PORT: u16 = 465;
const DEFAULT_MAILBOX_NAME: &str = "INBOX";
/// RFC 2177 advises refreshing IMAP IDLE at least once every 29 minutes (1,740 s).
const DEFAULT_IDLE_CYCLE_SECS: u64 = 1740;

const fn default_tls_imap_port() -> u16 {
    DEFAULT_TLS_IMAP_PORT
}

const fn default_tls_smtp_port() -> u16 {
    DEFAULT_TLS_SMTP_PORT
}

fn default_mailbox_name() -> String {
    DEFAULT_MAILBOX_NAME.to_string()
}

const fn default_idle_cycle_secs() -> u64 {
    DEFAULT_IDLE_CYCLE_SECS
}

const fn default_smtp_tls_enabled() -> bool {
    true
}

/// Transport, credential, and sender-filtering settings for [`super::EmailChannel`].
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[schemars(description = "Email channel configuration")]
pub struct EmailConfig {
    /// Hostname of the inbound IMAP server.
    #[schemars(description = "IMAP server hostname")]
    pub imap_host: String,

    /// TCP port of the inbound IMAP server (defaults to implicit TLS port 993).
    #[serde(default = "default_tls_imap_port")]
    #[schemars(description = "IMAP server port (default: 993 for TLS)")]
    pub imap_port: u16,

    /// Mailbox selected for unseen mail checks and IDLE notifications.
    #[serde(default = "default_mailbox_name")]
    #[schemars(description = "IMAP folder to poll (default: INBOX)")]
    pub imap_folder: String,

    /// Hostname of the outbound SMTP relay.
    #[schemars(description = "SMTP server hostname")]
    pub smtp_host: String,

    /// TCP port of the outbound SMTP server (defaults to TLS port 465).
    #[serde(default = "default_tls_smtp_port")]
    #[schemars(description = "SMTP server port (default: 465 for TLS)")]
    pub smtp_port: u16,

    /// Whether outbound SMTP uses TLS transport encryption.
    #[serde(default = "default_smtp_tls_enabled")]
    #[schemars(description = "Use TLS for SMTP (default: true)")]
    pub smtp_tls: bool,

    /// Account login shared by IMAP and SMTP authentication.
    #[schemars(description = "Email username for authentication")]
    pub username: String,

    /// Account secret shared by IMAP and SMTP authentication (redacted in `Debug`).
    #[schemars(description = "Email password for authentication")]
    pub password: String,

    /// `From` header mailbox used on outbound messages.
    #[schemars(description = "From address for outgoing emails")]
    pub from_address: String,

    /// Maximum duration in seconds of a single IMAP IDLE wait before re-arming.
    #[serde(default = "default_idle_cycle_secs", alias = "poll_interval_secs")]
    #[schemars(
        description = "IDLE timeout in seconds before re-establishing connection (default: 1740 = 29 minutes)\nRFC 2177 recommends clients restart IDLE every 29 minutes"
    )]
    pub idle_timeout_secs: u64,

    /// Sender address or domain rules (`[]` rejects all, `["*"]` admits all).
    #[serde(default)]
    #[schemars(description = "Allowed sender addresses/domains (empty = deny all, [\"*\"] = allow all)")]
    pub allowed_senders: Vec<String>,
}

impl Default for EmailConfig {
    fn default() -> Self {
        Self {
            imap_host: String::new(),
            imap_port: default_tls_imap_port(),
            imap_folder: default_mailbox_name(),
            smtp_host: String::new(),
            smtp_port: default_tls_smtp_port(),
            smtp_tls: default_smtp_tls_enabled(),
            username: String::new(),
            password: String::new(),
            from_address: String::new(),
            idle_timeout_secs: default_idle_cycle_secs(),
            allowed_senders: Vec::new(),
        }
    }
}

impl fmt::Debug for EmailConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::config::secret_paths::debug_redacted(f, "EmailConfig", self, "channels_config.email")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_public_contract() {
        let cfg = EmailConfig::default();
        assert_eq!(cfg.imap_host, "");
        assert_eq!(cfg.imap_port, 993);
        assert_eq!(cfg.imap_folder, "INBOX");
        assert_eq!(cfg.smtp_host, "");
        assert_eq!(cfg.smtp_port, 465);
        assert!(cfg.smtp_tls, "TLS should be enabled by default");
        assert_eq!(cfg.username, "");
        assert_eq!(cfg.password, "");
        assert_eq!(cfg.from_address, "");
        assert_eq!(cfg.idle_timeout_secs, 1740);
        assert_eq!(cfg.allowed_senders, Vec::<String>::new());
    }

    #[test]
    fn serde_populates_defaults_and_honors_poll_interval_alias() {
        let minimal_toml = r#"
            imap_host = "imap.example.org"
            smtp_host = "smtp.example.org"
            username = "prx_bot@example.org"
            password = "test-secret-value"
            from_address = "prx_bot@example.org"
        "#;
        let decoded: EmailConfig = toml::from_str(minimal_toml).expect("test: minimal TOML deserializes");
        assert_eq!(decoded.imap_port, 993);
        assert_eq!(decoded.imap_folder, "INBOX");
        assert_eq!(decoded.smtp_port, 465);
        assert!(decoded.smtp_tls);
        assert_eq!(decoded.idle_timeout_secs, 1740);
        assert_eq!(decoded.allowed_senders, Vec::<String>::new());

        let aliased_json = r#"{
            "imap_host": "imap.example.org",
            "smtp_host": "smtp.example.org",
            "username": "prx_bot@example.org",
            "password": "test-secret-value",
            "from_address": "prx_bot@example.org",
            "poll_interval_secs": 300,
            "allowed_senders": ["@example.org"]
        }"#;
        let aliased: EmailConfig = serde_json::from_str(aliased_json).expect("test: alias JSON deserializes");
        assert_eq!(
            aliased.idle_timeout_secs, 300,
            "poll_interval_secs alias must map to idle_timeout_secs"
        );
        assert_eq!(aliased.allowed_senders, vec!["@example.org".to_string()]);
    }

    #[test]
    fn debug_redacts_password_while_showing_non_secret_fields() {
        let cfg = EmailConfig {
            imap_host: "imap.example.org".into(),
            password: "ultra-sensitive-credential".into(),
            ..EmailConfig::default()
        };
        let rendered = format!("{cfg:?}");
        assert!(
            rendered.contains("imap.example.org"),
            "non-secret host should remain visible in Debug output: {rendered}"
        );
        assert!(
            !rendered.contains("ultra-sensitive-credential"),
            "password must never appear in Debug output: {rendered}"
        );
    }

    #[test]
    fn json_schema_matches_checked_in_fixture() {
        let full_schema = serde_json::to_value(schemars::schema_for!(crate::config::Config))
            .expect("test: serialize Config JsonSchema");
        let fixture_raw = include_str!("../../../tests/fixtures/config-schema.json");
        let fixture: serde_json::Value = serde_json::from_str(fixture_raw).expect("test: parse config-schema.json");
        assert_eq!(
            full_schema.pointer("/$defs/EmailConfig"),
            fixture.pointer("/$defs/EmailConfig"),
            "EmailConfig JsonSchema definition must match tests/fixtures/config-schema.json identically"
        );
    }
}
