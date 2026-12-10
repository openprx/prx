//! `Lark` and `Feishu` messaging channel adapter (`WebSocket` binary stream + `HTTP` webhook).

mod client;
mod frame;
mod webhook;

pub use client::LarkChannel;
pub use webhook::LarkWebhookError;

use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::protocol::WebSocketConfig};

type LarkWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Maximum `WebSocket` message payload size (2 MiB).
const MAX_WS_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum `WebSocket` single-frame size (1 MiB).
const MAX_WS_FRAME_BYTES: usize = 1024 * 1024;

/// Dials a `Feishu`/`Lark` `WebSocket` stream endpoint with bounded frame and message sizes.
async fn open_lark_ws_socket(endpoint_url: &str) -> anyhow::Result<LarkWsStream> {
    let mut ws_cfg = WebSocketConfig::default();
    ws_cfg.max_message_size = Some(MAX_WS_MESSAGE_BYTES);
    ws_cfg.max_frame_size = Some(MAX_WS_FRAME_BYTES);
    let (stream, _) = tokio_tungstenite::connect_async_with_config(endpoint_url, Some(ws_cfg), false).await?;
    Ok(stream)
}
