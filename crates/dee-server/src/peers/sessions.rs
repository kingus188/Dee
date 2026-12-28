use super::{device, param, text, uuid};
use crate::{
    api::reply::{Reply, error, failure},
    clock::now,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

const MAX_SAFE: i64 = 9_007_199_254_740_991;
const SESSIONS: &str = "/api/peers/sessions";
const CONVERSATIONS: &str = "/api/peers/conversations";

pub(super) fn init(db: &Connection) -> rusqlite::Result<()> {
    // A catalog can be empty, and an uploaded snapshot can outlive its catalog entry.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS desktop_catalogs(device TEXT PRIMARY KEY, synced_at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS desktop_sessions(
            device TEXT NOT NULL, session TEXT NOT NULL, agent TEXT NOT NULL,
            position INTEGER, status TEXT,
            conversation_id INTEGER UNIQUE REFERENCES conversations(id), revision INTEGER,
            PRIMARY KEY(device,session),
            CHECK((conversation_id IS NULL) = (revision IS NULL))
         );
         CREATE TEMP VIEW IF NOT EXISTS desktop_mirrors AS
            SELECT id,removed,archived_at FROM conversations c
            WHERE channel='desktop' AND fork_of IS NULL AND (removed=1 OR (
                NOT EXISTS(SELECT 1 FROM source_lifecycle WHERE source='conv:'||c.id AND revoked_at IS NOT NULL)
                AND NOT EXISTS(SELECT 1 FROM source_message_revocations WHERE source='conv:'||c.id)
            ));",
    )
}

fn address(agent: &str, session: &str) -> bool {
    match agent {
        "pi" => session.strip_prefix("pi-").is_some_and(|n| {
            !n.starts_with('0')
                && n.bytes().all(|b| b.is_ascii_digit())
                && n.parse::<i64>()
                    .is_ok_and(|id| (1..=MAX_SAFE).contains(&id))
        }),
        "codex" | "claude" | "acp" | "omp" => uuid(session),
        _ => false,
    }
}

fn catalog(db: &Connection, b: &Value) -> rusqlite::Result<Reply> {
    let (Some(node), Some(items)) = (
        b["deviceId"].as_str().filter(|s| device(s)),
        b["items"].as_array().filter(|a| a.len() <= 500),
    ) else {
        return Ok(error(400, "Agent 会话目录无效或超过五百条"));
    };
    let mut ids = HashSet::new();
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let agent = text(&item["agent"]);
        let session = text(&item["sessionId"]);
        if !address(agent, session) || !ids.insert(session) {
            return Ok(error(400, "Agent 会话目录地址无效或重复"));
        }
        let status = item["status"].as_str();
        if item.get("status").is_some()
            && !matches!(
                status,
                Some(
                    "idle"
                        | "running"
                        | "waiting"
                        | "done"
                        | "failed"
                        | "cancelled"
                        | "interrupted"
                )
            )
        {
            return Ok(error(400, "Agent 会话目录状态无效"));
        }
        entries.push((agent, session, status));
    }

    let tx = db.unchecked_transaction()?;
    if tx.query_row(
        "SELECT count(*) >= 100 FROM desktop_catalogs WHERE device<>?",
        [node],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(error(409, "登记设备数量已达上限"));
    }
    tx.execute(
        "INSERT INTO desktop_catalogs(device,synced_at) VALUES(?,?)
        ON CONFLICT(device) DO UPDATE SET synced_at=excluded.synced_at",
        params![node, now()],
    )?;
    tx.execute(
        "UPDATE desktop_sessions SET position=NULL,status=NULL WHERE device=?",
        [node],
    )?;
    {
        let mut save = tx.prepare(
            "INSERT INTO desktop_sessions(device,session,agent,position,status)
            VALUES(?,?,?,?,?) ON CONFLICT(device,session) DO UPDATE SET position=excluded.position,
            status=excluded.status WHERE agent=excluded.agent",
        )?;
        for (i, (agent, session, status)) in entries.into_iter().enumerate() {
            if save.execute(params![node, session, agent, i, status])? == 0 {
                return Ok(error(409, "本机对话 Agent 冲突"));
            }
        }
    }
    tx.execute("DELETE FROM desktop_sessions WHERE device=? AND position IS NULL AND conversation_id IS NULL", [node])?;
    tx.commit()?;
    Ok((200, json!({"count":items.len()})))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Upload<'a> {
    device_id: &'a str,
    session_id: &'a str,
    agent: &'a str,
    revision: i64,
    #[serde(borrow)]
    messages: Vec<Message<'a>>,
}

