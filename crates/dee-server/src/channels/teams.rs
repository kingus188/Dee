use super::*;
use crate::chat::failure;
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn retry_ms(header: Option<&str>, now: i64) -> i64 {
    let Some(value) = header else { return 60_000 };
    static SECONDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+)?$").unwrap());
    if SECONDS.is_match(value) {
        return value
            .parse::<f64>()
            .ok()
            .map(|n| n * 1000.0)
            .filter(|n| n.is_finite())
            .map_or(60_000, |ms| (ms.ceil() as i64).max(1000));
    }
    chrono::DateTime::parse_from_rfc2822(value).map_or(60_000, |date| {
        date.timestamp_millis().saturating_sub(now).max(1000)
    })
}

pub(super) fn throttle(db: &Connection, now: i64, until: Option<i64>) -> Read<()> {
    if let Some(until) = until {
        db.execute("INSERT INTO teams_archive_meta VALUES('retry_after',?)
            ON CONFLICT(key) DO UPDATE SET value=max(CAST(value AS INTEGER),CAST(excluded.value AS INTEGER))",
            [until]).map_err(failure)?;
    }
    let retry = db
        .query_row(
            "SELECT value FROM teams_archive_meta WHERE key='retry_after'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(failure)?;
    if let Some(at) = retry
        && now
            < at.parse::<i64>()
                .map_err(|_| error(503, "Teams 限流状态无效"))?
    {
        return Err(error(429, "微软服务请求频繁，请等待 Retry-After 后重试"));
    }
    Ok(())
}

pub(super) fn permitted(db: Option<&Connection>, chat: &str, message: Option<&str>) -> Read<bool> {
    let Some(db) = db else { return Ok(true) };
    if has_table(db, "teams_chat_access")?
        && db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM teams_chat_access WHERE chat_id=? AND available=0)",
                [chat],
                |r| r.get::<_, bool>(0),
            )
            .map_err(crate::chat::failure)?
    {
        return Ok(false);
    }
    source_allowed(db, chat, message)
}

pub(super) fn source_allowed(db: &Connection, chat: &str, message: Option<&str>) -> Read<bool> {
    let source = format!("teams:{chat}");
    if has_table(db, "source_lifecycle")? && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM source_lifecycle WHERE source=? AND revoked_at IS NOT NULL)",
        [&source], |r| r.get::<_,bool>(0)).map_err(crate::chat::failure)? { return Ok(false); }
    if let Some(mid) = message
        && has_table(db, "source_message_revocations")?
    {
        return db.query_row("SELECT NOT EXISTS(SELECT 1 FROM source_message_revocations WHERE source=? AND message_id=?)",
            [source,format!("{chat}:{mid}")], |r|r.get(0)).map_err(crate::chat::failure);
    }
    Ok(true)
}

pub(super) fn owner(db: Option<&Connection>, me: &str) -> Read<()> {
    if let Some(db) = db
        && has_table(db, "teams_archive_meta")?
    {
        let hash = format!("{:x}", Sha256::digest(me));
        let mismatch = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM teams_archive_meta WHERE key='owner' AND value<>?)",
                [hash],
                |r| r.get::<_, bool>(0),
            )
            .map_err(crate::chat::failure)?;
        if mismatch {
            return Err(error(403, DENIED));
        }
    }
    Ok(())
}

pub(super) fn revision(db: Option<&Connection>, chat: Option<&str>) -> Read<i64> {
    if let (Some(db), Some(chat)) = (db, chat)
        && has_table(db, "source_lifecycle")?
    {
        return db
            .query_row(
                "SELECT revision FROM source_lifecycle WHERE source=?",
                [format!("teams:{chat}")],
                |r| r.get(0),
            )
            .optional()
            .map(|r| r.unwrap_or(0))
            .map_err(crate::chat::failure);
    }
    Ok(0)
}

