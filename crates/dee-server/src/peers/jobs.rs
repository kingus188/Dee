use super::*;
use dee_core::peer_digest as digest;

pub(super) fn terminal(job: &Value) -> bool {
    matches!(text(&job["status"]), "done" | "failed")
}
fn pi(s: &str) -> Option<i64> {
    let n = s.strip_prefix("pi-")?.parse::<i64>().ok()?;
    (n > 0 && n <= 9_007_199_254_740_991 && s == format!("pi-{n}")).then_some(n)
}
fn valid_session(v: &Value) -> bool {
    let id = text(&v["sessionId"]);
    match text(&v["agent"]) {
        "pi" => pi(id).is_some(),
        "codex" | "claude" | "omp" | "acp" => uuid(id),
        _ => false,
    }
}
pub(super) fn private(db: &Connection, id: i64) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM conversations WHERE id=?1 AND channel='web' AND removed=0 AND archived_at IS NULL
        AND fork_of IS NULL AND NOT EXISTS (SELECT 1 FROM source_lifecycle WHERE source='conv:'||?1 AND (revoked_at IS NOT NULL OR revision<>0)))",[id],|r|r.get(0))?)
}
pub(super) fn transcript(db: &Connection, cid: i64) -> Result<Value> {
    if !private(db, cid)? {
        return Err(MISSING);
    }
    let mut stmt=db.prepare("SELECT id,kind,text FROM entries WHERE conversation_id=?1 AND kind IN ('assistant','user')
        AND text<>'' AND extra->>'error' IS NULL AND extra->>'peer' IS NULL
        AND NOT EXISTS (SELECT 1 FROM source_message_revocations WHERE source='conv:'||?1 AND message_id IN (cast(entries.id AS TEXT),'web:'||?1||':'||entries.id))
        ORDER BY id DESC LIMIT 201")?;
    let mut rows = stmt.query([cid])?;
    let mut messages = vec![];
    let mut remaining = 64000;
    let mut truncated = false;
    while let Some(row) = rows.next()? {
        if remaining == 0 || messages.len() == 200 {
            truncated = true;
            break;
        }
        let raw: String = row.get(2)?;
        if crate::personal::secret(&raw) {
            continue;
        }
        let mut start = raw.len();
        for (n, c) in raw.char_indices().rev() {
            if remaining < c.len_utf16() {
                truncated = true;
                break;
            }
            remaining -= c.len_utf16();
            start = n;
        }
        messages.push(json!({"id":row.get::<_,i64>(0)?.to_string(),"role":row.get::<_,String>(1)?,"text":&raw[start..]}));
        if truncated {
            break;
        }
    }
    messages.reverse();
    Ok(
        json!({"agent":"pi","sessionId":format!("pi-{cid}"),"messages":messages,"truncated":truncated}),
    )
}

pub(super) fn server_sessions(db: &Connection, url: &str) -> Result<Value> {
    match (param(url, "agent"), param(url, "sessionId")) {
        (None, None) => {
            let mut items = vec![];
            for id in db.prepare("SELECT id FROM conversations WHERE channel='web' AND removed=0 AND archived_at IS NULL ORDER BY id DESC")?.query_map([],|r|r.get::<_,i64>(0))?{
                let id=id?;
                if private(db,id)?{items.push(json!({"agent":"pi","sessionId":format!("pi-{id}")}))}
            }
            Ok(json!({"items":items}))
        }
        (Some(agent), Some(s)) if agent == "pi" => {
            Ok(json!({"item":transcript(db,pi(&s).ok_or(INVALID)?)?}))
        }
        _ => Err(INVALID),
    }
}
pub(super) fn admit(
    db: &Connection,
    b: &Value,
    origin: Option<(i64, i64)>,
    model: bool,
) -> Result<Value> {
    let id = text(&b["id"]);
    let remote = if origin.is_some() {
        text(&b["target"])
    } else {
        text(&b["source"])
    };
    if !uuid(id)
        || !device(remote)
        || text(&b["task"]).trim().is_empty()
        || text(&b["task"]).encode_utf16().count() > 16000
    {
        return Err(INVALID);
    }
    let mut payload = json!({"id":id,"task":b["task"],"source":b["source"],"target":b["target"]});
    for (key, max) in [
        ("workspace", 4096),
        ("constraints", 8000),
        ("acceptanceCriteria", 8000),
    ] {
        if let Some(v) = b.get(key) {
            if text(v).trim().is_empty() || text(v).encode_utf16().count() > max {
                return Err(INVALID);
            }
            payload[key] = v.clone()
        }
    }
    for key in ["sourceSession", "targetSession"] {
        if let Some(v) = b.get(key) {
            if !valid_session(v) {
                return Err(INVALID);
            }
            payload[key] = json!({"agent":v["agent"],"sessionId":v["sessionId"]});
        }
    }
    if let Some((prior, job)) = db
        .query_row("SELECT payload,job FROM peer_jobs WHERE id=?", [id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .optional()?
    {
        if serde_json::from_str::<Value>(&prior).map_err(|_| Failure(500, "任务读取失败"))?
            != payload
        {
            return Err(Failure(409, "任务 ID 与已有内容冲突"));
        }
        return serde_json::from_str(&job).map_err(|_| Failure(500, "任务读取失败"));
    }
    let owner = if let Some((cid, entry)) = origin {
        if b.get("targetSession").is_some() {
            return Err(Failure(403, "服务器仅可委派独立任务，不能接管已有桌面会话"));
        }
        if b["source"]!="server" || b["sourceSession"]["sessionId"]!=format!("pi-{cid}") || !private(db,cid)? ||
            !db.query_row("SELECT EXISTS(SELECT 1 FROM submissions s JOIN entries e ON s.id=e.id WHERE s.id=? AND s.conversation_id=? AND s.state='placed' AND e.kind='user' AND e.extra->>'peer' IS NULL)",params![entry,cid],|r|r.get::<_,bool>(0))?{
            return Err(Failure(403,"委派需要有效的私人会话用户输入"))
        }
        let online = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM peer_devices WHERE id=? AND seen>?)",
            params![remote, Utc::now().timestamp_millis() - 60000],
            |r| r.get::<_, bool>(0),
        )?;
        if !online {
            return Err(Failure(409, "目标设备未在线登记"));
        }
        Some(cid)
    } else {
        if b["target"] != "server" {
            return Err(INVALID);
        }
        if !model {
            return Err(Failure(409, "请先配置服务器模型"));
        }
        if let Some(s) = b.get("targetSession") {
            let cid = pi(text(&s["sessionId"])).ok_or(INVALID)?;
            if !private(db, cid)? {
                return Err(MISSING);
            }
            Some(cid)
        } else {
            None
        }
    };
    let mut job = payload.clone();
    job["status"] = json!("queued");
    job["createdAt"] = json!(now());
    job["updatedAt"] = job["createdAt"].clone();
    let expires = origin.map(|_| Utc::now().timestamp_millis() + 900000);
    db.execute(
        "INSERT INTO peer_jobs(id,device,payload,job,owner,origin,expires) VALUES(?,?,?,?,?,?,?)",
        params![
            id,
            remote,
            payload.to_string(),
            job.to_string(),
            owner,
            origin.map(|(_, entry)| entry),
            expires
        ],
    )?;
    Ok(job)
}
pub(super) fn authority(db: &Connection, j: &Value) -> Result<Value> {
    if terminal(j) || !j["cancellation"].is_null() || !j["targetSession"].is_null() {
        return Ok(Value::Null);
    }
    let row=db.query_row("SELECT p.owner,p.expires,p.payload FROM peer_jobs p JOIN entries e ON e.id=p.origin AND e.conversation_id=p.owner
        JOIN submissions s ON s.id=e.id WHERE p.id=? AND p.revoked=0 AND e.kind='user' AND s.state IN ('placed','done')
        AND NOT EXISTS(SELECT 1 FROM source_message_revocations WHERE source='conv:'||p.owner AND message_id IN (cast(e.id AS TEXT),'web:'||p.owner||':'||e.id))",
        [text(&j["id"])],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?))).optional()?;
    if let Some((cid, expires, payload)) = row
        && expires > Utc::now().timestamp_millis()
        && private(db, cid)?
    {
        let orig: Value = serde_json::from_str(&payload).map_err(|_| INVALID)?;
        if digest(&orig) == digest(j) {
            return Ok(
                json!({"id":j["id"],"revision":1,"expiresAt":expires,"payloadDigest":digest(j),"tools":["read","list_local_skills","read_local_skill"]}),
            );
        }
    }
    Ok(Value::Null)
}
pub(super) fn save(db: &Connection, j: &mut Value) -> Result<()> {
    j["updatedAt"] = json!(now());
    db.execute(
        "UPDATE peer_jobs SET job=? WHERE id=?",
        params![j.to_string(), text(&j["id"])],
    )?;
    Ok(())
}
pub(super) fn cancel(db: &Connection, j: &mut Value) -> Result<()> {
    if !terminal(j) && j["cancellation"].is_null() {
        j["cancellation"] = json!({"requestedAt":now()});
        if j["target"] == "server" {
            j["status"] = json!("failed");
            j["result"] = json!("已取消");
            j["cancellation"]["confirmedAt"] = json!(now());
        }
        save(db, j)?;
    }
    Ok(())
}
pub(super) fn complete(db: &Connection, j: &mut Value, b: &Value) -> Result<()> {
    if !terminal(b)
        || !b["result"].is_string()
        || text(&b["result"]).encode_utf16().count() > 16000
        || (b.get("cancellationConfirmed").is_some()
            && (b["cancellationConfirmed"] != true || b["status"] != "failed"))
    {
        return Err(INVALID);
    }
    if terminal(j) {
        if j["status"] == b["status"]
            && j["result"] == b["result"]
            && (b["cancellationConfirmed"] == true) != j["cancellation"]["confirmedAt"].is_null()
        {
            return Ok(());
        }
        return Err(Failure(409, "任务结果冲突"));
    }
    if !j["cancellation"].is_null() && b["cancellationConfirmed"] != true {
        return Err(Failure(409, "取消请求尚未确认"));
    }
    if b["status"] == "done" && authority(db, j)?.is_null() {
        return Err(Failure(409, "来源已撤权或授权已过期"));
    }
    if b["cancellationConfirmed"] == true {
        if j["cancellation"].is_null() {
            return Err(Failure(409, "没有取消请求"));
        }
        if j["cancellation"]["confirmedAt"].is_null() {
            j["cancellation"]["confirmedAt"] = json!(now())
        }
    }
    j["status"] = b["status"].clone();
    j["result"] = b["result"].clone();
    save(db, j)
}
