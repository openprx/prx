//! Deterministic unit, concurrency, 3-tier scope, erasure, redaction, and slow-observer
//! backpressure tests for [`AwarenessHub`] (`AW-T04`, `AW-T06`, `AW-T07`, `AW-T08`).

use super::*;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn sample_flow_input(flow_id: &str, scope: AwarenessEntityScope, stage: MessageFlowStage) -> AwarenessPublishInput {
    AwarenessPublishInput::new(
        "channels",
        format!("flow:{flow_id}"),
        scope,
        RedactedOperationalState::MessageFlow(MessageFlowSnapshot {
            channel: Arc::from("ramflux"),
            direction: FlowDirection::Bidirectional,
            stage,
            peer_fingerprint: Arc::from("peer:sha256:9b1c2d3e"),
            transport_ack: if matches!(
                stage,
                MessageFlowStage::DeliveryAck {
                    kind: DeliveryAckKind::TransportAccepted
                }
            ) {
                AckStatus::Accepted
            } else {
                AckStatus::Unknown
            },
            recipient_read: AckStatus::Unknown,
            payload_bytes: Some(128),
            latency_ms: Some(14),
            retry_count: 0,
            error_code: None,
        }),
    )
    .with_correlation_id(flow_id.to_owned())
}

#[tokio::test]
async fn gap_free_watermark_handoff_and_cursor_resume_or_resnapshot() -> anyhow::Result<()> {
    let hub = AwarenessHub::new();
    let owner_scope = AwarenessEntityScope::for_owner("ws-main", "api:install:owner1");
    let caller = AwarenessCallerScope::tier1_owner("ws-main", "api:install:owner1");

    // Seed 50 events while another thread publishes 200 more concurrently around snapshot_and_subscribe
    // while the subscriber actively drains live frames.
    for idx in 0..50_u64 {
        hub.publish(sample_flow_input(
            &format!("seed-{idx}"),
            owner_scope.clone(),
            MessageFlowStage::InboundReceived,
        ));
    }

    let hub_writer = Arc::clone(&hub);
    let writer_scope = owner_scope.clone();
    let writer = std::thread::spawn(move || {
        for idx in 50..250_u64 {
            hub_writer.publish(sample_flow_input(
                &format!("live-{idx}"),
                writer_scope.clone(),
                MessageFlowStage::Processing,
            ));
        }
    });

    let mut sub = hub.snapshot_and_subscribe(&caller, None)?;
    let first = sub
        .recv()
        .await
        .ok_or_else(|| anyhow::anyhow!("missing initial snapshot frame"))?;
    let (gen_id, watermark) = match first {
        ServerAwarenessFrame::ResyncSnapshot {
            resync_reason,
            stream_generation,
            watermark_hub_seq,
            snapshot,
            ..
        } => {
            assert_eq!(resync_reason, ResyncReason::Initial);
            assert_eq!(snapshot.watermark_hub_seq, watermark_hub_seq);
            (stream_generation, watermark_hub_seq)
        }
        other => anyhow::bail!("expected initial ResyncSnapshot, got {other:?}"),
    };

    // Every single event in (watermark + 1 ..= 250) must arrive in exact monotonic order with 0 gaps and 0 duplicates.
    let mut seen_seqs = BTreeSet::new();
    let mut expected_next = watermark + 1;
    while expected_next <= 250 {
        let frame = tokio::time::timeout(Duration::from_secs(2), sub.recv())
            .await?
            .ok_or_else(|| anyhow::anyhow!("subscription ended before seq {expected_next}"))?;
        let ServerAwarenessFrame::Event { envelope } = frame else {
            anyhow::bail!("expected Event frame, got {frame:?}");
        };
        assert_eq!(
            envelope.hub_seq, expected_next,
            "gap or out-of-order seq around snapshot handoff"
        );
        assert!(seen_seqs.insert(envelope.hub_seq), "duplicate hub_seq delivered");
        expected_next += 1;
    }
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("concurrent publisher thread failed"))?;
    assert!(sub.try_recv().is_none(), "unexpected trailing frames");
    drop(sub);

    // Publish 25 more events (251..=275) while disconnected, then resume from (gen_id, 250).
    for idx in 251..=275_u64 {
        hub.publish(sample_flow_input(
            &format!("delta-{idx}"),
            owner_scope.clone(),
            MessageFlowStage::ResponseGenerated,
        ));
    }

    let mut resumed = hub.snapshot_and_subscribe(&caller, Some((gen_id, 250)))?;
    for expected in 251..=275_u64 {
        let frame = resumed
            .try_recv()
            .ok_or_else(|| anyhow::anyhow!("missing replayed frame {expected}"))?;
        let ServerAwarenessFrame::Event { envelope } = frame else {
            anyhow::bail!("expected replayed Event frame, got {frame:?}");
        };
        assert_eq!(envelope.hub_seq, expected);
    }
    assert!(resumed.try_recv().is_none());
    drop(resumed);

    // Push past DEFAULT_RING_CAPACITY (2,048) so cursor 250 expires -> explicit CursorExpired resnapshot.
    for idx in 276..=2_500_u64 {
        hub.publish(sample_flow_input(
            &format!("wrap-{idx}"),
            owner_scope.clone(),
            MessageFlowStage::TerminalOutcome {
                outcome: FlowTerminalOutcome::Completed,
            },
        ));
    }

    let mut expired_sub = hub.snapshot_and_subscribe(&caller, Some((gen_id, 250)))?;
    match expired_sub.try_recv() {
        Some(ServerAwarenessFrame::ResyncSnapshot {
            resync_reason,
            watermark_hub_seq,
            ..
        }) => {
            assert_eq!(resync_reason, ResyncReason::CursorExpired);
            assert_eq!(watermark_hub_seq, 2_500);
        }
        other => anyhow::bail!("expected CursorExpired ResyncSnapshot, got {other:?}"),
    }
    drop(expired_sub);

    // Bump stream_generation (daemon restart) -> reconnecting with old generation gets GenerationChanged.
    let new_gen = hub.bump_generation();
    assert_ne!(new_gen, gen_id);
    let mut gen_sub = hub.snapshot_and_subscribe(&caller, Some((gen_id, 2_500)))?;
    match gen_sub.try_recv() {
        Some(ServerAwarenessFrame::ResyncSnapshot {
            resync_reason,
            stream_generation,
            ..
        }) => {
            assert_eq!(resync_reason, ResyncReason::GenerationChanged);
            assert_eq!(stream_generation, new_gen);
        }
        other => anyhow::bail!("expected GenerationChanged ResyncSnapshot, got {other:?}"),
    }

    Ok(())
}

