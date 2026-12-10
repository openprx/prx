//! `Signal` outbound `JSON-RPC` / `REST` transport client and [`Channel`] trait implementation.

use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use parking_lot::Mutex;
use reqwest::Client;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::storm_guard::SignalStormGuard;
use crate::channels::activity::LivenessModel;
use crate::channels::traits::{
    Channel, ChannelCapabilities, ChannelMessage, SendMessage, extract_outgoing_media, outgoing_marker_category,
};
use crate::config::MediaConfig;
use crate::config::schema::SignalStormProtectionConfig;
use crate::media::{MediaArtifactOwner, TypeHint};

/// Prefix applied to group conversation targets (`group:<id>`).
pub(super) const GROUP_ROUTE_PREFIX: &str = "group:";

/// Parsed outbound destination for a `Signal` message or action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RecipientTarget {
    /// Direct message addressed by `E.164` phone number or account `UUID`.
    Direct(String),
    /// Group conversation addressed by base64/opaque group identifier.
    Group(String),
}

/// `Signal` channel adapter communicating with `signal-cli` (`JSON-RPC` + `SSE` or `REST` wrapper).
#[derive(Clone)]
pub struct SignalChannel {
    pub(super) http_url: String,
    pub(super) account: String,
    pub(super) group_id: Option<String>,
    pub(super) allowed_from: Vec<String>,
    pub(super) ignore_attachments: bool,
    pub(super) ignore_stories: bool,
    pub(super) media_config: MediaConfig,
    pub(super) artifact_owner: Option<Arc<MediaArtifactOwner>>,
    pub(super) is_native: bool,
    pub(super) data_dir: Option<String>,
    pub(super) storm_guard: Arc<Mutex<SignalStormGuard>>,
}

impl fmt::Debug for SignalChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignalChannel")
            .field(
                "http_url",
                &crate::security::redaction::redact_provider_text(&self.http_url),
            )
            .field("account", &self.account)
            .field("group_id", &self.group_id)
            .field("is_native", &self.is_native)
            .field("ignore_attachments", &self.ignore_attachments)
            .field("ignore_stories", &self.ignore_stories)
            .finish_non_exhaustive()
    }
}

impl SignalChannel {
    /// Creates a `SignalChannel` in external `REST`/`SSE` mode with default storm protection.
    #[must_use]
    pub fn new(
        http_url: String,
        account: String,
        group_id: Option<String>,
        allowed_from: Vec<String>,
        ignore_attachments: bool,
        ignore_stories: bool,
        media_config: MediaConfig,
    ) -> Self {
        Self::new_with_storm_protection(
            http_url,
            account,
            group_id,
            allowed_from,
            ignore_attachments,
            ignore_stories,
            media_config,
            SignalStormProtectionConfig::default(),
        )
    }

