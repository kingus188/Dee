//! Offline import of the private, settled subset of the Pi Durable v1 store.
pub(crate) mod business;
#[cfg(test)]
mod business_tests;
mod files;
#[cfg(test)]
mod history_tests;
mod task_history;
mod transcript;

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

pub(crate) type Db<T> = rusqlite::Result<T>;
const INVALID: rusqlite::Error = rusqlite::Error::InvalidQuery;
const MARKER: &str = "legacy.private.v1";
const FAILED: &str = "旧版数据迁移失败，请核对数据库版本、完整性和访问权限。未写入迁移结果。";
const OFFLINE: &str = "迁移需要已关闭且完成检查点的旧版 SQLite，请保留数据库及其日志文件。";

fn snapshot(path: &Path) -> Result<(u64, std::time::SystemTime), &'static str> {
    let meta = path.symlink_metadata().map_err(|_| OFFLINE)?;
    if !meta.is_file() {
        return Err(OFFLINE);
    }
    // Immutable reads never create a WAL index, but would miss uncheckpointed revocations.
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        if !matches!(fs::symlink_metadata(file),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            return Err(OFFLINE);
        }
    }
    Ok((meta.len(), meta.modified().map_err(|_| OFFLINE)?))
}

pub fn import(db: &Connection, dir: &Path) -> Result<(), String> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(|_| FAILED)?;
    if exists(&tx, "SELECT 1 FROM settings WHERE key=?", [MARKER]).map_err(|_| FAILED)? {
        return Ok(());
    }
    let path = dir.join("agent.sqlite");
    if matches!(path.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
        return Ok(());
    }
    if exists(
        &tx,
        "SELECT 1 FROM conversations UNION ALL SELECT 1 FROM entries
         UNION ALL SELECT 1 FROM personal_items UNION ALL SELECT 1 FROM submissions LIMIT 1",
        [],
    )
    .map_err(|_| FAILED)?
        || (tx.table_exists(None, "task_items").map_err(|_| FAILED)?
            && exists(&tx, "SELECT 1 FROM task_items LIMIT 1", []).map_err(|_| FAILED)?)
    {
        return Err("目标库已有对话或个人数据，未合并旧版记录。".into());
    }
    read_offline(&path, |old| migrate(old, &tx))?;
    tx.execute("INSERT INTO settings(key,value) VALUES(?,'done')", [MARKER])
        .map_err(|_| FAILED)?;
    tx.commit().map_err(|_| FAILED.into())
}

pub(crate) fn read_offline<T>(
    path: &Path,
    read: impl FnOnce(&Connection) -> Db<T>,
) -> Result<T, &'static str> {
    let before = snapshot(path)?;
    let mut uri = url::Url::from_file_path(fs::canonicalize(path).map_err(|_| OFFLINE)?)
        .map_err(|_| OFFLINE)?;
    uri.set_query(Some("mode=ro&immutable=1"));
    let old = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| FAILED)?;
    old.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN")
        .map_err(|_| FAILED)?;
    let data = read(&old).map_err(|_| FAILED)?;
    if snapshot(path)? != before {
        return Err(OFFLINE);
    }
    Ok(data)
}

fn exists(db: &Connection, sql: &str, params: impl rusqlite::Params) -> Db<bool> {
    db.prepare(sql)?.exists(params)
}

fn parse(row: &rusqlite::Row<'_>, col: usize) -> Db<Value> {
    serde_json::from_str(&row.get::<_, String>(col)?).map_err(|_| INVALID)
}

fn index(v: &Value) -> Option<usize> {
    usize::try_from(v.as_u64()?).ok()
}

fn descend<'a>(mut value: &'a mut Value, path: &[Value]) -> Option<&'a mut Value> {
    for part in path {
        value = if let Some(key) = part.as_str() {
            if matches!(key, "constructor" | "prototype" | "__proto__") {
                return None;
            }
            value.as_object_mut()?.get_mut(key)?
        } else {
            value.as_array_mut()?.get_mut(index(part)?)?
        };
    }
    Some(value)
}

