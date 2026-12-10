//! TLS IRC transport, generation-tagged write-half lifecycle, and `Channel` implementation.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, mpsc};
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls;

use super::protocol::{
    IRC_PLAIN_TEXT_DIRECTIVE, IrcWireFrame, chunk_irc_payload, encode_sasl_plain_token, max_privmsg_payload_bytes,
};
use crate::channels::activity::LivenessModel;
use crate::channels::traits::{Channel, ChannelMessage, ChatKind, SendMessage};

/// Maximum idle interval before an IRC socket without server `PING` traffic is treated as dead.
const SOCKET_IDLE_DEADLINE: Duration = Duration::from_mins(5);

static INBOUND_IRC_COUNTER: AtomicU64 = AtomicU64::new(0);

type TlsWriteStream = WriteHalf<TlsStream<TcpStream>>;

/// Construction parameters for [`IrcChannel`].
pub struct IrcChannelConfig {
    pub server: String,
    pub port: u16,
    pub nickname: String,
    pub username: Option<String>,
    pub channels: Vec<String>,
    pub allowed_users: Vec<String>,
    pub server_password: Option<String>,
    pub nickserv_password: Option<String>,
    pub sasl_password: Option<String>,
    pub verify_tls: bool,
}

/// Write half of an active TLS IRC connection paired with the listener generation that opened it.
///
/// Tagging the writer prevents a delayed drop from an older listener generation
/// from clearing a newer listener generation's live socket (D-067 / D-072 L-6).
struct GenerationWriter {
    generation: u64,
    sink: TlsWriteStream,
}

fn clear_writer_if_matching(slot: &mut Option<GenerationWriter>, expected_generation: u64) {
    if slot
        .as_ref()
        .is_some_and(|active| active.generation == expected_generation)
    {
        slot.take();
    }
}

/// RAII guard bound to a single `listen()` invocation that releases its TLS write half on exit.
struct ListenerWriterLease {
    shared_slot: Arc<Mutex<Option<GenerationWriter>>>,
    generation: u64,
}

impl Drop for ListenerWriterLease {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared_slot.try_lock() {
            clear_writer_if_matching(&mut guard, self.generation);
            return;
        }

        let slot_ref = Arc::clone(&self.shared_slot);
        let owned_generation = self.generation;
        if let Ok(rt_handle) = tokio::runtime::Handle::try_current() {
            rt_handle.spawn(async move {
                let mut guard = slot_ref.lock().await;
                clear_writer_if_matching(&mut guard, owned_generation);
            });
        }
    }
}

/// Permissive certificate verifier active only when `verify_tls = false` is explicitly configured.
#[derive(Debug)]
struct UnverifiedTlsAcceptor;

impl rustls::client::danger::ServerCertVerifier for UnverifiedTlsAcceptor {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

const fn is_service_pseudonick(nick: &str) -> bool {
    nick.eq_ignore_ascii_case("NickServ") || nick.eq_ignore_ascii_case("ChanServ")
}

async fn write_irc_command(sink: &mut TlsWriteStream, command_line: &str) -> Result<()> {
    let wire = format!("{command_line}\r\n");
    sink.write_all(wire.as_bytes()).await?;
    sink.flush().await?;
    Ok(())
}

/// IRC over TLS channel adapter supporting channel rooms, direct messages, NickServ, and SASL PLAIN.
pub struct IrcChannel {
    server_host: String,
    server_port: u16,
    preferred_nick: String,
    ident_user: String,
    autojoin_channels: Vec<String>,
    permitted_nicks: Vec<String>,
    server_pass: Option<String>,
    nickserv_pass: Option<String>,
    sasl_pass: Option<String>,
    strict_tls: bool,
    shared_writer: Arc<Mutex<Option<GenerationWriter>>>,
    generation_seq: AtomicU64,
}

impl IrcChannel {
    /// Construct an IRC over TLS adapter from [`IrcChannelConfig`].
    #[must_use]
    pub fn new(cfg: IrcChannelConfig) -> Self {
        let ident_user = cfg.username.unwrap_or_else(|| cfg.nickname.clone());
        Self {
            server_host: cfg.server,
            server_port: cfg.port,
            preferred_nick: cfg.nickname,
            ident_user,
            autojoin_channels: cfg.channels,
            permitted_nicks: cfg.allowed_users,
            server_pass: cfg.server_password,
            nickserv_pass: cfg.nickserv_password,
            sasl_pass: cfg.sasl_password,
            strict_tls: cfg.verify_tls,
            shared_writer: Arc::new(Mutex::new(None)),
            generation_seq: AtomicU64::new(0),
        }
    }

