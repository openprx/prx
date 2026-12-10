//! SQLite DDL bootstrap and `DeviceStore` persistence for WhatsApp Web sessions.

use super::{RusqliteStore, conversion_failure, db_err, optional_row};
use async_trait::async_trait;
use prost::Message as _;
use rusqlite::{Connection, Row, params};
use wa_rs_core::libsignal::protocol::{KeyPair, PrivateKey, PublicKey};
use wa_rs_core::store::Device as CoreDevice;
use wa_rs_core::store::error::Result as StoreResult;
use wa_rs_core::store::traits::DeviceStore;
use wa_rs_proto::whatsapp::AdvSignedDeviceIdentity;

const CURVE25519_HALF_LEN: usize = 32;
const PACKED_KEYPAIR_LEN: usize = CURVE25519_HALF_LEN * 2;
const SIGNATURE_BYTE_LEN: usize = 64;
const ADV_SECRET_BYTE_LEN: usize = 32;

const TABLE_DEFINITIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS device (
        id INTEGER PRIMARY KEY,
        lid TEXT,
        pn TEXT,
        registration_id INTEGER NOT NULL,
        noise_key BLOB NOT NULL,
        identity_key BLOB NOT NULL,
        signed_pre_key BLOB NOT NULL,
        signed_pre_key_id INTEGER NOT NULL,
        signed_pre_key_signature BLOB NOT NULL,
        adv_secret_key BLOB NOT NULL,
        account BLOB,
        push_name TEXT NOT NULL,
        app_version_primary INTEGER NOT NULL,
        app_version_secondary INTEGER NOT NULL,
        app_version_tertiary INTEGER NOT NULL,
        app_version_last_fetched_ms INTEGER NOT NULL,
        edge_routing_info BLOB,
        props_hash TEXT
    );",
    "CREATE TABLE IF NOT EXISTS identities (
        address TEXT NOT NULL,
        key BLOB NOT NULL,
        device_id INTEGER NOT NULL,
        PRIMARY KEY (address, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS sessions (
        address TEXT NOT NULL,
        record BLOB NOT NULL,
        device_id INTEGER NOT NULL,
        PRIMARY KEY (address, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS prekeys (
        id INTEGER NOT NULL,
        key BLOB NOT NULL,
        uploaded INTEGER NOT NULL DEFAULT 0,
        device_id INTEGER NOT NULL,
        PRIMARY KEY (id, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS signed_prekeys (
        id INTEGER NOT NULL,
        record BLOB NOT NULL,
        device_id INTEGER NOT NULL,
        PRIMARY KEY (id, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS sender_keys (
        address TEXT NOT NULL,
        record BLOB NOT NULL,
        device_id INTEGER NOT NULL,
        PRIMARY KEY (address, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS app_state_keys (
        key_id BLOB NOT NULL,
        key_data BLOB NOT NULL,
        device_id INTEGER NOT NULL,
        PRIMARY KEY (key_id, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS app_state_versions (
        name TEXT NOT NULL,
        state_data BLOB NOT NULL,
        device_id INTEGER NOT NULL,
        PRIMARY KEY (name, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS app_state_mutation_macs (
        name TEXT NOT NULL,
        version INTEGER NOT NULL,
        index_mac BLOB NOT NULL,
        value_mac BLOB NOT NULL,
        device_id INTEGER NOT NULL,
        PRIMARY KEY (name, index_mac, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS lid_pn_mapping (
        lid TEXT NOT NULL,
        phone_number TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        learning_source TEXT NOT NULL,
        updated_at INTEGER NOT NULL,
        device_id INTEGER NOT NULL,
        PRIMARY KEY (lid, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS skdm_recipients (
        group_jid TEXT NOT NULL,
        device_jid TEXT NOT NULL,
        device_id INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (group_jid, device_jid, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS device_registry (
        user_id TEXT NOT NULL,
        devices_json TEXT NOT NULL,
        timestamp INTEGER NOT NULL,
        phash TEXT,
        device_id INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (user_id, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS base_keys (
        address TEXT NOT NULL,
        message_id TEXT NOT NULL,
        base_key BLOB NOT NULL,
        device_id INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (address, message_id, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS sender_key_status (
        group_jid TEXT NOT NULL,
        participant TEXT NOT NULL,
        device_id INTEGER NOT NULL,
        marked_at INTEGER NOT NULL,
        PRIMARY KEY (group_jid, participant, device_id)
    );",
    "CREATE TABLE IF NOT EXISTS tc_tokens (
        jid TEXT NOT NULL,
        token BLOB NOT NULL,
        token_timestamp INTEGER NOT NULL,
        sender_timestamp INTEGER,
        device_id INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (jid, device_id)
    );",
];

/// Ensure every table required by `SignalStore`, `AppSyncStore`, `ProtocolStore`,
/// and `DeviceStore` exists before serving traffic.
pub(super) fn bootstrap_tables(conn: &Connection) -> anyhow::Result<()> {
    let combined_ddl = TABLE_DEFINITIONS.join("\n");
    conn.execute_batch(&combined_ddl)?;
    Ok(())
}

fn pack_signal_keypair(pair: &KeyPair) -> Vec<u8> {
    let secret = pair.private_key.serialize();
    let public = pair.public_key.public_key_bytes();
    let mut packed = Vec::with_capacity(PACKED_KEYPAIR_LEN);
    packed.extend_from_slice(secret.as_slice());
    packed.extend_from_slice(public);
    packed
}

fn unpack_signal_keypair(raw: &[u8], column_label: &str) -> rusqlite::Result<KeyPair> {
    if raw.len() != PACKED_KEYPAIR_LEN {
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "{column_label} expected {PACKED_KEYPAIR_LEN} bytes, found {}",
            raw.len()
        )));
    }
    let Some((secret_bytes, public_bytes)) = raw.split_at_checked(CURVE25519_HALF_LEN) else {
        return Err(rusqlite::Error::InvalidParameterName(column_label.to_owned()));
    };
    let public_key = PublicKey::from_djb_public_key_bytes(public_bytes).map_err(conversion_failure)?;
    let private_key = PrivateKey::deserialize(secret_bytes).map_err(conversion_failure)?;
    Ok(KeyPair::new(public_key, private_key))
}

fn decode_exact_array<const N: usize>(raw: &[u8], column_label: &str) -> rusqlite::Result<[u8; N]> {
    <[u8; N]>::try_from(raw).map_err(|_| {
        rusqlite::Error::InvalidParameterName(format!("{column_label} expected {N} bytes, found {}", raw.len()))
    })
}

fn hydrate_device_row(row: &Row<'_>) -> rusqlite::Result<CoreDevice> {
    let noise_blob: Vec<u8> = row.get("noise_key")?;
    let identity_blob: Vec<u8> = row.get("identity_key")?;
    let spk_blob: Vec<u8> = row.get("signed_pre_key")?;
    let spk_sig_blob: Vec<u8> = row.get("signed_pre_key_signature")?;
    let adv_blob: Vec<u8> = row.get("adv_secret_key")?;
    let account_blob: Option<Vec<u8>> = row.get("account")?;
    let lid_raw: Option<String> = row.get("lid")?;
    let pn_raw: Option<String> = row.get("pn")?;

    let noise_key = unpack_signal_keypair(&noise_blob, "noise_key")?;
    let identity_key = unpack_signal_keypair(&identity_blob, "identity_key")?;
    let signed_pre_key = unpack_signal_keypair(&spk_blob, "signed_pre_key")?;
    let signed_pre_key_signature = decode_exact_array::<SIGNATURE_BYTE_LEN>(&spk_sig_blob, "signed_pre_key_signature")?;
    let adv_secret_key = decode_exact_array::<ADV_SECRET_BYTE_LEN>(&adv_blob, "adv_secret_key")?;

    let account = match account_blob {
        Some(encoded) => Some(AdvSignedDeviceIdentity::decode(encoded.as_slice()).map_err(conversion_failure)?),
        None => None,
    };

    Ok(CoreDevice {
        lid: lid_raw.and_then(|text| text.parse().ok()),
        pn: pn_raw.and_then(|text| text.parse().ok()),
        registration_id: row.get("registration_id")?,
        noise_key,
        identity_key,
        signed_pre_key,
        signed_pre_key_id: row.get("signed_pre_key_id")?,
        signed_pre_key_signature,
        adv_secret_key,
        account,
        push_name: row.get("push_name")?,
        app_version_primary: row.get("app_version_primary")?,
        app_version_secondary: row.get("app_version_secondary")?,
        app_version_tertiary: row.get("app_version_tertiary")?,
        app_version_last_fetched_ms: row.get("app_version_last_fetched_ms")?,
        edge_routing_info: row.get("edge_routing_info")?,
        props_hash: row.get("props_hash")?,
        ..CoreDevice::default()
    })
}

struct SerializedDeviceRow {
    slot: i32,
    lid: Option<String>,
    pn: Option<String>,
    registration_id: u32,
    noise_key: Vec<u8>,
    identity_key: Vec<u8>,
    signed_pre_key: Vec<u8>,
    signed_pre_key_id: u32,
    signed_pre_key_signature: Vec<u8>,
    adv_secret_key: Vec<u8>,
    account: Option<Vec<u8>>,
    push_name: String,
    app_version_primary: u32,
    app_version_secondary: u32,
    app_version_tertiary: u32,
    app_version_last_fetched_ms: i64,
    edge_routing_info: Option<Vec<u8>>,
    props_hash: Option<String>,
}

impl SerializedDeviceRow {
    fn from_core(slot: i32, device: &CoreDevice) -> Self {
        Self {
            slot,
            lid: device.lid.as_ref().map(ToString::to_string),
            pn: device.pn.as_ref().map(ToString::to_string),
            registration_id: device.registration_id,
            noise_key: pack_signal_keypair(&device.noise_key),
            identity_key: pack_signal_keypair(&device.identity_key),
            signed_pre_key: pack_signal_keypair(&device.signed_pre_key),
            signed_pre_key_id: device.signed_pre_key_id,
            signed_pre_key_signature: device.signed_pre_key_signature.to_vec(),
            adv_secret_key: device.adv_secret_key.to_vec(),
            account: device.account.as_ref().map(AdvSignedDeviceIdentity::encode_to_vec),
            push_name: device.push_name.clone(),
            app_version_primary: device.app_version_primary,
            app_version_secondary: device.app_version_secondary,
            app_version_tertiary: device.app_version_tertiary,
            app_version_last_fetched_ms: device.app_version_last_fetched_ms,
            edge_routing_info: device.edge_routing_info.clone(),
            props_hash: device.props_hash.clone(),
        }
    }
}

#[async_trait]
impl DeviceStore for RusqliteStore {
    async fn save(&self, device: &CoreDevice) -> StoreResult<()> {
        let row = SerializedDeviceRow::from_core(self.device_slot(), device);
        self.write_query(move |conn: &mut Connection| {
            conn.execute(
                "INSERT OR REPLACE INTO device (
                    id, lid, pn, registration_id, noise_key, identity_key,
                    signed_pre_key, signed_pre_key_id, signed_pre_key_signature,
                    adv_secret_key, account, push_name, app_version_primary,
                    app_version_secondary, app_version_tertiary, app_version_last_fetched_ms,
                    edge_routing_info, props_hash
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                params![
                    row.slot,
                    row.lid,
                    row.pn,
                    row.registration_id,
                    row.noise_key,
                    row.identity_key,
                    row.signed_pre_key,
                    row.signed_pre_key_id,
                    row.signed_pre_key_signature,
                    row.adv_secret_key,
                    row.account,
                    row.push_name,
                    row.app_version_primary,
                    row.app_version_secondary,
                    row.app_version_tertiary,
                    row.app_version_last_fetched_ms,
                    row.edge_routing_info,
                    row.props_hash,
                ],
            )
            .map(|_| ())
            .map_err(db_err)
        })
        .await
    }

    async fn load(&self) -> StoreResult<Option<CoreDevice>> {
        let slot = self.device_slot();
        self.read_query(move |conn: &Connection| {
            optional_row(conn.query_row(
                "SELECT
                    lid, pn, registration_id, noise_key, identity_key,
                    signed_pre_key, signed_pre_key_id, signed_pre_key_signature,
                    adv_secret_key, account, push_name, app_version_primary,
                    app_version_secondary, app_version_tertiary, app_version_last_fetched_ms,
                    edge_routing_info, props_hash
                 FROM device WHERE id = ?1",
                params![slot],
                hydrate_device_row,
            ))
        })
        .await
    }

    async fn exists(&self) -> StoreResult<bool> {
        let slot = self.device_slot();
        self.read_query(move |conn: &Connection| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM device WHERE id = ?1)",
                params![slot],
                |row| row.get::<_, bool>(0),
            )
            .map_err(db_err)
        })
        .await
    }

    async fn create(&self) -> StoreResult<i32> {
        Ok(self.device_slot())
    }

    async fn snapshot_db(&self, name: &str, extra_content: Option<&[u8]>) -> StoreResult<()> {
        let live_db = self.db_path_arc();
        let target_db = format!("{live_db}.snapshot.{name}");
        let sidecar_bytes = extra_content.map(<[u8]>::to_vec);

        self.write_query(move |conn: &mut Connection| {
            // Flush committed WAL frames into the primary database file while holding
            // the exclusive writer lock so the copied file reflects all prior commits.
            let blocked_readers: i64 = conn
                .query_row("PRAGMA wal_checkpoint(FULL)", [], |row| row.get(0))
                .map_err(db_err)?;
            if blocked_readers != 0 {
                tracing::warn!(
                    snapshot_target = %target_db,
                    "SQLite WAL FULL checkpoint reported active readers during WhatsApp session snapshot"
                );
            }

            std::fs::copy(&*live_db, &target_db).map_err(db_err)?;
            if let Some(payload) = sidecar_bytes {
                let sidecar_file = format!("{target_db}.extra");
                std::fs::write(&sidecar_file, payload).map_err(db_err)?;
            }
            Ok(())
        })
        .await
    }
}
