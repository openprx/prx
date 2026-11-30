//! Every rf account a named agent has been bound to, so its purge erases
//! the bridge data of an account the agent no longer names. A row is
//! written before and after each management write of the agent and removed
//! when the agent's purge completes; the account id is kept as configured,
//! because the bridge erase derives its file paths and data key from it.

use super::SqliteMemory;
use rusqlite::params;

pub(super) fn init_schema(conn: &rusqlite::Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_rf_accounts (
            workspace_id TEXT NOT NULL
                CHECK(length(CAST(workspace_id AS BLOB)) <= 4096 AND instr(CAST(workspace_id AS BLOB), x'00') = 0),
            agent_key TEXT NOT NULL
                CHECK(agent_key GLOB 'n:?*' AND length(CAST(agent_key AS BLOB)) <= 66
                      AND instr(CAST(agent_key AS BLOB), x'00') = 0),
            account_id TEXT NOT NULL
                CHECK(length(CAST(account_id AS BLOB)) BETWEEN 1 AND 1024
                      AND instr(CAST(account_id AS BLOB), x'00') = 0),
            PRIMARY KEY (workspace_id, agent_key, account_id)
        ) STRICT;",
    )?;
    Ok(())
}

pub(super) fn record(
    memory: &SqliteMemory,
    workspace_id: &str,
    agent_key: &str,
    account_id: &str,
) -> anyhow::Result<()> {
    memory.pool.write().execute(
        "INSERT INTO agent_rf_accounts(workspace_id, agent_key, account_id) VALUES (?1, ?2, ?3)
         ON CONFLICT(workspace_id, agent_key, account_id) DO NOTHING",
        params![workspace_id, agent_key, account_id],
    )?;
    Ok(())
}

pub(super) fn accounts(memory: &SqliteMemory, workspace_id: &str, agent_key: &str) -> anyhow::Result<Vec<String>> {
    let reader = memory.pool.read()?;
    let conn = reader.connection()?;
    let mut stmt = conn.prepare(
        "SELECT account_id FROM agent_rf_accounts WHERE workspace_id = ?1 AND agent_key = ?2 ORDER BY account_id",
    )?;
    Ok(stmt
        .query_map(params![workspace_id, agent_key], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(super) fn forget(memory: &SqliteMemory, workspace_id: &str, agent_key: &str) -> anyhow::Result<()> {
    memory.pool.write().execute(
        "DELETE FROM agent_rf_accounts WHERE workspace_id = ?1 AND agent_key = ?2",
        params![workspace_id, agent_key],
    )?;
    Ok(())
}