pub(super) fn cursor(base: &Url, value: &str, status: u16) -> Read<Url> {
    let invalid = || error(status, "Teams 分页地址无效，请从第一页重新读取");
    if value.len() > 16384 || value.is_empty() {
        return Err(invalid());
    }
    let next = Url::parse(value).map_err(|_| invalid())?;
    let path = |url: &Url| {
        url.path()
            .replace("%3A", ":")
            .replace("%3a", ":")
            .replace("%40", "@")
    };
    if next.origin() != base.origin()
        || path(&next) != path(base)
        || next.fragment().is_some()
        || !next.username().is_empty()
        || next.password().is_some()
    {
        return Err(invalid());
    }
    Ok(next)
}

pub(super) fn chat_url(chat: &str) -> Read<Url> {
    if id(&json!(chat)).is_err() || chat.contains(['/', '\\', '%', '\u{fffd}']) {
        return Err(error(400, "Teams 会话标识无效"));
    }
    let mut base = Url::parse(GRAPH).map_err(|_| error(500, INVALID))?;
    base.path_segments_mut()
        .map_err(|_| error(500, INVALID))?
        .extend(["chats", chat, "messages"]);
    Ok(base)
}

pub(super) async fn page(
    session: &mut Session,
    client: &Client,
    account: &Value,
    path: &str,
    query: &str,
    store: &Store<'_>,
) -> Read<Value> {
    store.init()?;
    let db = store.legacy;
    let param = |key: &str| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    let chat = if path.ends_with("/messages") {
        let value = param("chatId").unwrap_or_default();
        if !permitted(legacy(db)?.as_ref(), &value, None)?
            || !source_allowed(&*store.lock()?, &value, None)?
        {
            return Err(error(403, DENIED));
        }
        Some(value)
    } else {
        None
    };
    let base = if let Some(chat) = &chat {
        let mut base = chat_url(chat)?;
        base.set_query(Some(if path == "archive/messages" {
            "$top=50&$orderby=lastModifiedDateTime%20desc"
        } else {
            "$top=50&$orderby=createdDateTime%20desc"
        }));
        base
    } else if path == "triage/chats" {
        Url::parse(&format!(
            "{GRAPH}/me/chats?$expand=lastMessagePreview&$top=50"
        ))
        .map_err(|_| error(500, INVALID))?
    } else {
        Url::parse(&format!("{GRAPH}/me/chats?$expand=members&$top=50"))
            .map_err(|_| error(500, INVALID))?
    };
    let url = match param("cursor")
        .filter(|s| path != "triage/scan" && path != "teams/tool" && !s.is_empty())
    {
        Some(v) => cursor(&base, &v, 400)?,
        None => base.clone(),
    };
    let before = chat
        .as_deref()
        .map(|c| access::stamp(&*store.lock()?, legacy(db)?.as_ref(), c))
        .transpose()?;
    let profile = async {
        session.authenticate(client, account, "Chat.Read").await?;
        session
            .get(
                client,
                Url::parse(&format!("{GRAPH}/me?$select=id")).map_err(|_| error(500, INVALID))?,
                store,
            )
            .await
    }
    .await;
    if matches!(&profile, Err((401 | 403 | 404, _))) {
        triage::clear(&*store.lock()?)?;
    }
    let profile = profile?;
    let me = id(&profile["id"])?;
    owner(legacy(db)?.as_ref(), me)?;
    {
        let local = store.lock()?;
        local
            .execute(
                "INSERT OR IGNORE INTO teams_archive_meta(key,value) VALUES('owner',?)",
                [format!("{:x}", Sha256::digest(me))],
            )
            .map_err(crate::chat::failure)?;
        owner(Some(&local), me)?;
    }
    if path == "triage/scan" {
        return triage::scan(session, client, store, me, account, query).await;
    }
    if path == "teams/tool" {
        return teams_tools::execute(session, client, store, me, account, query).await;
    }
    if path.starts_with("archive/") && param("scope").as_deref() != Some(&triage::scope(account)) {
        return Err(error(409, DENIED));
    }
    if path == "archive/media" {
        return triage::media::download(session, client, store)
            .await
            .map(|()| json!(true));
    }
    let page = match session.get(client, url.clone(), store).await {
        Err(reply) => {
            if let Some(chat) = chat
                && matches!(reply.0, 403 | 404)
            {
                access::deny(&*store.lock()?, &chat)?;
            } else if matches!(reply.0, 401 | 403 | 404) {
                triage::clear(&*store.lock()?)?;
            }
            return Err(reply);
        }
        Ok(page) => page,
    };
    let next = if let Some(link) = page.get("@odata.nextLink") {
        let next = cursor(&base, text(link), 502)?;
        if next == url {
            return Err(error(502, "Teams 分页未推进"));
        }
        Some(next.to_string())
    } else {
        None
    };
    let ledger = legacy(db)?;
    let db = ledger.as_ref();
    owner(db, me)?;
    let local = store.lock()?;
    owner(Some(&local), me)?;
    if path == "archive/chats" {
        triage::archive::discover(&local, db, rows(&page)?, next.as_deref())?;
        return Ok(json!(true));
    }
    let mut data = json!({"nextCursor":next,"fetchedAt":now()});
    let mut items = vec![];
    if let Some(chat) = chat {
        if !permitted(db, &chat, None)? || !source_allowed(&local, &chat, None)? {
            return Err(error(403, DENIED));
        }
        let stamp = access::stamp(&local, db, &chat)?;
        if before != Some(stamp) {
            return Err(error(409, "Teams 访问状态已变化，请重新读取"));
        }
        for v in rows(&page)?.iter().filter(|v| deleted(v)) {
            if v.get("chatId").is_some_and(|c| c != &chat) {
                return Err(error(502, INVALID));
            }
            access::withdraw(&local, &chat, id(&v["id"])?)?;
        }
        triage::archive::init(&local)?;
        triage::archive::save(
            &local,
            db,
            &chat,
            rows(&page)?,
            (path == "archive/messages").then_some(next.as_deref()),
        )?;
        if path == "archive/messages" {
            return Ok(json!(true));
        }
        for v in rows(&page)? {
            let mid = id(&v["id"])?;
            let created = timestamp(&v["createdDateTime"])?;
            let unavailable =
                !permitted(db, &chat, Some(mid))? || !source_allowed(&local, &chat, Some(mid))?;
            items.push((created, mid, message(v, &chat, me, unavailable)));
        }
        items.sort_by_key(|(time, id, _)| (*time, *id));
        access::restore(&local, &chat, stamp[0])?;
        triage::observe(&local, db, &chat, me, account, rows(&page)?, &mut items)?;
        data["chatId"] = json!(chat);
        data["items"] = Value::Array(items.into_iter().map(|(_, _, item)| item).collect());
    } else {
        if path == "triage/chats" {
            data["items"] = triage::chats(&local, db, rows(&page)?)?;
            return Ok(data);
        }
        data["items"] = chats(&local, db, me, rows(&page)?)?;
        data["available"] = json!(true);
        data["canSend"] = json!(reply::enabled());
    }
    Ok(data)
}

