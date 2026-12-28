use super::*;
use crate::api::reply::failure;

impl Store<'_> {
    pub(super) fn init(&self) -> Read<()> {
        self.lock()?.execute_batch("
            CREATE TABLE IF NOT EXISTS teams_archive_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS teams_chat_access(chat_id TEXT PRIMARY KEY,available INTEGER NOT NULL,generation INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS source_lifecycle(source TEXT PRIMARY KEY, revision INTEGER NOT NULL DEFAULT 0, revoked_at TEXT);
            CREATE TABLE IF NOT EXISTS source_message_revocations(source TEXT NOT NULL,message_id TEXT NOT NULL,revoked_at TEXT NOT NULL,PRIMARY KEY(source,message_id));
            CREATE TABLE IF NOT EXISTS teams_direct_replies(request_id TEXT PRIMARY KEY,chat_id TEXT NOT NULL,fingerprint TEXT NOT NULL,state TEXT NOT NULL,error TEXT);
        ").map_err(failure)
    }
}

fn generation(db: Option<&Connection>, chat: &str) -> Read<i64> {
    if let Some(db) = db
        && has_table(db, "teams_chat_access")?
        && db
            .column_exists(None, "teams_chat_access", "generation")
            .map_err(failure)?
    {
        return db
            .query_row(
                "SELECT generation FROM teams_chat_access WHERE chat_id=?",
                [chat],
                |r| r.get(0),
            )
            .optional()
            .map(|v| v.unwrap_or(0))
            .map_err(failure);
    }
    Ok(0)
}

pub(super) fn stamp(local: &Connection, old: Option<&Connection>, chat: &str) -> Read<[i64; 4]> {
    Ok([
        generation(Some(local), chat)?,
        generation(old, chat)?,
        messages::revision(Some(local), Some(chat))?,
        messages::revision(old, Some(chat))?,
    ])
}

pub(super) fn deny(local: &Connection, chat: &str) -> Read<()> {
    let tx = local.unchecked_transaction().map_err(failure)?;
    tx.execute(
        "INSERT INTO teams_chat_access VALUES(?,0,1)
        ON CONFLICT(chat_id) DO UPDATE SET available=0,generation=generation+1",
        [chat],
    )
    .map_err(failure)?;
    invalidate(&tx, chat)?;
    tx.commit().map_err(failure)
}

fn invalidate(db: &Connection, chat: &str) -> Read<()> {
    db.execute(
        "INSERT INTO source_lifecycle(source,revision) VALUES(?,1)
        ON CONFLICT(source) DO UPDATE SET revision=revision+1",
        [format!("teams:{chat}")],
    )
    .map_err(failure)?;
    Ok(())
}

pub(super) fn restore(local: &Connection, chat: &str, expected: i64) -> Read<()> {
    if generation(Some(local), chat)? != expected {
        return Err(error(409, "Teams 访问状态已变化，请重新读取"));
    }
    local
        .execute(
            "UPDATE teams_chat_access SET available=1 WHERE chat_id=? AND generation=?",
            rusqlite::params![chat, expected],
        )
        .map_err(failure)?;
    Ok(())
}

pub(super) fn withdraw(local: &Connection, chat: &str, mid: &str) -> Read<()> {
    let tx = local.unchecked_transaction().map_err(failure)?;
    let added = tx
        .execute(
            "INSERT OR IGNORE INTO source_message_revocations VALUES(?,?,?)",
            [format!("teams:{chat}"), format!("{chat}:{mid}"), now()],
        )
        .map_err(failure)?;
    if added == 1 {
        invalidate(&tx, chat)?;
    }
    tx.commit().map_err(failure)
}
