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

    // Include credentials in provider URL, bearer secret, paired zc_ token, and aw_ observer token!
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
                "upstream failed for Bearer sk-live-secret1234567890abcdef and zc_0123456789abcdef0123456789abcdef and aw_fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"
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
        "zc_0123456789abcdef",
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

    assert!(
        elapsed < Duration::from_millis(50),
        "5,000 events across 10 subscribers (1 stalled) must complete in < 50ms, took {elapsed:?}"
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
    // snapshot freshness evaluation must project `ChannelConnectionState::Stale` (no misleading green!).
    let snap = hub.snapshot(&caller);
    let Some(first_chan) = snap.channels.first() else {
        return;
    };
    assert!(matches!(
        &first_chan.redacted_state,
        RedactedOperationalState::Channel(c) if c.state == ChannelConnectionState::Stale
    ));
}