#[tokio::test]
async fn three_tier_scope_isolation_synchronous_erasure_and_secret_url_redaction() -> anyhow::Result<()> {
    let hub = AwarenessHub::new();

    let caller_b = AwarenessCallerScope::tier1_owner("ws-main", "api:install:owner-b").without_system_global();
    let caller_proj_2 = AwarenessCallerScope::tier1_owner("ws-main", "api:install:owner-a")
        .with_project("proj-2")
        .without_system_global();
    let caller_acc_2 = AwarenessCallerScope::tier1_owner("ws-main", "api:install:owner-a")
        .with_allowed_accounts(["acc-hash-2"])
        .without_system_global();
    let caller_tier3_s2 = AwarenessCallerScope::tier3_isolated_session("ws-main", "api:install:owner-a", "chat:s2");
    let caller_a = AwarenessCallerScope::tier1_owner("ws-main", "api:install:owner-a");

    let mut sub_b = hub.snapshot_and_subscribe(&caller_b, None)?;
    let _ = sub_b.try_recv(); // consume initial empty snapshot

    // Publish sensitive operational metadata belonging to owner-a / proj-1 / rf-account-alpha / chat:s1 / run-99
    let scope_a = AwarenessEntityScope::for_owner("ws-main", "api:install:owner-a")
        .with_project("proj-1")
        .with_rf_account("rf-account-alpha")
        .with_session("chat:s1")
        .with_agent("researcher")
        .with_erasure_tag(ErasureTag::rf_conversation("conv-secret-1"))
        .with_erasure_tag(ErasureTag::Message(Arc::from("msg-42")));

    // Include credentials in provider URL, bearer secret, paired prx_ token, and aw_ observer token!
    hub.publish(AwarenessPublishInput::new(
        "observer",
        "provider:byo",
        scope_a.clone(),
        RedactedOperationalState::Provider(ProviderStateSnapshot {
            provider: "custom:https://alice:SuperSecretPass99@llm.internal:8443/v1?api_key=sk-1234567890abcdefghijklmnop"
                .to_owned(),
            model: "gpt-4o".to_owned(),
            circuit_state: CircuitBreakerState::Open,
            available: false,
            last_outcome_ok: Some(false),
            latency_ms: Some(320),
            rate_limited: false,
            retry_in_ms: Some(5_000),
            consecutive_failures: 3,
            error_class: Some(
                "upstream failed for Bearer sk-live-secret1234567890abcdef and prx_0123456789abcdef0123456789abcdef and aw_fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"
                    .to_owned(),
            ),
        }),
    ));

    hub.publish(sample_flow_input(
        "run-99",
        scope_a.clone(),
        MessageFlowStage::Processing,
    ));

    hub.publish(AwarenessPublishInput::new(
        "runtime",
        "work:run-99",
        scope_a.clone(),
        RedactedOperationalState::Worker(WorkerStateSnapshot {
            work_kind: Arc::from("sub_agent"),
            status: WorkerLifecycleStatus::Running,
            run_id: Some(Arc::from("run-99")),
            parent_run_id: None,
            agent_id: Some(Arc::from("researcher")),
            origin: Arc::from("model"),
            elapsed_ms: 150,
            detail: None,
        }),
    ));

    hub.publish(AwarenessPublishInput::new(
        "memory",
        "memory:mem-note-1",
        scope_a.with_erasure_tag(ErasureTag::MemoryKey(Arc::from("mem-note-1"))),
        RedactedOperationalState::MemoryIndex(MemoryIndexSnapshot {
            operation: MemoryIndexOperation::MemoryStored,
            items_affected: 1,
            chunk_count: Some(3),
            duration_ms: 5,
            outcome: MemoryIndexOutcome::Ok,
            content_digest_prefix: Some("9f86d081884c".to_owned()),
        }),
    ));

    // 1. Cross-owner, cross-project, cross-account, and Tier-3 cross-session callers see ZERO items AND ZERO counter increments!
    for restricted_caller in [&caller_b, &caller_proj_2, &caller_acc_2, &caller_tier3_s2] {
        let snap = hub.snapshot(restricted_caller);
        assert_eq!(snap.summary_counts, AwarenessSummaryCounts::default());
        assert_eq!(snap.providers, []);
        assert_eq!(snap.active_flows, []);
        assert_eq!(snap.active_workers, []);
        assert_eq!(snap.recent_history, []);
        assert_eq!(
            snap.pipeline_health.ring_len, 0,
            "unauthorized ring entries must not increment visible ring_len"
        );
        assert_eq!(
            snap.pipeline_health.published_total, 0,
            "unauthorized publishes must not increment visible published_total"
        );
        assert_eq!(snap.pipeline_health.coalesced_updates, 0);
    }
    assert!(
        sub_b.try_recv().is_none(),
        "cross-owner live subscription must receive zero frames"
    );

    // 2. Authorized owner-a sees all items, and EVERY secret / URL userinfo / token is redacted!
    let snap_a = hub.snapshot(&caller_a);
    assert_eq!(snap_a.providers.len(), 1);
    assert_eq!(snap_a.active_flows.len(), 1);
    assert_eq!(snap_a.active_workers.len(), 1);
    assert_eq!(snap_a.recent_history.len(), 1);
    let serialized = serde_json::to_string(&snap_a)?;
    for forbidden in [
        "SuperSecretPass99",
        "alice:",
        "sk-1234567890",
        "sk-live-secret",
        "prx_0123456789abcdef",
        "aw_fedcba9876543210",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "awareness snapshot leaked secret substring `{forbidden}`: {serialized}"
        );
    }

    // 3. Synchronous erasure purge wipes live entities, flows, history, AND ring buffer immediately!
    let purged_mem = hub.purge_erased(&[ErasureTag::MemoryKey(Arc::from("mem-note-1"))]);
    assert!(purged_mem >= 2, "expected history + ring entries purged for mem-note-1");
    assert_eq!(hub.snapshot(&caller_a).recent_history, []);

    let purged_acc = hub.purge_erased(&[ErasureTag::rf_account("rf-account-alpha")]);
    assert!(
        purged_acc >= 3,
        "expected live + ring entries purged for rf-account-alpha"
    );

    let after_purge = hub.snapshot(&caller_a);
    assert_eq!(after_purge.summary_counts, AwarenessSummaryCounts::default());
    assert_eq!(after_purge.pipeline_health.ring_len, 0);

    // Replaying from hub_seq = 0 after erasure must yield 0 erased events from the ring!
    let mut replay_sub = hub.snapshot_and_subscribe(&caller_a, Some((after_purge.stream_generation, 0)))?;
    assert!(
        replay_sub.try_recv().is_none(),
        "erased events must be completely removed from the 2,048-event ring buffer"
    );

    Ok(())
}

