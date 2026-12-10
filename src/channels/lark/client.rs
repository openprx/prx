//! `Lark` / `Feishu` `OpenAPI` client, `WebSocket` session runner, and [`Channel`] implementation.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use prost::Message as ProstMessage;
use serde::Deserialize;
use tokio::sync::{RwLock, mpsc};
use tokio_tungstenite::tungstenite::Message as WsFrame;
use uuid::Uuid;

use super::frame::{
    BinaryWsPacket, FragmentCollector, decode_lark_message_body, extract_service_id_from_query, is_live_ws_frame,
    remove_feishu_mention_tokens, ws_target_label,
};
use crate::channels::activity::LivenessModel;
use crate::channels::traits::{Channel, ChannelMessage, ChatKind, SendMessage};
use crate::config::schema::{LarkConfig, LarkReceiveMode};

/// `Feishu` (China) `OpenAPI` base endpoint.
pub(super) const FEISHU_OPENAPI_ROOT: &str = "https://open.feishu.cn/open-apis";
/// `Feishu` (China) `WebSocket` discovery base endpoint.
pub(super) const FEISHU_GATEWAY_ROOT: &str = "https://open.feishu.cn";
/// `Lark` (International) `OpenAPI` base endpoint.
pub(super) const LARK_OPENAPI_ROOT: &str = "https://open.larksuite.com/open-apis";
/// `Lark` (International) `WebSocket` discovery base endpoint.
pub(super) const LARK_GATEWAY_ROOT: &str = "https://open.larksuite.com";

/// Maximum silence duration on the `WebSocket` long connection before reconnecting.
const WS_WATCHDOG_WINDOW: Duration = Duration::from_mins(5);

/// Early-refresh buffer subtracted from `tenant_access_token` expiry announcements.
const TENANT_TOKEN_SKEW: Duration = Duration::from_mins(2);

/// Default `tenant_access_token` lifetime when the server omits `expire` / `expires_in`.
pub(super) const DEFAULT_TENANT_TOKEN_TTL: Duration = Duration::from_hours(2);

/// `Feishu`/`Lark` business error code indicating an expired or invalid `tenant_access_token`.
pub(super) const ERR_INVALID_TENANT_TOKEN: i64 = 99_991_663;

/// Retention duration for `WebSocket` inbound message IDs to suppress duplicate deliveries.
const WS_DEDUP_RETENTION: Duration = Duration::from_mins(30);

/// Cached `tenant_access_token` with monotonic refresh deadline.
#[derive(Clone, Debug)]
struct TenantTokenEntry {
    secret: String,
    refresh_at: Instant,
}

/// Server-pushed `WebSocket` client heartbeat configuration.
#[derive(Clone, Debug, Default, Deserialize)]
struct ServerWsTuning {
    #[serde(rename = "PingInterval")]
    ping_interval_secs: Option<u64>,
}

/// JSON envelope returned by `POST /callback/ws/endpoint`.
#[derive(Debug, Deserialize)]
struct EndpointDiscoveryReply {
    code: i32,
    #[serde(default)]
    msg: Option<String>,
    #[serde(default)]
    data: Option<EndpointDiscoveryData>,
}

#[derive(Debug, Deserialize)]
struct EndpointDiscoveryData {
    #[serde(rename = "URL")]
    endpoint_url: String,
    #[serde(rename = "ClientConfig")]
    tuning: Option<ServerWsTuning>,
}

/// Schema 2.0 event envelope carried inside `WebSocket` data frames.
#[derive(Debug, Deserialize)]
struct WsEventEnvelope {
    header: WsEventHeader,
    event: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct WsEventHeader {
    event_type: String,
}

#[derive(Debug, Deserialize)]
struct InboundMessageEvent {
    sender: InboundSender,
    message: InboundMessageBody,
}

#[derive(Debug, Deserialize)]
struct InboundSender {
    sender_id: InboundSenderIds,
    #[serde(default)]
    sender_type: String,
}

#[derive(Debug, Default, Deserialize)]
struct InboundSenderIds {
    open_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InboundMessageBody {
    message_id: String,
    chat_id: String,
    chat_type: String,
    message_type: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    mentions: Vec<serde_json::Value>,
}

/// `Lark` / `Feishu` channel implementation supporting `WebSocket` long connections and `HTTP` webhooks.
pub struct LarkChannel {
    pub(super) app_id: String,
    pub(super) app_secret: String,
    pub(super) verification_token: String,
    pub(super) port: Option<u16>,
    pub(super) allowed_users: Vec<String>,
    pub(super) use_feishu: bool,
    pub(super) receive_mode: LarkReceiveMode,
    cached_token: Arc<RwLock<Option<TenantTokenEntry>>>,
    delivered_ws_ids: Arc<RwLock<HashMap<String, Instant>>>,
}

impl fmt::Debug for LarkChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LarkChannel")
            .field("app_id", &self.app_id)
            .field("app_secret", &"[REDACTED]")
            .field("verification_token", &"[REDACTED]")
            .field("port", &self.port)
            .field("allowed_users", &self.allowed_users)
            .field("use_feishu", &self.use_feishu)
            .field("receive_mode", &self.receive_mode)
            .finish_non_exhaustive()
    }
}

