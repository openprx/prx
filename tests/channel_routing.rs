//! Integration tests for channel message identity fields, outbound envelopes, and trait defaults.

use anyhow::ensure;
use openprx::channels::traits::{Channel, ChannelMessage, ChatKind, SendMessage};
use parking_lot::Mutex;
use std::time::Duration;

const ASYNC_STEP_LIMIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct LoopbackTransport {
    dispatched: Mutex<Vec<SendMessage>>,
}

impl LoopbackTransport {
    fn snapshot_outbound(&self) -> Vec<SendMessage> {
        self.dispatched.lock().clone()
    }
}

#[async_trait::async_trait]
impl Channel for LoopbackTransport {
    fn name(&self) -> &'static str {
        "prx_loopback"
    }

    async fn send(&self, envelope: &SendMessage) -> anyhow::Result<()> {
        self.dispatched.lock().push(envelope.clone());
        Ok(())
    }

    async fn listen(&self, sink: tokio::sync::mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        let inbound = ChannelMessage {
            id: String::from("evt_900"),
            sender: String::from("actor_prx_user_7"),
            reply_target: String::from("room_prx_ops_42"),
            content: String::from("ping runtime"),
            channel: String::from("prx_loopback"),
            timestamp: 1_705_000_123,
            chat_kind: ChatKind::Group,
            chat_title: Some(String::from("PRX Ops")),
            sender_display: Some(String::from("PRXOperator")),
            thread_ts: Some(String::from("thr_11")),
            ..ChannelMessage::default()
        };
        let send_outcome = sink.send(inbound).await;
        send_outcome.map_err(|err| anyhow::anyhow!("inbound sink closed: {err}"))
    }
}

#[core::prelude::v1::test]
fn inbound_channel_message_keeps_actor_identity_separate_from_delivery_route() -> anyhow::Result<()> {
    let direct_numeric = ChannelMessage {
        id: String::from("tg_101"),
        sender: String::from("884422110"),
        reply_target: String::from("-10099887766"),
        content: String::from("deploy check"),
        channel: String::from("telegram"),
        timestamp: 1_705_000_000,
        chat_kind: ChatKind::Group,
        ..ChannelMessage::default()
    };

    ensure!(
        direct_numeric.sender.bytes().all(|b| b.is_ascii_digit()),
        "numeric platform user identifier must remain intact"
    );
    ensure!(
        direct_numeric.sender == "884422110",
        "sender must hold actor identity rather than chat route"
    );
    ensure!(
        direct_numeric.reply_target == "-10099887766",
        "reply_target must hold destination conversation route"
    );
    ensure!(
        direct_numeric.sender != direct_numeric.reply_target,
        "actor identity and destination route must never be transposed"
    );
    Ok(())
}

#[core::prelude::v1::test]
fn cloning_inbound_message_retains_metadata_and_routing_coordinates() -> anyhow::Result<()> {
    let source = ChannelMessage {
        id: String::from("dc_55"),
        sender: String::from("prx_user_alpha"),
        reply_target: String::from("chan_engineering"),
        content: String::from("status report"),
        channel: String::from("discord"),
        timestamp: 1_705_111_222,
        chat_kind: ChatKind::Thread,
        chat_title: Some(String::from("Release Thread")),
        sender_display: Some(String::from("PRXMaintainer")),
        thread_ts: Some(String::from("1705111000.01")),
        mentioned_uuids: vec![String::from("uuid-bot-1")],
        mentioned: true,
        is_group_hint: true,
        sender_is_bot: false,
    };

    let duplicate = source.clone();
    ensure!(duplicate.id == source.id);
    ensure!(duplicate.sender == "prx_user_alpha");
    ensure!(duplicate.reply_target == "chan_engineering");
    ensure!(duplicate.content == source.content);
    ensure!(duplicate.channel == "discord");
    ensure!(duplicate.timestamp == 1_705_111_222);
    ensure!(duplicate.chat_kind == ChatKind::Thread);
    ensure!(duplicate.thread_ts.as_deref() == Some("1705111000.01"));
    ensure!(duplicate.mentioned && duplicate.is_group_hint && !duplicate.sender_is_bot);
    Ok(())
}

