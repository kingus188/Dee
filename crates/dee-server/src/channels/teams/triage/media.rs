use super::*;
use regex::Regex;
use rusqlite::params;
use std::sync::LazyLock;

pub(super) fn init(db: &Connection) -> Read<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS teams_archive_media(
        id TEXT PRIMARY KEY,chat_id TEXT NOT NULL,message_id TEXT NOT NULL,source TEXT NOT NULL,
        name TEXT NOT NULL,kind TEXT NOT NULL,url TEXT,mime TEXT,bytes BLOB,status TEXT NOT NULL,
        error TEXT NOT NULL DEFAULT '',attempts INTEGER NOT NULL DEFAULT 0,retry_at INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX IF NOT EXISTS teams_archive_media_message ON teams_archive_media(chat_id,message_id);
        CREATE INDEX IF NOT EXISTS teams_archive_media_pending ON teams_archive_media(status,retry_at);").map_err(failure)
}

pub(super) fn record(db: &Connection, cid: &str, mid: &str, v: &Value) -> Read<()> {
    db.execute(
        "DELETE FROM teams_archive_media WHERE chat_id=? AND message_id=?",
        [cid, mid],
    )
    .map_err(failure)?;
    let add = |source: &str, name: &str, kind: &str, url: Option<&str>, status: &str| {
        let key = format!(
            "{:x}",
            Sha256::digest(json!([cid, mid, source]).to_string())
        );
        db.execute("INSERT OR IGNORE INTO teams_archive_media(id,chat_id,message_id,source,name,kind,url,status) VALUES(?,?,?,?,?,?,?,?)",
            params![key,cid,mid,source,name,kind,url,status]).map_err(failure)
    };
    if let Some(files) = v["attachments"].as_array() {
        for (i, f) in files.iter().enumerate() {
            let url = f["contentUrl"].as_str().filter(|s| {
                Url::parse(s).is_ok_and(|u| {
                    u.scheme() == "https" && u.username().is_empty() && u.password().is_none()
                })
            });
            add(
                &format!("attachment:{}", f["id"].as_str().unwrap_or(&i.to_string())),
                f["name"].as_str().unwrap_or("附件"),
                "file",
                url,
                if url.is_some() {
                    "reference"
                } else {
                    "unavailable"
                },
            )?;
        }
    }
    static IMAGES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<img\b[^>]*\bsrc\s*=\s*["']?[^"'\s>]*?/hostedContents/([^/?#"'\s>]+)/(?:\$value|%24value)"#).unwrap()
    });
    for (i, cap) in IMAGES
        .captures_iter(text(&v["body"]["content"]))
        .enumerate()
    {
        let source =
            url::form_urlencoded::parse(format!("id={}", cap[1].replace('+', "%2B")).as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
        if id(&json!(source)).is_ok() && !source.contains(['/', '\\', '%', '\u{fffd}']) {
            add(
                &source,
                &format!("截图 {}", i + 1),
                "image",
                None,
                "pending",
            )?;
        }
    }
    Ok(())
}

fn image(
    store: &Store<'_>,
    me: Option<&str>,
    key: &str,
) -> Read<(String, String, Vec<u8>, [i64; 4])> {
    let db = store.lock()?;
    let old = legacy(store.legacy)?;
    for (conn, legacy) in [(Some(&*db), false), (old.as_ref(), true)] {
        let Some(conn) = conn else { continue };
        if !has_table(conn, "teams_archive_media")? {
            continue;
        }
        if legacy {
            let Some(me) = me else { continue };
            if !has_table(conn, "teams_archive_meta")? || !conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM teams_archive_meta WHERE key='owner' AND value=?)",
                [format!("{:x}", Sha256::digest(me))],
                |row| row.get::<_, bool>(0),
            ).map_err(failure)? {
                continue;
            }
        }
        let Some((cid, mid, name, mime, bytes)) = conn.query_row(
            "SELECT chat_id,message_id,name,mime,bytes FROM teams_archive_media
             WHERE id=? AND status='ready' AND kind='image' AND length(bytes) BETWEEN 1 AND 5242880",
            [key],
            |row| Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Vec<u8>>(4)?,
            )),
        ).optional().map_err(failure)? else {continue};
        if !messages::permitted(Some(&db), &cid, Some(&mid))?
            || !messages::permitted(old.as_ref(), &cid, Some(&mid))?
            || (legacy && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM teams_archive_messages WHERE chat_id=? AND id=?)",
                [&cid,&mid], |row| row.get::<_,bool>(0),
            ).map_err(failure)?) {
            break;
        }
        let raw = conn
            .query_row(
                "SELECT value FROM teams_archive_messages WHERE chat_id=? AND id=?",
                [&cid, &mid],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(failure)?;
        if raw
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .is_none_or(|v| messages::deleted(&v))
        {
            break;
        }
        return Ok((name, mime, bytes, access::stamp(&db, old.as_ref(), &cid)?));
    }
    Err(error(404, "截图尚未保存或不可读取"))
}

pub(crate) fn screenshot(app: &App, key: &str) -> Read<(String, String, Vec<u8>)> {
    let missing = || error(404, "截图尚未保存或不可读取");
    if key.len() != 64
        || !key
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
    {
        return Err(missing());
    }
    let ledger = super::ledger(app);
    let store = Store {
        local: &app.db,
        legacy: &ledger,
    };
    // Only a live Graph identity can authorize reading a legacy account's archive.
    let (name, mime, bytes, _) = image(&store, None, key)?;
    if !crate::conversations::attachments::valid_image(&mime, &bytes) {
        return Err(missing());
    }
    Ok((name, mime, bytes))
}