    fn allows_nick(&self, nick: &str) -> bool {
        self.permitted_nicks
            .iter()
            .any(|entry| entry == "*" || entry.eq_ignore_ascii_case(nick))
    }

    fn build_tls_client_config(&self) -> rustls::ClientConfig {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap_or_else(|_| rustls::ClientConfig::builder());

        if self.strict_tls {
            let roots: rustls::RootCertStore = webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect();
            builder.with_root_certificates(roots).with_no_client_auth()
        } else {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(UnverifiedTlsAcceptor))
                .with_no_client_auth()
        }
    }

    async fn open_tls_session(&self) -> Result<TlsStream<TcpStream>> {
        let tcp_stream = TcpStream::connect((self.server_host.as_str(), self.server_port)).await?;
        let tls_cfg = Arc::new(self.build_tls_client_config());
        let connector = tokio_rustls::TlsConnector::from(tls_cfg);
        let sni_name = rustls::pki_types::ServerName::try_from(self.server_host.clone())?;
        let tls_stream = connector.connect(sni_name, tcp_stream).await?;
        Ok(tls_stream)
    }

    async fn send_if_connected(&self, command_line: &str) -> Result<()> {
        let mut guard = self.shared_writer.lock().await;
        if let Some(ref mut active) = *guard {
            write_irc_command(&mut active.sink, command_line).await?;
        }
        Ok(())
    }

    fn build_inbound_privmsg(&self, frame: &IrcWireFrame) -> Option<ChannelMessage> {
        let target = frame.args.first().map_or("", String::as_str);
        let body_text = frame.args.get(1).map_or("", String::as_str);
        let sender_nick = frame.sender_nick().unwrap_or("unknown");

        if is_service_pseudonick(sender_nick) || !self.allows_nick(sender_nick) {
            return None;
        }

        let in_room = target.starts_with('#') || target.starts_with('&');
        let reply_target = if in_room {
            target.to_owned()
        } else {
            sender_nick.to_owned()
        };
        let formatted_content = if in_room {
            format!("{IRC_PLAIN_TEXT_DIRECTIVE}<{sender_nick}> {body_text}")
        } else {
            format!("{IRC_PLAIN_TEXT_DIRECTIVE}{body_text}")
        };

        let seq = INBOUND_IRC_COUNTER.fetch_add(1, Ordering::Relaxed);
        let millis = chrono::Utc::now().timestamp_millis();

        Some(ChannelMessage {
            id: format!("irc_{millis}_{seq}"),
            sender: sender_nick.to_owned(),
            reply_target,
            content: formatted_content,
            channel: "irc".to_owned(),
            timestamp: unix_now_secs(),
            chat_kind: ChatKind::Dm,
            ..ChannelMessage::default()
        })
    }
}

#[async_trait]
impl Channel for IrcChannel {
    fn name(&self) -> &str {
        "irc"
    }