impl LarkChannel {
    /// Creates a `LarkChannel` defaulting to `Feishu` endpoints and `WebSocket` receive mode.
    #[must_use]
    pub fn new(
        app_id: String,
        app_secret: String,
        verification_token: String,
        port: Option<u16>,
        allowed_users: Vec<String>,
    ) -> Self {
        Self {
            app_id,
            app_secret,
            verification_token,
            port,
            allowed_users,
            use_feishu: true,
            receive_mode: LarkReceiveMode::default(),
            cached_token: Arc::new(RwLock::new(None)),
            delivered_ws_ids: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Builds a `LarkChannel` from [`LarkConfig`], preserving regional domain and receive mode.
    #[must_use]
    pub fn from_config(config: &LarkConfig) -> Self {
        let mut instance = Self::new(
            config.app_id.clone(),
            config.app_secret.clone(),
            config.verification_token.clone().unwrap_or_default(),
            config.port,
            config.allowed_users.clone(),
        );
        instance.use_feishu = config.use_feishu;
        instance.receive_mode = config.receive_mode.clone();
        instance
    }

    fn build_http_client(&self) -> reqwest::Client {
        match crate::config::build_runtime_proxy_client("channel.lark") {
            Ok(client) => client,
            Err(err) => {
                tracing::error!("channel.lark proxy client failed, falling back to direct client: {err}");
                reqwest::Client::new()
            }
        }
    }

    pub(super) const fn openapi_root(&self) -> &'static str {
        if self.use_feishu {
            FEISHU_OPENAPI_ROOT
        } else {
            LARK_OPENAPI_ROOT
        }
    }

    pub(super) const fn gateway_root(&self) -> &'static str {
        if self.use_feishu {
            FEISHU_GATEWAY_ROOT
        } else {
            LARK_GATEWAY_ROOT
        }
    }

    /// Returns `true` when `open_id` is authorized by `allowed_users` (`"*"` admits all users).
    pub(super) fn allows_open_id(&self, open_id: &str) -> bool {
        self.allowed_users.iter().any(|entry| entry == "*" || entry == open_id)
    }

