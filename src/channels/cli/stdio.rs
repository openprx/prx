//! Line-oriented standard I/O transport for non-interactive or local CLI turns.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use async_trait::async_trait;
use tokio::io::{self, AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::channels::traits::{Channel, ChannelMessage, ChatKind, SendMessage};

const CHANNEL_ID: &str = "cli";
const DEFAULT_CONSOLE_ACTOR: &str = "user";

/// Stateless standard-input / standard-output channel adapter.
///
/// Kept as a zero-sized unit struct so callers can construct it either via
/// the unit literal `CliChannel` or `CliChannel::new()`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CliChannel;

impl CliChannel {
    /// Construct a new console channel instance.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn is_termination_command(text: &str) -> bool {
    matches!(text, "/quit" | "/exit")
}

fn build_console_inbound(line_body: String, timestamp: u64) -> ChannelMessage {
    ChannelMessage {
        id: Uuid::new_v4().to_string(),
        sender: DEFAULT_CONSOLE_ACTOR.to_owned(),
        reply_target: DEFAULT_CONSOLE_ACTOR.to_owned(),
        content: line_body,
        channel: CHANNEL_ID.to_owned(),
        timestamp,
        chat_kind: ChatKind::Dm,
        ..ChannelMessage::default()
    }
}

async fn forward_lines_until_eof<R>(reader: R, sink: &mpsc::Sender<ChannelMessage>) -> Result<()>
where
    R: AsyncBufRead + Unpin,
{
    let mut stream = reader.lines();
    while let Ok(Some(raw_line)) = stream.next_line().await {
        let cleaned = raw_line.trim();
        if cleaned.is_empty() {
            continue;
        }
        if is_termination_command(cleaned) {
            break;
        }
        let inbound = build_console_inbound(cleaned.to_owned(), current_epoch_secs());
        if sink.send(inbound).await.is_err() {
            break;
        }
    }
    Ok(())
}

#[async_trait]
impl Channel for CliChannel {
    fn name(&self) -> &str {
        CHANNEL_ID
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        println!("{}", message.content);
        Ok(())
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        let buffered_stdin = BufReader::new(io::stdin());
        forward_lines_until_eof(buffered_stdin, &tx).await
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::time::Duration;

    use super::*;

    #[test]
    fn unit_literal_and_constructor_report_cli_identifier() {
        let from_literal = CliChannel;
        let from_ctor = CliChannel::new();
        assert_eq!(from_literal, from_ctor, "unit literal and constructor must match");
        assert_eq!(from_literal.name(), "cli", "channel identifier must be cli");
    }

    #[tokio::test]
    async fn outbound_send_succeeds_for_text_and_empty_payloads() {
        let adapter = CliChannel::new();
        adapter
            .send(&SendMessage::new("status report", "user"))
            .await
            .expect("test: non-empty stdout write should succeed");
        adapter
            .send(&SendMessage::new("", ""))
            .await
            .expect("test: empty stdout write should succeed");
        assert!(adapter.health_check().await, "default CLI health check must pass");
    }

    #[tokio::test]
    async fn line_pump_skips_blank_lines_and_stops_on_quit() {
        let fixture = Cursor::new(b"   \nfirst prompt\n  second prompt  \n/quit\nafter quit\n".to_vec());
        let (tx, mut rx) = mpsc::channel(8);

        tokio::time::timeout(Duration::from_secs(2), forward_lines_until_eof(fixture, &tx))
            .await
            .expect("test: reader loop timed out")
            .expect("test: reader loop failed");
        drop(tx);

        let first = rx.recv().await.expect("test: expected first prompt");
        assert_eq!(first.content, "first prompt", "first line must be forwarded");
        assert_eq!(first.sender, "user", "sender must default to user");
        assert_eq!(first.reply_target, "user", "reply target must default to user");
        assert_eq!(first.channel, "cli", "channel tag must be cli");

        let second = rx.recv().await.expect("test: expected second prompt");
        assert_eq!(second.content, "second prompt", "whitespace must be trimmed");

        assert!(
            rx.recv().await.is_none(),
            "lines after /quit directive must not be emitted"
        );
    }

    #[tokio::test]
    async fn line_pump_stops_on_exit_command() {
        let fixture = Cursor::new(b"hello prx\n/exit\ntrailing text\n".to_vec());
        let (tx, mut rx) = mpsc::channel(4);

        tokio::time::timeout(Duration::from_secs(2), forward_lines_until_eof(fixture, &tx))
            .await
            .expect("test: reader loop timed out")
            .expect("test: reader loop failed");
        drop(tx);

        let first = rx.recv().await.expect("test: expected message before /exit");
        assert_eq!(first.content, "hello prx", "message before /exit must arrive");
        assert!(
            rx.recv().await.is_none(),
            "lines following /exit directive must be ignored"
        );
    }

    #[tokio::test]
    async fn line_pump_exits_cleanly_when_receiver_drops() {
        let fixture = Cursor::new(b"one\ntwo\n".to_vec());
        let (tx, rx) = mpsc::channel(1);
        drop(rx);

        tokio::time::timeout(Duration::from_secs(2), forward_lines_until_eof(fixture, &tx))
            .await
            .expect("test: closed-channel pump timed out")
            .expect("test: closed-channel pump should return Ok");
    }
}
