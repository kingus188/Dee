use super::*;
use rusqlite::params;

pub(super) fn init(store: &Store<'_>) -> Read<()> {
    store.init()?;
    store.lock()?.execute_batch("
        CREATE TABLE IF NOT EXISTS teams_triage_settings(id INTEGER PRIMARY KEY CHECK(id=1),value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS teams_triage_actions(message_id TEXT PRIMARY KEY,revision INTEGER NOT NULL,state TEXT NOT NULL,until_at INTEGER,task_id TEXT);
        CREATE TABLE IF NOT EXISTS teams_triage_candidates(
            id TEXT PRIMARY KEY,chat TEXT NOT NULL,mid TEXT NOT NULL,created INTEGER NOT NULL,
            scope TEXT NOT NULL,stamp TEXT NOT NULL,digest TEXT NOT NULL,item TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS teams_candidate_chat ON teams_triage_candidates(chat);
        CREATE TABLE IF NOT EXISTS teams_triage_sync(scope TEXT PRIMARY KEY,success TEXT NOT NULL);
    ").map_err(failure)?;
    archive::init(&*store.lock()?)?;
    digest::init(&*store.lock()?)
}

fn available(db: &Connection, old: Option<&Connection>, chat: &str, mid: &str) -> Read<bool> {
    Ok(messages::permitted(Some(db), chat, Some(mid))?
        && messages::permitted(old, chat, Some(mid))?)
}

pub(super) fn replace(
    db: &Connection,
    old: Option<&Connection>,
    scope: &str,
    me: &str,
    chat: &Value,
    rules: &Rules,
    messages: &[Value],
) -> Read<()> {
    let cid = id(&chat["id"])?;
    let stamp = access::stamp(db, old, cid)?;
    let tx = db.unchecked_transaction().map_err(failure)?;
    access::restore(&tx, cid, stamp[0])?;
    tx.execute("DELETE FROM teams_triage_candidates WHERE chat=?", [cid])
        .map_err(failure)?;
    let now = Utc::now().timestamp_millis();
    let mut replied = 0;
    for v in messages {
        if v["from"]["user"]["id"] == me && v["messageType"] == "message" && !messages::deleted(v) {
            let mid = id(&v["id"])?;
            let at = timestamp(&v["createdDateTime"])?.timestamp_millis();
            if at <= now
                && available(&tx, old, cid, mid)?
                && !automatic(&tx, old, &format!("{cid}:{mid}"))?
            {
                replied = replied.max(at);
            }
        }
    }
    for v in messages {
        let mid = id(&v["id"])?;
        if messages::deleted(v) || !available(&tx, old, cid, mid)? {
            continue;
        }
        let at = timestamp(&v["createdDateTime"])?.timestamp_millis();
        if !(now - DAY..=now).contains(&at) || at < replied {
            continue;
        }
        if let Some(item) = classify::suggestion(rules, chat, me, v, stamp)? {
            tx.execute(
                "INSERT INTO teams_triage_candidates VALUES(?,?,?,?,?,?,?,?)",
                params![
                    text(&item["id"]),
                    cid,
                    mid,
                    at,
                    scope,
                    json!(stamp).to_string(),
                    classify::digest(v),
                    item.to_string()
                ],
            )
            .map_err(failure)?;
        }
    }
    tx.commit().map_err(failure)
}

fn automatic(local: &Connection, old: Option<&Connection>, source: &str) -> Read<bool> {
    if actions::is_auto_reply(local, source).map_err(failure)? {
        return Ok(true);
    }
    let Some(db) = old else { return Ok(false) };
    for (table, sql) in [
        (
            "teams_auto_replies",
            "SELECT EXISTS(SELECT 1 FROM teams_auto_replies WHERE message_id=?)",
        ),
        (
            "teams_auto_reply_attempts",
            "SELECT EXISTS(SELECT 1 FROM teams_auto_reply_attempts WHERE candidate_message_id=?)",
        ),
    ] {
        if has_table(db, table)?
            && db
                .query_row(sql, [source], |r| r.get::<_, bool>(0))
                .map_err(failure)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(in crate::channels) fn clear(db: &Connection) -> Read<()> {
    if has_table(db, "teams_triage_candidates")? {
        db.execute_batch("DELETE FROM teams_triage_candidates; DELETE FROM teams_triage_sync;")
            .map_err(failure)?;
    }
    Ok(())
}

pub(super) fn owners_match(db: &Connection, old: Option<&Connection>) -> Read<()> {
    if let Some(old) = old
        && has_table(old, "teams_archive_meta")?
    {
        let owner = |db: &Connection| {
            db.query_row(
                "SELECT value FROM teams_archive_meta WHERE key='owner'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(failure)
        };
        if let Some(previous) = owner(old)?
            && owner(db)?.as_ref() != Some(&previous)
        {
            return Err(error(403, DENIED));
        }
    }
    Ok(())
}

pub(super) fn list(
    db: &Connection,
    old: Option<&Connection>,
    scope: &str,
) -> Read<(Vec<Value>, bool)> {
    let now = Utc::now().timestamp_millis();
    let mut stmt = db
        .prepare(
            "SELECT id,chat,mid,stamp,item FROM teams_triage_candidates c
        WHERE scope=? AND created BETWEEN ? AND ?
        AND NOT EXISTS(SELECT 1 FROM teams_triage_actions a WHERE a.message_id=c.id AND
            (state IN ('created','dismissed') OR until_at>?)) ORDER BY created DESC,id",
        )
        .map_err(failure)?;
    let mut rows = stmt
        .query(params![scope, now - DAY, now, now])
        .map_err(failure)?;
    let mut items = Vec::<Value>::new();
    let mut truncated = false;
    let decisions = if let Some(old) = old
        && has_table(old, "teams_triage_actions")?
    {
        Some(old)
    } else {
        None
    };
    // A new installation can show settings before the first Graph owner binding.
    let mut first = true;
    while let Some(row) = rows.next().map_err(failure)? {
        if first {
            owners_match(db, old)?;
            first = false;
        }
        let field = |i: usize| row.get::<_, String>(i).map_err(failure);
        let (source, cid, mid) = (field(0)?, field(1)?, field(2)?);
        if !available(db, old, &cid, &mid)?
            || serde_json::from_str::<[i64; 4]>(&field(3)?)
                .map_err(|_| error(500, "Teams 来源版本损坏"))?
                != access::stamp(db, old, &cid)?
        {
            continue;
        }
        if let Some(old)=decisions && old.query_row(
            "SELECT EXISTS(SELECT 1 FROM teams_triage_actions WHERE message_id=? AND (state IN ('created','dismissed') OR until_at>?))",
            params![source,now],|r|r.get::<_,bool>(0)).map_err(failure)?{continue}
        if items.len() == 100 {
            truncated = true;
            break;
        }
        items.push(serde_json::from_str(&field(4)?).map_err(|_| error(500, "Teams 建议数据损坏"))?);
    }
    items.sort_by_key(|i| match text(&i["attention"]) {
        "now" => 0,
        "later" => 1,
        _ => 2,
    });
    Ok((items, truncated))
}

pub(super) fn created(
    db: &Connection,
    old: Option<&Connection>,
    source: &str,
) -> Read<Option<String>> {
    owners_match(db, old)?;
    for conn in [Some(db), old].into_iter().flatten() {
        if has_table(conn,"teams_triage_actions")? && let Some(task)=conn.query_row(
            "SELECT task_id FROM teams_triage_actions WHERE message_id=? AND state='created'",[source],|r|r.get(0)).optional().map_err(failure)?{
            return Ok(Some(task))
        }
    }
    Ok(None)
}

pub(super) fn decide(db: &Connection, item: &Value, state: &str, task: Option<&str>) -> Read<()> {
    let until = (state == "snoozed").then(|| Utc::now().timestamp_millis() + 7_200_000);
    let n=db.execute("INSERT INTO teams_triage_actions(message_id,revision,state,until_at,task_id) VALUES(?,?,?,?,?)
        ON CONFLICT(message_id) DO UPDATE SET revision=excluded.revision,state=excluded.state,until_at=excluded.until_at,task_id=excluded.task_id
        WHERE teams_triage_actions.state!='created'",
        params![text(&item["id"]),item["revision"].as_i64(),state,until,task]).map_err(failure)?;
    if n == 0 {
        return Err(changed());
    }
    Ok(())
}

// Browsing may invalidate a projection immediately, but never creates a suggestion.
pub(in crate::channels) fn observe(
    db: &Connection,
    old: Option<&Connection>,
    cid: &str,
    me: &str,
    account: &Value,
    raw: &[Value],
    items: &mut [(chrono::DateTime<chrono::FixedOffset>, &str, Value)],
) -> Read<()> {
    if !has_table(db, "teams_triage_candidates")? {
        return Ok(());
    }
    for v in raw {
        let mid = id(&v["id"])?;
        db.execute(
            "DELETE FROM teams_triage_candidates WHERE chat=? AND mid=? AND digest<>?",
            params![cid, mid, classify::digest(v)],
        )
        .map_err(failure)?;
        if v["from"]["user"]["id"] == me
            && v["messageType"] == "message"
            && !messages::deleted(v)
            && available(db, old, cid, mid)?
            && !automatic(db, old, &format!("{cid}:{mid}"))?
        {
            let at = timestamp(&v["createdDateTime"])?.timestamp_millis();
            if at <= Utc::now().timestamp_millis() {
                db.execute(
                    "DELETE FROM teams_triage_candidates WHERE chat=? AND created<?",
                    params![cid, at],
                )
                .map_err(failure)?;
            }
        }
    }
    let (suggestions, _) = list(db, old, &scope(account))?;
    for (_, mid, item) in items {
        if item["direction"] == "in"
            && let Some(s) = suggestions
                .iter()
                .find(|s| s["id"] == format!("{cid}:{mid}") && s["chatId"] == cid)
        {
            item["suggestion"] = s.clone();
        }
    }
    Ok(())
}