    /// Creates a `SignalChannel` in external `REST`/`SSE` mode with explicit storm-protection settings.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_storm_protection(
        http_url: String,
        account: String,
        group_id: Option<String>,
        allowed_from: Vec<String>,
        ignore_attachments: bool,
        ignore_stories: bool,
        media_config: MediaConfig,
        storm_protection: SignalStormProtectionConfig,
    ) -> Self {
        Self::new_with_mode(
            http_url,
            account,
            group_id,
            allowed_from,
            ignore_attachments,
            ignore_stories,
            media_config,
            false,
            None,
            storm_protection,
        )
    }

    /// Creates a `SignalChannel` with explicit native-daemon vs external-daemon transport mode.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_mode(
        http_url: String,
        account: String,
        group_id: Option<String>,
        allowed_from: Vec<String>,
        ignore_attachments: bool,
        ignore_stories: bool,
        media_config: MediaConfig,
        is_native: bool,
        data_dir: Option<String>,
        storm_protection: SignalStormProtectionConfig,
    ) -> Self {
        let normalized_url = http_url.trim_end_matches('/').to_string();
        Self {
            http_url: normalized_url,
            account,
            group_id,
            allowed_from,
            ignore_attachments,
            ignore_stories,
            media_config,
            artifact_owner: None,
            is_native,
            data_dir,
            storm_guard: Arc::new(Mutex::new(SignalStormGuard::new(storm_protection))),
        }
    }

    /// Attaches a workspace [`MediaArtifactOwner`] for bounded inbound attachment admission.
    #[must_use]
    pub fn with_artifact_owner(mut self, owner: Arc<MediaArtifactOwner>) -> Self {
        self.artifact_owner = Some(owner);
        self
    }

    pub(super) fn build_http_client(&self) -> Client {
        let base_builder = Client::builder().connect_timeout(Duration::from_secs(10));
        let configured = crate::config::apply_runtime_proxy_to_builder(base_builder, "channel.signal");
        match configured.build() {
            Ok(client) => client,
            Err(err) => {
                tracing::error!("channel.signal proxy client failed, falling back to direct client: {err}");
                Client::new()
            }
        }
    }

    /// Returns `true` when `candidate` is a valid `E.164` telephone number (`+` followed by 2..=15 digits).
    fn is_valid_e164(candidate: &str) -> bool {
        let Some(digits) = candidate.strip_prefix('+') else {
            return false;
        };
        (2..=15).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    }

    /// Returns `true` when `candidate` parses as a standard `UUID`.
    pub(super) fn is_uuid(candidate: &str) -> bool {
        Uuid::parse_str(candidate).is_ok()
    }

    /// Classifies an outbound recipient string as a direct user (`E.164` / `UUID`) or a group chat.
    pub(super) fn parse_recipient_target(recipient: &str) -> RecipientTarget {
        if let Some(stripped_group) = recipient.strip_prefix(GROUP_ROUTE_PREFIX) {
            return RecipientTarget::Group(stripped_group.to_string());
        }
        if Self::is_valid_e164(recipient) || Self::is_uuid(recipient) {
            RecipientTarget::Direct(recipient.to_string())
        } else {
            RecipientTarget::Group(recipient.to_string())
        }
    }

    /// Invokes a `JSON-RPC 2.0` method against `{http_url}/api/v1/rpc`.
    pub(super) async fn invoke_json_rpc(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let rpc_endpoint = format!("{}/api/v1/rpc", self.http_url);
        let request_payload = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
            "id": Uuid::new_v4().to_string(),
        });

        let response = self
            .build_http_client()
            .post(rpc_endpoint)
            .timeout(Duration::from_secs(30))
            .header("Content-Type", "application/json")
            .json(&request_payload)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        if response.status().as_u16() == 201 {
            return Ok(None);
        }

        let body_text = response.text().await.map_err(reqwest::Error::without_url)?;
        if body_text.is_empty() {
            return Ok(None);
        }

        let envelope: serde_json::Value = serde_json::from_str(&body_text)?;
        if let Some(rpc_err) = envelope.get("error") {
            let code = rpc_err.get("code").and_then(serde_json::Value::as_i64).unwrap_or(-1);
            let detail = rpc_err
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            anyhow::bail!("Signal JSON-RPC error ({code}): {detail}");
        }

        Ok(envelope.get("result").cloned())
    }

    /// Sends an emoji reaction targeting a prior message identified by `(target_author, timestamp)`.
    pub async fn send_reaction(
        &self,
        recipient: &str,
        emoji: &str,
        target_author: &str,
        timestamp: u64,
    ) -> anyhow::Result<()> {
        let target = Self::parse_recipient_target(recipient);
        if self.is_native {
            let rpc_params = match target {
                RecipientTarget::Direct(peer) => serde_json::json!({
                    "recipient": [peer],
                    "emoji": emoji,
                    "targetAuthor": target_author,
                    "targetTimestamp": timestamp,
                }),
                RecipientTarget::Group(gid) => serde_json::json!({
                    "groupId": gid,
                    "emoji": emoji,
                    "targetAuthor": target_author,
                    "targetTimestamp": timestamp,
                }),
            };
            self.invoke_json_rpc("sendReaction", rpc_params).await?;
            return Ok(());
        }

        let endpoint = format!("{}/v1/reactions/{}", self.http_url, self.account);
        let recipient_wire = match target {
            RecipientTarget::Direct(peer) => peer,
            RecipientTarget::Group(gid) => format!("{GROUP_ROUTE_PREFIX}{gid}"),
        };
        let rest_body = serde_json::json!({
            "recipient": recipient_wire,
            "reaction": emoji,
            "target_author": target_author,
            "timestamp": timestamp,
        });

        let response = self
            .build_http_client()
            .put(endpoint)
            .timeout(Duration::from_secs(10))
            .header("Content-Type", "application/json")
            .json(&rest_body)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        if !response.status().is_success() {
            let status = response.status();
            let detail = response.text().await.unwrap_or_default();
            tracing::warn!(status = %status, "Signal REST reaction request rejected: {detail}");
        }
        Ok(())
    }

    async fn send_via_native_rpc(
        &self,
        message: &SendMessage,
        clean_text: &str,
        media_items: &[(String, String)],
    ) -> anyhow::Result<()> {
        let local_files: Vec<String> = media_items
            .iter()
            .filter_map(|(_kind, path_str)| {
                if Path::new(path_str).exists() {
                    Some(path_str.clone())
                } else {
                    tracing::warn!(path = %path_str, "Signal native: skipping missing attachment file");
                    None
                }
            })
            .collect();

        let mut rpc_params = match Self::parse_recipient_target(&message.recipient) {
            RecipientTarget::Direct(peer) => serde_json::json!({
                "recipient": [peer],
                "message": clean_text,
            }),
            RecipientTarget::Group(gid) => serde_json::json!({
                "groupId": gid,
                "message": clean_text,
            }),
        };

        if let Some(obj) = rpc_params.as_object_mut() {
            if !local_files.is_empty() {
                obj.insert("attachment".to_string(), serde_json::json!(local_files));
            }
            if let (Some(quote_ts), Some(quote_author)) = (&message.quote_timestamp, &message.quote_author) {
                obj.insert("quoteTimestamp".to_string(), serde_json::json!(quote_ts));
                obj.insert("quoteAuthor".to_string(), serde_json::json!(quote_author));
            }
        }

        self.invoke_json_rpc("send", rpc_params).await?;
        Ok(())
    }

    async fn send_via_rest_endpoints(
        &self,
        message: &SendMessage,
        clean_text: &str,
        media_items: &[(String, String)],
    ) -> anyhow::Result<()> {
        let encoded_attachments = encode_rest_data_uri_attachments(media_items).await;
        let target = Self::parse_recipient_target(&message.recipient);

        let mut payload = match &target {
            RecipientTarget::Direct(peer) => serde_json::json!({
                "number": &self.account,
                "recipients": [peer],
            }),
            RecipientTarget::Group(gid) => serde_json::json!({
                "number": &self.account,
                "recipients": [format!("{GROUP_ROUTE_PREFIX}{gid}")],
            }),
        };

        if let Some(fields) = payload.as_object_mut() {
            if !clean_text.is_empty() {
                fields.insert("message".to_string(), serde_json::Value::String(clean_text.to_string()));
            } else if encoded_attachments.is_empty() {
                fields.insert(
                    "message".to_string(),
                    serde_json::Value::String(message.content.clone()),
                );
            }

            if !encoded_attachments.is_empty() {
                fields.insert("base64_attachments".to_string(), serde_json::json!(encoded_attachments));
            }
            if let (Some(quote_ts), Some(quote_author)) = (&message.quote_timestamp, &message.quote_author) {
                fields.insert("quote_timestamp".to_string(), serde_json::json!(quote_ts));
                fields.insert("quote_author".to_string(), serde_json::json!(quote_author));
            }
        }

        let candidate_paths = ["/v2/send", "/v1/send"];
        let mut last_failure: Option<String> = None;

        for suffix in candidate_paths {
            let endpoint = format!("{}{suffix}", self.http_url);
            let result = self
                .build_http_client()
                .post(&endpoint)
                .timeout(Duration::from_secs(30))
                .header("Content-Type", "application/json")
                .json(&payload)
                .send()
                .await
                .map_err(reqwest::Error::without_url);

            match result {
                Ok(resp) if resp.status().is_success() || resp.status().as_u16() == 201 => {
                    return Ok(());
                }
                Ok(resp) => {
                    let status = resp.status();
                    let err_body = resp.text().await.unwrap_or_default();
                    last_failure = Some(format!("{suffix}: {status} - {err_body}"));
                    if !matches!(status.as_u16(), 404 | 405) {
                        break;
                    }
                }
                Err(err) => {
                    last_failure = Some(format!("{suffix}: {err}"));
                }
            }
        }

        if let Some(reason) = &last_failure {
            tracing::warn!("Signal REST send unsuccessful ({reason}); checking JSON-RPC fallback");
        }

        if encoded_attachments.is_empty() {
            let fallback_params = match target {
                RecipientTarget::Direct(peer) => serde_json::json!({
                    "recipient": [peer],
                    "message": clean_text,
                    "account": &self.account,
                }),
                RecipientTarget::Group(gid) => serde_json::json!({
                    "groupId": gid,
                    "message": clean_text,
                    "account": &self.account,
                }),
            };
            self.invoke_json_rpc("send", fallback_params).await?;
        }

        Ok(())
    }
}