#[tokio::test]
async fn slow_observer_backpressure_under_5000_events_keeps_fast_subscribers_under_50ms_and_recovers()
-> anyhow::Result<()> {
    let hub = AwarenessHub::new();
    let entity_scope = AwarenessEntityScope::for_owner("ws-bench", "api:install:bench");
    let caller_scope = AwarenessCallerScope::tier1_owner("ws-bench", "api:install:bench");

    // Register 9 fast subscribers + 1 stalled subscriber (10 total, matching AW-T08).
    let mut fast_subs = Vec::with_capacity(9);
    for _ in 0..9 {
        let mut sub = hub.snapshot_and_subscribe(&caller_scope, None)?;
        let _ = sub.try_recv(); // drain initial snapshot
        fast_subs.push(sub);
    }
    let mut stalled_sub = hub.snapshot_and_subscribe(&caller_scope, None)?;
    let _ = stalled_sub.try_recv(); // drain initial snapshot, then never read during burst!

    // Publish 5,000 discrete events (> 2,048 ring wrap); drain the 9 fast subscribers while stalled_sub stays unread.
    let mut fast_received = [0_u64; 9];
    let start = Instant::now();
    for seq in 1..=5_000_u64 {
        hub.publish(sample_flow_input(
            &format!("burst-{seq}"),
            entity_scope.clone(),
            if seq % 2 == 0 {
                MessageFlowStage::TerminalOutcome {
                    outcome: FlowTerminalOutcome::Completed,
                }
            } else {
                MessageFlowStage::InboundReceived
            },
        ));
        if seq % 128 == 0 || seq == 5_000 {
            for (idx, sub) in fast_subs.iter_mut().enumerate() {
                while let Some(frame) = sub.try_recv() {
                    if matches!(frame, ServerAwarenessFrame::Event { .. }) {
                        if let Some(slot) = fast_received.get_mut(idx) {
                            *slot += 1;
                        }
                    }
                }
            }
        }
    }
    let elapsed = start.elapsed();
    let max_elapsed = if cfg!(debug_assertions) {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(50)
    };

    assert!(
        elapsed < max_elapsed,
        "5,000 events across 10 subscribers (1 stalled) must complete in < {max_elapsed:?}, took {elapsed:?}"
    );
    for (idx, count) in fast_received.iter().enumerate() {
        assert_eq!(
            *count, 5_000,
            "fast subscriber {idx} missed frames despite timely drain"
        );
    }

    // Verify ring buffer and active_flows memory caps!
    let health = hub.raw_pipeline_health();
    assert_eq!(health.ring_capacity, DEFAULT_RING_CAPACITY);
    assert_eq!(health.ring_len, DEFAULT_RING_CAPACITY, "ring must stay capped at 2,048");
    assert_eq!(health.ring_evicted_total, 5_000 - DEFAULT_RING_CAPACITY as u64);
    assert_eq!(health.active_subscribers, 10);
    assert_eq!(
        health.dropped_subscriber_frames,
        5_000 - SUBSCRIBER_QUEUE_CAPACITY as u64,
        "stalled subscriber drops must be accounted without blocking producers"
    );
    let snap = hub.snapshot(&caller_scope);
    assert!(
        snap.active_flows.len() <= MAX_TRACKED_FLOWS,
        "active_flows must stay bounded to {MAX_TRACKED_FLOWS}"
    );

    // Now drain the stalled subscriber: it reads its 256 buffered frames, then transitions cleanly
    // to `Lagged` + `ResyncSnapshot (LaggedRecovery)` at watermark 5,000!
    let mut buffered_events = 0_usize;
    let mut saw_lagged = false;
    let mut saw_recovery_snapshot = false;
    while let Some(frame) = stalled_sub.try_recv() {
        match frame {
            ServerAwarenessFrame::Event { .. } => {
                buffered_events += 1;
            }
            ServerAwarenessFrame::Lagged {
                skipped_frames,
                latest_hub_seq,
                resync_recommended,
                ..
            } => {
                assert_eq!(buffered_events, SUBSCRIBER_QUEUE_CAPACITY);
                assert_eq!(skipped_frames, 5_000 - SUBSCRIBER_QUEUE_CAPACITY as u64);
                assert_eq!(latest_hub_seq, 5_000);
                assert!(resync_recommended, "ring wrap > 2,048 must recommend resync");
                saw_lagged = true;
            }
            ServerAwarenessFrame::ResyncSnapshot {
                resync_reason,
                watermark_hub_seq,
                ..
            } => {
                assert_eq!(resync_reason, ResyncReason::LaggedRecovery);
                assert_eq!(watermark_hub_seq, 5_000);
                saw_recovery_snapshot = true;
            }
            ServerAwarenessFrame::Heartbeat { .. } => {}
        }
    }
    assert!(saw_lagged, "stalled subscriber must receive explicit Lagged marker");
    assert!(
        saw_recovery_snapshot,
        "stalled subscriber must converge via LaggedRecovery ResyncSnapshot"
    );

    // Publish event #5,001 and verify the recovered subscriber receives it live!
    hub.publish(sample_flow_input(
        "post-recovery-5001",
        entity_scope,
        MessageFlowStage::InboundReceived,
    ));
    match stalled_sub.try_recv() {
        Some(ServerAwarenessFrame::Event { envelope }) => {
            assert_eq!(envelope.hub_seq, 5_001);
        }
        other => anyhow::bail!("expected live event 5,001 after lag recovery, got {other:?}"),
    }

    Ok(())
}

#[test]
fn replaceable_channel_coalescing_and_two_period_staleness_degradation() {
    let hub = AwarenessHub::new();
    let scope = AwarenessEntityScope::for_owner("ws-1", "api:install:o1");
    let caller = AwarenessCallerScope::tier1_owner("ws-1", "api:install:o1");
    let base_ms = chrono::Utc::now().timestamp_millis() - 120_000;

    let make_chan = |observed_ms: i64, state: ChannelConnectionState| {
        let mut input = AwarenessPublishInput::new(
            "ramflux",
            "channel:ramflux:abc",
            scope.clone(),
            RedactedOperationalState::Channel(ChannelStateSnapshot {
                channel: Arc::from("ramflux"),
                account_label: Some(Arc::from("abc")),
                bound_agent: Some(Arc::from("main")),
                state,
                source: Arc::from("socket_ping"),
                observed_at_ms: observed_ms,
                freshness_ttl_ms: 30_000,
                delivery_ack_supported: true,
                recipient_read_supported: false,
                last_ok_at_ms: Some(observed_ms),
                last_inbound_ms_ago: None,
                last_outbound_ms_ago: None,
                outbox_pending: Some(0),
                in_flight_turns: 0,
                restart_count: 0,
                detail: None,
            }),
        );
        input.occurred_at_ms = Some(observed_ms);
        input
    };

    let first = hub.publish(make_chan(base_ms, ChannelConnectionState::Connected));
    assert!(matches!(first, PublishOutcome::Emitted(_)));
    let second = hub.publish(make_chan(base_ms + 1_000, ChannelConnectionState::Connected));
    assert!(
        matches!(second, PublishOutcome::Coalesced { .. }),
        "unchanged replaceable status within heartbeat window must coalesce"
    );
    assert_eq!(hub.watermark_hub_seq(), 1);
    assert_eq!(hub.raw_pipeline_health().coalesced_updates, 1);

    // Since observed_at_ms inside ChannelStateSnapshot is 119s in the past (> 2 * 30s = 60s),
    // snapshot freshness evaluation must project `ChannelConnectionState::Stale` for Connected,
    // Connecting, and Reconnecting snapshots with positive TTLs, while leaving passive ttl=0 intact.
    let snap = hub.snapshot(&caller);
    let Some(first_chan) = snap.channels.first() else {
        return;
    };
    assert!(matches!(
        &first_chan.redacted_state,
        RedactedOperationalState::Channel(c) if c.state == ChannelConnectionState::Stale
    ));

    for transitional in [ChannelConnectionState::Connecting, ChannelConnectionState::Reconnecting] {
        hub.publish(make_chan(base_ms, transitional).without_coalesce());
        let aged_snap = hub.snapshot(&caller);
        let aged_chan = aged_snap.channels.first().expect("test: channel snapshot present");
        assert!(
            matches!(
                &aged_chan.redacted_state,
                RedactedOperationalState::Channel(c) if c.state == ChannelConnectionState::Stale
            ),
            "{transitional:?} with positive TTL must degrade to Stale beyond two freshness periods"
        );
    }

    let mut passive_input =
        make_chan(base_ms - 6 * 3_600 * 1_000, ChannelConnectionState::Reconnecting).without_coalesce();
    if let RedactedOperationalState::Channel(ref mut chan) = passive_input.state {
        chan.freshness_ttl_ms = 0;
        chan.detail = Some("awaiting_peer".to_owned());
    }
    hub.publish(passive_input);
    let passive_snap = hub.snapshot(&caller);
    let passive_chan = passive_snap
        .channels
        .first()
        .expect("test: passive channel snapshot present");
    assert!(
        matches!(
            &passive_chan.redacted_state,
            RedactedOperationalState::Channel(c)
                if c.state == ChannelConnectionState::Reconnecting && c.detail.as_deref() == Some("awaiting_peer")
        ),
        "event-driven Reconnecting with freshness_ttl_ms == 0 must not degrade to Stale"
    );
}

