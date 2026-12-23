use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

pub(super) fn list(db: &Connection, task: Option<&str>, file: Option<&str>) -> Result<Value> {
    if let Some(id) = file {
        let item = db
            .query_row(
                "SELECT metadata,data FROM peer_files WHERE task=? AND id=?",
                params![task, id],
                |r| {
                    let mut item = decode(r)?;
                    item["data"] = json!(STANDARD.encode(r.get::<_, Vec<u8>>(1)?));
                    Ok(item)
                },
            )
            .optional()?
            .ok_or(Failure(404, "结果文件不存在"))?;
        return Ok(json!({"item":item}));
    }
    let items = db
        .prepare("SELECT metadata FROM peer_files WHERE ?1 IS NULL OR task=?1 ORDER BY rowid")?
        .query_map([task], decode)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"items":items}))
}

pub(super) fn upload(db: &Connection, task: &str, b: &Value) -> Result<Value> {
    let id = text(&b["id"]);
    let name = text(&b["name"]);
    let mime = text(&b["mimeType"]);
    let data = text(&b["data"]);
    if !uuid(id)
        || name.trim().is_empty()
        || matches!(name, "." | "..")
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
        || name.encode_utf16().count() > 255
        || mime.len() > 100
        || !mime.split_once('/').is_some_and(|(a, b)| {
            [a, b].iter().all(|p| {
                !p.is_empty()
                    && p.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_.+-".contains(&c))
            })
        })
        || !b["data"].is_string()
        || data.len() > 1_398_104
        || b["size"].as_u64().is_none_or(|n| n > 1_048_576)
    {
        return Err(Failure(400, "文件信息无效或超过 1 MiB"));
    }
    let bytes = STANDARD.decode(data).map_err(|_| INVALID)?;
    if b["size"] != bytes.len() || b["sha256"] != format!("{:x}", Sha256::digest(&bytes)) {
        return Err(Failure(400, "文件校验失败"));
    }
    let tx = db.unchecked_transaction()?;
    let mut item = json!({"taskId":task,"id":id,"deviceId":b["deviceId"],"name":name,"mimeType":mime,
        "size":bytes.len(),"sha256":b["sha256"],"status":"available"});
    if let Some(existing) = tx
        .query_row("SELECT metadata FROM peer_files WHERE id=?", [id], decode)
        .optional()?
    {
        item["createdAt"] = existing["createdAt"].clone();
        if existing != item {
            return Err(Failure(409, "文件 ID 已占用"));
        }
    } else {
        item["createdAt"] = json!(now());
        let changed=tx.execute("INSERT INTO peer_files(id,task,metadata,data) SELECT ?1,?2,?3,?4
            WHERE (SELECT count(*) FROM peer_files WHERE task=?2)<5 AND
            (SELECT count(*)<500 AND coalesce(sum(length(data)),0)+length(?4)<=52428800 FROM peer_files)",
            params![id,task,item.to_string(),bytes])?;
        if changed != 1 {
            return Err(Failure(409, "结果文件数量或容量已达上限"));
        }
    }
    tx.commit()?;
    Ok(json!({"item":item}))
}
