//! Unit tests for the pooled WhatsApp Web SQLite store (`RusqliteStore`).

use super::*;
use crate::runtime::sqlite_pool::default_read_pool_size;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use wa_rs_binary::jid::Jid;
use wa_rs_core::appstate::hash::HashState;
use wa_rs_core::appstate::processor::AppStateMutationMAC;
use wa_rs_core::store::Device as CoreDevice;
use wa_rs_core::store::traits::{
    AppStateSyncKey, AppSyncStore, DeviceInfo, DeviceListRecord, DeviceStore, LidPnMappingEntry, ProtocolStore,
    SignalStore, TcTokenEntry,
};

const TEST_DEADLINE: Duration = Duration::from_secs(30);
const FORGET_MARK_COUNT: usize = 32;
const WORKER_LOAD_CONCURRENCY: usize = 48;
const WORKER_LOAD_ROUNDS: usize = 40;
const SESSION_PAYLOAD_SIZE: usize = 4096;
const TICK_INTERVAL: Duration = Duration::from_millis(5);

fn open_temp_store(read_pool_size: Option<usize>) -> (TempDir, RusqliteStore) {
    let dir = TempDir::new().expect("test: allocate temp dir");
    let db_file = dir.path().join("nested").join("wa-session.sqlite");
    let store = read_pool_size
        .map_or_else(
            || RusqliteStore::new(&db_file),
            |cap| RusqliteStore::with_read_pool_size(&db_file, Some(cap)),
        )
        .expect("test: open session store");
    (dir, store)
}

#[test]
fn pool_sizing_uses_cpu_default_or_configured_override() {
    let (_dir_a, default_store) = open_temp_store(None);
    assert_eq!(
        default_store.pool_stats().max_readers,
        default_read_pool_size(),
        "default constructor must inherit CPU-derived reader count"
    );

    let (_dir_b, custom_store) = open_temp_store(Some(3));
    assert_eq!(
        custom_store.pool_stats().max_readers,
        3,
        "explicit reader pool cap must be honoured"
    );
}

#[tokio::test]
async fn device_store_round_trips_keys_metadata_and_wal_snapshot() {
    tokio::time::timeout(TEST_DEADLINE, async {
        let (dir, store) = open_temp_store(Some(2));
        assert_eq!(
            DeviceStore::create(&store).await.expect("test: create slot"),
            1,
            "primary device slot must default to 1"
        );
        assert!(
            !DeviceStore::exists(&store).await.expect("test: exists before save"),
            "fresh database must report no persisted device"
        );

        let mut original = CoreDevice::default();
        original.push_name = "PRXAgent".to_owned();
        original.registration_id = 4242;
        original.pn = Some("15550100101@s.whatsapp.net".parse::<Jid>().expect("test: pn jid"));
        original.props_hash = Some("hash-v1".to_owned());

        DeviceStore::save(&store, &original).await.expect("test: save device");
        assert!(
            DeviceStore::exists(&store).await.expect("test: exists after save"),
            "saved device row must be visible"
        );

        let hydrated = DeviceStore::load(&store)
            .await
            .expect("test: load device")
            .expect("test: device row must exist");
        assert_eq!(hydrated.push_name, "PRXAgent", "push_name must round-trip");
        assert_eq!(hydrated.registration_id, 4242, "registration_id must round-trip");
        assert_eq!(
            hydrated.props_hash.as_deref(),
            Some("hash-v1"),
            "props_hash must round-trip"
        );

        DeviceStore::snapshot_db(&store, "checkpoint", Some(b"meta"))
            .await
            .expect("test: snapshot_db");
        let base_file = dir.path().join("nested").join("wa-session.sqlite");
        let snap_file = dir.path().join("nested").join("wa-session.sqlite.snapshot.checkpoint");
        let extra_file = dir
            .path()
            .join("nested")
            .join("wa-session.sqlite.snapshot.checkpoint.extra");
        assert!(
            base_file.exists() && snap_file.exists() && extra_file.exists(),
            "WAL-checkpointed snapshot and sidecar file must exist on disk"
        );
    })
    .await
    .expect("test: device_store_round_trips timed out");
}