#[derive(Deserialize, Serialize)]
struct Message<'a> {
    id: &'a str,
    role: &'a str,
    text: &'a str,
}

fn sensitive(s: &str) -> bool {
    static CREDENTIAL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?ix)
            (?:pass(?:word|wd|phrase)|secret|token|api[_\s-]?key|密码|密钥|口令|令牌|authorization|cookie)["'\s]*[:=：]\s*\S
            |(?:bearer|basic)\s+[a-z0-9._~+/=-]{8,}
            |https?://[^\s/@]+:[^\s/@]+@
            |eyJ[a-z0-9_-]{5,}\.[a-z0-9_-]+\.[a-z0-9_-]+
        "#).unwrap()
    });
    s.contains('\0') || crate::personal::secret(s) || CREDENTIAL.is_match(s)
}

fn upload(db: &Connection, b: &Value) -> rusqlite::Result<Reply> {
    let invalid = || error(400, "本机对话格式无效");
    if !b["messages"]
        .as_array()
        .is_some_and(|a| (1..=10000).contains(&a.len()) && a.iter().all(Value::is_object))
    {
        return Ok(invalid());
    }
    let Ok(value) = Upload::deserialize(b) else {
        return Ok(invalid());
    };
    let Upload {
        device_id: node,
        session_id: session,
        agent,
        revision,
        ref messages,
    } = value;
    if !device(node) || !address(agent, session) || !(1..=MAX_SAFE).contains(&revision) {
        return Ok(invalid());
    }
    let mut ids = HashSet::new();
    for m in messages {
        if !matches!(m.role, "user" | "assistant")
            || m.id.trim().is_empty()
            || m.id.encode_utf16().count() > 200
            || m.text.encode_utf16().count() > 1_000_000
            || !ids.insert((m.role, m.id))
        {
            return Ok(error(400, "本机消息格式无效"));
        }
    }
    const LIMIT: usize = 20 * 1024 * 1024;
    if messages.iter().map(|m| m.text.len()).sum::<usize>() > LIMIT
        || serde_json::to_vec(&value)
            .map_err(|_| rusqlite::Error::InvalidQuery)?
            .len()
            > LIMIT
    {
        return Ok(error(413, "本机对话超过 20 MiB"));
    }
    if messages
        .iter()
        .any(|m| sensitive(m.id) || sensitive(m.text))
    {
        return Ok(error(400, "本机消息含敏感信息"));
    }

    let tx = db.unchecked_transaction()?;
    let conflict = || error(409, "本机对话版本冲突");
    let existing = tx
        .query_row(
            "SELECT s.agent,s.conversation_id,s.revision,c.removed
             FROM desktop_sessions s LEFT JOIN desktop_mirrors c ON c.id=s.conversation_id
             WHERE s.device=? AND s.session = ?",
            params![node, session],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<bool>>(3)?,
                ))
            },
        )
        .optional()?;
    let mut keep = 0;
    let mut obsolete = None;
    let id = match existing {
        Some((owner, ..)) if owner != agent => return Ok(conflict()),
        Some((_, Some(id), Some(old), Some(removed))) => {
            if removed {
                return Ok((200, json!({"id":id,"revision":revision,"removed":true})));
            }
            if revision < old {
                return Ok(conflict());
            }
            // Preserve entry IDs for the unchanged prefix. Never replace unattributed entries.
            let mut stmt = tx.prepare(
                "SELECT id,kind,text,extra->>'desktopMessageId' FROM entries
                 WHERE conversation_id=? ORDER BY id",
            )?;
            let mut rows = stmt.query([id])?;
            while let Some(row) = rows.next()? {
                let Some(source) = row.get::<_, Option<String>>(3)? else {
                    return Ok(conflict());
                };
                if obsolete.is_none()
                    && let Some(m) = messages.get(keep)
                    && m.id == source
                    && m.role == row.get::<_, String>(1)?
                    && m.text == row.get::<_, String>(2)?
                {
                    keep += 1;
                } else {
                    let entry = row.get::<_, i64>(0)?;
                    let range = obsolete.get_or_insert((entry, entry));
                    range.1 = entry;
                }
            }
            if revision == old {
                return Ok(if keep == messages.len() && obsolete.is_none() {
                    (200, json!({"id":id,"revision":revision}))
                } else {
                    conflict()
                });
            }
            id
        }
        None | Some((_, None, None, ..)) => {
            let text = messages
                .iter()
                .find(|m| m.role == "user")
                .map(|m| m.text.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("本机对话");
            let title = String::from_utf16_lossy(&text.encode_utf16().take(48).collect::<Vec<_>>());
            tx.execute(
                "INSERT INTO conversations(title,created_at,channel) VALUES(?,?,'desktop')",
                params![title, now()],
            )?;
            tx.last_insert_rowid()
        }
        _ => return Ok(conflict()),
    };
    if !(1..=MAX_SAFE).contains(&id) {
        return Ok(error(409, "本机对话 ID 超出安全范围"));
    }
    tx.execute(
        "INSERT INTO desktop_sessions(device,session,agent,conversation_id,revision)
        VALUES(?,?,?,?,?) ON CONFLICT(device,session) DO UPDATE SET
        conversation_id=excluded.conversation_id, revision=excluded.revision",
        params![node, session, agent, id, revision],
    )?;
    {
        // The desktop protocol has no message timestamp. Record when each entry was imported.
        let at = chrono::Utc::now().timestamp_millis();
        let mut add = tx
            .prepare("INSERT INTO entries(conversation_id,kind,text,at,extra) VALUES(?,?,?,?,?)")?;
        for m in &messages[keep..] {
            add.execute(params![
                id,
                m.role,
                m.text,
                at,
                json!({"desktopMessageId":m.id}).to_string()
            ])?;
            if !(1..=MAX_SAFE).contains(&tx.last_insert_rowid()) {
                return Ok(error(409, "本机消息 ID 超出安全范围"));
            }
        }
    }
    if let Some((first, last)) = obsolete {
        tx.execute(
            "DELETE FROM entries WHERE conversation_id=? AND id BETWEEN ? AND ?",
            params![id, first, last],
        )?;
    }
    tx.commit()?;
    Ok((200, json!({"id":id,"revision":revision})))
}