    /// Retrieves a valid `tenant_access_token`, refreshing proactively before expiration.
    async fn resolve_tenant_token(&self) -> anyhow::Result<String> {
        if let Some(entry) = self.cached_token.read().await.as_ref()
            && Instant::now() < entry.refresh_at
        {
            return Ok(entry.secret.clone());
        }

        let endpoint = format!("{}/auth/v3/tenant_access_token/internal", self.openapi_root());
        let request_payload = serde_json::json!({
            "app_id": self.app_id,
            "app_secret": self.app_secret,
        });

        let response = self
            .build_http_client()
            .post(endpoint)
            .json(&request_payload)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        let status = response.status();
        let body: serde_json::Value = response
            .json()
            .await
            .map_err(|err| anyhow::anyhow!("Lark token JSON parse error: {}", err.without_url()))?;

        if !status.is_success() {
            anyhow::bail!("Lark tenant_access_token HTTP failure: status={status}, body={body}");
        }

        let status_code = read_api_code(&body).unwrap_or(-1);
        if status_code != 0 {
            let reason = body
                .get("msg")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unspecified error");
            anyhow::bail!("Lark tenant_access_token rejected (code={status_code}): {reason}");
        }

        let token_str = body
            .get("tenant_access_token")
            .and_then(serde_json::Value::as_str)
            .filter(|val| !val.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Lark token response omitted tenant_access_token"))?
            .to_string();

        let ttl_secs = parse_token_ttl_secs(&body);
        let refresh_at = compute_token_refresh_instant(Instant::now(), ttl_secs);
        *self.cached_token.write().await = Some(TenantTokenEntry {
            secret: token_str.clone(),
            refresh_at,
        });

        Ok(token_str)
    }

    async fn clear_cached_token(&self) {
        *self.cached_token.write().await = None;
    }

    async fn post_im_message(
        &self,
        endpoint: &str,
        bearer_token: &str,
        payload: &serde_json::Value,
    ) -> anyhow::Result<(reqwest::StatusCode, serde_json::Value)> {
        let response = self
            .build_http_client()
            .post(endpoint)
            .header("Authorization", format!("Bearer {bearer_token}"))
            .header("Content-Type", "application/json; charset=utf-8")
            .json(payload)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        let status = response.status();
        let raw_text = response.text().await.unwrap_or_default();
        let json_body = serde_json::from_str::<serde_json::Value>(&raw_text)
            .unwrap_or_else(|_| serde_json::json!({ "raw": raw_text }));
        Ok((status, json_body))
    }

    /// Queries `/callback/ws/endpoint` for the authenticated `WebSocket` stream URL and ping tuning.
    async fn discover_ws_endpoint(&self) -> anyhow::Result<(String, ServerWsTuning)> {
        let locale = if self.use_feishu { "zh" } else { "en" };
        let url = format!("{}/callback/ws/endpoint", self.gateway_root());
        let credentials = serde_json::json!({
            "AppID": self.app_id,
            "AppSecret": self.app_secret,
        });

        let reply = self
            .build_http_client()
            .post(url)
            .header("locale", locale)
            .json(&credentials)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?
            .json::<EndpointDiscoveryReply>()
            .await
            .map_err(|err| anyhow::anyhow!("Lark WS endpoint decode error: {}", err.without_url()))?;

        if reply.code != 0 {
            let detail = reply.msg.as_deref().unwrap_or("unknown");
            anyhow::bail!("Lark WS endpoint discovery rejected (code={}): {detail}", reply.code);
        }

        let endpoint_data = reply
            .data
            .ok_or_else(|| anyhow::anyhow!("Lark WS endpoint discovery returned empty data"))?;
        Ok((endpoint_data.endpoint_url, endpoint_data.tuning.unwrap_or_default()))
    }

    /// Establishes and drives a single `Feishu`/`Lark` binary `WebSocket` session.
    async fn run_websocket_session(&self, tx: mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        let (endpoint_url, tuning) = self.discover_ws_endpoint().await?;
        let service_id = extract_service_id_from_query(&endpoint_url);
        tracing::info!("Lark: dialing WebSocket gateway {}", ws_target_label(&endpoint_url));

        let ws_stream = super::open_lark_ws_socket(&endpoint_url).await?;
        let (mut sink, mut source) = ws_stream.split();
        tracing::info!(service_id, "Lark: WebSocket session established");

        let mut ping_cadence_secs = tuning.ping_interval_secs.unwrap_or(120).max(10);
        let mut ping_ticker = tokio::time::interval(Duration::from_secs(ping_cadence_secs));
        let mut watchdog_ticker = tokio::time::interval(Duration::from_secs(10));
        ping_ticker.tick().await;

        let mut sequence_counter: u64 = 1;
        let mut last_frame_instant = Instant::now();
        let first_ping = BinaryWsPacket::new_ping(sequence_counter, service_id);
        if sink
            .send(WsFrame::Binary(first_ping.encode_to_vec().into()))
            .await
            .is_err()
        {
            anyhow::bail!("Lark: failed to transmit initial WebSocket ping frame");
        }

        let mut fragments = FragmentCollector::default();

        loop {
            tokio::select! {
                biased;

                _ = ping_ticker.tick() => {
                    sequence_counter = sequence_counter.wrapping_add(1);
                    let ping_pkt = BinaryWsPacket::new_ping(sequence_counter, service_id);
                    if sink.send(WsFrame::Binary(ping_pkt.encode_to_vec().into())).await.is_err() {
                        tracing::warn!("Lark: WebSocket ping transmission failed; ending session");
                        break;
                    }
                    fragments.purge_expired(Instant::now());
                }

                _ = watchdog_ticker.tick() => {
                    if last_frame_instant.elapsed() > WS_WATCHDOG_WINDOW {
                        tracing::warn!("Lark: WebSocket heartbeat watchdog elapsed; reconnecting");
                        break;
                    }
                }

                incoming = source.next() => {
                    let payload_bytes = match incoming {
                        Some(Ok(frame)) => {
                            crate::channels::activity::record_upstream(self.name());
                            if is_live_ws_frame(&frame) {
                                last_frame_instant = Instant::now();
                            }
                            match frame {
                                WsFrame::Binary(bytes) => bytes,
                                WsFrame::Ping(data) => {
                                    let _ = sink.send(WsFrame::Pong(data)).await;
                                    continue;
                                }
                                WsFrame::Pong(_) => continue,
                                WsFrame::Close(_) => {
                                    tracing::info!("Lark: WebSocket closed by peer");
                                    break;
                                }
                                _ => continue,
                            }
                        }
                        None => {
                            tracing::info!("Lark: WebSocket stream ended");
                            break;
                        }
                        Some(Err(err)) => {
                            tracing::error!("Lark: WebSocket read failure: {err}");
                            break;
                        }
                    };

                    if !self
                        .process_ws_binary_frame(
                            &payload_bytes,
                            &mut ping_cadence_secs,
                            &mut ping_ticker,
                            &mut fragments,
                            &mut sink,
                            &tx,
                        )
                        .await
                    {
                        break;
                    }
                }
            }
        }

        Ok(())
    }

    /// Decodes and dispatches one binary `pbbp2` frame. Returns `false` if `tx` closed.
    async fn process_ws_binary_frame<S>(
        &self,
        raw_bytes: &[u8],
        ping_cadence_secs: &mut u64,
        ping_ticker: &mut tokio::time::Interval,
        fragments: &mut FragmentCollector,
        sink: &mut S,
        tx: &mpsc::Sender<ChannelMessage>,
    ) -> bool
    where
        S: futures_util::Sink<WsFrame> + Unpin,
    {
        let packet = match BinaryWsPacket::decode(raw_bytes) {
            Ok(pkt) => pkt,
            Err(err) => {
                tracing::error!("Lark: malformed protobuf WebSocket frame: {err}");
                return true;
            }
        };

        if packet.is_control() {
            if packet.header_str("type") == "pong"
                && let Some(body) = packet.body.as_deref()
                && let Ok(cfg) = serde_json::from_slice::<ServerWsTuning>(body)
                && let Some(updated_secs) = cfg.ping_interval_secs
            {
                let clamped = updated_secs.max(10);
                if clamped != *ping_cadence_secs {
                    *ping_cadence_secs = clamped;
                    *ping_ticker = tokio::time::interval(Duration::from_secs(clamped));
                    tracing::info!(ping_interval_secs = clamped, "Lark: updated WebSocket ping cadence");
                }
            }
            return true;
        }

        let frame_kind = packet.header_str("type").to_string();
        let ack_bytes = packet.clone().into_ack_bytes();
        let _ = sink.send(WsFrame::Binary(ack_bytes.into())).await;

        let Some(assembled_payload) = fragments.ingest(&packet) else {
            return true;
        };
        if frame_kind != "event" {
            return true;
        }

        self.dispatch_ws_event_payload(&assembled_payload, tx).await
    }

    /// Parses a reassembled `im.message.receive_v1` event payload and forwards it to `tx`.
    async fn dispatch_ws_event_payload(&self, payload_bytes: &[u8], tx: &mpsc::Sender<ChannelMessage>) -> bool {
        let envelope: WsEventEnvelope = match serde_json::from_slice(payload_bytes) {
            Ok(env) => env,
            Err(err) => {
                tracing::error!("Lark: failed to parse WebSocket event envelope: {err}");
                return true;
            }
        };
        if envelope.header.event_type != "im.message.receive_v1" {
            return true;
        }

        let inbound: InboundMessageEvent = match serde_json::from_value(envelope.event) {
            Ok(ev) => ev,
            Err(err) => {
                tracing::error!("Lark: failed to decode im.message.receive_v1 body: {err}");
                return true;
            }
        };

        if matches!(inbound.sender.sender_type.as_str(), "app" | "bot") {
            return true;
        }

        let open_id = inbound.sender.sender_id.open_id.as_deref().unwrap_or("");
        if !self.allows_open_id(open_id) {
            tracing::warn!(
                open_id = %open_id,
                "Lark WS: dropping message from unauthorized user"
            );
            return true;
        }

        if self.record_or_detect_ws_duplicate(&inbound.message.message_id).await {
            tracing::debug!(
                message_id = %inbound.message.message_id,
                "Lark WS: skipping duplicate message"
            );
            return true;
        }

        let Some(decoded_text) = decode_lark_message_body(&inbound.message.message_type, &inbound.message.content)
        else {
            return true;
        };

        let cleaned = remove_feishu_mention_tokens(&decoded_text).trim().to_string();
        if cleaned.is_empty() {
            return true;
        }

        if inbound.message.chat_type == "group" && inbound.message.mentions.is_empty() {
            return true;
        }

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let channel_msg = ChannelMessage {
            id: Uuid::new_v4().to_string(),
            sender: inbound.message.chat_id.clone(),
            reply_target: inbound.message.chat_id,
            content: cleaned,
            channel: "lark".to_string(),
            timestamp,
            chat_kind: ChatKind::Dm,
            chat_title: None,
            sender_display: None,
            thread_ts: None,
            mentioned_uuids: Vec::new(),
            mentioned: false,
            is_group_hint: false,
            sender_is_bot: false,
        };

        tx.send(channel_msg).await.is_ok()
    }

    async fn record_or_detect_ws_duplicate(&self, message_id: &str) -> bool {
        let now = Instant::now();
        let mut seen = self.delivered_ws_ids.write().await;
        seen.retain(|_, ts| now.saturating_duration_since(*ts) < WS_DEDUP_RETENTION);
        if seen.contains_key(message_id) {
            return true;
        }
        seen.insert(message_id.to_string(), now);
        false
    }
}

#[async_trait]
impl Channel for LarkChannel {
    fn name(&self) -> &str {
        "lark"
    }