#[core::prelude::v1::test]
fn outbound_send_message_builders_populate_target_subject_and_thread() -> anyhow::Result<()> {
    let basic = SendMessage::new("ack", "room_77");
    ensure!(basic.content == "ack");
    ensure!(basic.recipient == "room_77");
    ensure!(basic.subject.is_none(), "plain constructor must leave subject unset");
    ensure!(
        basic.thread_ts.is_none(),
        "plain constructor must leave thread_ts unset"
    );

    let titled = SendMessage::with_subject("digest body", "ops@example.com", "Daily PRX Digest")
        .in_thread(Some(String::from("thread_88")));
    ensure!(titled.content == "digest body");
    ensure!(titled.recipient == "ops@example.com");
    ensure!(titled.subject.as_deref() == Some("Daily PRX Digest"));
    ensure!(titled.thread_ts.as_deref() == Some("thread_88"));
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn listen_to_reply_pipeline_routes_outbound_to_reply_target() -> anyhow::Result<()> {
    tokio::time::timeout(ASYNC_STEP_LIMIT, async {
        let adapter = LoopbackTransport::default();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);

        adapter.listen(tx).await?;
        let inbound = rx
            .recv()
            .await
            .ok_or_else(|| anyhow::anyhow!("expected inbound message from loopback listener"))?;

        ensure!(inbound.sender == "actor_prx_user_7");
        ensure!(inbound.reply_target == "room_prx_ops_42");

        let response = SendMessage::new("pong runtime", &inbound.reply_target).in_thread(inbound.thread_ts.clone());
        adapter.send(&response).await?;

        let log = adapter.snapshot_outbound();
        ensure!(log.len() == 1, "expected exactly one outbound reply");
        let recorded = log
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing recorded outbound message"))?;
        ensure!(
            recorded.recipient == "room_prx_ops_42",
            "outbound reply must address reply_target rather than sender"
        );
        ensure!(recorded.content == "pong runtime");
        ensure!(recorded.thread_ts.as_deref() == Some("thr_11"));
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn sequential_dispatches_retain_fifo_order_and_per_message_destinations() -> anyhow::Result<()> {
    tokio::time::timeout(ASYNC_STEP_LIMIT, async {
        let adapter = LoopbackTransport::default();
        let batch = [
            SendMessage::new("first", "dest_alpha"),
            SendMessage::new("second", "dest_beta"),
            SendMessage::new("third", "dest_alpha"),
        ];

        for item in &batch {
            adapter.send(item).await?;
        }

        let captured = adapter.snapshot_outbound();
        let pairs: Vec<(&str, &str)> = captured
            .iter()
            .map(|m| (m.recipient.as_str(), m.content.as_str()))
            .collect();
        ensure!(
            pairs
                == [
                    ("dest_alpha", "first"),
                    ("dest_beta", "second"),
                    ("dest_alpha", "third"),
                ],
            "channel send log must preserve FIFO ordering and recipient isolation"
        );
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "current_thread")]
async fn channel_trait_optional_hooks_expose_safe_no_op_defaults() -> anyhow::Result<()> {
    tokio::time::timeout(ASYNC_STEP_LIMIT, async {
        let adapter = LoopbackTransport::default();
        ensure!(adapter.name() == "prx_loopback");
        ensure!(adapter.bot_identity().is_none());
        ensure!(adapter.health_check().await, "default health_check must report healthy");

        adapter.start_typing("room_1").await?;
        adapter.stop_typing("room_1").await?;

        ensure!(
            !adapter.supports_draft_updates(),
            "streaming draft updates must be opt-in"
        );
        let draft_id = adapter.send_draft(&SendMessage::new("partial", "room_1")).await?;
        ensure!(draft_id.is_none(), "default send_draft must yield None");
        adapter.update_draft("room_1", "d1", "more").await?;
        adapter.finalize_draft("room_1", "d1", "complete").await?;
        Ok(())
    })
    .await?
}
