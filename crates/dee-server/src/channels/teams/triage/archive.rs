use super::*;
use rusqlite::params;

pub(in crate::channels) fn init(db: &Connection) -> Read<()> {
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS teams_archive_chats(
            id TEXT PRIMARY KEY,value TEXT NOT NULL,cursor TEXT,complete INTEGER NOT NULL DEFAULT 0,
            newest INTEGER,scan_floor INTEGER,scanned_at INTEGER NOT NULL DEFAULT 0,
            error TEXT NOT NULL DEFAULT '',retry_at INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS teams_archive_messages(
            chat_id TEXT NOT NULL,id TEXT NOT NULL,created_at TEXT NOT NULL,sender TEXT NOT NULL,
            text TEXT NOT NULL,value TEXT NOT NULL,saved_at TEXT NOT NULL,modified INTEGER NOT NULL,
            PRIMARY KEY(chat_id,id));
        CREATE INDEX IF NOT EXISTS teams_archive_time ON teams_archive_messages(created_at,chat_id,id);
        CREATE TABLE IF NOT EXISTS teams_archive_pages(chat TEXT,hash TEXT,PRIMARY KEY(chat,hash));
    ").map_err(failure)?;
    media::init(db)
}

fn cursor(db: &Connection, chat: &str, next: Option<&str>) -> Read<()> {
    if let Some(next) = next {
        if db
            .execute(
                "INSERT OR IGNORE INTO teams_archive_pages VALUES(?,?)",
                [chat, &format!("{:x}", Sha256::digest(next))],
            )
            .map_err(failure)?
            == 0
        {
            return Err(error(502, "Teams 归档分页循环"));
        }
    } else {
        db.execute("DELETE FROM teams_archive_pages WHERE chat=?", [chat])
            .map_err(failure)?;
    }
    Ok(())
}

pub(in crate::channels) fn discover(
    db: &Connection,
    old: Option<&Connection>,
    items: &[Value],
    next: Option<&str>,
) -> Read<()> {
    let tx = db.unchecked_transaction().map_err(failure)?;
    let mut visible = vec![];
    for chat in items {
        let cid = id(&chat["id"])?;
        messages::chat_url(cid)?;
        if messages::permitted(old, cid, None)? && messages::source_allowed(&tx, cid, None)? {
            visible.push(chat.clone());
        }
    }
    remember(&tx, &visible)?;
    cursor(&tx, "", next)?;
    tx.execute(
        "INSERT OR REPLACE INTO teams_archive_meta VALUES('discovery',?)",
        [next.unwrap_or("")],
    )
    .map_err(failure)?;
    tx.commit().map_err(failure)
}

pub(in crate::channels) fn remember(db: &Connection, items: &[Value]) -> Read<()> {
    for chat in items {
        let cid = id(&chat["id"])?;
        messages::chat_url(cid)?;
        db.execute(
            "INSERT INTO teams_archive_chats(id,value) VALUES(?,?)
            ON CONFLICT(id) DO UPDATE SET value=excluded.value",
            [cid, &chat.to_string()],
        )
        .map_err(failure)?;
    }
    Ok(())
}

fn progress(db: &Connection, cid: &str, range: Option<i64>, next: Option<&str>) -> Read<()> {
    let (complete,newest,floor)=db.query_row(
        "SELECT complete,newest,CASE WHEN cursor IS NULL THEN newest ELSE scan_floor END FROM teams_archive_chats WHERE id=?",
        [cid],|r|Ok((r.get::<_,bool>(0)?,r.get::<_,Option<i64>>(1)?,r.get::<_,Option<i64>>(2)?))).map_err(failure)?;
    let caught_up = complete
        && floor
            .zip(range)
            .is_some_and(|(floor, high)| high < floor.saturating_sub(300_000));
    let next = if caught_up { None } else { next };
    cursor(db, cid, next)?;
    db.execute("UPDATE teams_archive_chats SET cursor=?,complete=max(complete,?),newest=?,scan_floor=?,scanned_at=?,error='',retry_at=0 WHERE id=?",
        params![next,next.is_none(),newest.max(range),floor,Utc::now().timestamp_millis(),cid]).map_err(failure)?;
    Ok(())
}

// The checkpoint belongs to the same transaction as its page. Interactive reads never advance it.
pub(in crate::channels) fn save(
    db: &Connection,
    old: Option<&Connection>,
    cid: &str,
    items: &[Value],
    checkpoint: Option<Option<&str>>,
) -> Read<()> {
    let tx = db.unchecked_transaction().map_err(failure)?;
    let mut range = None::<i64>;
    let mut changed = false;
    let has_cache = has_table(db, "teams_triage_candidates")?;
    for v in items {
        let mid = id(&v["id"])?;
        if v.get("chatId").is_some_and(|c| c != cid) {
            return Err(error(502, INVALID));
        }
        let created = timestamp(&v["createdDateTime"])?;
        let modified = if v["lastModifiedDateTime"].is_null() {
            created
        } else {
            timestamp(&v["lastModifiedDateTime"])?
        }
        .timestamp_millis();
        range = range.max(Some(modified));
        if messages::deleted(v)
            || !messages::source_allowed(&tx, cid, Some(mid))?
            || !messages::permitted(old, cid, Some(mid))?
        {
            tx.execute(
                "DELETE FROM teams_archive_messages WHERE chat_id=? AND id=?",
                [cid, mid],
            )
            .map_err(failure)?;
            tx.execute(
                "DELETE FROM teams_archive_media WHERE chat_id=? AND message_id=?",
                [cid, mid],
            )
            .map_err(failure)?;
            continue;
        }
        let prior = tx
            .query_row(
                "SELECT modified,value FROM teams_archive_messages WHERE chat_id=? AND id=?",
                [cid, mid],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(failure)?;
        if let Some((at, raw)) = prior {
            if modified < at {
                if checkpoint.is_some() {
                    continue;
                }
                return Err(super::changed());
            }
            let previous: Value =
                serde_json::from_str(&raw).map_err(|_| error(500, "Teams 归档数据损坏"))?;
            if classify::digest(&previous) == classify::digest(v) {
                continue;
            }
            changed = true;
        }
        if has_cache {
            changed |= tx
                .execute(
                    "DELETE FROM teams_triage_candidates WHERE chat=? AND mid=? AND digest<>?",
                    params![cid, mid, classify::digest(v)],
                )
                .map_err(failure)?
                > 0;
        }
        media::record(&tx, cid, mid, v)?;
        tx.execute(
            "INSERT OR REPLACE INTO teams_archive_messages VALUES(?,?,?,?,?,?,?,?)",
            params![
                cid,
                mid,
                created
                    .with_timezone(&Utc)
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                text(&v["from"]["user"]["displayName"]),
                messages::original(v),
                v.to_string(),
                now(),
                modified
            ],
        )
        .map_err(failure)?;
    }
    if changed {
        tx.execute("INSERT INTO source_lifecycle(source,revision) VALUES(?,1) ON CONFLICT(source) DO UPDATE SET revision=revision+1",
            [format!("teams:{cid}")]).map_err(failure)?;
    }
    if let Some(next) = checkpoint {
        progress(&tx, cid, range, next)?;
    }
    tx.commit().map_err(failure)
}

fn due(db: &Connection) -> Read<Vec<(String, Option<String>)>> {
    db.prepare("SELECT id,cursor FROM teams_archive_chats c WHERE retry_at<=?
        AND NOT EXISTS(SELECT 1 FROM teams_chat_access a WHERE a.chat_id=c.id AND a.available=0)
        AND NOT EXISTS(SELECT 1 FROM source_lifecycle l WHERE l.source='teams:'||c.id AND revoked_at IS NOT NULL)
        ORDER BY complete,scanned_at,id LIMIT 20").map_err(failure)?
        .query_map([Utc::now().timestamp_millis()],|r|Ok((r.get(0)?,r.get(1)?))).map_err(failure)?
        .collect::<rusqlite::Result<_>>().map_err(failure)
}

pub(super) async fn collect(store: &Store<'_>, file: &Path) -> Read<()> {
    let identity = scope(&account(file)?);
    let discovery = store
        .lock()?
        .query_row(
            "SELECT value FROM teams_archive_meta WHERE key='discovery'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(failure)?;
    let query = |chat: &str, next: Option<&str>| {
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("scope", &identity)
            .append_pair("chatId", chat)
            .append_pair("cursor", next.unwrap_or(""))
            .finish()
    };
    read(
        "archive/chats",
        &query("", discovery.as_deref()),
        false,
        Some(file),
        store,
    )
    .await?;
    let chats = due(&*store.lock()?)?;
    for (cid, next) in chats {
        if let Err(e) = read(
            "archive/messages",
            &query(&cid, next.as_deref()),
            false,
            Some(file),
            store,
        )
        .await
        {
            let at = Utc::now().timestamp_millis();
            store.lock()?.execute("UPDATE teams_archive_chats SET error='聊天归档未完成',retry_at=?,scanned_at=? WHERE id=?",params![at+300_000,at,cid]).map_err(failure)?;
            if matches!(e.0, 401 | 429 | 503) {
                return Err(e);
            }
        }
    }
    if media::pending(&*store.lock()?)? {
        read("archive/media", &query("", None), false, Some(file), store).await?;
    }
    Ok(())
}

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};

pub(in crate::channels) fn status(db: &Connection) -> Read<Value> {
    let mut status=db.query_row("SELECT count(*),coalesce(sum(complete),0),coalesce(sum(error!=''),0),
        (SELECT count(*) FROM teams_archive_messages),
        EXISTS(SELECT 1 FROM teams_archive_meta WHERE key='discovery' AND value!='')
        FROM teams_archive_chats",[],|r|Ok(json!({"chats":{"total":r.get::<_,i64>(0)?,"complete":r.get::<_,i64>(1)?,"failed":r.get::<_,i64>(2)?},
            "messages":r.get::<_,i64>(3)?,"discoveryPending":r.get::<_,bool>(4)?,
            "retention":"Rust 归档不按 90 天自动删除，进度不含旧库。未完成同步不能视为全部历史。"}))).map_err(failure)?;
    let media=db.prepare("SELECT kind,status,count(*) FROM teams_archive_media GROUP BY kind,status").map_err(failure)?
        .query_map([],|r|Ok(json!({"kind":r.get::<_,String>(0)?,"status":r.get::<_,String>(1)?,"count":r.get::<_,i64>(2)?}))).map_err(failure)?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(failure)?;
    status["media"] = json!(media);
    Ok(status)
}