fn chats(local: &Connection, old: Option<&Connection>, me: &str, rows: &[Value]) -> Read<Value> {
    for v in rows {
        let preview = &v["lastMessagePreview"];
        if deleted(preview)
            && let Ok(mid) = id(&preview["id"])
        {
            access::withdraw(local, id(&v["id"])?, mid)?;
        }
    }
    let mut items = vec![];
    for v in rows {
        let chat = id(&v["id"])?;
        if !permitted(Some(local), chat, None)? || !permitted(old, chat, None)? {
            continue;
        }
        let mut item = conversation(v, chat, me, old)?;
        if !source_allowed(local, chat, v["lastMessagePreview"]["id"].as_str())?
            && let Some(fields) = item.as_object_mut()
        {
            fields.remove("preview");
        }
        items.push(item);
    }
    Ok(Value::Array(items))
}

fn source_url(v: &Value, item: &mut Value) {
    if text(&v["webUrl"]).len() <= 4096
        && let Ok(url) = Url::parse(text(&v["webUrl"]))
        && url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some("teams.microsoft.com" | "teams.cloud.microsoft")
        )
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
    {
        item["sourceUrl"] = json!(url.as_str());
    }
}

fn conversation(v: &Value, chat: &str, me: &str, db: Option<&Connection>) -> Read<Value> {
    let mut title = text(&v["topic"]).trim().to_owned();
    if title.is_empty()
        && let Some(members) = v["members"].as_array()
    {
        title = members
            .iter()
            .filter(|m| m["userId"] != me)
            .map(|m| text(&m["displayName"]))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("、");
    }
    if title.is_empty() {
        title = "未命名会话".to_owned();
    }
    let kind = match text(&v["chatType"]) {
        k @ ("group" | "meeting" | "oneOnOne") => k,
        _ => "unknown",
    };
    let mut item = json!({"id":chat,"title":title,"kind":kind});
    if timestamp(&v["lastUpdatedDateTime"]).is_ok() {
        item["updatedAt"] = v["lastUpdatedDateTime"].clone();
    }
    let preview = &v["lastMessagePreview"];
    if let Ok(mid) = id(&preview["id"])
        && !deleted(preview)
        && permitted(db, chat, Some(mid))?
    {
        let content: String = original(preview).chars().take(160).collect();
        if !content.is_empty() {
            item["preview"] = json!(content);
        }
    }
    source_url(v, &mut item);
    Ok(item)
}

