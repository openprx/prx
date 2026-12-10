//! WhatsApp app-state sync (`AppSyncStore`) and protocol metadata (`ProtocolStore`) tables.

use super::{RusqliteStore, conversion_failure, current_epoch_secs, db_err, optional_row};
use crate::runtime::sqlite_pool::begin_immediate;
use async_trait::async_trait;
use rusqlite::{Connection, Row, params};
use wa_rs_binary::jid::Jid;
use wa_rs_core::appstate::hash::HashState;
use wa_rs_core::appstate::processor::AppStateMutationMAC;
use wa_rs_core::store::error::{Result as StoreResult, StoreError};
use wa_rs_core::store::traits::{
    AppStateSyncKey, AppSyncStore, DeviceInfo, DeviceListRecord, LidPnMappingEntry, ProtocolStore, TcTokenEntry,
};

fn decode_lid_mapping_row(row: &Row<'_>) -> rusqlite::Result<LidPnMappingEntry> {
    Ok(LidPnMappingEntry {
        lid: row.get(0)?,
        phone_number: row.get(1)?,
        created_at: row.get(2)?,
        learning_source: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

#[async_trait]
impl AppSyncStore for RusqliteStore {
    async fn get_sync_key(&self, key_id: &[u8]) -> StoreResult<Option<AppStateSyncKey>> {
        let slot = self.device_slot();
        let lookup_id = key_id.to_vec();
        self.read_query(move |conn: &Connection| {
            optional_row(conn.query_row(
                "SELECT key_data FROM app_state_keys WHERE key_id = ?1 AND device_id = ?2",
                params![lookup_id, slot],
                |row| {
                    let raw: Vec<u8> = row.get(0)?;
                    serde_json::from_slice(&raw).map_err(conversion_failure)
                },
            ))
        })
        .await
    }

    async fn set_sync_key(&self, key_id: &[u8], key: AppStateSyncKey) -> StoreResult<()> {
        let slot = self.device_slot();
        let lookup_id = key_id.to_vec();
        let serialized = serde_json::to_vec(&key).map_err(db_err)?;
        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "INSERT OR REPLACE INTO app_state_keys (key_id, key_data, device_id) VALUES (?1, ?2, ?3)",
                params![lookup_id, serialized, slot],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn get_version(&self, name: &str) -> StoreResult<HashState> {
        let slot = self.device_slot();
        let collection = name.to_owned();
        self.read_query(move |conn: &Connection| {
            let encoded: Vec<u8> = conn
                .query_row(
                    "SELECT state_data FROM app_state_versions WHERE name = ?1 AND device_id = ?2",
                    params![collection, slot],
                    |row| row.get(0),
                )
                .map_err(db_err)?;
            serde_json::from_slice(&encoded).map_err(db_err)
        })
        .await
    }

    async fn set_version(&self, name: &str, state: HashState) -> StoreResult<()> {
        let slot = self.device_slot();
        let collection = name.to_owned();
        let encoded = serde_json::to_vec(&state).map_err(db_err)?;
        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "INSERT OR REPLACE INTO app_state_versions (name, state_data, device_id) VALUES (?1, ?2, ?3)",
                params![collection, encoded, slot],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn put_mutation_macs(&self, name: &str, version: u64, mutations: &[AppStateMutationMAC]) -> StoreResult<()> {
        let slot = self.device_slot();
        let collection = name.to_owned();
        let stored_version = i64::try_from(version).unwrap_or(i64::MAX);

        let mut pairs = Vec::with_capacity(mutations.len());
        for entry in mutations {
            let idx_json = serde_json::to_vec(&entry.index_mac).map_err(db_err)?;
            let val_json = serde_json::to_vec(&entry.value_mac).map_err(db_err)?;
            pairs.push((idx_json, val_json));
        }

        self.write_query(move |conn: &mut Connection| {
            let tx: rusqlite::Transaction<'_> = begin_immediate(conn).map_err(db_err)?;
            for (idx_json, val_json) in pairs {
                tx.execute(
                    "INSERT OR REPLACE INTO app_state_mutation_macs
                     (name, version, index_mac, value_mac, device_id)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![collection, stored_version, idx_json, val_json, slot],
                )
                .map_err(db_err)?;
            }
            tx.commit().map_err(db_err)
        })
        .await
    }

    async fn get_mutation_mac(&self, name: &str, index_mac: &[u8]) -> StoreResult<Option<Vec<u8>>> {
        let slot = self.device_slot();
        let collection = name.to_owned();
        let idx_json = serde_json::to_vec(index_mac).map_err(db_err)?;

        self.read_query(move |conn: &Connection| {
            optional_row(conn.query_row(
                "SELECT value_mac FROM app_state_mutation_macs
                 WHERE name = ?1 AND index_mac = ?2 AND device_id = ?3",
                params![collection, idx_json, slot],
                |row| row.get::<_, Vec<u8>>(0),
            ))
        })
        .await
    }

    async fn delete_mutation_macs(&self, name: &str, index_macs: &[Vec<u8>]) -> StoreResult<()> {
        let slot = self.device_slot();
        let collection = name.to_owned();

        let mut encoded_keys = Vec::with_capacity(index_macs.len());
        for key in index_macs {
            encoded_keys.push(serde_json::to_vec(key).map_err(db_err)?);
        }

        self.write_query(move |conn: &mut Connection| {
            let tx: rusqlite::Transaction<'_> = begin_immediate(conn).map_err(db_err)?;
            for idx_json in encoded_keys {
                tx.execute(
                    "DELETE FROM app_state_mutation_macs
                     WHERE name = ?1 AND index_mac = ?2 AND device_id = ?3",
                    params![collection, idx_json, slot],
                )
                .map_err(db_err)?;
            }
            tx.commit().map_err(db_err)
        })
        .await
    }
}

#[async_trait]
impl ProtocolStore for RusqliteStore {
    async fn get_skdm_recipients(&self, group_jid: &str) -> StoreResult<Vec<Jid>> {
        let slot = self.device_slot();
        let group = group_jid.to_owned();
        self.read_query(move |conn: &Connection| {
            let mut stmt = conn
                .prepare("SELECT device_jid FROM skdm_recipients WHERE group_jid = ?1 AND device_id = ?2")
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![group, slot], |row| row.get::<_, String>(0))
                .map_err(db_err)?;

            let mut recipients = Vec::new();
            for row in rows {
                let raw_jid = row.map_err(db_err)?;
                if let Ok(parsed) = raw_jid.parse::<Jid>() {
                    recipients.push(parsed);
                }
            }
            Ok(recipients)
        })
        .await
    }

    async fn add_skdm_recipients(&self, group_jid: &str, device_jids: &[Jid]) -> StoreResult<()> {
        let slot = self.device_slot();
        let group = group_jid.to_owned();
        let serialized_jids: Vec<String> = device_jids.iter().map(ToString::to_string).collect();
        let recorded_at = current_epoch_secs();

        self.write_query(move |conn: &mut Connection| {
            let tx: rusqlite::Transaction<'_> = begin_immediate(conn).map_err(db_err)?;
            for jid_text in serialized_jids {
                tx.execute(
                    "INSERT OR IGNORE INTO skdm_recipients (group_jid, device_jid, device_id, created_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![group, jid_text, slot, recorded_at],
                )
                .map_err(db_err)?;
            }
            tx.commit().map_err(db_err)
        })
        .await
    }

    async fn clear_skdm_recipients(&self, group_jid: &str) -> StoreResult<()> {
        let slot = self.device_slot();
        let group = group_jid.to_owned();
        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "DELETE FROM skdm_recipients WHERE group_jid = ?1 AND device_id = ?2",
                params![group, slot],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn get_lid_mapping(&self, lid: &str) -> StoreResult<Option<LidPnMappingEntry>> {
        let slot = self.device_slot();
        let target_lid = lid.to_owned();
        self.read_query(move |conn: &Connection| {
            optional_row(conn.query_row(
                "SELECT lid, phone_number, created_at, learning_source, updated_at
                 FROM lid_pn_mapping WHERE lid = ?1 AND device_id = ?2",
                params![target_lid, slot],
                decode_lid_mapping_row,
            ))
        })
        .await
    }

    async fn get_pn_mapping(&self, phone: &str) -> StoreResult<Option<LidPnMappingEntry>> {
        let slot = self.device_slot();
        let target_phone = phone.to_owned();
        self.read_query(move |conn: &Connection| {
            optional_row(conn.query_row(
                "SELECT lid, phone_number, created_at, learning_source, updated_at
                 FROM lid_pn_mapping WHERE phone_number = ?1 AND device_id = ?2
                 ORDER BY updated_at DESC LIMIT 1",
                params![target_phone, slot],
                decode_lid_mapping_row,
            ))
        })
        .await
    }

    async fn put_lid_mapping(&self, entry: &LidPnMappingEntry) -> StoreResult<()> {
        let slot = self.device_slot();
        let cloned = entry.clone();
        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "INSERT OR REPLACE INTO lid_pn_mapping
                 (lid, phone_number, created_at, learning_source, updated_at, device_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    cloned.lid,
                    cloned.phone_number,
                    cloned.created_at,
                    cloned.learning_source,
                    cloned.updated_at,
                    slot,
                ],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn get_all_lid_mappings(&self) -> StoreResult<Vec<LidPnMappingEntry>> {
        let slot = self.device_slot();
        self.read_query(move |conn: &Connection| {
            let mut stmt = conn
                .prepare(
                    "SELECT lid, phone_number, created_at, learning_source, updated_at
                     FROM lid_pn_mapping WHERE device_id = ?1",
                )
                .map_err(db_err)?;
            let rows = stmt.query_map(params![slot], decode_lid_mapping_row).map_err(db_err)?;

            let mut entries = Vec::new();
            for row in rows {
                entries.push(row.map_err(db_err)?);
            }
            Ok(entries)
        })
        .await
    }

    async fn save_base_key(&self, address: &str, message_id: &str, base_key: &[u8]) -> StoreResult<()> {
        let slot = self.device_slot();
        let peer_addr = address.to_owned();
        let msg_id = message_id.to_owned();
        let key_bytes = base_key.to_vec();
        let recorded_at = current_epoch_secs();

        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "INSERT OR REPLACE INTO base_keys (address, message_id, base_key, device_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![peer_addr, msg_id, key_bytes, slot, recorded_at],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn has_same_base_key(&self, address: &str, message_id: &str, current_base_key: &[u8]) -> StoreResult<bool> {
        let slot = self.device_slot();
        let peer_addr = address.to_owned();
        let msg_id = message_id.to_owned();
        let candidate = current_base_key.to_vec();

        self.read_query(move |conn: &Connection| {
            let stored = optional_row(conn.query_row(
                "SELECT base_key FROM base_keys WHERE address = ?1 AND message_id = ?2 AND device_id = ?3",
                params![peer_addr, msg_id, slot],
                |row| row.get::<_, Vec<u8>>(0),
            ))?;
            Ok(stored.is_some_and(|existing| existing == candidate))
        })
        .await
    }

    async fn delete_base_key(&self, address: &str, message_id: &str) -> StoreResult<()> {
        let slot = self.device_slot();
        let peer_addr = address.to_owned();
        let msg_id = message_id.to_owned();
        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "DELETE FROM base_keys WHERE address = ?1 AND message_id = ?2 AND device_id = ?3",
                params![peer_addr, msg_id, slot],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn update_device_list(&self, record: DeviceListRecord) -> StoreResult<()> {
        let slot = self.device_slot();
        let devices_json = serde_json::to_string(&record.devices).map_err(db_err)?;
        let updated_at = current_epoch_secs();

        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "INSERT OR REPLACE INTO device_registry
                 (user_id, devices_json, timestamp, phash, device_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    record.user,
                    devices_json,
                    record.timestamp,
                    record.phash,
                    slot,
                    updated_at
                ],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn get_devices(&self, user: &str) -> StoreResult<Option<DeviceListRecord>> {
        let slot = self.device_slot();
        let account_user = user.to_owned();
        self.read_query(move |conn: &Connection| {
            optional_row(conn.query_row(
                "SELECT user_id, devices_json, timestamp, phash
                 FROM device_registry WHERE user_id = ?1 AND device_id = ?2",
                params![account_user, slot],
                |row| {
                    let raw_json: String = row.get(1)?;
                    let devices: Vec<DeviceInfo> = serde_json::from_str(&raw_json).map_err(conversion_failure)?;
                    Ok(DeviceListRecord {
                        user: row.get(0)?,
                        devices,
                        timestamp: row.get(2)?,
                        phash: row.get(3)?,
                    })
                },
            ))
        })
        .await
    }

    async fn mark_forget_sender_key(&self, group_jid: &str, participant: &str) -> StoreResult<()> {
        let slot = self.device_slot();
        let group = group_jid.to_owned();
        let member = participant.to_owned();
        let marked_at = current_epoch_secs();

        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "INSERT OR REPLACE INTO sender_key_status (group_jid, participant, device_id, marked_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![group, member, slot, marked_at],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn consume_forget_marks(&self, group_jid: &str) -> StoreResult<Vec<String>> {
        let slot = self.device_slot();
        let group = group_jid.to_owned();

        // Execute SELECT + DELETE atomically inside a BEGIN IMMEDIATE transaction on
        // the single writer so racing callers never observe duplicate participants.
        self.write_query(move |conn: &mut Connection| {
            let tx: rusqlite::Transaction<'_> = begin_immediate(conn).map_err(db_err)?;
            let mut participants = Vec::new();
            {
                let mut stmt = tx
                    .prepare(
                        "SELECT participant FROM sender_key_status
                         WHERE group_jid = ?1 AND device_id = ?2",
                    )
                    .map_err(db_err)?;
                let rows = stmt
                    .query_map(params![group, slot], |row| row.get::<_, String>(0))
                    .map_err(db_err)?;
                for row in rows {
                    participants.push(row.map_err(db_err)?);
                }
            }

            tx.execute(
                "DELETE FROM sender_key_status WHERE group_jid = ?1 AND device_id = ?2",
                params![group, slot],
            )
            .map_err(db_err)?;
            tx.commit().map_err(db_err)?;

            Ok(participants)
        })
        .await
    }

    async fn get_tc_token(&self, jid: &str) -> StoreResult<Option<TcTokenEntry>> {
        let slot = self.device_slot();
        let contact_jid = jid.to_owned();
        self.read_query(move |conn: &Connection| {
            optional_row(conn.query_row(
                "SELECT token, token_timestamp, sender_timestamp
                 FROM tc_tokens WHERE jid = ?1 AND device_id = ?2",
                params![contact_jid, slot],
                |row| {
                    Ok(TcTokenEntry {
                        token: row.get(0)?,
                        token_timestamp: row.get(1)?,
                        sender_timestamp: row.get(2)?,
                    })
                },
            ))
        })
        .await
    }

    async fn put_tc_token(&self, jid: &str, entry: &TcTokenEntry) -> StoreResult<()> {
        let slot = self.device_slot();
        let contact_jid = jid.to_owned();
        let cloned = entry.clone();
        let updated_at = current_epoch_secs();

        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "INSERT OR REPLACE INTO tc_tokens
                 (jid, token, token_timestamp, sender_timestamp, device_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    contact_jid,
                    cloned.token,
                    cloned.token_timestamp,
                    cloned.sender_timestamp,
                    slot,
                    updated_at,
                ],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn delete_tc_token(&self, jid: &str) -> StoreResult<()> {
        let slot = self.device_slot();
        let contact_jid = jid.to_owned();
        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "DELETE FROM tc_tokens WHERE jid = ?1 AND device_id = ?2",
                params![contact_jid, slot],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn get_all_tc_token_jids(&self) -> StoreResult<Vec<String>> {
        let slot = self.device_slot();
        self.read_query(move |conn: &Connection| {
            let mut stmt = conn
                .prepare("SELECT jid FROM tc_tokens WHERE device_id = ?1")
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![slot], |row| row.get::<_, String>(0))
                .map_err(db_err)?;

            let mut jids = Vec::new();
            for row in rows {
                jids.push(row.map_err(db_err)?);
            }
            Ok(jids)
        })
        .await
    }

    async fn delete_expired_tc_tokens(&self, cutoff_timestamp: i64) -> StoreResult<u32> {
        let slot = self.device_slot();
        self.write_query(move |conn: &mut Connection| {
            let removed = conn
                .execute(
                    "DELETE FROM tc_tokens WHERE token_timestamp < ?1 AND device_id = ?2",
                    params![cutoff_timestamp, slot],
                )
                .map_err(db_err)?;
            u32::try_from(removed)
                .map_err(|_| StoreError::Database(format!("deleted tc_tokens count exceeded u32::MAX: {removed}")))
        })
        .await
    }
}