pub(in crate::channels) async fn read_image(store: &Store<'_>, me: &str, key: &str) -> Read<Value> {
    let saved = image(store, Some(me), key)?;
    let parts = tools::parts("screenshot", &saved.1, &saved.2).await?;
    if !parts.iter().any(|p| p["type"] == "image") || image(store, Some(me), key)? != saved {
        return Err(changed());
    }
    Ok(json!({"data":{"id":key,"name":saved.0},"parts":parts}))
}

pub(in crate::channels) fn rows(db: &Connection, cid: &str, mid: &str) -> Read<Vec<Value>> {
    if !has_table(db, "teams_archive_media")? {
        return Ok(vec![]);
    }
    db.prepare("SELECT id,name,kind,status,url,error FROM teams_archive_media WHERE chat_id=? AND message_id=? ORDER BY id").map_err(failure)?
    .query_map([cid,mid],|r|{
        let s=|i|r.get::<_,String>(i);
        let mut row=json!({"id":s(0)?,"name":s(1)?,"kind":s(2)?,"status":s(3)?});
        if let Some(url)=r.get::<_,Option<String>>(4)? && Url::parse(&url).is_ok_and(|u|u.scheme()=="https"&&u.username().is_empty()&&u.password().is_none()){row["url"]=json!(url)}
        if !s(5)?.is_empty(){row["error"]=json!(s(5)?)}
        Ok(row)
    }).map_err(failure)?.collect::<rusqlite::Result<_>>().map_err(failure)
}

const DUE:&str="FROM teams_archive_media m WHERE kind='image' AND status IN ('pending','failed') AND attempts<3 AND retry_at<=?
    AND NOT EXISTS(SELECT 1 FROM source_message_revocations r WHERE r.source='teams:'||m.chat_id AND r.message_id=m.chat_id||':'||m.message_id)
    AND NOT EXISTS(SELECT 1 FROM source_lifecycle l WHERE l.source='teams:'||m.chat_id AND l.revoked_at IS NOT NULL)
    AND NOT EXISTS(SELECT 1 FROM teams_chat_access a WHERE a.chat_id=m.chat_id AND a.available=0)";
pub(super) fn pending(db: &Connection) -> Read<bool> {
    db.query_row(
        &format!("SELECT EXISTS(SELECT 1 {DUE})"),
        [Utc::now().timestamp_millis()],
        |r| r.get(0),
    )
    .map_err(failure)
}

pub(in crate::channels) async fn download(
    session: &mut Session,
    client: &Client,
    store: &Store<'_>,
) -> Read<()> {
    let jobs = store
        .lock()?
        .prepare(&format!(
            "SELECT id,chat_id,message_id,source {DUE} ORDER BY retry_at,id LIMIT 8"
        ))
        .map_err(failure)?
        .query_map([Utc::now().timestamp_millis()], |r| {
            Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?])
        })
        .map_err(failure)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(failure)?;
    for [key, cid, mid, source] in jobs {
        let allowed = || -> Read<Option<[i64; 4]>> {
            let db = store.lock()?;
            let old = legacy(store.legacy)?;
            if !messages::permitted(Some(&db), &cid, Some(&mid))?
                || !messages::permitted(old.as_ref(), &cid, Some(&mid))?
            {
                return Ok(None);
            }
            Ok(Some(access::stamp(&db, old.as_ref(), &cid)?))
        };
        let Some(stamp) = allowed()? else { continue };
        let result = async {
            let mut url = messages::chat_url(&cid)?;
            if [&mid, &source]
                .iter()
                .any(|v| id(&json!(v)).is_err() || v.contains(['/', '\\', '%']))
            {
                return Err(error(502, INVALID));
            }
            url.path_segments_mut()
                .map_err(|_| error(502, INVALID))?
                .extend([&mid, "hostedContents", &source, "$value"]);
            let response = session.graph(client, url, store, None).await?;
            let mime = response
                .headers()
                .get("content-type")
                .and_then(|s| s.to_str().ok())
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .to_owned();
            if !matches!(
                mime.as_str(),
                "image/png" | "image/jpeg" | "image/gif" | "image/webp"
            ) {
                return Err(error(502, INVALID));
            }
            let bytes = tools::bytes(response).await?;
            tools::parts("screenshot", &mime, &bytes).await?;
            Ok((mime, bytes))
        }
        .await;
        if allowed()? != Some(stamp) {
            continue;
        }
        match result {
            Ok((mime, bytes)) => {
                store.lock()?.execute("UPDATE teams_archive_media SET mime=?,bytes=?,status='ready',error='',attempts=0,retry_at=0 WHERE id=?",params![mime,bytes,key]).map_err(failure)?;
            }
            Err(e) if matches!(e.0, 401 | 429) => return Err(e),
            Err(_) => {
                store.lock()?.execute("UPDATE teams_archive_media SET status='failed',error='截图未保存',attempts=attempts+1,retry_at=? WHERE id=?",params![Utc::now().timestamp_millis()+300_000,key]).map_err(failure)?;
            }
        }
    }
    Ok(())
}
