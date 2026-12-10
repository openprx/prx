//! Signal Protocol cryptographic state storage (`SignalStore`) on pooled SQLite.

use super::{RusqliteStore, db_err, optional_row};
use async_trait::async_trait;
use rusqlite::{Connection, ToSql, params};
use wa_rs_core::store::error::Result as StoreResult;
use wa_rs_core::store::traits::SignalStore;

fn read_blob_by_key<K: ToSql>(conn: &Connection, sql: &str, key: K, slot: i32) -> StoreResult<Option<Vec<u8>>> {
    optional_row(conn.query_row(sql, params![key, slot], |row| row.get::<_, Vec<u8>>(0)))
}

fn write_blob_by_key<K: ToSql>(conn: &Connection, sql: &str, key: K, payload: &[u8], slot: i32) -> StoreResult<()> {
    conn.execute(sql, params![key, payload, slot])
        .map(|_| ())
        .map_err(db_err)
}

fn remove_by_key<K: ToSql>(conn: &Connection, sql: &str, key: K, slot: i32) -> StoreResult<()> {
    conn.execute(sql, params![key, slot]).map(|_| ()).map_err(db_err)
}

#[async_trait]
impl SignalStore for RusqliteStore {
    async fn put_identity(&self, address: &str, key: [u8; 32]) -> StoreResult<()> {
        let slot = self.device_slot();
        let peer_addr = address.to_owned();
        self.write_query(move |conn: &mut Connection| {
            write_blob_by_key(
                conn,
                "INSERT OR REPLACE INTO identities (address, key, device_id) VALUES (?1, ?2, ?3)",
                peer_addr,
                &key,
                slot,
            )
        })
        .await
    }

    async fn load_identity(&self, address: &str) -> StoreResult<Option<Vec<u8>>> {
        let slot = self.device_slot();
        let peer_addr = address.to_owned();
        self.read_query(move |conn: &Connection| {
            read_blob_by_key(
                conn,
                "SELECT key FROM identities WHERE address = ?1 AND device_id = ?2",
                peer_addr,
                slot,
            )
        })
        .await
    }

    async fn delete_identity(&self, address: &str) -> StoreResult<()> {
        let slot = self.device_slot();
        let peer_addr = address.to_owned();
        self.write_query(move |conn: &mut Connection| {
            remove_by_key(
                conn,
                "DELETE FROM identities WHERE address = ?1 AND device_id = ?2",
                peer_addr,
                slot,
            )
        })
        .await
    }

    async fn get_session(&self, address: &str) -> StoreResult<Option<Vec<u8>>> {
        let slot = self.device_slot();
        let peer_addr = address.to_owned();
        self.read_query(move |conn: &Connection| {
            read_blob_by_key(
                conn,
                "SELECT record FROM sessions WHERE address = ?1 AND device_id = ?2",
                peer_addr,
                slot,
            )
        })
        .await
    }

    async fn put_session(&self, address: &str, session: &[u8]) -> StoreResult<()> {
        let slot = self.device_slot();
        let peer_addr = address.to_owned();
        let encoded = session.to_vec();
        self.write_query(move |conn: &mut Connection| {
            write_blob_by_key(
                conn,
                "INSERT OR REPLACE INTO sessions (address, record, device_id) VALUES (?1, ?2, ?3)",
                peer_addr,
                &encoded,
                slot,
            )
        })
        .await
    }

    async fn delete_session(&self, address: &str) -> StoreResult<()> {
        let slot = self.device_slot();
        let peer_addr = address.to_owned();
        self.write_query(move |conn: &mut Connection| {
            remove_by_key(
                conn,
                "DELETE FROM sessions WHERE address = ?1 AND device_id = ?2",
                peer_addr,
                slot,
            )
        })
        .await
    }

