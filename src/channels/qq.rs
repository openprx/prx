//! Tencent QQ Official Bot REST v2 and Gateway WebSocket channel adapter.

mod client;
mod gateway;

pub use self::client::QQChannel;

use anyhow::Result;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const QQ_WS_MAX_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
const QQ_WS_MAX_FRAME_BYTES: usize = 1024 * 1024;

type QqGatewaySocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Establish a size-bounded WebSocket session with the QQ Bot Gateway endpoint.
async fn connect_qq_gateway_socket(gateway_endpoint: &str) -> Result<QqGatewaySocket> {
    let mut ws_limits = WebSocketConfig::default();
    ws_limits.max_message_size = Some(QQ_WS_MAX_MESSAGE_BYTES);
    ws_limits.max_frame_size = Some(QQ_WS_MAX_FRAME_BYTES);
    let (socket, _handshake) =
        tokio_tungstenite::connect_async_with_config(gateway_endpoint, Some(ws_limits), false).await?;
    Ok(socket)
}