fn transcript(db: &Connection, id: i64, item: &mut Value) -> rusqlite::Result<()> {
    let mut stmt = db.prepare(
        "SELECT extra->>'desktopMessageId',kind,text FROM entries
        WHERE conversation_id=? ORDER BY id DESC LIMIT 201",
    )?;
    let mut rows = stmt.query([id])?;
    let mut messages = vec![];
    let mut remaining = 64_000;
    while let Some(r) = rows.next()? {
        if messages.len() == 200 || remaining == 0 {
            item["truncated"] = true.into();
            break;
        }
        let text = r.get::<_, String>(2)?;
        let mut start = text.len();
        for (i, ch) in text.char_indices().rev() {
            if ch.len_utf16() > remaining {
                item["truncated"] = true.into();
                remaining = 0;
                break;
            }
            remaining -= ch.len_utf16();
            start = i;
        }
        messages.push(
            json!({"id":r.get::<_,String>(0)?,"role":r.get::<_,String>(1)?,"text":&text[start..]}),
        );
    }
    messages.reverse();
    item["messages"] = messages.into();
    Ok(())
}

fn read(
    db: &Connection,
    node: &str,
    agent: Option<&str>,
    session: Option<&str>,
) -> rusqlite::Result<Reply> {
    if !device(node) {
        return Ok(error(400, "deviceId 必须为 desktop-UUID"));
    }
    if (agent.is_some() || session.is_some())
        && !address(agent.unwrap_or_default(), session.unwrap_or_default())
    {
        return Ok(error(400, "Agent 会话地址无效"));
    }
    let mut stmt = db.prepare(
        "SELECT s.agent,s.session,s.position,s.status,d.synced_at,s.conversation_id
        FROM desktop_sessions s LEFT JOIN desktop_catalogs d ON d.device=s.device
        LEFT JOIN desktop_mirrors c ON c.id=s.conversation_id
        WHERE s.device=?1 AND (?2 IS NULL OR (s.agent=?2 AND s.session = ?3))
        AND (s.conversation_id IS NULL OR (c.removed=0 AND c.archived_at IS NULL))
        ORDER BY s.position IS NULL,s.position,s.conversation_id",
    )?;
    let mut rows = stmt.query(params![node, agent, session])?;
    let mut items = vec![];
    while let Some(r) = rows.next()? {
        let mut item = json!({"agent":r.get::<_,String>(0)?,"sessionId":r.get::<_,String>(1)?});
        if r.get::<_, Option<i64>>(2)?.is_some() {
            if let Some(status) = r.get::<_, Option<String>>(3)? {
                item["status"] = status.into();
            }
            item["syncedAt"] = r.get::<_, String>(4)?.into();
        } else {
            item["status"] = "snapshot".into();
        }
        if session.is_some() {
            if let Some(id) = r.get::<_, Option<i64>>(5)? {
                transcript(db, id, &mut item)?;
            } else {
                item["messages"] = json!([]);
            }
            return Ok((200, json!({"item":item})));
        }
        items.push(item);
    }
    if session.is_some() {
        return Ok(error(404, "本机 Agent 会话尚未同步或已移除"));
    }
    Ok((200, json!({"items":items})))
}

