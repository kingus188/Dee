use crate::{personal, tasks};
use chrono::Utc;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

pub fn init_schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;
    CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS conversations(
      id INTEGER PRIMARY KEY,title TEXT NOT NULL, created_at TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active',
      archived_at TEXT, removed INTEGER NOT NULL DEFAULT 0, fork_of INTEGER,fork_at INTEGER,
      notes TEXT NOT NULL DEFAULT '{\"todos\":[],\"memos\":[]}' );
    CREATE TABLE IF NOT EXISTS entries(id INTEGER PRIMARY KEY,conversation_id INTEGER NOT NULL REFERENCES conversations(id),
      kind TEXT NOT NULL, text TEXT NOT NULL, at INTEGER NOT NULL, extra TEXT NOT NULL DEFAULT '{}');
    CREATE INDEX IF NOT EXISTS conversation_entries ON entries(conversation_id,id);
    CREATE TABLE IF NOT EXISTS submissions(id INTEGER PRIMARY KEY REFERENCES entries(id),conversation_id INTEGER NOT NULL,
      request_id TEXT,state TEXT NOT NULL,UNIQUE(conversation_id,request_id));
    DROP INDEX IF EXISTS active_turn;
    CREATE UNIQUE INDEX IF NOT EXISTS placed_turn ON submissions(conversation_id) WHERE state='placed';
    CREATE INDEX IF NOT EXISTS pending_turn ON submissions(conversation_id,state);
    ")?;
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('conversations') WHERE name='channel')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute_batch(
            "ALTER TABLE conversations ADD COLUMN channel TEXT NOT NULL DEFAULT 'web'",
        )?;
    }
    personal::init(db)
}
pub fn init(db: &Connection) -> rusqlite::Result<i64> {
    init_schema(db)?;
    db.execute_batch("BEGIN IMMEDIATE;
    INSERT INTO entries(conversation_id,kind,text,at) SELECT conversation_id,'assistant','服务重启，上一轮执行结果未确认，请核对后继续。',unixepoch()*1000 FROM submissions WHERE state='placed';
    UPDATE submissions SET state='unanswered' WHERE state='placed';
    INSERT INTO settings VALUES('boots',1) ON CONFLICT(key) DO UPDATE SET value=value+1;
    COMMIT;")?;
    tasks::init(db)?;
    crate::history::init(db)?;
    crate::materials::init(db)?;
    crate::peers::init(db)?;
    db.query_row(
        "SELECT CAST(value AS INTEGER) FROM settings WHERE key='boots'",
        [],
        |r| r.get(0),
    )
}
pub(super) fn item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut value = json!({"id":row.get::<_,i64>("id")?,"title":row.get::<_,String>("title")?,
        "createdAt":row.get::<_,String>("created_at")?,"status":row.get::<_,String>("status")?,
        "archivedAt":row.get::<_,Option<String>>("archived_at")?,"channel":row.get::<_,String>("channel")?});
    if let Some(parent) = row.get::<_, Option<i64>>("fork_of")? {
        value["forkOf"] = parent.into();
        value["forkAtEntry"] = row.get::<_, i64>("fork_at")?.into();
    }
    Ok(value)
}
pub(super) fn conversation(db: &Connection, id: i64) -> rusqlite::Result<Value> {
    db.query_row(
        "SELECT * FROM conversations WHERE id=? AND removed=0",
        [id],
        item,
    )
}
pub(crate) fn entries(db: &Connection, id: i64, for_model: bool) -> rusqlite::Result<Vec<Value>> {
    // Tool calls and their results belong to the live turn. Old tool grants can be revoked.
    let mut q = db.prepare(if for_model {
        "SELECT id,kind,text,at,extra FROM entries WHERE conversation_id=?1
         AND kind IN ('user','assistant') AND json_type(extra,'$.toolCalls') IS NULL
         AND NOT EXISTS (SELECT 1 FROM source_message_revocations WHERE source='conv:'||?1
           AND message_id IN (cast(entries.id AS TEXT),'web:'||?1||':'||entries.id))
         ORDER BY id"
    } else {
        "SELECT id,kind,text,at,extra FROM entries WHERE conversation_id=? ORDER BY id"
    })?;
    q.query_map([id], |row| {
        let mut v: Value = serde_json::from_str(&row.get::<_, String>(4)?)
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        v["id"] = row.get::<_, i64>(0)?.into();
        v["kind"] = row.get::<_, String>(1)?.into();
        v["text"] = row.get::<_, String>(2)?.into();
        v["timestamp"] = row.get::<_, i64>(3)?.into();
        Ok(v)
    })?
    .collect()
}
pub(crate) fn add(
    db: &Connection,
    id: i64,
    kind: &str,
    text: &str,
    extra: Value,
) -> rusqlite::Result<i64> {
    db.execute(
        "INSERT INTO entries(conversation_id,kind,text,at,extra) VALUES(?,?,?,?,?)",
        params![
            id,
            kind,
            text,
            Utc::now().timestamp_millis(),
            extra.to_string()
        ],
    )?;
    Ok(db.last_insert_rowid())
}
pub(super) fn pending(db: &Connection, id: i64) -> rusqlite::Result<(bool, i64)> {
    db.query_row("SELECT count(*)>0,count(*) FILTER(WHERE state='queued') FROM submissions WHERE conversation_id=? AND state IN ('queued','placed')",[id],|r|Ok((r.get(0)?,r.get(1)?)))
}
pub(super) fn notes(db: &Connection, id: i64) -> rusqlite::Result<Value> {
    let raw: String = db.query_row("SELECT notes FROM conversations WHERE id=?", [id], |r| {
        r.get(0)
    })?;
    serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)
}
