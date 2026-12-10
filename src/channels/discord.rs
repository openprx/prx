//! Discord Gateway v10 WebSocket and REST v10 channel adapter.

mod client;
mod gateway;
mod text;

pub use self::client::DiscordChannel;

use anyhow::Result;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const DISCORD_WS_MAX_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
const DISCORD_WS_MAX_FRAME_BYTES: usize = 1024 * 1024;

type DiscordWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Establish a size-bounded WebSocket stream to the Discord Gateway endpoint.
async fn open_discord_gateway_socket(endpoint_url: &str) -> Result<DiscordWsStream> {
    let mut socket_cfg = WebSocketConfig::default();
    socket_cfg.max_message_size = Some(DISCORD_WS_MAX_MESSAGE_BYTES);
    socket_cfg.max_frame_size = Some(DISCORD_WS_MAX_FRAME_BYTES);
    let (stream, _handshake) =
        tokio_tungstenite::connect_async_with_config(endpoint_url, Some(socket_cfg), false).await?;
    Ok(stream)
}