pub(super) fn dispatch(db: &Connection, method: &str, url: &str, b: &Value) -> Option<Reply> {
    let path = url.split('?').next()?;
    let result = match (method, path) {
        ("POST", CONVERSATIONS) => upload(db, b),
        ("POST", SESSIONS) => catalog(db, b),
        ("GET", SESSIONS) => {
            let node = param(url, "nodeId")?;
            if node == "server" {
                return None;
            }
            read(
                db,
                &node,
                param(url, "agent").as_deref(),
                param(url, "sessionId").as_deref(),
            )
        }
        _ => return None,
    };
    Some(result.unwrap_or_else(failure))
}

#[cfg(test)]
mod tests {
    use super::*;
    const NODE: &str = "desktop-00000000-0000-4000-8000-000000000001";
    const OTHER: &str = "desktop-00000000-0000-4000-8000-000000000002";
    const SID: &str = "10000000-0000-4000-8000-000000000001";

    fn open(path: &std::path::Path) -> Connection {
        let db = Connection::open(path).unwrap();
        crate::conversations::init_schema(&db).unwrap();
        crate::history::init(&db).unwrap();
        init(&db).unwrap();
        db
    }
    fn fixture() -> Value {
        json!({"deviceId":NODE,"agent":"codex","sessionId":SID,"revision":1,"conversationId":1,
            "messages":[{"role":"user","text":" 问题 ","id":"1","nativeId":"private"},
                        {"role":"assistant","text":"回答","id":"1"}]})
    }
    fn post(db: &Connection, b: &Value) -> Reply {
        dispatch(db, "POST", CONVERSATIONS, b).unwrap()
    }
    fn sync(db: &Connection, items: Value) -> Reply {
        dispatch(
            db,
            "POST",
            SESSIONS,
            &json!({"deviceId":NODE,"items":items}),
        )
        .unwrap()
    }
    fn get(db: &Connection, query: &str) -> Reply {
        dispatch(
            db,
            "GET",
            &format!("{SESSIONS}?nodeId={NODE}{query}"),
            &Value::Null,
        )
        .unwrap()
    }
    fn detail(db: &Connection) -> Reply {
        get(db, &format!("&agent=codex&sessionId={SID}"))
    }

