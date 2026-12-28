use super::*;
use std::collections::{HashMap, HashSet};

const MAX_PAGES: usize = 1000;

pub(in crate::channels) fn chats(
    db: &Connection,
    old: Option<&Connection>,
    rows: &[Value],
) -> Read<Value> {
    let mut chats = Vec::new();
    for row in rows {
        let cid = id(&row["id"])?;
        let preview = &row["lastMessagePreview"];
        if messages::deleted(preview)
            && let Ok(mid) = id(&preview["id"])
        {
            access::withdraw(db, cid, mid)?;
        }
        if messages::permitted(old, cid, None)? && messages::source_allowed(db, cid, None)? {
            let kind = id(&row["chatType"])?;
            chats.push(json!({"id":cid,"kind":kind,"topic":row["topic"],"latest":preview["createdDateTime"]}));
        }
    }
    Ok(Value::Array(chats))
}

fn check_chat(db: &Connection, old: Option<&Connection>, me: &str, cid: &str) -> Read<[i64; 4]> {
    messages::owner(old, me)?;
    messages::owner(Some(db), me)?;
    if !messages::permitted(old, cid, None)? || !messages::source_allowed(db, cid, None)? {
        return Err(error(403, DENIED));
    }
    access::stamp(db, old, cid)
}

// Only advance the local revision for tombstones observed by this scan.
fn withdraw(db: &Connection, cid: &str, mid: &str, before: &mut [i64; 4]) -> Read<()> {
    if messages::revision(Some(db), Some(cid))? != before[2] {
        return Err(changed());
    }
    access::withdraw(db, cid, mid)?;
    before[2] = messages::revision(Some(db), Some(cid))?;
    Ok(())
}

fn exact(messages: &HashMap<String, Value>, mid: &str, v: &Value) -> Read<()> {
    if id(&v["id"])? != mid
        || messages::deleted(v)
        || messages
            .get(mid)
            .is_none_or(|m| classify::digest(m) != classify::digest(v))
    {
        return Err(changed());
    }
    Ok(())
}