    fn liveness_expectation(&self) -> LivenessModel {
        match self.receive_mode {
            LarkReceiveMode::Websocket => LivenessModel::Bounded(WS_WATCHDOG_WINDOW),
            LarkReceiveMode::Webhook => LivenessModel::Passive,
        }
    }

    async fn send(&self, message: &SendMessage) -> anyhow::Result<()> {
        let bearer = self.resolve_tenant_token().await?;
        let endpoint = format!("{}/im/v1/messages?receive_id_type=chat_id", self.openapi_root());
        let encoded_content = serde_json::json!({ "text": message.content }).to_string();
        let payload = serde_json::json!({
            "receive_id": message.recipient,
            "msg_type": "text",
            "content": encoded_content,
        });

        let (status, body) = self.post_im_message(&endpoint, &bearer, &payload).await?;
        if requires_tenant_token_refresh(status, &body) {
            self.clear_cached_token().await;
            let refreshed = self.resolve_tenant_token().await?;
            let (retry_status, retry_body) = self.post_im_message(&endpoint, &refreshed, &payload).await?;
            if requires_tenant_token_refresh(retry_status, &retry_body) {
                anyhow::bail!("Lark send rejected after token refresh: status={retry_status}, body={retry_body}");
            }
            verify_send_reply(retry_status, &retry_body, "after token refresh")?;
            return Ok(());
        }

        verify_send_reply(status, &body, "on initial attempt")
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        match self.receive_mode {
            LarkReceiveMode::Websocket => self.run_websocket_session(tx).await,
            LarkReceiveMode::Webhook => self.listen_http(tx).await,
        }
    }