async fn encode_rest_data_uri_attachments(media_items: &[(String, String)]) -> Vec<String> {
    let mut encoded = Vec::new();
    for (marker_kind, file_path) in media_items {
        match tokio::fs::read(file_path).await {
            Ok(raw_bytes) => {
                let hint = TypeHint::new().with_file_name(file_path);
                let detected = crate::media::type_id::resolve(&hint, &raw_bytes);
                if let Some(expected_cat) = outgoing_marker_category(marker_kind)
                    && expected_cat != detected.category
                {
                    tracing::warn!(
                        marker = %marker_kind,
                        detected = %detected.category.as_str(),
                        path = %file_path,
                        "Signal: outgoing media marker category differs from sniffed file bytes"
                    );
                }
                let mime_type = detected.mime.unwrap_or("application/octet-stream");
                let b64_payload = base64::engine::general_purpose::STANDARD.encode(&raw_bytes);
                encoded.push(format!("data:{mime_type};base64,{b64_payload}"));
            }
            Err(err) => {
                tracing::warn!(path = %file_path, "Signal: failed to read outgoing attachment: {err}");
            }
        }
    }
    encoded
}

#[async_trait]
impl Channel for SignalChannel {
    fn name(&self) -> &str {
        "signal"
    }

    fn liveness_expectation(&self) -> LivenessModel {
        LivenessModel::Passive
    }