// Called only by the internal read path while TEAMS holds the account lock.
pub(in crate::channels) async fn scan(
    session: &mut Session,
    client: &Client,
    store: &Store<'_>,
    me: &str,
    account: &Value,
    query: &str,
) -> Read<Value> {
    let request: Value = serde_json::from_str(query).map_err(|_| error(500, INVALID))?;
    let chat = &request["chat"];
    let cid = id(&chat["id"])?;
    let scope = scope(account);
    if request["scope"] != scope {
        return Err(changed());
    }
    let rules = Rules::parse(&request)?;
    let mut before = check_chat(&*store.lock()?, legacy(store.legacy)?.as_ref(), me, cid)?;
    let mut base = messages::chat_url(cid)?;
    base.set_query(Some("$top=50&$orderby=createdDateTime%20desc"));
    let mut url = base.clone();
    let mut seen = HashSet::new();
    let mut messages = HashMap::<String, Value>::new();
    let lower = Utc::now().timestamp_millis() - DAY;
    loop {
        if seen.len() >= MAX_PAGES || !seen.insert(url.clone()) {
            return Err(error(502, "Teams 消息分页未完成"));
        }
        let page = match session.get(client, url, store).await {
            Err(e) if matches!(e.0, 403 | 404) => {
                access::deny(&*store.lock()?, cid)?;
                return Ok(json!(false));
            }
            other => other?,
        };
        let rows = rows(&page)?;
        let mut past = !rows.is_empty();
        for v in rows {
            let mid = id(&v["id"])?;
            if v.get("chatId").is_some_and(|id| id != cid) {
                return Err(error(502, INVALID));
            }
            if messages::deleted(v) {
                withdraw(&*store.lock()?, cid, mid, &mut before)?;
                past &=
                    timestamp(&v["createdDateTime"]).is_ok_and(|t| t.timestamp_millis() < lower);
                continue;
            }
            if timestamp(&v["createdDateTime"])?.timestamp_millis() >= lower {
                past = false;
                if let Some(previous) = messages.insert(mid.to_owned(), v.clone())
                    && classify::digest(&previous) != classify::digest(v)
                {
                    return Err(changed());
                }
            }
        }
        let Some(next) = page.get("@odata.nextLink") else {
            break;
        };
        if past {
            break;
        }
        url = messages::cursor(&base, text(next), 502)?;
    }
    if let Some(mid) = request["exact"].as_str() {
        if mid.contains(['/', '\\', '%']) || id(&request["exact"]).is_err() {
            return Err(changed());
        }
        let mut url = messages::chat_url(cid)?;
        url.path_segments_mut()
            .map_err(|_| error(500, INVALID))?
            .push(mid);
        let v = match session.get(client, url, store).await {
            Err(e) if e.0 == 404 => {
                access::withdraw(&*store.lock()?, cid, mid)?;
                return Err(changed());
            }
            Err(e) if e.0 == 403 => {
                access::deny(&*store.lock()?, cid)?;
                return Err(changed());
            }
            other => other?,
        };
        if v.get("chatId").is_some_and(|id| id != cid) {
            return Err(error(502, INVALID));
        }
        if messages::deleted(&v) && v["id"] == mid {
            access::withdraw(&*store.lock()?, cid, mid)?
        }
        if let Err(e) = exact(&messages, mid, &v) {
            store
                .lock()?
                .execute(
                    "DELETE FROM teams_triage_candidates WHERE chat=? AND mid=?",
                    [cid, mid],
                )
                .map_err(failure)?;
            return Err(e);
        }
    }
    let ledger = legacy(store.legacy)?;
    let db = store.lock()?;
    if check_chat(&db, ledger.as_ref(), me, cid)? != before {
        return Err(changed());
    }
    let messages = messages.into_values().collect::<Vec<_>>();
    archive::save(&db, ledger.as_ref(), cid, &messages, None)?;
    cache::replace(&db, ledger.as_ref(), &scope, me, chat, &rules, &messages)?;
    Ok(json!(true))
}

fn reconcile(db: &Connection, chats: &HashMap<String, Value>) -> Read<HashSet<String>> {
    let mut stmt = db
        .prepare(
            "SELECT DISTINCT chat FROM teams_triage_candidates
            UNION SELECT chat_id FROM teams_chat_access WHERE available=0",
        )
        .map_err(failure)?;
    let pending = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(failure)?
        .collect::<rusqlite::Result<HashSet<_>>>()
        .map_err(failure)?;
    for cid in &pending {
        if !chats.contains_key(cid) && messages::permitted(Some(db), cid, None)? {
            access::deny(db, cid)?;
            db.execute("DELETE FROM teams_triage_candidates WHERE chat=?", [cid])
                .map_err(failure)?;
        }
    }
    if has_table(db, "teams_archive_chats")? {
        let archived=db.prepare("SELECT id FROM teams_archive_chats UNION SELECT DISTINCT chat_id FROM teams_archive_messages").map_err(failure)?
            .query_map([],|r|r.get::<_,String>(0)).map_err(failure)?.collect::<rusqlite::Result<Vec<_>>>().map_err(failure)?;
        for cid in archived {
            if !chats.contains_key(&cid) && messages::permitted(Some(db), &cid, None)? {
                access::deny(db, &cid)?;
            }
        }
    }
    Ok(pending)
}