#[tokio::test]
async fn signal_and_app_sync_stores_round_trip_all_key_families() {
    tokio::time::timeout(TEST_DEADLINE, async {
        let (_dir, store) = open_temp_store(Some(2));
        let peer = "15550100101@s.whatsapp.net";

        // Identity keys
        SignalStore::put_identity(&store, peer, [7_u8; 32])
            .await
            .expect("test: put_identity");
        assert_eq!(
            SignalStore::load_identity(&store, peer)
                .await
                .expect("test: load_identity")
                .as_deref(),
            Some(&[7_u8; 32][..]),
            "identity key bytes must round-trip"
        );
        SignalStore::delete_identity(&store, peer)
            .await
            .expect("test: delete_identity");
        assert!(
            SignalStore::load_identity(&store, peer)
                .await
                .expect("test: load deleted identity")
                .is_none(),
            "deleted identity must return None"
        );

        // Prekeys, signed prekeys, and sender keys
        SignalStore::store_prekey(&store, 11, b"prekey-11", true)
            .await
            .expect("test: store_prekey");
        assert_eq!(
            SignalStore::load_prekey(&store, 11)
                .await
                .expect("test: load_prekey")
                .as_deref(),
            Some(&b"prekey-11"[..]),
            "prekey must round-trip"
        );
        SignalStore::remove_prekey(&store, 11)
            .await
            .expect("test: remove_prekey");

        SignalStore::store_signed_prekey(&store, 21, b"spk-21")
            .await
            .expect("test: store_signed_prekey");
        let all_spks = SignalStore::load_all_signed_prekeys(&store)
            .await
            .expect("test: load_all_signed_prekeys");
        assert_eq!(all_spks.len(), 1, "expected one signed prekey");
        SignalStore::remove_signed_prekey(&store, 21)
            .await
            .expect("test: remove_signed_prekey");

        SignalStore::put_sender_key(&store, "120363001@g.us::peer", b"sender-rec")
            .await
            .expect("test: put_sender_key");
        assert_eq!(
            SignalStore::get_sender_key(&store, "120363001@g.us::peer")
                .await
                .expect("test: get_sender_key")
                .as_deref(),
            Some(&b"sender-rec"[..]),
            "sender key must round-trip"
        );
        SignalStore::delete_sender_key(&store, "120363001@g.us::peer")
            .await
            .expect("test: delete_sender_key");

        // AppSyncStore sync keys, versions, and batch mutation MACs
        let sync_key = AppStateSyncKey {
            key_data: vec![1, 2, 3, 4],
            fingerprint: vec![9, 9],
            timestamp: 1_701_000_000,
        };
        AppSyncStore::set_sync_key(&store, b"kid-1", sync_key)
            .await
            .expect("test: set_sync_key");
        let loaded_key = AppSyncStore::get_sync_key(&store, b"kid-1")
            .await
            .expect("test: get_sync_key")
            .expect("test: sync key present");
        assert_eq!(
            (loaded_key.key_data, loaded_key.fingerprint, loaded_key.timestamp),
            (vec![1, 2, 3, 4], vec![9, 9], 1_701_000_000),
            "app-state sync key fields must round-trip"
        );

        let mut version_state = HashState::default();
        version_state.version = 9;
        AppSyncStore::set_version(&store, "regular_high", version_state)
            .await
            .expect("test: set_version");
        assert_eq!(
            AppSyncStore::get_version(&store, "regular_high")
                .await
                .expect("test: get_version")
                .version,
            9,
            "HashState version must round-trip"
        );

        let macs = vec![AppStateMutationMAC {
            index_mac: vec![10, 20],
            value_mac: vec![30, 40],
        }];
        AppSyncStore::put_mutation_macs(&store, "regular_high", 9, &macs)
            .await
            .expect("test: put_mutation_macs");
        assert!(
            AppSyncStore::get_mutation_mac(&store, "regular_high", &[10, 20])
                .await
                .expect("test: get_mutation_mac")
                .is_some(),
            "stored mutation MAC must be queryable by index_mac"
        );
        AppSyncStore::delete_mutation_macs(&store, "regular_high", &[vec![10, 20]])
            .await
            .expect("test: delete_mutation_macs");
        assert!(
            AppSyncStore::get_mutation_mac(&store, "regular_high", &[10, 20])
                .await
                .expect("test: get deleted mutation_mac")
                .is_none(),
            "deleted mutation MAC must disappear"
        );
    })
    .await
    .expect("test: signal_and_app_sync_stores timed out");
}

