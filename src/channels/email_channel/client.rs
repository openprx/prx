//! IMAP IDLE receiver and `lettre` SMTP sender implementation for [`EmailChannel`].

use super::config::EmailConfig;
use super::mime::{ExtractedEnvelope, decode_rfc822_message, split_outbound_subject_and_body, strip_html_tags};
use crate::channels::activity::{LivenessModel, record_upstream};
use crate::channels::traits::{Channel, ChannelMessage, ChatKind, SendMessage};
use anyhow::{Context, Result, anyhow};
use async_imap::Session;
use async_imap::extensions::idle::IdleResponse;
use async_imap::types::Fetch;
use async_trait::async_trait;
use futures_util::TryStreamExt;
use lettre::message::{Mailbox, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{Message, SmtpTransport, Transport};
use parking_lot::Mutex;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::ServerName;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// Margin added above `idle_timeout_secs` for report-only liveness tracking.
const IDLE_LIVENESS_GRACE_SECS: u64 = 300;
const HEALTH_PROBE_TIMEOUT_SECS: u64 = 10;
const RECONNECT_INITIAL_DELAY_SECS: u64 = 1;
const RECONNECT_MAX_DELAY_SECS: u64 = 60;

type TlsImapSession = Session<TlsStream<TcpStream>>;

enum IdleOutcome {
    Wakeup,
    ManualStop,
}

/// Email channel adapter supporting IMAP IDLE push reception and SMTP delivery.
pub struct EmailChannel {
    /// Active IMAP/SMTP transport and allowlist configuration.
    pub config: EmailConfig,
    seen_ids: Arc<Mutex<HashSet<String>>>,
}

impl EmailChannel {
    /// Create a new [`EmailChannel`] from [`EmailConfig`].
    #[must_use]
    pub fn new(config: EmailConfig) -> Self {
        Self {
            config,
            seen_ids: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Evaluate whether `email` satisfies `config.allowed_senders`.
    ///
    /// Rules:
    /// - Empty `allowed_senders` denies all senders.
    /// - `"*"` permits any sender.
    /// - `"@domain"` or `"domain"` matches the domain suffix case-insensitively.
    /// - `"local@domain"` matches the full address case-insensitively.
    #[must_use]
    pub fn is_sender_allowed(&self, email: &str) -> bool {
        if self.config.allowed_senders.is_empty() {
            return false;
        }
        if self.config.allowed_senders.iter().any(|entry| entry == "*") {
            return true;
        }

        self.config.allowed_senders.iter().any(|rule| {
            rule.strip_prefix('@').map_or_else(
                || {
                    if rule.contains('@') {
                        rule.eq_ignore_ascii_case(email)
                    } else {
                        email
                            .rsplit_once('@')
                            .is_some_and(|(_, sender_domain)| sender_domain.eq_ignore_ascii_case(rule))
                    }
                },
                |domain_suffix| {
                    email
                        .rsplit_once('@')
                        .is_some_and(|(_, sender_domain)| sender_domain.eq_ignore_ascii_case(domain_suffix))
                },
            )
        })
    }

    /// Strip HTML markup from `html` and normalize whitespace runs.
    #[must_use]
    pub fn strip_html(html: &str) -> String {
        strip_html_tags(html)
    }

    fn record_unique_message_id(&self, message_id: &str) -> bool {
        let mut guard = self.seen_ids.lock();
        guard.insert(message_id.to_string())
    }

    async fn open_imap_session(&self) -> Result<TlsImapSession> {
        let host = self.config.imap_host.as_str();
        let port = self.config.imap_port;
        tracing::debug!(host = %host, port = port, "opening TLS IMAP connection");

        let tcp_socket = TcpStream::connect((host, port))
            .await
            .with_context(|| format!("IMAP TCP connect to {host}:{port} failed"))?;

        let root_store = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.into(),
        };
        let tls_cfg = ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(tls_cfg));
        let server_name = ServerName::try_from(self.config.imap_host.clone())
            .map_err(|err| anyhow!("invalid IMAP server name '{}': {err}", self.config.imap_host))?;

        let tls_socket = connector
            .connect(server_name, tcp_socket)
            .await
            .context("IMAP TLS handshake failed")?;

        let imap_client = async_imap::Client::new(tls_socket);
        let session = imap_client
            .login(&self.config.username, &self.config.password)
            .await
            .map_err(|(err, _client)| anyhow!("IMAP authentication failed: {err}"))?;

        Ok(session)
    }

    async fn collect_unseen_envelopes(&self, session: &mut TlsImapSession) -> Result<Vec<ExtractedEnvelope>> {
        let unseen_uids = session.uid_search("UNSEEN").await?;
        if unseen_uids.is_empty() {
            return Ok(Vec::new());
        }

        let uid_sequence = unseen_uids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");

        let fetch_stream = session.uid_fetch(&uid_sequence, "RFC822").await?;
        let fetched_items: Vec<Fetch> = fetch_stream.try_collect().await?;

        let mut extracted = Vec::with_capacity(fetched_items.len());
        for item in &fetched_items {
            if let Some(raw_rfc822) = item.body() {
                if let Some(envelope) = decode_rfc822_message(raw_rfc822) {
                    extracted.push(envelope);
                }
            }
        }

        if !extracted.is_empty() {
            if let Ok(store_stream) = session.uid_store(&uid_sequence, "+FLAGS (\\Seen)").await {
                if let Err(err) = store_stream.try_collect::<Vec<_>>().await {
                    tracing::warn!(error = %err, "failed to drain IMAP Seen flag acknowledgement");
                }
            }
        }

        Ok(extracted)
    }

    async fn drain_mailbox_to_bus(
        &self,
        session: &mut TlsImapSession,
        tx: &mpsc::Sender<ChannelMessage>,
    ) -> Result<bool> {
        let batch = self.collect_unseen_envelopes(session).await?;
        record_upstream(self.name());

        for envelope in batch {
            if !self.is_sender_allowed(&envelope.sender_address) {
                tracing::warn!(sender = %envelope.sender_address, "Email: rejected message from non-allowlisted sender");
                continue;
            }
            if !self.record_unique_message_id(&envelope.message_id) {
                continue;
            }

            let inbound = ChannelMessage {
                id: envelope.message_id,
                reply_target: envelope.sender_address.clone(),
                sender: envelope.sender_address,
                content: envelope.formatted_content,
                channel: "email".to_string(),
                timestamp: envelope.unix_timestamp,
                chat_kind: ChatKind::Dm,
                chat_title: None,
                sender_display: None,
                thread_ts: None,
                mentioned_uuids: Vec::new(),
                mentioned: false,
                is_group_hint: false,
                sender_is_bot: false,
            };

            if tx.send(inbound).await.is_err() {
                return Ok(false);
            }
        }

        Ok(true)
    }

    async fn await_idle_cycle(&self, session: TlsImapSession) -> Result<(IdleOutcome, TlsImapSession)> {
        let cycle_window = Duration::from_secs(self.config.idle_timeout_secs);
        let mut handle = session.idle();
        handle.init().await?;

        let (wait_future, _interrupt_token) = handle.wait();
        match tokio::time::timeout(cycle_window, wait_future).await {
            Ok(Ok(IdleResponse::ManualInterrupt)) => {
                let restored = handle.done().await?;
                Ok((IdleOutcome::ManualStop, restored))
            }
            Ok(Ok(IdleResponse::NewData(_) | IdleResponse::Timeout)) | Err(_) => {
                let restored = handle.done().await?;
                Ok((IdleOutcome::Wakeup, restored))
            }
            Ok(Err(err)) => {
                if let Err(done_err) = handle.done().await {
                    tracing::debug!(error = %done_err, "IMAP IDLE cleanup after error failed");
                }
                Err(anyhow!("IMAP IDLE wait failed: {err}"))
            }
        }
    }

    async fn run_single_imap_connection(&self, tx: &mpsc::Sender<ChannelMessage>) -> Result<()> {
        let mut session = self.open_imap_session().await?;
        session.select(&self.config.imap_folder).await?;
        tracing::info!(folder = %self.config.imap_folder, "Email IMAP IDLE listener ready");

        if !self.drain_mailbox_to_bus(&mut session, tx).await? {
            return Ok(());
        }

        loop {
            let (outcome, mut restored) = self.await_idle_cycle(session).await?;
            match outcome {
                IdleOutcome::ManualStop => return Ok(()),
                IdleOutcome::Wakeup => {
                    if !self.drain_mailbox_to_bus(&mut restored, tx).await? {
                        return Ok(());
                    }
                    session = restored;
                }
            }
        }
    }

    fn build_smtp_mailer(cfg: &EmailConfig) -> Result<SmtpTransport> {
        let credentials = Credentials::new(cfg.username.clone(), cfg.password.clone());
        let mailer = if cfg.smtp_tls {
            SmtpTransport::relay(&cfg.smtp_host)?
                .port(cfg.smtp_port)
                .credentials(credentials)
                .build()
        } else {
            SmtpTransport::builder_dangerous(&cfg.smtp_host)
                .port(cfg.smtp_port)
                .credentials(credentials)
                .build()
        };
        Ok(mailer)
    }
}

#[async_trait]
impl Channel for EmailChannel {
    fn name(&self) -> &str {
        "email"
    }

    fn liveness_expectation(&self) -> LivenessModel {
        let budget = self
            .config
            .idle_timeout_secs
            .saturating_add(IDLE_LIVENESS_GRACE_SECS)
            .max(IDLE_LIVENESS_GRACE_SECS);
        LivenessModel::Bounded(Duration::from_secs(budget))
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        let (subject_str, body_str) = split_outbound_subject_and_body(message);
        let from_box: Mailbox = self
            .config
            .from_address
            .parse()
            .context("invalid EmailConfig.from_address")?;
        let to_box: Mailbox = message.recipient.parse().context("invalid outbound email recipient")?;

        let mime_email = Message::builder()
            .from(from_box)
            .to(to_box)
            .subject(subject_str)
            .singlepart(SinglePart::plain(body_str.to_string()))?;

        let mailer = Self::build_smtp_mailer(&self.config)?;
        let recipient_label = message.recipient.clone();

        tokio::task::spawn_blocking(move || mailer.send(&mime_email))
            .await
            .context("SMTP worker task aborted")??;

        tracing::info!(recipient = %recipient_label, "outbound email delivered via SMTP");
        Ok(())
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        let mut retry_delay = Duration::from_secs(RECONNECT_INITIAL_DELAY_SECS);
        let delay_ceiling = Duration::from_secs(RECONNECT_MAX_DELAY_SECS);

        loop {
            match self.run_single_imap_connection(&tx).await {
                Ok(()) => return Ok(()),
                Err(err) => {
                    tracing::error!(
                        error = %err,
                        retry_in_secs = retry_delay.as_secs(),
                        "IMAP IDLE session disconnected; scheduling reconnect"
                    );
                    tokio::time::sleep(retry_delay).await;
                    retry_delay = retry_delay.saturating_mul(2).min(delay_ceiling);
                }
            }
        }
    }

    async fn health_check(&self) -> bool {
        let deadline = Duration::from_secs(HEALTH_PROBE_TIMEOUT_SECS);
        match tokio::time::timeout(deadline, self.open_imap_session()).await {
            Ok(Ok(mut session)) => {
                if let Err(err) = session.logout().await {
                    tracing::debug!(error = %err, "IMAP health check logout warning");
                }
                true
            }
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "Email IMAP health probe failed");
                false
            }
            Err(_) => {
                tracing::debug!("Email IMAP health probe timed out");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel_with_allowlist(rules: Vec<&str>) -> EmailChannel {
        EmailChannel::new(EmailConfig {
            allowed_senders: rules.into_iter().map(str::to_string).collect(),
            ..EmailConfig::default()
        })
    }

    #[test]
    fn channel_name_and_liveness_window() {
        let ch = EmailChannel::new(EmailConfig {
            idle_timeout_secs: 900,
            ..EmailConfig::default()
        });
        assert_eq!(ch.name(), "email");
        assert_eq!(ch.config.idle_timeout_secs, 900);
        assert_eq!(
            ch.liveness_expectation(),
            LivenessModel::Bounded(Duration::from_mins(20)),
            "liveness budget should add 300s grace to configured IDLE cycle"
        );
    }

    #[test]
    fn sender_allowlist_covers_empty_wildcard_exact_and_domain_forms() {
        let deny_all = channel_with_allowlist(Vec::new());
        assert!(!deny_all.is_sender_allowed("prx_user@example.org"));

        let allow_all = channel_with_allowlist(vec!["*"]);
        assert!(allow_all.is_sender_allowed("prx_user@example.org"));
        assert!(allow_all.is_sender_allowed("anyone@anywhere.test"));

        let exact = channel_with_allowlist(vec!["Operator@Example.ORG"]);
        assert!(exact.is_sender_allowed("operator@example.org"));
        assert!(exact.is_sender_allowed("OPERATOR@EXAMPLE.ORG"));
        assert!(!exact.is_sender_allowed("other@example.org"));
        assert!(!exact.is_sender_allowed("operator@other.org"));

        let at_domain = channel_with_allowlist(vec!["@Example.ORG"]);
        assert!(at_domain.is_sender_allowed("prx_user@example.org"));
        assert!(at_domain.is_sender_allowed("@example.org"));
        assert!(!at_domain.is_sender_allowed(""));
        assert!(!at_domain.is_sender_allowed("prx_user@sub.example.org"));
        assert!(!at_domain.is_sender_allowed("prx_user@other.org"));

        let bare_domain = channel_with_allowlist(vec!["example.org"]);
        assert!(bare_domain.is_sender_allowed("prx_user@example.org"));
        assert!(!bare_domain.is_sender_allowed("prx_user@evil-example.org"));
        assert!(!bare_domain.is_sender_allowed("prx_user@other.org"));
    }

    #[test]
    fn strip_html_method_delegates_to_clean_stripper() {
        assert_eq!(
            EmailChannel::strip_html("<div><p>Alpha</p>  <p>Beta</p></div>"),
            "Alpha Beta"
        );
    }

    #[test]
    fn deduplication_set_accepts_first_occurrence_only() {
        let ch = EmailChannel::new(EmailConfig::default());
        assert!(ch.record_unique_message_id("<id-1@example.org>"));
        assert!(!ch.record_unique_message_id("<id-1@example.org>"));
        assert!(ch.record_unique_message_id("<id-2@example.org>"));
    }
}