async fn collect(store: &Store<'_>, path: &Path, scope: &str, target: Option<&Value>) -> Read<()> {
    let config: Value = serde_json::from_slice(&fs::read(path).map_err(|_| error(409, DENIED))?)
        .map_err(|_| error(409, DENIED))?;
    Rules::parse(&config)?;
    let mut chats = HashMap::new();
    let mut query = String::new();
    let mut seen = HashSet::new();
    loop {
        let page = read("triage/chats", &query, false, Some(path), store).await?;
        for chat in page["items"]
            .as_array()
            .ok_or_else(|| error(502, INVALID))?
        {
            chats.insert(id(&chat["id"])?.to_owned(), chat.clone());
        }
        let Some(next) = page["nextCursor"].as_str() else {
            break;
        };
        if seen.len() >= MAX_PAGES - 1 || !seen.insert(next.to_owned()) {
            return Err(error(502, "Teams 会话分页未完成"));
        }
        query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("cursor", next)
            .finish();
    }
    if super::scope(&account(path)?) != scope {
        return Err(changed());
    }
    let pending = reconcile(&*store.lock()?, &chats)?;
    let lower = Utc::now().timestamp_millis() - DAY;
    let mut failure = None;
    for (cid, chat) in chats {
        let mut request = json!({"scope":scope,"chat":chat});
        if let Some(rules) = config.get("important") {
            request["important"] = rules.clone()
        }
        if let Some(item) = target {
            if item["chatId"] != cid {
                continue;
            }
            request["exact"] = json!(
                text(&item["id"])
                    .strip_prefix(&format!("{cid}:"))
                    .ok_or_else(changed)?
            );
        } else if !pending.contains(&cid)
            && timestamp(&chat["latest"]).is_ok_and(|t| t.timestamp_millis() < lower)
        {
            continue;
        }
        match read(
            "triage/scan",
            &request.to_string(),
            false,
            Some(path),
            store,
        )
        .await
        {
            Ok(v) if target.is_some() => return if v == true { Ok(()) } else { Err(changed()) },
            Ok(_) => {}
            Err(e) if target.is_some() || matches!(e.0, 401 | 403 | 429 | 503) => return Err(e),
            Err(e) => failure = Some(e),
        }
    }
    if target.is_some() {
        return Err(changed());
    }
    if let Some(e) = failure {
        return Err(e);
    }
    if super::scope(&account(path)?) != scope {
        return Err(changed());
    }
    store
        .lock()?
        .execute(
            "INSERT OR REPLACE INTO teams_triage_sync VALUES(?,?)",
            [scope, &now()],
        )
        .map_err(crate::api::reply::failure)?;
    Ok(())
}

pub(super) async fn refresh(
    store: &Store<'_>,
    path: &Path,
    scope: &str,
    target: Option<&Value>,
) -> Read<()> {
    let result = collect(store, path, scope, target).await;
    if let Err((status, _)) = &result {
        if matches!(status, 401 | 403) {
            cache::clear(&*store.lock()?)?;
        }
        if *status != 409 {
            return Err(error(
                503,
                "Teams 来源核对失败，请稍后重试；没有根据旧缓存创建待办",
            ));
        }
    }
    result
}

#[test]
fn exact_read_must_match_the_recent_chat_snapshot() {
    let v = json!({"id":"m","body":{"content":"old"}});
    let messages = HashMap::from([("m".to_string(), v.clone())]);
    exact(&messages, "m", &v).unwrap();
    for other in [
        json!({"id":"wrong"}),
        json!({"id":"m","body":{"content":"edit"}}),
        json!({"id":"m","deletedDateTime":"now"}),
        json!({"id":"m","@removed":{}}),
    ] {
        assert!(exact(&messages, "m", &other).is_err())
    }
}

#[test]
fn a_tombstone_advances_only_its_own_revision() {
    let local = std::sync::Mutex::new(Connection::open_in_memory().unwrap());
    let store = Store {
        local: &local,
        legacy: Path::new(""),
    };
    store.init().unwrap();
    let db = store.lock().unwrap();
    let mut before = check_chat(&db, None, "me", "c").unwrap();
    withdraw(&db, "c", "m", &mut before).unwrap();
    assert_eq!(check_chat(&db, None, "me", "c").unwrap(), before);
    assert!(!messages::permitted(Some(&db), "c", Some("m")).unwrap());
    access::deny(&db, "c").unwrap();
    assert_eq!(withdraw(&db, "c", "n", &mut before).unwrap_err().0, 409);
    assert_ne!(check_chat(&db, None, "me", "c").unwrap(), before);
}
