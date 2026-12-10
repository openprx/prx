//! `DingTalk` channel adapter using Stream Mode `WebSocket` and `OpenAPI` fallback delivery.

mod client;
mod stream;

pub use client::DingTalkChannel;

use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// Maximum `WebSocket` message payload size (2 MiB).
const MAX_WS_MESSAGE_BYTES: usize = 2 * 1024 * 1024;

/// Maximum `WebSocket` single-frame size (1 MiB).
const MAX_WS_FRAME_BYTES: usize = 1024 * 1024;

/// Dials the authenticated `DingTalk` Stream Mode `WebSocket` endpoint with bounded frame sizes.
async fn listen(gw: &client::StreamTicketReply) -> anyhow::Result<stream::DingTalkWsStream> {
    let stream_socket_url = format!("{}?ticket={}", gw.endpoint, gw.ticket);

    let mut ws_cfg = WebSocketConfig::default();
    ws_cfg.max_message_size = Some(MAX_WS_MESSAGE_BYTES);
    ws_cfg.max_frame_size = Some(MAX_WS_FRAME_BYTES);

    tracing::info!("DingTalk: opening Stream Mode WebSocket connection");
    let (socket, _) = tokio_tungstenite::connect_async_with_config(&stream_socket_url, Some(ws_cfg), false).await?;
    Ok(socket)
}