// Chord stores decoded operations, not JSON Patch. Never fall back to a stale base.
fn apply(doc: &mut Value, ops: Value) -> Option<()> {
    for raw in ops.as_array()? {
        let op = raw.as_array()?;
        match op.as_slice() {
            [verb, value] if verb == "r" => *doc = value.clone(),
            [verb, path, start, count, insert] if verb == "p" => {
                let array = descend(doc, path.as_array()?)?.as_array_mut()?;
                let from = index(start)?;
                let to = from.checked_add(index(count)?)?;
                if to > array.len() {
                    return None;
                }
                array.splice(from..to, insert.as_array()?.iter().cloned());
            }
            [verb, path, order] if verb == "m" => {
                let array = descend(doc, path.as_array()?)?.as_array_mut()?;
                let order = order.as_array()?;
                if order.len() != array.len() {
                    return None;
                }
                let mut seen = HashSet::new();
                let mut sorted = Vec::new();
                for n in order {
                    let i = index(n)?;
                    if !seen.insert(i) {
                        return None;
                    }
                    sorted.push(array.get_mut(i)?.take());
                }
                *array = sorted;
            }
            [verb, path, ..] => {
                let (key, parent) = path.as_array()?.split_last()?;
                let parent = descend(doc, parent)?;
                match (verb.as_str()?, op.len()) {
                    ("s", 3) | ("d", 2) => {
                        if let Some(k) = key.as_str() {
                            if matches!(k, "constructor" | "prototype" | "__proto__") {
                                return None;
                            }
                            let obj = parent.as_object_mut()?;
                            if verb == "s" {
                                obj.insert(k.into(), op[2].clone());
                            } else {
                                obj.remove(k);
                            }
                        } else {
                            let arr = parent.as_array_mut()?;
                            let i = index(key)?;
                            if verb == "s" && i == arr.len() {
                                arr.push(op[2].clone());
                            } else if verb == "s" {
                                *arr.get_mut(i)? = op[2].clone();
                            } else if i < arr.len() {
                                arr.remove(i);
                            } else {
                                return None;
                            }
                        }
                    }
                    ("a", 3) | ("t", 3) => {
                        let Value::String(target) = descend(parent, std::slice::from_ref(key))?
                        else {
                            return None;
                        };
                        if verb == "a" {
                            target.push_str(op[2].as_str()?);
                        } else {
                            *target = String::from_utf16(
                                &target
                                    .encode_utf16()
                                    .skip(index(&op[2])?)
                                    .collect::<Vec<_>>(),
                            )
                            .ok()?;
                        }
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    Some(())
}

pub(crate) fn document(db: &Connection, kind: &str) -> Db<Option<Value>> {
    scoped_document(db, kind, None)
}

fn scoped_document(db: &Connection, kind: &str, owner: Option<i64>) -> Db<Option<Value>> {
    let mut q = db.prepare(
        "SELECT id,record,created_at,kind,scope_kind,owner_id,family,key_value FROM documents
        WHERE retired_at IS NULL AND (kind=?1 OR record->>'kind'=?2)
        AND (?3 IS NULL OR owner_id=?3 OR record->'scope'->>'conversationId'=?3)",
    )?;
    let encoded = json!(kind).to_string();
    let mut rows = q.query(params![encoded, kind, owner])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let id = row.get::<_, i64>(0)?;
    let created = row.get::<_, i64>(2)?;
    let mut header = json!({"id":id,"kind":kind,"scope":{"kind":"session"},"createdAt":created});
    if let Some(cid) = owner {
        header["scope"] = json!({"kind":"conversation","conversationId":cid});
        header["fork"] = json!("initial");
        if kind == "app.executions" {
            header["history"] = json!("latest");
        }
    }
    if parse(row, 1)? != header
        || row.get::<_, String>(3)? != encoded
        || row.get::<_, String>(4)? != header["scope"]["kind"]
        || row.get::<_, i64>(5)? != owner.unwrap_or(0)
        || row.get::<_, i64>(6)? != 0
        || row.get::<_, String>(7)? != "\"\""
        || rows.next()?.is_some()
    {
        return Err(INVALID);
    }
    materialize(db, id, created).map(Some)
}

fn materialize(db: &Connection, id: i64, created: i64) -> Db<Value> {
    // Pi Durable checkpoints rewindable documents with a new base.
    let mut q = db.prepare(
        "SELECT kind,version,content,seq FROM document_revisions WHERE document_id=?1
         AND seq >= (SELECT max(seq) FROM document_revisions WHERE document_id=?1 AND kind='base')
         ORDER BY seq",
    )?;
    let mut rows = q.query([id])?;
    let mut value = None;
    while let Some(row) = rows.next()? {
        if row.get::<_, i64>(1)? != 1 || row.get::<_, i64>(3)? < created {
            return Err(INVALID);
        }
        match row.get::<_, String>(0)?.as_str() {
            "base" if value.is_none() => value = Some(parse(row, 2)?),
            "delta" => apply(value.as_mut().ok_or(INVALID)?, parse(row, 2)?).ok_or(INVALID)?,
            _ => return Err(INVALID),
        }
    }
    value.ok_or(INVALID)
}

fn id(v: &Value) -> Db<i64> {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
        .ok_or(INVALID)
}

pub(crate) fn excluded(db: &Connection, idx: &Value) -> Db<HashSet<i64>> {
    let mut blocked = HashSet::from([1]);
    let mut transcripts = db.prepare(
        "SELECT owner_id,json_extract(record,'$.scope.conversationId') FROM documents
         WHERE kind='\"app.desktop-transcript\"' OR record->>'kind'='app.desktop-transcript'",
    )?;
    let mut rows = transcripts.query([])?;
    while let Some(row) = rows.next()? {
        blocked.insert(row.get(0)?);
        blocked.insert(row.get(1)?);
    }
    if let Some(state) = document(db, "app.wechat.state")? {
        for binding in state["bindings"].as_object().ok_or(INVALID)?.values() {
            blocked.insert(id(&binding["conversationId"])?);
        }
    }
    if let Some(sessions) = document(db, "app.desktop-conversations")? {
        for v in sessions["ids"].as_object().ok_or(INVALID)?.values() {
            blocked.insert(id(v)?);
        }
    }
    for kind in ["app.wechat.notifications", "app.peer-jobs"] {
        if let Some(doc) = document(db, kind)? {
            for item in doc["items"].as_array().ok_or(INVALID)? {
                if kind == "app.peer-jobs" {
                    for field in ["sourceSession", "targetSession"] {
                        if let Some(raw) = item[field]["sessionId"]
                            .as_str()
                            .and_then(|s| s.strip_prefix("pi-"))
                        {
                            blocked.insert(raw.parse().map_err(|_| INVALID)?);
                        }
                    }
                    if item["conversationId"].is_null() {
                        continue;
                    }
                }
                blocked.insert(id(&item["conversationId"])?);
            }
        }
    }
    let parents = document(db, "app.v3.parents")?;
    for children in [
        idx.get("children"),
        parents.as_ref().map(|p| &p["children"]),
    ]
    .into_iter()
    .flatten()
    {
        for child in children.as_object().ok_or(INVALID)?.keys() {
            blocked.insert(child.parse().map_err(|_| INVALID)?);
        }
    }
    Ok(blocked)
}

fn only(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|obj| obj.keys().all(|k| keys.contains(&k.as_str())))
}

fn uuid(s: &str) -> bool {
    uuid::Uuid::parse_str(s).is_ok_and(|u| u.get_version_num() == 4 && u.to_string() == s)
}

fn web_request(s: &str) -> bool {
    uuid(s)
        || s.strip_prefix("req-")
            .and_then(|s| s.split_once('-'))
            .is_some_and(|(time, suffix)| {
                time.len() == 13
                    && time.bytes().all(|c| c.is_ascii_digit())
                    && (1..=8).contains(&suffix.len())
                    && suffix
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            })
}

fn valid_time(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|t| chrono::DateTime::parse_from_rfc3339(t).is_ok())
}

fn migrate(old: &Connection, tx: &Connection) -> Db<()> {
    if exists(
        old,
        "SELECT 1 FROM sqlite_schema WHERE type='view' AND name IN ('documents','document_revisions','source_lifecycle','source_message_revocations','entries','conversations','tasks','submissions','durable_schema')",
        [],
    )? {
        return Err(INVALID);
    }
    if !exists(
        old,
        "SELECT 1 FROM durable_schema WHERE singleton=1 AND version=1",
        [],
    )? {
        return Err(INVALID);
    }
    if let Some(idx) = document(old, "app.index")? {
        let blocked = excluded(old, &idx)?;
        let mut seen = HashSet::new();
        let mut items: Vec<_> = idx["items"].as_array().ok_or(INVALID)?.iter().collect();
        // Roots retain their IDs. Assign copied entries after all roots to keep fork order.
        items.sort_by_key(|item| (item.get("forkOf").is_some(), item["id"].as_i64()));
        let mut imported = 0;
        for item in &items {
            let cid = id(&item["id"])?;
            if !seen.insert(cid) {
                return Err(INVALID);
            }
            if blocked.contains(&cid)
                || !item["id"].is_i64()
                || !item["archivingAt"].is_null()
                || item.get("channel").is_some_and(|v| v != "web")
                || !only(
                    item,
                    &[
                        "id",
                        "title",
                        "channel",
                        "createdAt",
                        "archivedAt",
                        "archivingAt",
                        "status",
                        "forkOf",
                        "forkAtEntry",
                    ],
                )
            {
                continue;
            }
            let (Some(created), Some(title)) =
                (valid_time(&item["createdAt"]), item["title"].as_str())
            else {
                continue;
            };
            if title.trim().is_empty() || title.contains('\0') || crate::personal::secret(title) {
                continue;
            }
            let archived = valid_time(&item["archivedAt"]);
            if !item["archivedAt"].is_null() && archived.is_none() {
                continue;
            }
            let status = match item.get("status") {
                None => "active",
                Some(Value::String(s))
                    if matches!(s.as_str(), "active" | "waiting" | "completed") =>
                {
                    s
                }
                _ => continue,
            };
            let (parent, fork_at) = match (item.get("forkOf"), item.get("forkAtEntry")) {
                (None, None) => (None, None),
                (Some(p), Some(a)) => {
                    let (Some(p), Some(a)) = (p.as_i64(), a.as_i64()) else {
                        continue;
                    };
                    if p >= cid || a <= 0 || a >= cid {
                        continue;
                    }
                    let mut q=tx.prepare("SELECT id FROM entries WHERE conversation_id=? AND coalesce(extra->>'legacyId',id)=?")?;
                    let mut rows = q.query([p, a])?;
                    let Some(row) = rows.next()? else { continue };
                    (Some((p, a)), Some(row.get::<_, i64>(0)?))
                }
                _ => continue,
            };
            let Some((entries, history)) = transcript::read(old, cid, parent)? else {
                continue;
            };
            if entries.is_empty() && item["channel"] != "web" && parent.is_none() {
                continue;
            }
            tx.execute("INSERT INTO conversations(id,title,created_at,status,archived_at,fork_of,fork_at) VALUES(?,?,?,?,?,?,?)",
                params![cid,title,created,status,archived,parent.map(|p|p.0),fork_at])?;
            if let Some((p, _)) = parent {
                tx.execute("INSERT INTO entries(conversation_id,kind,text,at,extra)
                    SELECT ?,kind,text,at,json_set(extra,'$.legacyId',coalesce(extra->>'legacyId',id))
                    FROM entries WHERE conversation_id=? AND id<=? ORDER BY id",params![cid,p,fork_at])?;
            }
            for mut entry in entries {
                if parent.is_some() {
                    entry.extra["legacyId"] = json!(entry.id);
                }
                tx.execute(
                    "INSERT INTO entries(id,conversation_id,kind,text,at,extra) VALUES(?,?,?,?,?,?)",
                    params![parent.is_none().then_some(entry.id), cid, entry.kind, entry.text, entry.at,entry.extra.to_string()],
                )?;
            }
            history.write(tx, cid)?;
            imported += 1;
        }
        if imported < items.len() {
            eprintln!(
                "旧版会话中有 {} 个未迁入，包含非私有、来源或权限无法核实、未结束或格式不支持的记录。",
                items.len() - imported
            );
        }
    }
    // Reuse the live validators and capacity limits without committing outside the import.
    let stage = Connection::open_in_memory()?;
    let mut accepted = HashSet::new();
    crate::personal::init(&stage)?;
    for kind in ["memory", "skills"] {
        let Some(doc) = document(old, &format!("app.{kind}"))? else {
            continue;
        };
        let mut seen = HashSet::new();
        for item in doc["items"].as_array().ok_or(INVALID)? {
            let Some(key) = item["id"].as_str().filter(|s| uuid(s)) else {
                continue;
            };
            if !seen.insert(key) {
                return Err(INVALID);
            }
            if item["source"]!="user" || item["status"]!="approved" || item.get("conversationId")!=Some(&Value::Null)
                || item["createdAt"]!=item["decidedAt"] || !item["createdAt"].as_i64().is_some_and(|n|n>0 && chrono::DateTime::from_timestamp_millis(n).is_some())
                || item.get("revision").is_some_and(|r|r!=1) || item.get("history").is_some_and(|h|h!=&json!([]))
                || item.get("updatedAt").is_some_and(|t|t!=&item["createdAt"])
                || item.get("provenance").is_some_and(|p|p!=&json!({"conversationId":null,"messageId":null,"quote":null,"quoteTruncated":false}))
                || !only(item,&["id","source","status","createdAt","decidedAt","conversationId","revision","history","updatedAt","provenance","name","body","description","text"]){continue;}
            let path = format!("/api/personal/{kind}");
            let Some((201, result)) = crate::personal::dispatch(&stage, "POST", &path, item) else {
                continue;
            };
            let mut clean = result["item"].clone();
            if !accepted.insert(clean["id"].as_str().ok_or(INVALID)?.to_owned()) {
                continue;
            }
            clean["id"] = json!(key);
            clean["createdAt"] = item["createdAt"].clone();
            clean["decidedAt"] = item["decidedAt"].clone();
            if kind == "memory" {
                clean["updatedAt"] = item["createdAt"].clone();
            }
            tx.execute(
                "INSERT INTO personal_items(id,kind,item) VALUES(?,?,?)",
                (key, kind, clean.to_string()),
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn target() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        crate::conversations::init_schema(&db).unwrap();
        db
    }

    pub(super) fn doc(old: &Connection, id: i64, kind: &str, base: Value) {
        let header = json!({"id":id,"kind":kind,"createdAt":1,"scope":{"kind":"session"}});
        old.execute(
            "INSERT INTO documents VALUES(?,?,0,'\"\"','session',0,1,NULL,?)",
            params![id, json!(kind).to_string(), header.to_string()],
        )
        .unwrap();
        old.execute(
            "INSERT INTO document_revisions VALUES(?,1,'base',1,?)",
            (id, base.to_string()),
        )
        .unwrap();
    }

    pub(super) fn fixture(dir: &Path) {
        let old = Connection::open(dir.join("agent.sqlite")).unwrap();
        old.execute_batch("CREATE TABLE durable_schema(singleton,version); INSERT INTO durable_schema VALUES(1,1);
            CREATE TABLE documents(id,kind,family,key_value,scope_kind,owner_id,created_at,retired_at,record);
            CREATE TABLE document_revisions(document_id,seq,kind,version,content);
            CREATE TABLE source_lifecycle(source,revision,revoked_at);
            CREATE TABLE source_message_revocations(source,message_id,revoked_at);
            CREATE TABLE conversations(id,owner_conversation_id,owner_task_id,record);
            CREATE TABLE entries(id,conversation_id,record,head);
            CREATE TABLE submissions(id,conversation_id,request_id,status,record);
            CREATE TABLE tasks(conversation_id,status);
            INSERT INTO source_lifecycle VALUES('conv:5',1,'revoked');
            INSERT INTO source_message_revocations VALUES('conv:6','61','revoked');
            INSERT INTO tasks VALUES(11,'waiting');").unwrap();
        let mut items = Vec::new();
        for cid in 2..=17 {
            let mut item = json!({"id":cid,"title":"fixture","channel":"web","createdAt":"2025-02-01T00:00:00Z"});
            match cid {
                3 => item["status"] = json!("completed"),
                7 => item["channel"] = json!("desktop"),
                8 => item["channel"] = json!("wechat"),
                9 => item["archivingAt"] = item["createdAt"].clone(),
                14 => item["archivedAt"] = json!("invalid"),
                15 => item["forkOf"] = json!(2),
                _ => {}
            }
            items.push(item);
            old.execute(
                "INSERT INTO conversations VALUES(?,NULL,NULL,?)",
                (cid, json!({"id":cid}).to_string()),
            )
            .unwrap();
            let key = if cid == 10 {
                "notification:blocked".to_string()
            } else {
                uuid::Uuid::new_v4().to_string()
            };
            let request = json!({"id":cid*100,"conversationId":cid,"requestId":key,"type":"input","status":"done","entry":cid*10+1,"answer":cid*10+2});
            old.execute(
                "INSERT INTO submissions VALUES(?,?,?,'done',?)",
                params![cid * 100, cid, json!(key).to_string(), request.to_string()],
            )
            .unwrap();
            for (n, kind, msg) in [
                (
                    1,
                    "pi.user",
                    json!({"role":"user","content":"fixture","timestamp":1234}),
                ),
                (
                    2,
                    "pi.assistant",
                    json!({"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}],"timestamp":1235}),
                ),
            ] {
                let mut e = json!({"id":cid*10+n,"kind":kind,"conversationId":cid,"model":[msg]});
                if cid == 12 {
                    e["edits"] = json!([]);
                }
                old.execute(
                    "INSERT INTO entries VALUES(?,?,?,NULL)",
                    params![cid * 10 + n, cid, e.to_string()],
                )
                .unwrap();
            }
        }
        old.execute(
            "UPDATE submissions SET status='queued' WHERE conversation_id=16",
            [],
        )
        .unwrap();
        old.execute("INSERT INTO documents VALUES(25,?,0,'\"\"','conversation',17,1,NULL,?)",
            (json!("app.desktop-transcript").to_string(),json!({"kind":"app.desktop-transcript","scope":{"kind":"conversation","conversationId":17}}).to_string())).unwrap();
        doc(&old, 21, "app.index", json!({"items":items}));
        let delta = json!([
            ["s", ["items", 1, "archivedAt"], "2025-02-02T00:00:00Z"],
            ["p", ["items"], 11, 1, []]
        ]);
        old.execute(
            "INSERT INTO document_revisions VALUES(21,2,'delta',1,?)",
            [delta.to_string()],
        )
        .unwrap();
        doc(
            &old,
            22,
            "app.wechat.state",
            json!({"bindings":{"x":{"conversationId":4}}}),
        );
        let item = json!({"id":uuid::Uuid::new_v4().to_string(),"text":"fixture","status":"approved","source":"user","conversationId":null,"decidedAt":1,"createdAt":1});
        let mut revoked = item.clone();
        revoked["id"] = json!(uuid::Uuid::new_v4().to_string());
        revoked["text"] = json!("removed");
        let mut agent = revoked.clone();
        agent["id"] = json!(uuid::Uuid::new_v4().to_string());
        agent["source"] = json!("agent");
        doc(
            &old,
            23,
            "app.memory",
            json!({"items":[item,revoked,agent]}),
        );
        old.execute(
            "INSERT INTO document_revisions VALUES(23,2,'delta',1,?)",
            [json!([["s", ["items", 1, "status"], "rejected"]]).to_string()],
        )
        .unwrap();
        doc(
            &old,
            24,
            "app.skills",
            json!({"items":[{"id":uuid::Uuid::new_v4().to_string(),"name":"demo","body":"test","description":"test","status":"approved","source":"user","conversationId":null,"decidedAt":1,"createdAt":1}]}),
        );
    }

    #[test]
    fn private_only_once() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let db = target();
        let path = dir.path().join("agent.sqlite");
        let bytes = fs::read(&path).unwrap();
        import(&db, dir.path()).unwrap();
        assert!(fs::read(path).unwrap() == bytes);
        assert!(exists(&db,"SELECT 1 WHERE (SELECT count(*) FROM conversations)=2
            AND (SELECT count(*) FROM entries)=4 AND (SELECT count(*) FROM personal_items)=2
            AND EXISTS(SELECT 1 FROM conversations WHERE id=2 AND status='active' AND archived_at IS NULL)
            AND EXISTS(SELECT 1 FROM conversations WHERE id=3 AND status='completed' AND archived_at='2025-02-02T00:00:00Z')
            AND EXISTS(SELECT 1 FROM personal_items WHERE kind='memory' AND item->>'text'='fixture')
            AND EXISTS(SELECT 1 FROM personal_items WHERE kind='skills')",[]).unwrap());
        db.execute_batch(
            "DELETE FROM entries; DELETE FROM conversations; DELETE FROM personal_items;",
        )
        .unwrap();
        import(&db, dir.path()).unwrap();
        assert!(
            !exists(
                &db,
                "SELECT 1 FROM conversations UNION ALL SELECT 1 FROM personal_items",
                []
            )
            .unwrap()
        );
    }

    #[test]
    fn refuses_nonempty_target_without_marking_it() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let db = target();
        db.execute("INSERT INTO conversations(id,title,created_at,removed) VALUES(2,'test','2025-02-02T00:00:00Z',1)",[]).unwrap();
        assert!(import(&db, dir.path()).is_err());
        assert!(
            exists(
                &db,
                "SELECT 1 FROM conversations WHERE id=2 AND removed=1",
                []
            )
            .unwrap()
        );
        assert!(
            !exists(
                &db,
                "SELECT 1 FROM settings UNION ALL SELECT 1 FROM entries",
                []
            )
            .unwrap()
        );
    }

    #[test]
    fn incomplete_snapshot_or_unknown_delta_never_commits() {
        let dir = tempfile::tempdir().unwrap();
        let db = target();
        import(&db, dir.path()).unwrap();
        fixture(dir.path());
        let wal = dir.path().join("agent.sqlite-wal");
        fs::write(&wal, []).unwrap();
        assert!(import(&db, dir.path()).is_err());
        fs::remove_file(wal).unwrap();
        {
            let old = Connection::open(dir.path().join("agent.sqlite")).unwrap();
            old.execute(
                "INSERT INTO document_revisions VALUES(23,3,'delta',1,?)",
                [json!([["unknown"]]).to_string()],
            )
            .unwrap();
        }
        assert!(import(&db, dir.path()).is_err());
        assert!(
            !exists(
                &db,
                "SELECT 1 FROM conversations UNION ALL SELECT 1 FROM settings",
                []
            )
            .unwrap()
        );
    }
}
