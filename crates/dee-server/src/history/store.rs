use super::*;
use episodes::{bound, iso};
use rusqlite::Result as Sql;

pub(super) fn init(db: &Connection) -> Sql<()> {
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS episodes(
            id TEXT PRIMARY KEY,source TEXT NOT NULL,label TEXT NOT NULL,channel TEXT NOT NULL,
            level INTEGER NOT NULL DEFAULT 0,period_start TEXT NOT NULL,period_end TEXT NOT NULL,
            summary TEXT NOT NULL,open_items TEXT NOT NULL DEFAULT '[]',
            created_at TEXT NOT NULL,last_used_at TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS episodes_source ON episodes(source,level,period_start);
        CREATE INDEX IF NOT EXISTS episodes_recent ON episodes(period_end DESC,id ASC);
        CREATE TABLE IF NOT EXISTS episode_cursors(source TEXT PRIMARY KEY,cursor TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS episode_reads(
            episode_id TEXT NOT NULL,revision INTEGER NOT NULL,caller_id INTEGER NOT NULL,
            task_id INTEGER NOT NULL,call_id TEXT NOT NULL,observed_at TEXT NOT NULL,
            PRIMARY KEY(episode_id,revision,caller_id,task_id,call_id));
        CREATE TRIGGER IF NOT EXISTS episode_reads_cleanup AFTER DELETE ON episodes
        BEGIN DELETE FROM episode_reads WHERE episode_id=OLD.id; END;",
    )?;
    for (name, definition) in [
        ("source_revision", "INTEGER NOT NULL DEFAULT 0"),
        ("message_ids", "TEXT NOT NULL DEFAULT '[]'"),
        ("source_time_verified", "INTEGER NOT NULL DEFAULT 0"),
        ("last_exposed_at", "TEXT"),
        ("last_read_at", "TEXT"),
        ("read_retired_through", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !tx.column_exists(None, "episodes", name)? {
            tx.execute_batch(&format!(
                "ALTER TABLE episodes ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    // Removal is permanent even if a later import reuses the conversation ID.
    tx.execute_batch(
        "
        CREATE TRIGGER IF NOT EXISTS episode_removed AFTER UPDATE OF removed ON conversations
        WHEN NEW.removed!=0 AND OLD.removed=0 AND OLD.channel='web'
        BEGIN
            INSERT INTO source_lifecycle VALUES('conv:'||OLD.id,1,strftime('%FT%H:%M:%fZ','now'))
            ON CONFLICT(source) DO UPDATE SET revision=revision+1,revoked_at=excluded.revoked_at
            WHERE revoked_at IS NULL;
            DELETE FROM episodes WHERE source='conv:'||OLD.id;
            DELETE FROM episode_cursors WHERE source='conv:'||OLD.id;
        END;",
    )?;
    for event in ["UPDATE", "DELETE"] {
        tx.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS episode_entry_{event} AFTER {event} ON entries
            WHEN OLD.kind IN ('user','assistant') AND EXISTS(SELECT 1 FROM conversations WHERE id=OLD.conversation_id AND channel='web')
            BEGIN
                INSERT INTO source_lifecycle(source,revision) VALUES('conv:'||OLD.conversation_id,1)
                ON CONFLICT(source) DO UPDATE SET revision=revision+1;
                DELETE FROM episode_cursors WHERE source='conv:'||OLD.conversation_id;
            END;"))?;
    }
    tx.commit()
}

#[derive(PartialEq)]
pub(super) struct Episode {
    pub id: String,
    pub cid: i64,
    pub revision: i64,
    pub label: String,
    pub level: i64,
    pub start: String,
    pub end: String,
    pub recorded: Option<String>,
    pub verified: bool,
    pub summary: String,
    pub items: Vec<String>,
    pub ids: Vec<String>,
}

impl Episode {
    pub fn expose(&self, db: &Connection) -> Sql<()> {
        db.execute(
            "UPDATE episodes SET last_exposed_at=? WHERE id=?",
            params![crate::clock::now(), self.id],
        )?;
        Ok(())
    }

    pub fn insert(&self, db: &Connection) -> Sql<()> {
        let now = crate::clock::now();
        db.execute("INSERT INTO episodes(id,source,label,channel,level,period_start,period_end,
            summary,open_items,created_at,last_used_at,source_revision,message_ids,source_time_verified)
            VALUES(?,?,?,'web',?,?,?,?,?,?9,?9,?10,?11,?12)",
            params![self.id,format!("conv:{}",self.cid),self.label,self.level,self.start,self.end,
                self.summary,json!(self.items).to_string(),now,self.revision,json!(self.ids).to_string(),self.verified])?;
        Ok(())
    }
}

// Validate every locator, not just the first eight returned as tool arguments.
pub(super) fn original(db: &Connection, c: &Conversation, id: &str) -> Sql<Option<Message>> {
    let raw = id.strip_prefix(&format!("web:{}:", c.id)).unwrap_or(id);
    let Ok(eid) = positive(raw) else {
        return Ok(None);
    };
    let mut out = None;
    page(db, c, eid + 1, Some(eid), 1, |m| {
        out = m;
        true
    })?;
    Ok(out)
}

pub(super) fn get(db: &Connection, id: &str) -> Sql<Option<Episode>> {
    let mut q = db.prepare_cached(
        "SELECT source,source_revision,label,level,period_start,period_end,created_at,
        source_time_verified,summary,open_items,message_ids FROM episodes
        WHERE id=? AND channel='web' AND level IN (0,1) AND length(id) BETWEEN 1 AND 128
        AND octet_length(summary)<=8192 AND octet_length(open_items)<=8192
        AND octet_length(label)<=4096 AND octet_length(message_ids)<=65536",
    )?;
    let mut rows = q.query([id])?;
    let Some(r) = rows.next()? else {
        return Ok(None);
    };
    let source: String = r.get(0)?;
    let Some(cid) = source.strip_prefix("conv:").and_then(|s| positive(s).ok()) else {
        return Ok(None);
    };
    let Some(c) = conversation(db, cid)? else {
        return Ok(None);
    };
    if r.get::<_, i64>(1)? != c.revision {
        return Ok(None);
    }
    let array = |i: usize| -> Sql<Option<Vec<String>>> {
        Ok(serde_json::from_str(&r.get::<_, String>(i)?).ok())
    };
    let (Some(items), Some(ids)) = (array(9)?, array(10)?) else {
        return Ok(None);
    };
    let time = |i: usize| -> Sql<Option<String>> {
        Ok(bound(&json!(r.get::<_, String>(i)?))
            .ok()
            .flatten()
            .and_then(iso))
    };
    let (Some(start), Some(end)) = (time(4)?, time(5)?) else {
        return Ok(None);
    };
    let e = Episode {
        id: id.into(),
        cid,
        revision: c.revision,
        label: r.get(2)?,
        level: r.get(3)?,
        start,
        end,
        recorded: time(6)?,
        verified: r.get::<_, i64>(7)? == 1,
        summary: r.get(8)?,
        items,
        ids,
    };
    if e.start > e.end
        || e.ids.is_empty()
        || e.ids.len() > 1000
        || e.items.len() > 8
        || e.summary.trim().is_empty()
        || e.summary.chars().count() > 800
        || e.items
            .iter()
            .any(|s| s.trim().is_empty() || s.chars().count() > 120)
        || privacy::sensitive(&[id, &e.label, &e.summary, &e.items.join("\n")].join("\n"))
    {
        return Ok(None);
    }
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    for mid in &e.ids {
        let Some(m) = original(db, &c, mid)? else {
            return Ok(None);
        };
        lo = lo.min(m.at);
        hi = hi.max(m.at);
    }
    if e.verified && (iso(lo).as_ref() != Some(&e.start) || iso(hi).as_ref() != Some(&e.end)) {
        return Ok(None);
    }
    Ok(Some(e))
}

// runtime::turn writes this exact call while holding the connection lock. A direct
// tool invocation without that durable identity must not renew retention.
pub(super) fn evidence(db: &Connection, e: &Episode, caller: i64, args: &Value) -> Sql<Value> {
    let mut out = json!({"kind":"explicit_read","status":"unverified"});
    let pending=db.query_row("SELECT s.id, a.extra, p.read_retired_through FROM submissions s
        JOIN entries a ON a.id=(SELECT max(id) FROM entries WHERE conversation_id=s.conversation_id)
        JOIN episodes p ON p.id=? WHERE s.conversation_id=? AND s.state='placed' AND a.kind='assistant'
        AND a.text='' AND octet_length(a.extra)<=4096",params![e.id,caller],
        |r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?))).optional()?;
    let Some((task, raw, retired)) = pending else {
        return Ok(out);
    };
    let Ok(extra) = serde_json::from_str::<Value>(&raw) else {
        return Ok(out);
    };
    let Some(call) = extra["toolCalls"][0]["id"].as_str() else {
        return Ok(out);
    };
    if !(1..=MAX).contains(&task)
        || !(1..=256).contains(&call.len())
        || extra != json!({"turn":task,"toolCalls":[{"id":call,"name":"read_episode","args":args}]})
    {
        return Ok(out);
    }
    out["status"] = json!("outside_window");
    if task <= retired {
        return Ok(out);
    }
    let now = crate::clock::now();
    let fresh = db.execute(
        "INSERT OR IGNORE INTO episode_reads VALUES(?,?,?,?,?,?)",
        params![e.id, e.revision, caller, task, call, now],
    )? == 1;
    if fresh {
        let cutoff=db.query_row("SELECT task_id FROM episode_reads WHERE episode_id=? ORDER BY task_id DESC LIMIT 1 OFFSET 256",
            [&e.id],|r|r.get::<_,i64>(0)).optional()?;
        if let Some(n) = cutoff {
            db.execute(
                "UPDATE episodes SET read_retired_through=max(read_retired_through,?) WHERE id=?",
                params![n, e.id],
            )?;
            db.execute(
                "DELETE FROM episode_reads WHERE episode_id=? AND task_id<=?",
                params![e.id, n],
            )?;
            if task <= n {
                return Ok(out);
            }
        }
        db.execute(
            "UPDATE episodes SET last_read_at=max(coalesce(last_read_at,?1),?1) WHERE id=?2",
            params![now, e.id],
        )?;
    }
    let observed:String=db.query_row("SELECT observed_at FROM episode_reads WHERE episode_id=? AND revision=? AND caller_id=? AND task_id=? AND call_id=?",
        params![e.id,e.revision,caller,task,call],|r|r.get(0))?;
    Ok(
        json!({"kind":"explicit_read","status":if fresh{"recorded"}else{"replayed"},"observedAt":observed}),
    )
}