    async fn send(&self, message: &SendMessage) -> anyhow::Result<()> {
        let (clean_text, media_items) = extract_outgoing_media(&message.content)?;
        tracing::info!(
            is_native = self.is_native,
            endpoint = %crate::security::redaction::redact_provider_text(&self.http_url),
            "Signal: dispatching outbound message"
        );

        if self.is_native {
            return self.send_via_native_rpc(message, &clean_text, &media_items).await;
        }
        self.send_via_rest_endpoints(message, &clean_text, &media_items).await
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        if self.is_native {
            let events_endpoint = format!("{}/api/v1/events", self.http_url);
            tracing::info!(
                endpoint = %crate::security::redaction::redact_provider_text(&events_endpoint),
                "Signal native: starting SSE listener"
            );
            return self.listen_sse(&events_endpoint, tx).await;
        }

        let about_endpoint = format!("{}/v1/about", self.http_url);
        let supports_rest_polling = self
            .build_http_client()
            .get(about_endpoint)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .is_ok_and(|resp| resp.status().is_success());

        if supports_rest_polling {
            let receive_endpoint = format!("{}/v1/receive/{}", self.http_url, self.account);
            tracing::info!(
                endpoint = %crate::security::redaction::redact_provider_text(&self.http_url),
                "Signal: starting REST receive polling listener"
            );
            self.listen_polling(&receive_endpoint, tx).await
        } else {
            let events_endpoint = format!("{}/api/v1/events?account={}", self.http_url, self.account);
            tracing::info!(
                endpoint = %crate::security::redaction::redact_provider_text(&self.http_url),
                "Signal: starting SSE event listener"
            );
            self.listen_sse(&events_endpoint, tx).await
        }
    }

