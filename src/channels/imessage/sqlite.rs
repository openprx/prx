//! macOS `~/Library/Messages/chat.db` read-only SQLite poller and `IMessageChannel`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use rusqlite::{Connection, OpenFlags};
use tokio::sync::mpsc;

use super::applescript::dispatch_imessage_applescript;
use crate::channels::activity::LivenessModel;
use crate::channels::traits::{Channel, ChannelMessage, ChatKind, SendMessage};

const DEFAULT_POLL_SECS: u64 = 3;
const LIVENESS_GRACE_SECS: u64 = 30;
const BATCH_FETCH_LIMIT: i64 = 20;

type InboundDbRow = (i64, String, String);

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn messages_database_path() -> Option<PathBuf> {
    crate::config::user_home_dir().map(|home| home.join("Library/Messages/chat.db"))
}

fn open_readonly_chat_db(db_path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Ok(Connection::open_with_flags(db_path, flags)?)
}

fn query_latest_inbound_rowid(conn: &Connection) -> Result<i64> {
    let mut stmt = conn.prepare("SELECT MAX(ROWID) FROM message WHERE is_from_me = 0")?;
    let max_id: Option<i64> = stmt.query_row([], |row| row.get(0))?;
    Ok(max_id.unwrap_or(0))
}

fn query_inbound_rows_since(conn: &Connection, watermark_rowid: i64) -> Result<Vec<InboundDbRow>> {
    let mut stmt = conn.prepare(
        "SELECT m.ROWID, h.id, m.text \
         FROM message m \
         JOIN handle h ON m.handle_id = h.ROWID \
         WHERE m.ROWID > ?1 \
           AND m.is_from_me = 0 \
           AND m.text IS NOT NULL \
         ORDER BY m.ROWID ASC \
         LIMIT ?2",
    )?;
    let mapped = stmt.query_map([watermark_rowid, BATCH_FETCH_LIMIT], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let collected = mapped.collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(collected)
}

/// macOS iMessage channel adapter reading `~/Library/Messages/chat.db` and sending via `osascript`.
#[derive(Clone)]
pub struct IMessageChannel {
    permitted_contacts: Vec<String>,
    poll_cadence_secs: u64,
}

impl IMessageChannel {
    /// Create an iMessage adapter with the configured contact allowlist.
    #[must_use]
    pub const fn new(allowed_contacts: Vec<String>) -> Self {
        Self {
            permitted_contacts: allowed_contacts,
            poll_cadence_secs: DEFAULT_POLL_SECS,
        }
    }

    fn allows_contact(&self, sender_handle: &str) -> bool {
        self.permitted_contacts
            .iter()
            .any(|entry| entry == "*" || entry.eq_ignore_ascii_case(sender_handle))
    }
}

#[async_trait]
impl Channel for IMessageChannel {
    fn name(&self) -> &str {
        "imessage"
    }

    fn liveness_expectation(&self) -> LivenessModel {
        let budget = self
            .poll_cadence_secs
            .saturating_add(LIVENESS_GRACE_SECS)
            .max(LIVENESS_GRACE_SECS);
        LivenessModel::Bounded(Duration::from_secs(budget))
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        dispatch_imessage_applescript(&message.recipient, &message.content).await
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        tracing::info!("iMessage adapter starting local chat.db poll loop");

        let db_file = messages_database_path()
            .ok_or_else(|| anyhow!("Unable to resolve user home directory for Messages chat.db"))?;
        if !db_file.exists() {
            bail!(
                "Messages database missing at {} (verify Messages.app configuration and Full Disk Access)",
                db_file.display()
            );
        }

        let (mut db_conn, mut watermark_rowid) =
            crate::runtime::blocking::spawn_blocking(move || -> Result<(Connection, i64)> {
                let conn = open_readonly_chat_db(&db_file)?;
                let baseline = query_latest_inbound_rowid(&conn)?;
                Ok((conn, baseline))
            })
            .await??;

        loop {
            tokio::time::sleep(Duration::from_secs(self.poll_cadence_secs)).await;

            let cursor = watermark_rowid;
            let (returned_conn, batch_outcome) =
                crate::runtime::blocking::spawn_blocking(move || -> (Connection, Result<Vec<InboundDbRow>>) {
                    let rows = query_inbound_rows_since(&db_conn, cursor);
                    (db_conn, rows)
                })
                .await
                .map_err(|err| anyhow!("iMessage SQLite worker failed to join: {err}"))?;

            db_conn = returned_conn;
            crate::channels::activity::record_upstream(self.name());

            let rows = match batch_outcome {
                Ok(batch) => batch,
                Err(err) => {
                    tracing::warn!("iMessage chat.db query failed: {err}");
                    continue;
                }
            };

            for (rowid, handle_id, body_text) in rows {
                if rowid > watermark_rowid {
                    watermark_rowid = rowid;
                }
                if !self.allows_contact(&handle_id) || body_text.trim().is_empty() {
                    continue;
                }

                let inbound = ChannelMessage {
                    id: rowid.to_string(),
                    sender: handle_id.clone(),
                    reply_target: handle_id,
                    content: body_text,
                    channel: "imessage".to_owned(),
                    timestamp: current_unix_secs(),
                    chat_kind: ChatKind::Dm,
                    ..ChannelMessage::default()
                };

                if tx.send(inbound).await.is_err() {
                    return Ok(());
                }
            }
        }
    }

    async fn health_check(&self) -> bool {
        cfg!(target_os = "macos") && messages_database_path().is_some_and(|p| p.exists())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn seed_messages_fixture() -> (TempDir, PathBuf) {
        let temp = tempfile::tempdir().expect("test: create temp dir");
        let db_file = temp.path().join("chat.db");
        let conn = Connection::open(&db_file).expect("test: open fixture sqlite");
        conn.execute_batch(
            "CREATE TABLE handle (
                ROWID INTEGER PRIMARY KEY,
                id TEXT NOT NULL
            );
            CREATE TABLE message (
                ROWID INTEGER PRIMARY KEY,
                handle_id INTEGER,
                text TEXT,
                is_from_me INTEGER DEFAULT 0
            );",
        )
        .expect("test: initialize fixture schema");
        (temp, db_file)
    }

    #[test]
    fn contact_allowlist_supports_case_insensitive_handles_wildcard_and_empty_deny() {
        let empty = IMessageChannel::new(Vec::new());
        assert_eq!(empty.name(), "imessage");
        assert!(!empty.allows_contact("+15550001111"));

        let specific = IMessageChannel::new(vec![
            "+15550001111".to_owned(),
            "Operator@Example.com".to_owned(),
            "  literal_space  ".to_owned(),
        ]);
        assert!(specific.allows_contact("+15550001111"));
        assert!(specific.allows_contact("operator@example.com"));
        assert!(specific.allows_contact("OPERATOR@EXAMPLE.COM"));
        assert!(specific.allows_contact("  literal_space  "));
        assert!(!specific.allows_contact("literal_space"));
        assert!(!specific.allows_contact("+15559999999"));

        let wildcard = IMessageChannel::new(vec!["+15550001111".to_owned(), "*".to_owned()]);
        assert!(wildcard.allows_contact("unlisted@example.org"));
    }

    #[test]
    fn sqlite_queries_track_max_inbound_rowid_and_filter_outbound_or_null_rows() {
        let (_dir, db_file) = seed_messages_fixture();
        {
            let conn = Connection::open(&db_file).expect("test: open writable fixture");
            assert_eq!(
                query_latest_inbound_rowid(&conn).expect("test: empty max rowid"),
                0,
                "empty message table must report baseline rowid 0"
            );

            conn.execute("INSERT INTO handle (ROWID, id) VALUES (1, '+15551112222')", [])
                .expect("test: insert handle 1");
            conn.execute("INSERT INTO handle (ROWID, id) VALUES (2, 'prx_user@example.com')", [])
                .expect("test: insert handle 2");

            conn.execute(
                "INSERT INTO message (ROWID, handle_id, text, is_from_me) VALUES (30, 2, 'third', 0)",
                [],
            )
            .expect("test: insert row 30");
            conn.execute(
                "INSERT INTO message (ROWID, handle_id, text, is_from_me) VALUES (10, 1, 'first 🦀', 0)",
                [],
            )
            .expect("test: insert row 10");
            conn.execute(
                "INSERT INTO message (ROWID, handle_id, text, is_from_me) VALUES (20, 1, NULL, 0)",
                [],
            )
            .expect("test: insert null-text row 20");
            conn.execute(
                "INSERT INTO message (ROWID, handle_id, text, is_from_me) VALUES (40, 1, 'outbound', 1)",
                [],
            )
            .expect("test: insert outbound row 40");
        }

        let ro_conn = open_readonly_chat_db(&db_file).expect("test: open readonly db");
        assert_eq!(
            query_latest_inbound_rowid(&ro_conn).expect("test: max inbound rowid"),
            30,
            "is_from_me=1 rows must not advance inbound max ROWID"
        );

        let all_inbound = query_inbound_rows_since(&ro_conn, 0).expect("test: query since 0");
        assert_eq!(
            all_inbound,
            vec![
                (10, "+15551112222".to_owned(), "first 🦀".to_owned()),
                (30, "prx_user@example.com".to_owned(), "third".to_owned()),
            ],
            "inbound rows must be ordered ascending by ROWID and exclude NULL or outbound rows"
        );

        let after_ten = query_inbound_rows_since(&ro_conn, 10).expect("test: query since 10");
        assert_eq!(after_ten.len(), 1);
        assert_eq!(after_ten.first().map(|r| r.0), Some(30));
    }

    #[test]
    fn sqlite_batch_query_caps_results_at_twenty_rows() {
        let (_dir, db_file) = seed_messages_fixture();
        {
            let conn = Connection::open(&db_file).expect("test: open writable fixture");
            conn.execute("INSERT INTO handle (ROWID, id) VALUES (1, '+15551112222')", [])
                .expect("test: insert handle");
            for idx in 1..=25_i64 {
                conn.execute(
                    "INSERT INTO message (ROWID, handle_id, text, is_from_me) VALUES (?1, 1, ?2, 0)",
                    rusqlite::params![idx, format!("row-{idx}")],
                )
                .expect("test: insert batch row");
            }
        }

        let ro_conn = open_readonly_chat_db(&db_file).expect("test: open readonly db");
        let rows = query_inbound_rows_since(&ro_conn, 0).expect("test: fetch capped batch");
        assert_eq!(rows.len(), 20, "poll batch must cap at 20 rows");
        assert_eq!(rows.first().map(|r| r.0), Some(1));
        assert_eq!(rows.last().map(|r| r.0), Some(20));
    }
}
