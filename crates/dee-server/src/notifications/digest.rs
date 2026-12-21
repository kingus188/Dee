use super::*;

pub(super) fn assemble(db: &Connection, c: &Config, at: i64) -> Sql<()> {
    let mut q=db.prepare("SELECT id,body,attention_class FROM notification_outbox WHERE target=? AND status='pending'
        AND priority='normal' AND digest_eligible=1 AND attempts=0 AND digest_id IS NULL AND member_ids IS NULL AND next_at<=?
        ORDER BY attention_class='normal',created_at,id LIMIT 100")?;
    let members = q
        .query_map(params![c.target, at], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Sql<Vec<_>>>()?;
    let mut ids = Vec::new();
    let mut events = Vec::new();
    let mut lines = String::new();
    let mut snapshot = None;
    let mut class = "normal";
    let feishu = c.kind == "feishu";
    let budget = if feishu { 16384 } else { 32768 };
    for (id, body, category) in members {
        let event: Value =
            serde_json::from_str(&body).unwrap_or_else(|_| json!({"id":id,"text":body}));
        let line = event["text"]
            .as_str()
            .or_else(|| event["content"]["text"].as_str())
            .unwrap_or(&body);
        let length = lines.len();
        lines.push_str("\n• ");
        lines.push_str(line);
        ids.push(id);
        events.push(event);
        let digest = format!(
            "digest:{:x}",
            Sha256::digest(json!([c.target, ids]).to_string())
        );
        let text = format!("通知摘要（{} 条）{lines}", ids.len());
        let payload=if feishu{json!({"msg_type":"text","content":{"text":text}})}else{
            let date=DateTime::from_timestamp_millis(at).ok_or(rusqlite::Error::InvalidQuery)?;
            json!({"id":digest,"type":"digest","text":text,"failed":false,"at":date.to_rfc3339_opts(chrono::SecondsFormat::Millis,true),"events":events})
        }.to_string();
        if payload.len() > budget {
            let oversized = ids.pop().ok_or(rusqlite::Error::InvalidQuery)?;
            if !ids.is_empty() {
                break;
            }
            events.pop();
            lines.truncate(length);
            db.execute(
                "UPDATE notification_outbox SET digest_eligible=0 WHERE target=? AND id=?",
                params![c.target, oversized],
            )?;
            continue;
        }
        if category == "requested" {
            class = "requested"
        } else if category == "unclassified" && class == "normal" {
            class = "unclassified"
        }
        snapshot = Some((digest, payload));
    }
    if let Some((id, body)) = snapshot {
        db.execute("INSERT INTO notification_outbox(target,id,body,next_at,created_at,member_ids,attention_class) VALUES(?,?,?,?,?,?,?)",
            params![c.target,id,body,at,at,json!(ids).to_string(),class])?;
        for member in ids {
            db.execute(
                "UPDATE notification_outbox SET digest_id=?,next_at=? WHERE target=? AND id=?",
                params![id, at, c.target, member],
            )?;
        }
    }
    Ok(())
}