#[cfg(unix)]
async fn read_rf_json_line(
    reader: &mut tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
) -> anyhow::Result<serde_json::Value> {
    use tokio::io::AsyncBufReadExt;
    let mut line = Vec::new();
    let n = tokio::time::timeout(Duration::from_secs(5), reader.read_until(b'\n', &mut line)).await??;
    anyhow::ensure!(n > 0, "ramflux test socket EOF while waiting for JSON-RPC frame");
    Ok(serde_json::from_slice(&line)?)
}

#[cfg(unix)]
async fn write_rf_json_line(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    value: &serde_json::Value,
) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let bytes = serde_json::to_vec(value)?;
    writer.write_all(&bytes).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn aw_t01_ramflux_socket_lifecycle_disconnect_replay_and_transport_ack_without_body_leak() -> anyhow::Result<()> {
    use crate::channels::ramflux::RamfluxChannel;
    use crate::channels::rich::{RichChannel, RichReply, TurnState, TurnStatus};
    use crate::channels::traits::{Channel, SendMessage};
    use crate::config::RamfluxConfig;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use tokio_util::sync::CancellationToken;

    let dir = tempfile::tempdir()?;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    let sock_path = dir.path().join("rf-awt01.sock");
    let raw_account = "rf-awt01-secret-account-7711";
    let acc_hash = crate::security::ramflux_aead::id_hash(raw_account);
    let rf_entity_id = format!("channel:ramflux:{acc_hash}");
    let ws_id = (crate::config::Config {
        workspace_dir: dir.path().to_path_buf(),
        ..crate::config::Config::default()
    })
    .workspace_id()
    .into_owned();

    let hub = AwarenessHub::global();
    let caller = AwarenessCallerScope::tier1_owner(ws_id.clone(), "api:install:awt01");
    let mut sub = hub.snapshot_and_subscribe(&caller, None)?;
    let _ = sub.try_recv();

    let rf_cfg = RamfluxConfig {
        socket_path: Some(sock_path.clone()),
        ..RamfluxConfig::default()
    };
    let channel = RamfluxChannel::new(rf_cfg, dir.path())?;
    let memory = Arc::new(crate::memory::SqliteMemory::new(dir.path())?);
    channel.attach_stores(
        memory,
        Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new())),
    );
    channel.start().await?;

    // Before any peer socket connects, socket bind emits passive `Disconnected` (`awaiting_peer`, ttl=0)
    // on `channel:ramflux:unbound`.
    let unbound_snap = hub
        .channel_snapshot("channel:ramflux:unbound")
        .ok_or_else(|| anyhow::anyhow!("missing passive Disconnected snapshot after RamfluxChannel::start"))?;
    assert_eq!(unbound_snap.state, ChannelConnectionState::Disconnected);
    assert_eq!(unbound_snap.detail.as_deref(), Some("awaiting_peer"));
    assert_eq!(unbound_snap.freshness_ttl_ms, 0);
    assert_eq!(unbound_snap.source.as_ref(), "ramflux_bridge");
    assert!(unbound_snap.delivery_ack_supported);
    assert!(!unbound_snap.recipient_read_supported);

    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let listening = channel.clone();
    let listen_handle = tokio::spawn(async move {
        let _ = listening.listen_rich(tx).await;
    });

    let stream = tokio::net::UnixStream::connect(&sock_path).await?;
    // Once the peer socket is accepted (before bridge.hello), `Accepted` emits `Connecting` with positive TTL.
    let mut saw_accepted_connecting = false;
    for _ in 0..100 {
        if let Some(snap) = hub.channel_snapshot("channel:ramflux:unbound")
            && snap.state == ChannelConnectionState::Connecting
        {
            assert_eq!(snap.freshness_ttl_ms, 30_000);
            saw_accepted_connecting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        saw_accepted_connecting,
        "accepted Unix socket before bridge.hello must transition channel:ramflux:unbound to Connecting"
    );
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(read_half);

    // 1. bridge.hello -> Connected on `channel:ramflux:<acc_hash>`.
    write_rf_json_line(
        &mut write_half,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "bridge.hello",
            "params": {
                "protocol_version": "1",
                "agent_account_id": raw_account,
                "capabilities": ["bridge"],
                "authorization": "full"
            }
        }),
    )
    .await?;
    let hello_ack = read_rf_json_line(&mut reader).await?;
    assert_eq!(
        hello_ack.pointer("/result/ok").and_then(serde_json::Value::as_bool),
        Some(true)
    );

    let connected_snap = hub
        .channel_snapshot(&rf_entity_id)
        .ok_or_else(|| anyhow::anyhow!("missing Connected snapshot after bridge.hello"))?;
    assert_eq!(connected_snap.state, ChannelConnectionState::Connected);
    assert_eq!(connected_snap.source.as_ref(), "ramflux_bridge");

    // 2. bridge.ping -> refreshes freshness via coalesced replaceable update.
    write_rf_json_line(
        &mut write_half,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "bridge.ping",
            "params": {}
        }),
    )
    .await?;
    let ping_ack = read_rf_json_line(&mut reader).await?;
    assert_eq!(
        ping_ack.pointer("/result/ok").and_then(serde_json::Value::as_bool),
        Some(true)
    );

    // 3. inbound.message with confidential text & raw sender principal -> InboundReceived without leaking either.
    let secret_inbound_body = "TOP_SECRET_RF_INBOUND_BODY_9911";
    let raw_sender_principal = "human-raw-principal-7788";
    let conv_id = "conv-awt01";
    let msg_id = "msg-awt01-1";
    write_rf_json_line(
        &mut write_half,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "inbound.message",
            "params": {
                "conversation_id": conv_id,
                "message_id": msg_id,
                "sender": {
                    "principal_id": raw_sender_principal,
                    "device_id": "device-awt01",
                    "kind": "human",
                    "trust": "verified",
                    "is_self": false
                },
                "chat": {
                    "conversation_id": conv_id,
                    "kind": "dm",
                    "member_count": 2,
                    "mentioned": true
                },
                "text": secret_inbound_body,
                "timestamp_ms": 100,
                "idempotency_key": "idem-awt01-1"
            }
        }),
    )
    .await?;
    let _admitted = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing RichInbound message"))?;

    // 4. Claim turn, bind, mark Started (`Routed` -> `Processing`).
    let turn_id = "turn-awt01-1";
    assert!(channel.claim_admitted(conv_id, msg_id, turn_id));
    let flow_id = crate::channels::ramflux::awareness::flow_id_for_turn(turn_id)
        .ok_or_else(|| anyhow::anyhow!("missing correlated flow_id for claimed Ramflux turn"))?;
    channel.bind_turn(conv_id, turn_id, CancellationToken::new());
    let started_channel = channel.clone();
    let started_task = tokio::spawn(async move {
        started_channel
            .send_rich(&RichReply::Status(TurnStatus {
                conversation_id: conv_id.to_owned(),
                turn_id: turn_id.to_owned(),
                state: TurnState::Started,
                error: None,
                approval_id: None,
            }))
            .await
    });
    let started_ack_req = read_rf_json_line(&mut reader).await?;
    let started_id = started_ack_req.get("id").cloned().unwrap_or(serde_json::Value::Null);
    write_rf_json_line(
        &mut write_half,
        &json!({
            "jsonrpc": "2.0",
            "id": started_id,
            "result": {"ok": true}
        }),
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(5), started_task).await???;

    let during_turn = hub
        .channel_snapshot(&rf_entity_id)
        .ok_or_else(|| anyhow::anyhow!("missing channel snapshot during turn"))?;
    assert_eq!(during_turn.in_flight_turns, 1);

    // 5. Submit final reply, read `reply.text` WITHOUT acknowledging, then drop socket to force `on_bridge_lost` + outbox replay!
    let secret_reply_body = "TOP_SECRET_RF_REPLY_BODY_8822";
    let send_channel = channel.clone();
    let send_task = tokio::spawn(crate::channels::rich_turn::scope(conv_id, turn_id, async move {
        send_channel.send(&SendMessage::new(secret_reply_body, conv_id)).await
    }));
    let first_reply_req = loop {
        let frame = read_rf_json_line(&mut reader).await?;
        if frame.get("method").and_then(serde_json::Value::as_str) == Some("reply.text") {
            break frame;
        }
    };
    assert_eq!(
        first_reply_req
            .pointer("/params/final")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );

    // Drop peer socket before sending JSON-RPC response -> triggers `on_bridge_lost` (`Reconnecting`, `Retrying`).
    drop(reader);
    drop(write_half);

    let mut saw_reconnecting = false;
    for _ in 0..100 {
        if let Some(snap) = hub.channel_snapshot(&rf_entity_id)
            && snap.state == ChannelConnectionState::Reconnecting
        {
            assert!(
                snap.outbox_pending.unwrap_or(0) >= 1,
                "expected pending outbox frames while disconnected"
            );
            assert!(snap.restart_count >= 1);
            assert_eq!(snap.freshness_ttl_ms, 0);
            saw_reconnecting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(saw_reconnecting, "bridge drop must transition channel to Reconnecting");

    // 6. Reconnect fresh UnixStream, send bridge.hello -> RpcHub replays unacked `reply.text`, peer acks -> DeliveryAck(TransportAccepted)!
    let stream2 = tokio::net::UnixStream::connect(&sock_path).await?;
    let (read_half2, mut write_half2) = stream2.into_split();
    let mut reader2 = tokio::io::BufReader::new(read_half2);
    write_rf_json_line(
        &mut write_half2,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "bridge.hello",
            "params": {
                "protocol_version": "1",
                "agent_account_id": raw_account,
                "capabilities": ["bridge"],
                "authorization": "full"
            }
        }),
    )
    .await?;

    // Drain frames on reconnected socket until both hello response and replayed `reply.text` are acked.
    let mut hello2_ok = false;
    let mut replayed_reply_acked = false;
    while !(hello2_ok && replayed_reply_acked) {
        let frame = read_rf_json_line(&mut reader2).await?;
        if frame.get("id").and_then(serde_json::Value::as_i64) == Some(10)
            && frame.pointer("/result/ok").and_then(serde_json::Value::as_bool) == Some(true)
        {
            hello2_ok = true;
        } else if frame.get("method").and_then(serde_json::Value::as_str) == Some("reply.text") {
            let frame_id = frame.get("id").cloned().unwrap_or(serde_json::Value::Null);
            write_rf_json_line(
                &mut write_half2,
                &json!({
                    "jsonrpc": "2.0",
                    "id": frame_id,
                    "result": {"ok": true}
                }),
            )
            .await?;
            replayed_reply_acked = true;
        } else if frame.get("method").is_some()
            && let Some(frame_id) = frame.get("id").cloned()
        {
            write_rf_json_line(
                &mut write_half2,
                &json!({
                    "jsonrpc": "2.0",
                    "id": frame_id,
                    "result": {"ok": true}
                }),
            )
            .await?;
        }
    }
    let send_outcome = tokio::time::timeout(Duration::from_secs(5), send_task).await??;
    assert!(
        send_outcome.is_err(),
        "mid-flight socket drop releases the waiter while keeping replayable reply.text queued in outbox"
    );

    // 7. Complete terminal `turn.status` (`done`) and ack it -> `TerminalOutcome { Completed }`.
    let status_channel = channel.clone();
    let status_task = tokio::spawn(async move {
        status_channel
            .send_rich(&RichReply::Status(TurnStatus {
                conversation_id: conv_id.to_owned(),
                turn_id: turn_id.to_owned(),
                state: TurnState::Done,
                error: None,
                approval_id: None,
            }))
            .await
    });
    loop {
        let frame = read_rf_json_line(&mut reader2).await?;
        if frame.get("method").is_some()
            && let Some(frame_id) = frame.get("id").cloned()
        {
            let is_completed_status = frame.get("method").and_then(serde_json::Value::as_str) == Some("turn.status")
                && frame.pointer("/params/state").and_then(serde_json::Value::as_str) == Some("done");
            write_rf_json_line(
                &mut write_half2,
                &json!({
                    "jsonrpc": "2.0",
                    "id": frame_id,
                    "result": {"ok": true}
                }),
            )
            .await?;
            if is_completed_status {
                break;
            }
        }
    }
    tokio::time::timeout(Duration::from_secs(5), status_task).await???;
    channel.unbind_turn(conv_id, turn_id);

    let reconnected_snap = hub
        .channel_snapshot(&rf_entity_id)
        .ok_or_else(|| anyhow::anyhow!("missing Connected snapshot after reconnect + replay"))?;
    assert_eq!(reconnected_snap.state, ChannelConnectionState::Connected);
    assert_eq!(reconnected_snap.outbox_pending, Some(0));
    assert_eq!(reconnected_snap.in_flight_turns, 0);

    // Collect every frame observed for our flow:<flow_id> and channel:ramflux:<acc_hash> and verify full lifecycle + zero leaks!
    let flow_entity = format!("flow:{flow_id}");
    let mut flow_stages = Vec::new();
    let mut raw_envelopes = Vec::new();
    while let Some(frame) = sub.try_recv() {
        if let ServerAwarenessFrame::Event { envelope } = frame {
            if envelope.entity_id.as_ref() == flow_entity
                && let RedactedOperationalState::MessageFlow(flow) = &envelope.redacted_state
            {
                assert_eq!(
                    flow.recipient_read,
                    AckStatus::Unknown,
                    "Ramflux transport ack must NEVER fabricate recipient_read"
                );
                if matches!(
                    flow.stage,
                    MessageFlowStage::DeliveryAck {
                        kind: DeliveryAckKind::TransportAccepted
                    }
                ) {
                    assert_eq!(flow.transport_ack, AckStatus::Accepted);
                }
                flow_stages.push(flow.stage.clone());
            }
            raw_envelopes.push(envelope);
        }
    }

    for expected_stage in [
        MessageFlowStage::InboundReceived,
        MessageFlowStage::Routed,
        MessageFlowStage::Processing,
        MessageFlowStage::ResponseGenerated,
        MessageFlowStage::OutboundSubmitted,
        MessageFlowStage::Retrying,
        MessageFlowStage::DeliveryAck {
            kind: DeliveryAckKind::TransportAccepted,
        },
        MessageFlowStage::TerminalOutcome {
            outcome: FlowTerminalOutcome::Completed,
        },
    ] {
        assert!(
            flow_stages.contains(&expected_stage),
            "missing expected Ramflux flow stage {expected_stage:?} in observed {flow_stages:?}"
        );
    }

    let final_snap = hub.snapshot(&caller);
    let dumped = format!(
        "{}\n{}",
        serde_json::to_string(&raw_envelopes)?,
        serde_json::to_string(&final_snap)?
    );
    for forbidden in [
        secret_inbound_body,
        secret_reply_body,
        raw_sender_principal,
        raw_account,
    ] {
        assert!(
            !dumped.contains(forbidden),
            "AW-T01 leaked raw body or principal `{forbidden}` in awareness stream/snapshot"
        );
    }

    channel.shutdown();
    let _ = listen_handle.await;
    Ok(())
}