    async fn health_check(&self) -> bool {
        self.resolve_tenant_token().await.is_ok()
    }
}

pub(super) fn read_api_code(body: &serde_json::Value) -> Option<i64> {
    body.get("code").and_then(serde_json::Value::as_i64)
}

pub(super) fn requires_tenant_token_refresh(status: reqwest::StatusCode, body: &serde_json::Value) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED || read_api_code(body) == Some(ERR_INVALID_TENANT_TOKEN)
}

pub(super) fn parse_token_ttl_secs(body: &serde_json::Value) -> u64 {
    let raw_field = body.get("expire").or_else(|| body.get("expires_in"));
    let parsed = raw_field
        .and_then(serde_json::Value::as_u64)
        .or_else(|| {
            raw_field
                .and_then(serde_json::Value::as_i64)
                .and_then(|signed| u64::try_from(signed).ok())
        })
        .unwrap_or(DEFAULT_TENANT_TOKEN_TTL.as_secs());
    parsed.max(1)
}

pub(super) fn compute_token_refresh_instant(now: Instant, ttl_secs: u64) -> Instant {
    let lifetime = Duration::from_secs(ttl_secs.max(1));
    let usable = lifetime
        .checked_sub(TENANT_TOKEN_SKEW)
        .unwrap_or(Duration::from_secs(1));
    now + usable
}

pub(super) fn verify_send_reply(
    status: reqwest::StatusCode,
    body: &serde_json::Value,
    attempt_label: &str,
) -> anyhow::Result<()> {
    if !status.is_success() {
        anyhow::bail!("Lark message send failed ({attempt_label}): status={status}, body={body}");
    }
    let api_code = read_api_code(body).unwrap_or(0);
    if api_code != 0 {
        anyhow::bail!("Lark message send failed ({attempt_label}): code={api_code}, body={body}");
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