    async fn health_check(&self) -> bool {
        let check_endpoint = format!("{}/api/v1/check", self.http_url);
        self.build_http_client()
            .get(check_endpoint)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .is_ok_and(|resp| resp.status().is_success())
    }

    async fn start_typing(&self, recipient: &str) -> anyhow::Result<()> {
        let rpc_params = match Self::parse_recipient_target(recipient) {
            RecipientTarget::Direct(peer) => serde_json::json!({
                "recipient": [peer],
                "account": &self.account,
            }),
            RecipientTarget::Group(gid) => serde_json::json!({
                "groupId": gid,
                "account": &self.account,
            }),
        };
        self.invoke_json_rpc("sendTyping", rpc_params).await?;
        Ok(())
    }

    async fn stop_typing(&self, _recipient: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            edit: false,
            delete: true,
            thread: false,
            react: true,
        }
    }

    async fn delete_message(&self, channel_id: &str, message_id: &str) -> anyhow::Result<()> {
        let target_ts: u64 = message_id
            .parse()
            .map_err(|_| anyhow::anyhow!("Signal message_id must be a millisecond timestamp"))?;
        let parsed_target = Self::parse_recipient_target(channel_id);

        if self.is_native {
            let rpc_params = match parsed_target {
                RecipientTarget::Direct(peer) => serde_json::json!({
                    "account": &self.account,
                    "recipient": [peer],
                    "targetTimestamp": target_ts,
                }),
                RecipientTarget::Group(gid) => serde_json::json!({
                    "account": &self.account,
                    "groupId": gid,
                    "targetTimestamp": target_ts,
                }),
            };
            self.invoke_json_rpc("remoteDelete", rpc_params).await?;
            return Ok(());
        }

        let endpoint = format!("{}/v1/messages/{}", self.http_url, self.account);
        let recipient_wire = match parsed_target {
            RecipientTarget::Direct(peer) => peer,
            RecipientTarget::Group(gid) => format!("{GROUP_ROUTE_PREFIX}{gid}"),
        };
        let delete_payload = serde_json::json!({
            "recipient": recipient_wire,
            "timestamp": target_ts,
        });

        let response = self
            .build_http_client()
            .delete(endpoint)
            .timeout(Duration::from_secs(10))
            .header("Content-Type", "application/json")
            .json(&delete_payload)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        if !response.status().is_success() {
            let status = response.status();
            let detail = response.text().await.unwrap_or_default();
            anyhow::bail!("Signal REST remoteDelete failed ({status}): {detail}");
        }
        Ok(())
    }

    async fn send_thread_reply(&self, channel_id: &str, thread_id: &str, message: &str) -> anyhow::Result<()> {
        let quoted_ts: u64 = thread_id
            .parse()
            .map_err(|_| anyhow::anyhow!("Signal thread_id must be a millisecond timestamp"))?;

        let mut reply = SendMessage::new(message, channel_id);
        reply.quote_timestamp = Some(quoted_ts);
        reply.quote_author = Some(self.account.clone());
        self.send(&reply).await
    }
}

#[cfg(test)]
mod rpc_tests {
    use std::sync::Arc;

    use axum::extract::State;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use parking_lot::Mutex;
    use tokio::net::TcpListener;

    use super::*;