pub(super) fn deleted(v: &Value) -> bool {
    !v["deletedDateTime"].is_null() || v.get("@removed").is_some()
}

pub(super) fn message(v: &Value, chat: &str, me: &str, unavailable: bool) -> Value {
    let mut item = json!({"id":v["id"],"chatId":chat,"createdAt":v["createdDateTime"],"senderName":"",
        "text":"","media":[],"direction":"unknown","unavailable":unavailable,"deleted":deleted(v)});
    if unavailable || deleted(v) {
        return item;
    }
    let user = &v["from"]["user"];
    item["direction"] = json!(match text(&user["id"]) {
        "" => "unknown",
        s if s == me => "out",
        _ => "in",
    });
    item["senderName"] = json!(
        [
            text(&user["displayName"]),
            text(&v["from"]["application"]["displayName"])
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("发送者未提供")
    );
    item["text"] = json!(original(v));
    if timestamp(&v["lastModifiedDateTime"]).is_ok()
        && v["lastModifiedDateTime"] != v["createdDateTime"]
    {
        item["modifiedAt"] = v["lastModifiedDateTime"].clone();
    }
    source_url(v, &mut item);
    item
}

pub(super) fn original(v: &Value) -> String {
    let body = &v["body"];
    let content = text(&body["content"]);
    if !text(&body["contentType"]).eq_ignore_ascii_case("html") {
        return content.to_owned();
    }
    static TAGS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<script\b[^>]*>.*?(?:</script>|$)|<style\b[^>]*>.*?(?:</style>|$)|(<br\s*/?\s*>|</(?:p|div|li)>)|<[^>]*>").unwrap()
    });
    static ENTITY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)&(nbsp|amp|lt|gt|quot|apos|#\d+|#x[\da-f]+);").unwrap());
    let plain = TAGS.replace_all(
        content,
        |caps: &regex::Captures| if caps.get(1).is_some() { "\n" } else { "" },
    );
    ENTITY
        .replace_all(&plain, |caps: &regex::Captures| {
            let code = caps[1].to_ascii_lowercase();
            let ch = match code.as_str() {
                "nbsp" => Some(' '),
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                s if s.starts_with("#x") => u32::from_str_radix(&s[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                s => s[1..].parse().ok().and_then(char::from_u32),
            };
            ch.filter(|c| *c != '\0')
                .map_or_else(|| caps[0].to_owned(), |c| c.to_string())
        })
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_survives_reopening_and_never_shortens() {
        let now = timestamp(&json!("2026-12-19T00:00:00Z"))
            .unwrap()
            .timestamp_millis();
        assert_eq!(retry_ms(Some("Sat, 19 Dec 2026 00:02:00 GMT"), now), 120000);
        for (v, expected) in [
            (None, 60000),
            (Some("bad"), 60000),
            (Some("1.25"), 1250),
            (Some("0"), 1000),
        ] {
            assert_eq!(retry_ms(v, now), expected)
        }
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("db");
        let local = std::sync::Mutex::new(Connection::open(&path).unwrap());
        let store = Store {
            local: &local,
            legacy: Path::new(""),
        };
        store.init().unwrap();
        assert_eq!(
            throttle(&store.lock().unwrap(), now, Some(now + 120000))
                .unwrap_err()
                .0,
            429
        );
        drop(local);
        let db = Connection::open(path).unwrap();
        assert!(throttle(&db, now + 1000, Some(now + 2000)).is_err());
        assert!(throttle(&db, now + 119999, None).is_err());
        throttle(&db, now + 120000, None).unwrap();
    }

    #[test]
    fn pagination_stays_on_the_original_chat() {
        let base = Url::parse(&format!("{GRAPH}/chats/19:a@b/messages")).unwrap();
        assert!(
            cursor(
                &base,
                &format!("{GRAPH}/chats/19%3Aa%40b/messages?$skiptoken=next"),
                400
            )
            .is_ok()
        );
        for link in [
            "https://other.invalid/v1.0/chats/19:a@b/messages",
            "https://graph.microsoft.com/v1.0/chats/b/messages",
            "https://graph.microsoft.com/v1.0/chats/19:a@b%2Fmessages",
            "https://user@graph.microsoft.com/v1.0/chats/19:a@b/messages",
            "https://graph.microsoft.com/v1.0/chats/19:a@b/messages#fragment",
        ] {
            assert_eq!(cursor(&base, link, 400).unwrap_err().0, 400);
        }
    }

    #[test]
    fn revoked_or_deleted_messages_have_no_text_sender_or_link() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE source_message_revocations(source TEXT,message_id TEXT);
            INSERT INTO source_message_revocations VALUES('teams:c','c:m');
            CREATE TABLE teams_chat_access(chat_id TEXT,available INTEGER);
            INSERT INTO teams_chat_access VALUES('blocked',0);
            CREATE TABLE source_lifecycle(source TEXT,revoked_at TEXT);
            INSERT INTO source_lifecycle VALUES('teams:revoked','today');",
        )
        .unwrap();
        assert!(!permitted(Some(&db), "revoked", None).unwrap());
        assert!(!permitted(Some(&db), "blocked", None).unwrap());
        assert!(permitted(Some(&db), "c", None).unwrap());
        let mut v = json!({"id":"m","from":{"user":{"displayName":"private","id":"me"}},
            "webUrl":"https://teams.microsoft.com/private","body":{"content":"private"}});
        let allowed = permitted(Some(&db), "c", Some("m")).unwrap();
        assert!(!allowed);
        let hidden = message(&v, "c", "me", !allowed);
        assert!(!hidden.to_string().contains("private"));
        let chat = json!({"lastMessagePreview":v});
        assert!(
            conversation(&chat, "c", "me", Some(&db))
                .unwrap()
                .get("preview")
                .is_none()
        );
        v["deletedDateTime"] = json!("2026-12-10T00:00:00Z");
        assert!(
            !message(&v, "c", "me", false)
                .to_string()
                .contains("private")
        );
    }

    #[test]
    fn visible_message_has_plain_text_and_verified_direction() {
        let v = json!({"from":{"user":{"id":"me"}},"webUrl":"javascript:example",
            "body":{"contentType":"html","content":"<p>Hello &amp; &#65;</p><script>hidden</script>"}});
        let item = message(&v, "c", "me", false);
        assert_eq!(item["text"], "Hello & A");
        assert_eq!(item["direction"], "out");
        assert!(item.get("sourceUrl").is_none());
    }

    #[test]
    fn stale_preview_cannot_revive_a_withdrawn_message() {
        let local = std::sync::Mutex::new(Connection::open_in_memory().unwrap());
        let store = Store {
            local: &local,
            legacy: Path::new(""),
        };
        store.init().unwrap();
        let db = store.lock().unwrap();
        let rows = [
            json!({"id":"c","lastMessagePreview":{"id":"1","body":{"content":"withdrawn text"}}}),
            json!({"id":"c","lastMessagePreview":{"id":"1","deletedDateTime":"now"}}),
        ];
        let page = chats(&db, None, "me", &rows).unwrap();
        assert!(!page.to_string().contains("withdrawn text"));
        assert!(!source_allowed(&db, "c", Some("1")).unwrap());
        assert!(source_allowed(&db, "other", Some("1")).unwrap());
    }
}