    fn liveness_expectation(&self) -> LivenessModel {
        LivenessModel::Bounded(SOCKET_IDLE_DEADLINE)
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        let mut guard = self.shared_writer.lock().await;
        let active = guard
            .as_mut()
            .ok_or_else(|| anyhow!("IRC session is not currently connected"))?;

        let chunk_budget = max_privmsg_payload_bytes(&message.recipient);
        for line_chunk in chunk_irc_payload(&message.content, chunk_budget) {
            let cmd = format!("PRIVMSG {} :{line_chunk}", message.recipient);
            write_irc_command(&mut active.sink, &cmd).await?;
        }
        Ok(())
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        let mut active_nick = self.preferred_nick.clone();
        tracing::info!(
            host = %self.server_host,
            port = self.server_port,
            nick = %active_nick,
            "IRC adapter opening TLS session"
        );

        let tls_stream = self.open_tls_session().await?;
        let (read_half, mut write_half) = tokio::io::split(tls_stream);

        if self.sasl_pass.is_some() {
            write_irc_command(&mut write_half, "CAP REQ :sasl").await?;
        }
        if let Some(ref pass) = self.server_pass {
            write_irc_command(&mut write_half, &format!("PASS {pass}")).await?;
        }
        write_irc_command(&mut write_half, &format!("NICK {active_nick}")).await?;
        write_irc_command(&mut write_half, &format!("USER {} 0 * :OpenPRX", self.ident_user)).await?;

        let generation = self.generation_seq.fetch_add(1, Ordering::Relaxed);
        {
            let mut guard = self.shared_writer.lock().await;
            *guard = Some(GenerationWriter {
                generation,
                sink: write_half,
            });
        }
        let _writer_lease = ListenerWriterLease {
            shared_slot: Arc::clone(&self.shared_writer),
            generation,
        };

        let mut reader = BufReader::new(read_half);
        let mut raw_buf = String::new();
        let mut welcome_received = false;
        let mut awaiting_sasl = self.sasl_pass.is_some();

        loop {
            raw_buf.clear();
            let bytes_read = tokio::time::timeout(SOCKET_IDLE_DEADLINE, reader.read_line(&mut raw_buf))
                .await
                .map_err(|_| anyhow!("IRC socket idle timeout ({SOCKET_IDLE_DEADLINE:?})"))??;
            if bytes_read == 0 {
                bail!("IRC remote peer closed TLS stream");
            }

            crate::channels::activity::record_upstream(self.name());

            let Some(frame) = IrcWireFrame::decode(&raw_buf) else {
                continue;
            };

            match frame.verb.as_str() {
                "PING" => {
                    let nonce = frame.args.first().map_or("", String::as_str);
                    self.send_if_connected(&format!("PONG :{nonce}")).await?;
                }
                "CAP" => {
                    if awaiting_sasl && frame.args.iter().any(|arg| arg.contains("sasl")) {
                        if frame.args.iter().any(|arg| arg.contains("ACK")) {
                            self.send_if_connected("AUTHENTICATE PLAIN").await?;
                        } else if frame.args.iter().any(|arg| arg.contains("NAK")) {
                            tracing::warn!("IRC server declined SASL capability; finishing CAP negotiation");
                            awaiting_sasl = false;
                            self.send_if_connected("CAP END").await?;
                        }
                    }
                }
                "AUTHENTICATE" => {
                    if awaiting_sasl && frame.args.first().is_some_and(|arg| arg == "+") {
                        if let Some(secret) = self.sasl_pass.as_deref() {
                            let encoded = encode_sasl_plain_token(&active_nick, secret);
                            self.send_if_connected(&format!("AUTHENTICATE {encoded}")).await?;
                        } else {
                            awaiting_sasl = false;
                            self.send_if_connected("CAP END").await?;
                        }
                    }
                }
                "903" => {
                    awaiting_sasl = false;
                    self.send_if_connected("CAP END").await?;
                }
                "904" | "905" | "906" | "907" => {
                    tracing::warn!(numeric = %frame.verb, "IRC SASL authentication rejected; ending CAP negotiation");
                    awaiting_sasl = false;
                    self.send_if_connected("CAP END").await?;
                }
                "001" => {
                    welcome_received = true;
                    tracing::info!(nick = %active_nick, "IRC registration acknowledged");

                    if let Some(ref ns_pass) = self.nickserv_pass {
                        self.send_if_connected(&format!("PRIVMSG NickServ :IDENTIFY {ns_pass}"))
                            .await?;
                    }
                    for room in &self.autojoin_channels {
                        self.send_if_connected(&format!("JOIN {room}")).await?;
                    }
                }
                "433" => {
                    let fallback_nick = format!("{active_nick}_");
                    tracing::warn!(
                        occupied = %active_nick,
                        fallback = %fallback_nick,
                        "IRC nickname collision; requesting fallback nickname"
                    );
                    self.send_if_connected(&format!("NICK {fallback_nick}")).await?;
                    active_nick = fallback_nick;
                }
                "464" => {
                    bail!("IRC server rejected PASS authentication (ERR_PASSWDMISMATCH)");
                }
                "PRIVMSG" if welcome_received => {
                    if let Some(inbound) = self.build_inbound_privmsg(&frame) {
                        if tx.send(inbound).await.is_err() {
                            return Ok(());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    async fn health_check(&self) -> bool {
        let Ok(tls_stream) = self.open_tls_session().await else {
            return false;
        };
        let (_reader, mut writer) = tokio::io::split(tls_stream);
        let _ = write_irc_command(&mut writer, "QUIT :health probe").await;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use tokio::io::AsyncReadExt;

    use super::*;

    fn sample_config() -> IrcChannelConfig {
        IrcChannelConfig {
            server: "irc.example.org".to_owned(),
            port: 6697,
            nickname: "prx_bot".to_owned(),
            username: None,
            channels: vec!["#prx".to_owned()],
            allowed_users: vec!["*".to_owned()],
            server_password: None,
            nickserv_password: None,
            sasl_password: None,
            verify_tls: true,
        }
    }

    async fn start_self_signed_tls_harness() -> (u16, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let generated = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).expect("test: self-signed");
        let tls_server_cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![generated.cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(generated.signing_key.serialize_der().into()),
            )
            .expect("test: server TLS config");

        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls_server_cfg));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: bind loopback");
        let bound_port = listener.local_addr().expect("test: local addr").port();

        let live_sessions = Arc::new(AtomicUsize::new(0));
        let total_handshakes = Arc::new(AtomicUsize::new(0));

        let live_clone = Arc::clone(&live_sessions);
        let total_clone = Arc::clone(&total_handshakes);
        tokio::spawn(async move {
            while let Ok((tcp, _peer)) = listener.accept().await {
                let tls_acceptor = acceptor.clone();
                let live_inner = Arc::clone(&live_clone);
                total_clone.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let Ok(mut stream) = tls_acceptor.accept(tcp).await else {
                        return;
                    };
                    live_inner.fetch_add(1, Ordering::SeqCst);
                    let mut scratch = [0_u8; 512];
                    while matches!(stream.read(&mut scratch).await, Ok(n) if n > 0) {}
                    live_inner.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });

        (bound_port, live_sessions, total_handshakes)
    }

    async fn wait_for_atomic(counter: &AtomicUsize, expected: usize) -> bool {
        for _ in 0..500 {
            if counter.load(Ordering::SeqCst) == expected {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        counter.load(Ordering::SeqCst) == expected
    }

    #[test]
    fn constructor_defaults_ident_and_enforces_case_insensitive_allowlist() {
        let default_ident = IrcChannel::new(sample_config());
        assert_eq!(default_ident.name(), "irc");
        assert_eq!(default_ident.ident_user, "prx_bot");
        assert!(default_ident.allows_nick("any_nick"));

        let explicit = IrcChannel::new(IrcChannelConfig {
            username: Some("prx_ident".to_owned()),
            allowed_users: vec!["PRXOperator".to_owned()],
            server_password: Some("srv_pw".to_owned()),
            nickserv_password: Some("ns_pw".to_owned()),
            sasl_password: Some("sasl_pw".to_owned()),
            verify_tls: false,
            ..sample_config()
        });
        assert_eq!(explicit.ident_user, "prx_ident");
        assert!(explicit.allows_nick("prxoperator"));
        assert!(explicit.allows_nick("PRXOPERATOR"));
        assert!(!explicit.allows_nick("unlisted"));
        assert!(!explicit.strict_tls);

        let deny_all = IrcChannel::new(IrcChannelConfig {
            allowed_users: Vec::new(),
            ..sample_config()
        });
        assert!(!deny_all.allows_nick("prxoperator"));
    }

    #[test]
    fn privmsg_builder_distinguishes_room_and_dm_and_ignores_services() {
        let adapter = IrcChannel::new(sample_config());

        let room_frame = IrcWireFrame::decode(":user_a!u@h PRIVMSG #ops :status check").expect("test: room frame");
        let room_msg = adapter
            .build_inbound_privmsg(&room_frame)
            .expect("test: room message accepted");
        assert_eq!(room_msg.sender, "user_a");
        assert_eq!(room_msg.reply_target, "#ops");
        assert!(room_msg.content.ends_with("<user_a> status check"));

        let dm_frame = IrcWireFrame::decode(":user_a!u@h PRIVMSG prx_bot :direct ping").expect("test: dm frame");
        let dm_msg = adapter
            .build_inbound_privmsg(&dm_frame)
            .expect("test: dm message accepted");
        assert_eq!(dm_msg.reply_target, "user_a");
        assert!(dm_msg.content.ends_with("direct ping"));

        let nickserv_frame =
            IrcWireFrame::decode(":NickServ!service@services PRIVMSG prx_bot :identified").expect("test: ns frame");
        assert!(
            adapter.build_inbound_privmsg(&nickserv_frame).is_none(),
            "NickServ notices must not trigger agent turns"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn strict_tls_verification_rejects_self_signed_server_cert() {
        let (port, _live, _total) = start_self_signed_tls_harness().await;
        let strict_adapter = IrcChannel::new(IrcChannelConfig {
            server: "127.0.0.1".to_owned(),
            port,
            verify_tls: true,
            ..sample_config()
        });

        let result = tokio::time::timeout(Duration::from_secs(5), strict_adapter.open_tls_session())
            .await
            .expect("test: TLS handshake must not hang");
        assert!(
            result.is_err(),
            "verify_tls=true must reject untrusted self-signed certificate"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn aborted_listeners_close_sockets_and_stale_leases_preserve_newer_generations() {
        let (port, live_sessions, total_handshakes) = start_self_signed_tls_harness().await;
        let channel = Arc::new(IrcChannel::new(IrcChannelConfig {
            server: "127.0.0.1".to_owned(),
            port,
            channels: Vec::new(),
            verify_tls: false,
            ..sample_config()
        }));

        for expected_accepts in 1..=3 {
            let (tx, _rx) = mpsc::channel(8);
            let runner = Arc::clone(&channel);
            let handle = tokio::spawn(async move { runner.listen(tx).await });

            assert!(
                wait_for_atomic(&total_handshakes, expected_accepts).await,
                "listener attempt {expected_accepts} must complete TCP accept"
            );
            assert!(
                wait_for_atomic(&live_sessions, 1).await,
                "exactly one TLS session must be open while listening"
            );

            handle.abort();
            let _ = handle.await;
            assert!(
                wait_for_atomic(&live_sessions, 0).await,
                "dropping listener {expected_accepts} must release its TLS write half and close the session"
            );
        }
        assert!(channel.shared_writer.lock().await.is_none());

        // D-072 L-6 invariant: a delayed lease drop from generation 10 must never
        // evict generation 11's active writer.
        let newer_tls = tokio::time::timeout(Duration::from_secs(5), channel.open_tls_session())
            .await
            .expect("test: connect timeout")
            .expect("test: unverified loopback TLS session");
        assert!(wait_for_atomic(&live_sessions, 1).await);

        let (read_half, write_half) = tokio::io::split(newer_tls);
        *channel.shared_writer.lock().await = Some(GenerationWriter {
            generation: 11,
            sink: write_half,
        });

        drop(ListenerWriterLease {
            shared_slot: Arc::clone(&channel.shared_writer),
            generation: 10,
        });
        assert_eq!(
            channel.shared_writer.lock().await.as_ref().map(|w| w.generation),
            Some(11),
            "stale generation 10 lease must not drop generation 11 writer"
        );

        drop(ListenerWriterLease {
            shared_slot: Arc::clone(&channel.shared_writer),
            generation: 11,
        });
        assert!(channel.shared_writer.lock().await.is_none());
        drop(read_half);
        assert!(wait_for_atomic(&live_sessions, 0).await);
    }
}