pub(in crate::channels) fn record(db: &Connection, me: &str, cid: &str, v: &Value) -> Read<Value> {
    let mut record = messages::message(v, cid, me, false);
    let chat = if has_table(db, "teams_archive_chats")? {
        db.query_row(
            "SELECT value FROM teams_archive_chats WHERE id=?",
            [cid],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(failure)?
        .map(|raw| serde_json::from_str::<Value>(&raw))
        .transpose()
        .map_err(|_| error(500, INVALID))?
        .unwrap_or_default()
    } else {
        Value::Null
    };
    let label = chat["topic"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            chat["members"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["displayName"].as_str())
                .collect::<Vec<_>>()
                .join("、")
        });
    record["chatLabel"] = json!(if label.is_empty() {
        "聊天记录"
    } else {
        &label
    });
    record["sender"] = record["senderName"].take();
    record["media"] = json!(media::rows(db, cid, id(&v["id"])?)?);
    Ok(record)
}

pub(in crate::channels) fn search(
    db: &Connection,
    old: Option<&Connection>,
    me: &str,
    args: &Value,
) -> Read<Value> {
    let invalid = || error(400, "Teams 归档分页无效");
    let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 50) as usize;
    let before = if let Some(s) = args["before"].as_str() {
        let cursor: Value = serde_json::from_slice(&BASE64.decode(s).map_err(|_| invalid())?)
            .map_err(|_| invalid())?;
        timestamp(&cursor["at"]).map_err(|_| invalid())?;
        for k in ["chat", "id"] {
            id(&cursor[k]).map_err(|_| invalid())?;
        }
        cursor
    } else {
        Value::Null
    };
    let mut found = Vec::new();
    for (conn, legacy) in [(Some(db), false), (old, true)] {
        let Some(conn) = conn else { continue };
        if !has_table(conn, "teams_archive_messages")? {
            continue;
        }
        if legacy && (!has_table(conn,"teams_archive_meta")? || !conn.query_row("SELECT EXISTS(SELECT 1 FROM teams_archive_meta WHERE key='owner' AND value=?)",
            [format!("{:x}",Sha256::digest(me))],|r|r.get::<_,bool>(0)).map_err(failure)?){continue}
        let mut stmt=conn.prepare("SELECT chat_id,id,value,created_at FROM teams_archive_messages WHERE
            (?1='' OR chat_id=?1) AND (?2='' OR instr(lower(text),lower(?2))>0 OR instr(lower(sender),lower(?2))>0)
            AND (?3='' OR (created_at,chat_id,id)<(?3,?4,?5)) ORDER BY created_at DESC,chat_id DESC,id DESC").map_err(failure)?;
        let mut rows = stmt
            .query([
                text(&args["chatId"]),
                text(&args["text"]),
                text(&before["at"]),
                text(&before["chat"]),
                text(&before["id"]),
            ])
            .map_err(failure)?;
        let mut count = 0;
        while let Some(row) = rows.next().map_err(failure)? {
            let get = |i| row.get::<_, String>(i).map_err(failure);
            let (cid, mid) = (get(0)?, get(1)?);
            if !messages::permitted(Some(db), &cid, Some(&mid))?
                || !messages::permitted(old, &cid, Some(&mid))?
            {
                continue;
            }
            if legacy && db.query_row("SELECT EXISTS(SELECT 1 FROM teams_archive_messages WHERE chat_id=? AND id=?)",[&cid,&mid],|r|r.get::<_,bool>(0)).map_err(failure)?{continue}
            let mut v: Value = serde_json::from_str(&get(2)?).map_err(|_| error(500, INVALID))?;
            if messages::deleted(&v) || v["id"] != mid || v.get("chatId").is_some_and(|c| c != &cid)
            {
                continue;
            }
            let record = record(conn, me, &cid, &v)?;
            v["chatId"] = json!(cid);
            v["archiveMedia"] = record["media"].clone();
            found.push(((get(3)?, cid, mid), v, record));
            count += 1;
            if count > limit {
                break;
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let next = if found.len() > limit {
        let (at, chat, id) = &found[limit - 1].0;
        Some(BASE64.encode(json!({"at":at,"chat":chat,"id":id}).to_string()))
    } else {
        None
    };
    let (items, records): (Vec<_>, Vec<_>) = found
        .into_iter()
        .take(limit)
        .map(|(_, v, r)| (v, r))
        .unzip();
    Ok(json!({"data":{"items":items,"nextCursor":next,"sync":status(db)?},"records":records}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn message(mid: &str, minute: u32) -> Value {
        json!({"id":mid,"chatId":"c","createdDateTime":format!("2026-10-10T00:{minute:02}:00Z"),
            "body":{"contentType":"text","content":format!("body {mid}")},"from":{"user":{"id":"me","displayName":"Alice"}}})
    }
    #[test]
    fn failed_pages_do_not_advance_and_a_restart_continues_the_scan_floor() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.sqlite");
        let open = || {
            let local = std::sync::Mutex::new(Connection::open(&file).unwrap());
            cache::init(&Store {
                local: &local,
                legacy: Path::new(""),
            })
            .unwrap();
            local.into_inner().unwrap()
        };
        let db = open();
        discover(
            &db,
            None,
            &[json!({"id":"c","topic":"Example"})],
            Some("next"),
        )
        .unwrap();
        save(&db, None, "c", &[message("a", 10)], Some(Some("p2"))).unwrap();
        assert!(
            save(
                &db,
                None,
                "c",
                &[message("b", 7), json!({"id":"bad"})],
                Some(None)
            )
            .is_err()
        );
        assert_eq!(status(&db).unwrap()["messages"], 1);
        drop(db);
        let db = open();
        assert_eq!(
            due(&db).unwrap(),
            [("c".to_string(), Some("p2".to_string()))]
        );
        assert_eq!(status(&db).unwrap()["discoveryPending"], true);
        assert!(save(&db, None, "c", &[message("b", 7)], Some(Some("p2"))).is_err());
        save(&db, None, "c", &[message("b", 7)], Some(None)).unwrap();
        save(&db, None, "c", &[message("z", 50)], Some(Some("scan2"))).unwrap();
        save(&db, None, "c", &[message("e", 6)], Some(Some("scan3"))).unwrap();
        assert_eq!(due(&db).unwrap()[0].1.as_deref(), Some("scan3"));
        save(&db, None, "c", &[message("f", 4)], Some(Some("end"))).unwrap();
        assert_eq!(due(&db).unwrap()[0].1, None);
        assert_eq!(status(&db).unwrap()["chats"]["complete"], 1);
        let first = search(&db, None, "me", &json!({"text":"ALICE","limit":2})).unwrap();
        assert_eq!(first["records"][0]["id"], "z");
        assert_eq!(first["records"][0]["direction"], "out");
        assert_eq!(first["records"][0]["chatLabel"], "Example");
        let next = search(
            &db,
            None,
            "me",
            &json!({"before":first["data"]["nextCursor"]}),
        )
        .unwrap();
        assert_eq!(next["records"][0]["id"], "b");
        assert!(search(&db, None, "me", &json!({"before":"invalid"})).is_err());
        access::deny(&db, "c").unwrap();
        assert!(due(&db).unwrap().is_empty());
        assert_eq!(
            search(&db, None, "me", &json!({})).unwrap()["records"],
            json!([])
        );
    }

    #[test]
    fn edits_supersede_stale_history_and_remove_old_media_references() {
        let local = std::sync::Mutex::new(Connection::open_in_memory().unwrap());
        cache::init(&Store {
            local: &local,
            legacy: Path::new(""),
        })
        .unwrap();
        let db = local.into_inner().unwrap();
        let mut original = message("a", 10);
        original["attachments"] = json!([{"name":"old","contentUrl":"javascript:bad"}]);
        save(&db, None, "c", &[original.clone()], None).unwrap();
        assert_eq!(
            media::rows(&db, "c", "a").unwrap()[0]["status"],
            "unavailable"
        );
        let mut edited = message("a", 10);
        edited["lastModifiedDateTime"] = json!("2026-10-10T00:45:00Z");
        edited["body"]["content"] = json!("new");
        save(&db, None, "c", &[edited], None).unwrap();
        assert_eq!(messages::revision(Some(&db), Some("c")).unwrap(), 1);
        assert!(save(&db, None, "c", &[original], None).is_err());
        let out = search(&db, None, "me", &json!({"text":"new"})).unwrap();
        assert_eq!(out["records"][0]["text"], "new");
        assert_eq!(out["records"][0]["media"], json!([]));
    }
}