#[tokio::test]
async fn aw_t02_t03_supervised_channel_lifecycle_and_correlated_message_flow() -> anyhow::Result<()> {
    use crate::channels::traits::{ChannelMessage, ChatKind};
    use crate::channels::turn_awareness::{
        ChannelFlowTurnGuard, finish_active_channel_flow, on_active_channel_outbound_result,
        on_active_channel_outbound_submitted, on_active_channel_response_generated, on_dispatch_inbound_for_workspace,
        publish_supervised_channel_state, scope_channel_flow,
    };

    let hub = AwarenessHub::global();
    let ws_id = "ws-awt02-supervised";
    let chan_name = "telegram_awt02";
    let chan_entity = format!("channel:{chan_name}");
    let caller = AwarenessCallerScope::tier1_owner(ws_id, "api:install:awt02");
    let mut sub = hub.snapshot_and_subscribe(&caller, None)?;
    let _ = sub.try_recv();

    // 1. Supervised listener 9-state lifecycle: Connecting -> Connected -> Degraded -> Reconnecting -> Disconnected.
    for (state, retries, detail) in [
        (ChannelConnectionState::Connecting, 0, None),
        (ChannelConnectionState::Connected, 0, None),
        (
            ChannelConnectionState::Degraded,
            0,
            Some("inbound_outbound_stalled".to_owned()),
        ),
        (
            ChannelConnectionState::Reconnecting,
            1,
            Some("retry_backoff_secs=2".to_owned()),
        ),
    ] {
        publish_supervised_channel_state(chan_name, state, Duration::from_secs(30), retries, detail, false);
        let snap = hub
            .channel_snapshot(&chan_entity)
            .ok_or_else(|| anyhow::anyhow!("missing supervised channel snapshot"))?;
        assert_eq!(snap.state, state);
        assert_eq!(snap.source.as_ref(), "channel_supervisor");
        assert!(snap.delivery_ack_supported);
        assert!(!snap.recipient_read_supported);
    }
    publish_supervised_channel_state(
        chan_name,
        ChannelConnectionState::Connected,
        Duration::from_secs(30),
        1,
        None,
        false,
    );

    // 2. Correlated message flow across dispatch -> turn -> outbound send -> transport ack -> completed.
    let raw_phone = "+15557654321";
    let secret_msg_text = "SECRET_SUPERVISED_MESSAGE_BODY_3344";
    let secret_reply_text = "SECRET_SUPERVISED_REPLY_BODY_5566";
    let msg = ChannelMessage {
        id: "tg-msg-42".to_owned(),
        sender: raw_phone.to_owned(),
        reply_target: raw_phone.to_owned(),
        content: secret_msg_text.to_owned(),
        channel: chan_name.to_owned(),
        timestamp: 1_700_000_000,
        chat_kind: ChatKind::Dm,
        chat_title: None,
        sender_display: None,
        thread_ts: None,
        mentioned_uuids: Vec::new(),
        mentioned: false,
        is_group_hint: false,
        sender_is_bot: false,
    };

    on_dispatch_inbound_for_workspace(ws_id, &msg);
    let turn_guard = ChannelFlowTurnGuard::enter_for_workspace(ws_id, &msg, "run-awt02-42");
    assert_eq!(
        hub.channel_snapshot(&chan_entity).map(|c| c.in_flight_turns),
        Some(1),
        "active ChannelFlowTurnGuard must increment supervised channel in_flight_turns"
    );

    scope_channel_flow(turn_guard.flow(), async {
        on_active_channel_response_generated(secret_reply_text.len());
        on_active_channel_outbound_submitted(chan_name, secret_reply_text.len());
        on_active_channel_outbound_result(chan_name, true);
        finish_active_channel_flow(FlowTerminalOutcome::Completed, None);
    })
    .await;
    drop(turn_guard);
    assert_eq!(
        hub.channel_snapshot(&chan_entity).map(|c| c.in_flight_turns),
        Some(0),
        "dropping settled ChannelFlowTurnGuard must decrement in_flight_turns back to 0"
    );

    // 3. Unsettled guard dropped on abrupt task cancellation settles cleanly as `Dropped`.
    let dropped_msg = ChannelMessage {
        id: "tg-msg-dropped-43".to_owned(),
        ..msg.clone()
    };
    let dropped_guard = ChannelFlowTurnGuard::enter_for_workspace(ws_id, &dropped_msg, "run-awt02-dropped-43");
    drop(dropped_guard);

    publish_supervised_channel_state(
        chan_name,
        ChannelConnectionState::Disconnected,
        Duration::from_secs(30),
        1,
        Some("shutdown".to_owned()),
        false,
    );

    let expected_fp = crate::security::op_id::ref_for_channel_recipient(chan_name, raw_phone);
    let mut completed_stages = Vec::new();
    let mut saw_dropped = false;
    let mut collected = Vec::new();
    while let Some(frame) = sub.try_recv() {
        if let ServerAwarenessFrame::Event { envelope } = frame {
            if let RedactedOperationalState::MessageFlow(flow) = &envelope.redacted_state
                && flow.channel.as_ref() == chan_name
            {
                assert_eq!(flow.peer_fingerprint.as_ref(), expected_fp);
                assert_eq!(flow.recipient_read, AckStatus::Unknown);
                if flow.stage
                    == (MessageFlowStage::TerminalOutcome {
                        outcome: FlowTerminalOutcome::Dropped,
                    })
                {
                    saw_dropped = true;
                } else {
                    completed_stages.push(flow.stage.clone());
                }
            }
            collected.push(envelope);
        }
    }

    for stage in [
        MessageFlowStage::InboundReceived,
        MessageFlowStage::Routed,
        MessageFlowStage::Processing,
        MessageFlowStage::ResponseGenerated,
        MessageFlowStage::OutboundSubmitted,
        MessageFlowStage::DeliveryAck {
            kind: DeliveryAckKind::TransportAccepted,
        },
        MessageFlowStage::TerminalOutcome {
            outcome: FlowTerminalOutcome::Completed,
        },
    ] {
        assert!(
            completed_stages.contains(&stage),
            "missing supervised channel stage {stage:?} in {completed_stages:?}"
        );
    }
    assert!(
        saw_dropped,
        "unsettled dropped turn guard must emit TerminalOutcome::Dropped"
    );

    let serialized = serde_json::to_string(&collected)?;
    for forbidden in [raw_phone, secret_msg_text, secret_reply_text] {
        assert!(
            !serialized.contains(forbidden),
            "AW-T02/03 leaked raw sender or message body `{forbidden}`"
        );
    }

    Ok(())
}