    async fn store_prekey(&self, id: u32, record: &[u8], uploaded: bool) -> StoreResult<()> {
        let slot = self.device_slot();
        let encoded = record.to_vec();
        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "INSERT OR REPLACE INTO prekeys (id, key, uploaded, device_id) VALUES (?1, ?2, ?3, ?4)",
                params![id, encoded, uploaded, slot],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn load_prekey(&self, id: u32) -> StoreResult<Option<Vec<u8>>> {
        let slot = self.device_slot();
        self.read_query(move |conn: &Connection| {
            read_blob_by_key(
                conn,
                "SELECT key FROM prekeys WHERE id = ?1 AND device_id = ?2",
                id,
                slot,
            )
        })
        .await
    }

    async fn remove_prekey(&self, id: u32) -> StoreResult<()> {
        let slot = self.device_slot();
        self.write_query(move |conn: &mut Connection| {
            remove_by_key(conn, "DELETE FROM prekeys WHERE id = ?1 AND device_id = ?2", id, slot)
        })
        .await
    }

    async fn store_signed_prekey(&self, id: u32, record: &[u8]) -> StoreResult<()> {
        let slot = self.device_slot();
        let encoded = record.to_vec();
        self.write_query(move |conn: &mut Connection| {
            write_blob_by_key(
                conn,
                "INSERT OR REPLACE INTO signed_prekeys (id, record, device_id) VALUES (?1, ?2, ?3)",
                id,
                &encoded,
                slot,
            )
        })
        .await
    }

    async fn load_signed_prekey(&self, id: u32) -> StoreResult<Option<Vec<u8>>> {
        let slot = self.device_slot();
        self.read_query(move |conn: &Connection| {
            read_blob_by_key(
                conn,
                "SELECT record FROM signed_prekeys WHERE id = ?1 AND device_id = ?2",
                id,
                slot,
            )
        })
        .await
    }

    async fn load_all_signed_prekeys(&self) -> StoreResult<Vec<(u32, Vec<u8>)>> {
        let slot = self.device_slot();
        self.read_query(move |conn: &Connection| {
            let mut query = conn
                .prepare("SELECT id, record FROM signed_prekeys WHERE device_id = ?1")
                .map_err(db_err)?;
            let mapped = query
                .query_map(params![slot], |row| {
                    Ok((row.get::<_, u32>(0)?, row.get::<_, Vec<u8>>(1)?))
                })
                .map_err(db_err)?;

            let mut entries = Vec::new();
            for item in mapped {
                entries.push(item.map_err(db_err)?);
            }
            Ok(entries)
        })
        .await
    }

    async fn remove_signed_prekey(&self, id: u32) -> StoreResult<()> {
        let slot = self.device_slot();
        self.write_query(move |conn: &mut Connection| {
            remove_by_key(
                conn,
                "DELETE FROM signed_prekeys WHERE id = ?1 AND device_id = ?2",
                id,
                slot,
            )
        })
        .await
    }

    async fn put_sender_key(&self, address: &str, record: &[u8]) -> StoreResult<()> {
        let slot = self.device_slot();
        let group_sender = address.to_owned();
        let encoded = record.to_vec();
        self.write_query(move |conn: &mut Connection| {
            write_blob_by_key(
                conn,
                "INSERT OR REPLACE INTO sender_keys (address, record, device_id) VALUES (?1, ?2, ?3)",
                group_sender,
                &encoded,
                slot,
            )
        })
        .await
    }

    async fn get_sender_key(&self, address: &str) -> StoreResult<Option<Vec<u8>>> {
        let slot = self.device_slot();
        let group_sender = address.to_owned();
        self.read_query(move |conn: &Connection| {
            read_blob_by_key(
                conn,
                "SELECT record FROM sender_keys WHERE address = ?1 AND device_id = ?2",
                group_sender,
                slot,
            )
        })
        .await
    }

    async fn delete_sender_key(&self, address: &str) -> StoreResult<()> {
        let slot = self.device_slot();
        let group_sender = address.to_owned();
        self.write_query(move |conn: &mut Connection| {
            remove_by_key(
                conn,
                "DELETE FROM sender_keys WHERE address = ?1 AND device_id = ?2",
                group_sender,
                slot,
            )
        })
        .await
    }
}