    #[test]
    fn catalog_and_snapshot_survive_reopen_and_respect_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite");
        let db = open(&path);
        let item = json!({"agent":"codex","sessionId":SID,"nativeId":"private","status":"idle"});
        assert_eq!(sync(&db, json!([item])), (200, json!({"count":1})));
        let empty = detail(&db).1;
        assert!(empty["item"]["syncedAt"].is_string());
        assert_eq!(empty["item"]["messages"], json!([]));
        assert!(!empty.to_string().contains("private"));
        let mut body = fixture();
        let saved = post(&db, &body);
        assert_eq!(saved, (200, json!({"id":1,"revision":1})));
        drop(db);
        let db = open(&path);
        assert_eq!(post(&db, &body), saved);
        let transcript = detail(&db).1;
        assert_eq!(transcript["item"]["status"], "idle");
        assert_eq!(transcript["item"]["messages"][1], body["messages"][1]);
        assert!(!transcript.to_string().contains("private"));
        assert_eq!(sync(&db, json!([])).0, 200);
        assert_eq!(
            get(&db, "").1,
            json!({"items":[{"agent":"codex","sessionId":SID,"status":"snapshot"}]})
        );
        assert_eq!(sync(&db, json!([item])).0, 200);
        db.execute("UPDATE conversations SET archived_at='x'", [])
            .unwrap();
        assert_eq!(get(&db, "").1, json!({"items":[]}));
        assert_eq!(detail(&db).0, 404);
        db.execute("UPDATE conversations SET archived_at=NULL,removed=1", [])
            .unwrap();
        body["revision"] = json!(2);
        assert_eq!(
            post(&db, &body),
            (200, json!({"id":1,"revision":2,"removed":true}))
        );
        assert_eq!(detail(&db).0, 404);
        assert_eq!(get(&db, "").1, json!({"items":[]}));
    }

    #[test]
    fn revisions_are_atomic_and_scoped_by_device_and_agent() {
        let db = open(":memory:".as_ref());
        db.execute_batch(
            "INSERT INTO conversations(title,created_at) VALUES('web','now');
            INSERT INTO entries(conversation_id,kind,text,at) VALUES(1,'user','web',1);",
        )
        .unwrap();
        let mut b = fixture();
        assert_eq!(post(&db, &b), (200, json!({"id":2,"revision":1})));
        assert!(
            db.query_row(
                "SELECT channel='desktop' AND title='问题' FROM conversations WHERE id=2",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
        );
        b["messages"][1]["text"] = json!("修改");
        assert_eq!(post(&db, &b).0, 409);
        b["revision"] = json!(2);
        b["agent"] = json!("omp");
        assert_eq!(post(&db, &b).0, 409);
        b["agent"] = json!("codex");
        b["deviceId"] = json!(OTHER);
        assert_eq!(post(&db, &b), (200, json!({"id":3,"revision":2})));
        assert_eq!(detail(&db).1["item"]["messages"][1]["text"], "回答");
        b["deviceId"] = json!(NODE);
        assert_eq!(post(&db, &b), (200, json!({"id":2,"revision":2})));
        assert_eq!(post(&db, &fixture()).0, 409);
        assert_eq!(detail(&db).1["item"]["messages"][1]["text"], "修改");
        assert!(db.query_row("SELECT count(*)=5 AND sum(id=1 AND text='web')=1 AND sum(id=2 AND conversation_id=2)=1 FROM entries",[],|r|r.get::<_,bool>(0)).unwrap());
        b["revision"] = json!(3);
        b["messages"] = json!([{"role":"assistant","text":"摘要","id":"shared-summary"}]);
        assert_eq!(post(&db, &b).0, 200);
        assert_eq!(detail(&db).1["item"]["messages"], b["messages"]);
        db.execute(
            "INSERT INTO entries(conversation_id,kind,text,at) VALUES(2,'user','unknown',1)",
            [],
        )
        .unwrap();
        b["revision"] = json!(4);
        assert_eq!(post(&db, &b).0, 409);
        db.execute("UPDATE conversations SET channel='web' WHERE id=2", [])
            .unwrap();
        assert_eq!(post(&db, &b).0, 409);
        assert_eq!(detail(&db).0, 404);
    }

    #[test]
    fn catalog_validation_and_conflicts_do_not_partially_replace_items() {
        let db = open(":memory:".as_ref());
        let pi = json!({"agent":"pi","sessionId":"pi-1"});
        for items in [
            json!([pi, pi]),
            json!([{"agent":"pi","sessionId":"pi-01"}]),
            json!([{"agent":"pi","sessionId":"pi-1","status":null}]),
            json!([{"agent":"pi","sessionId":"pi-1","status":"snapshot"}]),
            json!([{"agent":"pi","sessionId":"pi-9007199254740992"}]),
        ] {
            assert_eq!(sync(&db, items).0, 400);
        }
        assert_eq!(sync(&db, json!([pi])).0, 200);
        assert_eq!(post(&db, &fixture()).0, 200);
        let before = get(&db, "");
        assert_eq!(before.1["items"][0]["sessionId"], "pi-1");
        assert_eq!(sync(&db, json!([{"agent":"omp","sessionId":SID}])).0, 409);
        assert_eq!(get(&db, ""), before);
        assert_eq!(get(&db, "&agent=pi").0, 400);
        assert_eq!(get(&db, "&agent=pi&sessionId=pi%2D1").0, 200);
        assert_eq!(
            dispatch(&db, "GET", "/api/peers/sessions?nodeId=bad", &Value::Null)
                .unwrap()
                .0,
            400
        );
        for url in [SESSIONS, "/api/peers/sessions?nodeId=server", CONVERSATIONS] {
            assert!(dispatch(&db, "GET", url, &Value::Null).is_none());
        }
    }

    #[test]
    fn unsafe_entry_id_rolls_back_the_entire_upload() {
        let db = open(":memory:".as_ref());
        db.execute(
            "INSERT INTO conversations(title,created_at) VALUES('web','now')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO entries(id,conversation_id,kind,text,at) VALUES(?,1,'user','web',1)",
            [MAX_SAFE - 1],
        )
        .unwrap();
        assert_eq!(post(&db, &fixture()).0, 409);
        assert_eq!(detail(&db).0, 404);
        assert!(db.query_row("SELECT (SELECT count(*) FROM entries)=1 AND (SELECT count(*) FROM conversations)=1", [], |r|r.get::<_,bool>(0)).unwrap());
    }

    #[test]
    fn revoked_sources_cannot_be_read_or_reintroduced_by_retries() {
        let db = open(":memory:".as_ref());
        let mut body = fixture();
        assert_eq!(post(&db, &body).0, 200);
        body["revision"] = json!(2);
        for sql in [
            "INSERT INTO source_lifecycle(source,revoked_at) VALUES('conv:1','now')",
            "DELETE FROM source_lifecycle; INSERT INTO source_message_revocations VALUES('conv:1','1','now')",
        ] {
            db.execute_batch(sql).unwrap();
            assert_eq!(detail(&db).0, 404);
            assert_eq!(get(&db, "").1, json!({"items":[]}));
            assert_eq!(post(&db, &body).0, 409);
        }
    }

    #[test]
    fn catalog_capacity_and_upload_bytes_are_bounded() {
        let db = open(":memory:".as_ref());
        let mut items = (1..=501)
            .map(|i| json!({"agent":"pi","sessionId":format!("pi-{i}")}))
            .collect::<Vec<_>>();
        assert_eq!(sync(&db, json!(items)).0, 400);
        items.pop();
        assert_eq!(sync(&db, json!(items)), (200, json!({"count":500})));
        for n in 1..=100 {
            let b =
                json!({"deviceId":format!("desktop-10000000-0000-4000-8000-{n:012}"),"items":[]});
            assert_eq!(
                dispatch(&db, "POST", SESSIONS, &b).unwrap().0,
                if n == 100 { 409 } else { 200 }
            );
        }
        assert_eq!(sync(&db, json!([])).0, 200);
        let mut b = fixture();
        b["messages"] = (1..=7)
            .map(|i| json!({"id":i.to_string(),"role":"assistant","text":"中".repeat(1_000_000)}))
            .collect();
        assert_eq!(post(&db, &b).0, 413);
        assert_eq!(detail(&db).0, 404);
    }

    #[test]
    fn malformed_unknown_or_sensitive_messages_never_create_history() {
        let db = open(":memory:".as_ref());
        let message = fixture()["messages"][0].clone();
        for (key, value) in [
            ("deviceId", json!("server")),
            ("agent", json!("pi")),
            ("agent", json!("other")),
            ("revision", json!(0)),
            ("revision", json!(1.1)),
            ("revision", json!(MAX_SAFE + 1)),
            ("messages", json!([message, message])),
            ("messages", json!([])),
            ("messages", json!([["id", "user", "text"]])),
            (
                "messages",
                json!([{"id":"x","role":"user","text":json!({"apiKey":"fixture"}).to_string()}]),
            ),
            ("messages", json!([{"id":"x","role":"tool","text":"tool"}])),
            (
                "messages",
                json!([{"id":"x","role":"user","text":"😀".repeat(500001)}]),
            ),
            (
                "messages",
                json!([{"id":"x","role":"user","text":format!("token={}", "x".repeat(12))}]),
            ),
        ] {
            let mut b = fixture();
            b[key] = value;
            assert_eq!(post(&db, &b).0, 400, "{key}");
        }
        assert_eq!(get(&db, "").1, json!({"items":[]}));
        assert_eq!(
            db.query_row("SELECT count(*) FROM conversations", [], |r| r
                .get::<_, usize>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn transcript_keeps_latest_200_and_last_64000_utf16_units() {
        let db = open(":memory:".as_ref());
        let mut b = fixture();
        b["messages"] = (0..201)
            .map(|i| json!({"id":i.to_string(),"role":"user","text":"x"}))
            .collect();
        assert_eq!(post(&db, &b).0, 200);
        let read = detail(&db).1;
        assert_eq!(read["item"]["truncated"], true);
        assert_eq!(
            read["item"]["messages"],
            json!(&b["messages"].as_array().unwrap()[1..])
        );
        b["revision"] = json!(2);
        b["messages"] = json!([{"id":"2","role":"user","text":"😀".repeat(32001)},{"id":"3","role":"assistant","text":"结束"}]);
        assert_eq!(post(&db, &b).0, 200);
        let read = detail(&db).1;
        assert_eq!(read["item"]["messages"][0]["text"], "😀".repeat(31999));
        assert_eq!(read["item"]["messages"][1]["text"], "结束");
        assert_eq!(read["item"]["truncated"], true);
    }
}