#[tokio::test]
async fn aw_t05_worker_schedule_observer_memory_and_daemon_system_producers_redacted() -> anyhow::Result<()> {
    use crate::config::{Config, ObservabilityConfig, new_shared};
    use crate::hooks::{ChildRun, ScheduleRun};
    use crate::memory::{DocumentIngestInput, Memory, MemoryCategory, MemoryFabric, MemoryVisibility, SqliteMemory};
    use crate::observability::{ObserverEvent, create_observer};
    use tokio_util::sync::CancellationToken;

    let dir = tempfile::tempdir()?;
    let config = Config {
        config_path: dir.path().join("config.toml"),
        workspace_dir: dir.path().join("workspace"),
        ..Config::default()
    };
    std::fs::create_dir_all(&config.workspace_dir)?;
    let ws_id = config.workspace_id().into_owned();

    let hub = AwarenessHub::global();
    let caller = AwarenessCallerScope::tier1_owner(ws_id.clone(), "api:install:awt05");
    let mut sub = hub.snapshot_and_subscribe(&caller, None)?;
    let _ = sub.try_recv();

    // 1. Workers (`runtime::registry` + `ChildRun`): Completed, Failed, Cancelled, and Orphaned kept distinct!
    {
        let turn_ok = crate::runtime::registry::register_turn("turn:awt05-ok", "run-awt05-ok", None);
        drop(turn_ok);

        let tool_fail = crate::runtime::registry::register_tool_call("shell", Some("run-awt05-fail"), None);
        crate::runtime::registry::mark_run_terminal_status("run-awt05-fail", WorkerLifecycleStatus::Failed);
        drop(tool_fail);

        let cancel_tok = CancellationToken::new();
        let sub_cancel = crate::runtime::registry::register_sub_agent(
            "subagent:awt05-cancel",
            "run-awt05-cancel",
            None,
            None,
            Some(cancel_tok),
        );
        let _ = crate::runtime::registry::kill(sub_cancel.id(), false).await;
        drop(sub_cancel);

        // Un-reaped OS child process with secret CLI flags -> emits `Orphaned` and strips flags to executable basename!
        let proc_orphan = crate::runtime::registry::register_process(
            "/usr/local/bin/python3 --token sk-proc-secret-1234567890abcdef",
            None,
            None,
        );
        drop(proc_orphan);
        let _ = crate::runtime::registry::snapshot_all();

        let child_ok = ChildRun::started("sess:awt05-c1", Some("child-awt05-ok"), "delegate", Some("coder"), 40);
        child_ok.finished(120);
        let child_fail = ChildRun::started(
            "sess:awt05-c2",
            Some("child-awt05-fail"),
            "sessions_spawn",
            Some("coder"),
            40,
        );
        child_fail.failed(false, "failed with Bearer sk-child-secret-9876543210fedcba");
        let child_cancel = ChildRun::started(
            "sess:awt05-c3",
            Some("child-awt05-cancel"),
            "sessions_spawn",
            Some("coder"),
            40,
        );
        child_cancel.failed(true, "cancelled by caller");
    }

    // 2. Schedules (`ScheduleRun` for Cron and Xin): Running -> Completed / Failed / Skipped.
    let cron_run = ScheduleRun::start(&config, "cron", "cron-job-awt05", "agent", Some("nightly")).await;
    cron_run
        .finish("success", "SECRET_CRON_OUTPUT_DO_NOT_EXPOSE_1111")
        .await;

    let xin_run = ScheduleRun::start(&config, "xin", "xin-task-awt05", "shell", Some("probe")).await;
    xin_run
        .finish("failed", "upstream error Bearer sk-xin-secret-1234567890abcdef")
        .await;

    let skipped_run = ScheduleRun::start(&config, "cron", "cron-skip-awt05", "shell", None).await;
    skipped_run.finish("skipped", "").await;

    // 3. `create_observer` (`AwarenessObserver` hooked via `RedactingObserver`): URL userinfo & secret redaction + latency.
    let obs = create_observer(&ObservabilityConfig {
        backend: "noop".to_owned(),
        ..ObservabilityConfig::default()
    });
    assert_eq!(obs.name(), "noop");
    let raw_byo_provider =
        "custom:https://alice:SuperSecretUrlPass99@llm.awt05.internal:8443/v1?api_key=sk-1234567890abcdefghijklmnop";
    obs.record_event(&ObserverEvent::LlmResponse {
        provider: raw_byo_provider.to_owned(),
        model: "gpt-4.1-mini".to_owned(),
        duration: Duration::from_millis(142),
        success: false,
        error_message: Some("HTTP 429 Too Many Requests for Bearer sk-obs-secret-1234567890abcdef".to_owned()),
    });
    obs.record_event(&ObserverEvent::LlmResponse {
        provider: raw_byo_provider.to_owned(),
        model: "gpt-4.1-mini".to_owned(),
        duration: Duration::from_millis(88),
        success: true,
        error_message: None,
    });

    // 4. Metadata-only Memory & Document Index producers (`MemoryFabric` + `SqliteMemory::ingest_document`).
    let secret_mem_body = "CONFIDENTIAL_SEMANTIC_MEMORY_TEXT_7711";
    let secret_doc_chunk = "CONFIDENTIAL_INGESTED_DOCUMENT_BODY_3322";
    let sqlite = Arc::new(SqliteMemory::new(&config.workspace_dir)?);
    let fabric = MemoryFabric::new(Arc::clone(&sqlite) as Arc<dyn Memory>, ws_id.clone());
    fabric
        .record_semantic_memory(
            "awt05-secret-note-key",
            secret_mem_body,
            MemoryCategory::Core,
            Some("chat:awt05-s1"),
        )
        .await?;
    let _ = fabric.forget_memory("awt05-secret-note-key", None).await?;
    let doc_rec = sqlite
        .ingest_document(DocumentIngestInput {
            document_id: Some("doc-awt05-secret".to_owned()),
            workspace_id: ws_id.clone(),
            owner_id: None,
            topic_id: None,
            task_id: None,
            source_message_event_id: None,
            source_kind: "note".to_owned(),
            source_uri: None,
            title: Some("CONFIDENTIAL_DOC_TITLE_4455".to_owned()),
            content: format!("# Section\n{secret_doc_chunk}"),
            mime_type: Some("text/markdown".to_owned()),
            visibility: MemoryVisibility::Workspace,
            metadata_json: None,
            session_key: None,
            agent_id: None,
            persona_id: None,
            agent_partition: None,
        })
        .await?;
    assert!(doc_rec.chunk_count >= 1);
    MemoryFabric::record_retention_trimmed(Some(&ws_id), 4, Duration::from_millis(7), true);

    // 5. Daemon `SystemStateSnapshot` producer + replaceable coalescing on unchanged tick.
    let shared_cfg = new_shared(config.clone());
    crate::daemon::publish_daemon_system_state(hub, &shared_cfg);
    let seq_after_first_sys = hub.watermark_hub_seq();
    crate::daemon::publish_daemon_system_state(hub, &shared_cfg);
    assert_eq!(
        hub.watermark_hub_seq(),
        seq_after_first_sys,
        "unchanged daemon status tick must coalesce without advancing hub_seq"
    );

    // Drain events and verify all 4 terminal worker states, schedule transitions, observer provider outcomes, and memory ops!
    let mut worker_statuses = BTreeSet::new();
    let mut schedule_statuses = Vec::new();
    let mut memory_ops = Vec::new();
    let mut saw_rate_limited_provider = false;
    let mut saw_recovered_provider = false;
    let mut envelopes = Vec::new();

    while let Some(frame) = sub.try_recv() {
        if let ServerAwarenessFrame::Event { envelope } = frame {
            match &envelope.redacted_state {
                RedactedOperationalState::Worker(w) => {
                    let key = match w.status {
                        WorkerLifecycleStatus::Running => "running",
                        WorkerLifecycleStatus::NeedsInput => "needs_input",
                        WorkerLifecycleStatus::Orphaned => "orphaned",
                        WorkerLifecycleStatus::Completed => "completed",
                        WorkerLifecycleStatus::Failed => "failed",
                        WorkerLifecycleStatus::Cancelled => "cancelled",
                    };
                    worker_statuses.insert(key);
                }
                RedactedOperationalState::Schedule(s) => {
                    schedule_statuses.push((s.engine, s.status));
                }
                RedactedOperationalState::Provider(p) if p.provider.contains("llm.awt05.internal") => {
                    if p.last_outcome_ok == Some(false) {
                        assert_eq!(p.latency_ms, Some(142));
                        assert!(p.rate_limited);
                        assert!(p.consecutive_failures >= 1);
                        saw_rate_limited_provider = true;
                    } else if p.last_outcome_ok == Some(true) {
                        assert_eq!(p.latency_ms, Some(88));
                        assert_eq!(p.consecutive_failures, 0);
                        saw_recovered_provider = true;
                    }
                }
                RedactedOperationalState::MemoryIndex(m) => {
                    if let Some(prefix) = &m.content_digest_prefix {
                        assert_eq!(prefix.len(), 12);
                        assert!(prefix.chars().all(|c| c.is_ascii_hexdigit()));
                    }
                    memory_ops.push(m.operation);
                }
                _ => {}
            }
            envelopes.push(envelope);
        }
    }

    for expected_worker in ["running", "orphaned", "completed", "failed", "cancelled"] {
        assert!(
            worker_statuses.contains(expected_worker),
            "missing distinct worker status `{expected_worker}` in {worker_statuses:?}"
        );
    }
    assert!(schedule_statuses.contains(&(ScheduleEngine::Cron, ScheduleRunStatus::Completed)));
    assert!(schedule_statuses.contains(&(ScheduleEngine::Xin, ScheduleRunStatus::Failed)));
    assert!(schedule_statuses.contains(&(ScheduleEngine::Cron, ScheduleRunStatus::Skipped)));
    assert!(saw_rate_limited_provider, "expected 429 LlmResponse provider snapshot");
    assert!(
        saw_recovered_provider,
        "expected recovered LlmResponse provider snapshot"
    );
    for expected_mem_op in [
        MemoryIndexOperation::MemoryStored,
        MemoryIndexOperation::MemoryForgotten,
        MemoryIndexOperation::DocumentIndexed,
        MemoryIndexOperation::RetentionTrimmed,
    ] {
        assert!(
            memory_ops.contains(&expected_mem_op),
            "missing memory index operation {expected_mem_op:?} in {memory_ops:?}"
        );
    }

    let snap = hub.snapshot(&caller);
    assert!(snap.system.is_some());
    let all_json = format!(
        "{}\n{}",
        serde_json::to_string(&envelopes)?,
        serde_json::to_string(&snap)?
    );
    for forbidden in [
        "SuperSecretUrlPass99",
        "alice:",
        "sk-1234567890",
        "sk-obs-secret",
        "sk-proc-secret",
        "sk-child-secret",
        "sk-xin-secret",
        "SECRET_CRON_OUTPUT_DO_NOT_EXPOSE_1111",
        secret_mem_body,
        secret_doc_chunk,
        "CONFIDENTIAL_DOC_TITLE_4455",
        "awt05-secret-note-key",
        "doc-awt05-secret",
    ] {
        assert!(
            !all_json.contains(forbidden),
            "AW-T05 leaked secret or memory/document content `{forbidden}` in awareness output"
        );
    }

    Ok(())
}