#[tokio::test]
async fn protocol_store_preserves_lid_mappings_devices_base_keys_and_token_expiry() {
    tokio::time::timeout(TEST_DEADLINE, async {
        let (_dir, store) = open_temp_store(Some(2));

        let mapping = LidPnMappingEntry {
            lid: "100000099887766".to_owned(),
            phone_number: "15550100101".to_owned(),
            created_at: 1_701_000_000,
            updated_at: 1_701_000_250,
            learning_source: "usync".to_owned(),
        };
        ProtocolStore::put_lid_mapping(&store, &mapping)
            .await
            .expect("test: put_lid_mapping");

        let by_lid = ProtocolStore::get_lid_mapping(&store, &mapping.lid)
            .await
            .expect("test: get_lid_mapping")
            .expect("test: lid row present");
        let by_pn = ProtocolStore::get_pn_mapping(&store, &mapping.phone_number)
            .await
            .expect("test: get_pn_mapping")
            .expect("test: pn row present");
        assert_eq!(
            by_lid.learning_source, "usync",
            "LID lookup must retain learning_source"
        );
        assert_eq!(by_pn.updated_at, 1_701_000_250, "PN lookup must retain updated_at");
        assert_eq!(
            ProtocolStore::get_all_lid_mappings(&store)
                .await
                .expect("test: get_all_lid_mappings")
                .len(),
            1,
            "all LID mappings query must return stored entry"
        );

        // Base key collision checks
        ProtocolStore::save_base_key(&store, "peer@s.whatsapp.net", "msg-1", b"base-a")
            .await
            .expect("test: save_base_key");
        assert!(
            ProtocolStore::has_same_base_key(&store, "peer@s.whatsapp.net", "msg-1", b"base-a")
                .await
                .expect("test: matching base key"),
            "identical base key must match"
        );
        assert!(
            !ProtocolStore::has_same_base_key(&store, "peer@s.whatsapp.net", "msg-1", b"base-b")
                .await
                .expect("test: differing base key"),
            "different base key must report false"
        );
        ProtocolStore::delete_base_key(&store, "peer@s.whatsapp.net", "msg-1")
            .await
            .expect("test: delete_base_key");

        // Device registry & SKDM recipients
        let jid: Jid = "15550100101@s.whatsapp.net".parse().expect("test: parse jid");
        ProtocolStore::add_skdm_recipients(&store, "120363001@g.us", std::slice::from_ref(&jid))
            .await
            .expect("test: add_skdm_recipients");
        assert_eq!(
            ProtocolStore::get_skdm_recipients(&store, "120363001@g.us")
                .await
                .expect("test: get_skdm_recipients")
                .len(),
            1,
            "SKDM recipient JID must be recorded"
        );
        ProtocolStore::clear_skdm_recipients(&store, "120363001@g.us")
            .await
            .expect("test: clear_skdm_recipients");

        ProtocolStore::update_device_list(
            &store,
            DeviceListRecord {
                user: "15550100101".to_owned(),
                devices: vec![DeviceInfo {
                    device_id: 0,
                    key_index: Some(1),
                }],
                timestamp: 1_701_000_300,
                phash: Some("2:hash".to_owned()),
            },
        )
        .await
        .expect("test: update_device_list");
        assert!(
            ProtocolStore::get_devices(&store, "15550100101")
                .await
                .expect("test: get_devices")
                .is_some(),
            "device list record must deserialize from JSON"
        );

        // Trusted-contact token pruning
        ProtocolStore::put_tc_token(
            &store,
            "15550100001",
            &TcTokenEntry {
                token: vec![1, 1],
                token_timestamp: 50,
                sender_timestamp: None,
            },
        )
        .await
        .expect("test: put stale tc_token");
        ProtocolStore::put_tc_token(
            &store,
            "15550100002",
            &TcTokenEntry {
                token: vec![2, 2],
                token_timestamp: 500,
                sender_timestamp: Some(500),
            },
        )
        .await
        .expect("test: put active tc_token");

        let pruned = ProtocolStore::delete_expired_tc_tokens(&store, 200)
            .await
            .expect("test: prune expired tc_tokens");
        assert_eq!(pruned, 1, "exactly one expired token must be deleted");
        assert_eq!(
            ProtocolStore::get_all_tc_token_jids(&store)
                .await
                .expect("test: remaining tc_token jids"),
            vec!["15550100002".to_owned()],
            "unexpired token must survive pruning"
        );
    })
    .await
    .expect("test: protocol_store round-trip timed out");
}