    #[derive(Clone, Default)]
    struct LoopbackRpcState {
        calls: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    async fn spawn_mock_signal_daemon(state: LoopbackRpcState) -> String {
        async fn handle_rpc(
            State(st): State<LoopbackRpcState>,
            Json(payload): Json<serde_json::Value>,
        ) -> Json<serde_json::Value> {
            let id = payload.get("id").cloned().unwrap_or(serde_json::Value::Null);
            st.calls.lock().push(payload);
            Json(serde_json::json!({
                "jsonrpc": "2.0",
                "result": { "timestamp": 1_700_000_999_000_u64 },
                "id": id,
            }))
        }

        async fn handle_check() -> axum::http::StatusCode {
            axum::http::StatusCode::OK
        }

        let app = Router::new()
            .route("/api/v1/rpc", post(handle_rpc))
            .route("/api/v1/check", get(handle_check))
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: bind mock signal daemon");
        let addr = listener.local_addr().expect("test: mock daemon addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn signal_native_rpc_send_reaction_delete_thread_and_health() {
        let state = LoopbackRpcState::default();
        let base_url = spawn_mock_signal_daemon(state.clone()).await;

        let channel = SignalChannel::new_with_mode(
            base_url,
            "+15550001111".into(),
            None,
            vec!["*".into()],
            false,
            false,
            MediaConfig::default(),
            true,
            None,
            SignalStormProtectionConfig::default(),
        );

        let caps = channel.capabilities();
        assert!(!caps.edit && caps.delete && !caps.thread && caps.react);
        assert!(
            tokio::time::timeout(Duration::from_secs(5), channel.health_check())
                .await
                .expect("test: health_check timeout"),
            "health_check must succeed against reachable /api/v1/check"
        );

        tokio::time::timeout(Duration::from_secs(5), async {
            channel
                .send(&SendMessage::new("outbound ping", "+15550002222"))
                .await
                .expect("test: native send");
            channel
                .send_reaction("group:grp-42", "👍", "+15550002222", 1_700_000_000_123)
                .await
                .expect("test: native reaction");
            channel
                .delete_message("+15550002222", "1700000000456")
                .await
                .expect("test: native remoteDelete");
            channel
                .send_thread_reply("+15550002222", "1700000000789", "quoted reply")
                .await
                .expect("test: thread reply degrades to quote");
        })
        .await
        .expect("test: rpc roundtrips within deadline");

        let recorded = state.calls.lock();
        assert_eq!(recorded.len(), 4, "expected 4 JSON-RPC invocations");
        assert_eq!(
            recorded
                .first()
                .and_then(|v| v.get("method"))
                .and_then(serde_json::Value::as_str),
            Some("send")
        );
        assert_eq!(
            recorded
                .get(1)
                .and_then(|v| v.get("method"))
                .and_then(serde_json::Value::as_str),
            Some("sendReaction")
        );
        assert_eq!(
            recorded
                .get(2)
                .and_then(|v| v.get("method"))
                .and_then(serde_json::Value::as_str),
            Some("remoteDelete")
        );
        assert_eq!(
            recorded
                .get(3)
                .and_then(|v| v.pointer("/params/quoteTimestamp"))
                .and_then(serde_json::Value::as_u64),
            Some(1_700_000_000_789)
        );
    }

    #[test]
    fn signal_debug_redacts_url_credentials() {
        let channel = SignalChannel::new(
            "http://op:secret_pw_token@127.0.0.1:8080".into(),
            "+15550001111".into(),
            None,
            vec![],
            false,
            false,
            MediaConfig::default(),
        );
        let dbg_str = format!("{channel:?}");
        assert!(
            !dbg_str.contains("secret_pw_token"),
            "Debug impl must scrub URL userinfo credentials: {dbg_str}"
        );
    }
}

#[cfg(test)]
use super::storm_guard::UserEventGuardDecision;
#[cfg(test)]
use super::wire::{self, DataMessage, Envelope, GroupInfo, SseEnvelope};
#[cfg(test)]
use std::time::Instant;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