#[tokio::test]
async fn consume_forget_marks_hands_each_participant_to_at_most_one_caller() {
    tokio::time::timeout(TEST_DEADLINE, async {
        let (_dir, store) = open_temp_store(Some(2));
        let group = "120363009@g.us";

        for idx in 0..FORGET_MARK_COUNT {
            ProtocolStore::mark_forget_sender_key(&store, group, &format!("member-{idx}"))
                .await
                .expect("test: mark_forget_sender_key");
        }

        let left = store.clone();
        let right = store.clone();
        let (res_a, res_b) = tokio::join!(
            tokio::spawn(async move { ProtocolStore::consume_forget_marks(&left, group).await }),
            tokio::spawn(async move { ProtocolStore::consume_forget_marks(&right, group).await }),
        );

        let mut combined = res_a.expect("test: join a").expect("test: consume a");
        combined.extend(res_b.expect("test: join b").expect("test: consume b"));
        combined.sort();
        let total = combined.len();
        combined.dedup();
        assert_eq!(combined.len(), total, "no participant mark may be consumed twice");
        assert_eq!(
            combined.len(),
            FORGET_MARK_COUNT,
            "all recorded participant marks must be consumed"
        );
    })
    .await
    .expect("test: consume_forget_marks timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_blocking_pool_io_keeps_async_workers_responsive() {
    tokio::time::timeout(TEST_DEADLINE, async {
        let (_dir, store) = open_temp_store(None);
        let done = Arc::new(AtomicBool::new(false));
        let probe_done = Arc::clone(&done);

        let ticker = tokio::spawn(async move {
            let mut count = 0_u32;
            let mut max_pause = Duration::ZERO;
            let mut prev = Instant::now();
            while !probe_done.load(Ordering::Relaxed) {
                tokio::time::sleep(TICK_INTERVAL).await;
                let now = Instant::now();
                max_pause = max_pause.max(now.duration_since(prev));
                prev = now;
                count += 1;
            }
            (count, max_pause)
        });

        let mut workers = Vec::with_capacity(WORKER_LOAD_CONCURRENCY);
        for worker_idx in 0..WORKER_LOAD_CONCURRENCY {
            let handle_store = store.clone();
            workers.push(tokio::spawn(async move {
                for step in 0..WORKER_LOAD_ROUNDS {
                    let key = format!("peer-{worker_idx}-{step}@s.whatsapp.net");
                    SignalStore::put_session(&handle_store, &key, &[0xAB; SESSION_PAYLOAD_SIZE])
                        .await
                        .expect("test: concurrent put_session");
                    let fetched = SignalStore::get_session(&handle_store, &key)
                        .await
                        .expect("test: concurrent get_session");
                    assert_eq!(
                        fetched.map(|buf| buf.len()),
                        Some(SESSION_PAYLOAD_SIZE),
                        "session record length must stay intact under concurrent load"
                    );
                }
            }));
        }

        for worker in workers {
            worker.await.expect("test: storage load task");
        }

        done.store(true, Ordering::Relaxed);
        let (ticks, max_pause) = ticker.await.expect("test: ticker task");
        let stats = store.pool_stats();

        assert!(
            stats.reader_connects > 1,
            "WAL read pool should open multiple reader connections under concurrency: {stats:?}"
        );
        assert_eq!(
            stats.readers_in_use, 0,
            "all pooled readers must be returned after completion: {stats:?}"
        );
        assert!(
            ticks >= 10 && max_pause < Duration::from_millis(250),
            "Tokio worker threads must stay responsive during SQLite load (ticks={ticks}, max_pause={max_pause:?})"
        );
    })
    .await
    .expect("test: concurrent_blocking_pool_io timed out");
}
