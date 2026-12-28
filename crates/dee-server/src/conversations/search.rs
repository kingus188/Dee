use crate::api::reply::{Reply, error};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::HashMap;

fn safe(s: &str) -> &str {
    if crate::personal::secret(s) {
        "[已省略可能含敏感数据的内容]"
    } else {
        s
    }
}
pub fn search(db: &Connection, query: &str, single: bool) -> rusqlite::Result<Reply> {
    let q: HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).collect();
    let get = |k: &str| q.get(k).map_or("", |s| s.as_ref());
    let needle = get("q").trim().to_lowercase();
    let number = |name: &str, default: i64| {
        q.get(name)
            .map_or(default, |v| v.parse::<i64>().unwrap_or(-1))
    };
    let (after, before, limit) = (
        number("after", 0),
        number("before", i64::MAX),
        number("limit", 20),
    );
    let (cid, eid) = (number("conversationId", 0), number("entryId", 0));
    let archived = get("archived");
    let status = get("status");
    let cursor = if let Some(v) = q.get("cursor") {
        v.split_once(':')
            .and_then(|(c, e)| Some((c.parse::<i64>().ok()?, e.parse::<i64>().ok()?)))
    } else {
        Some((i64::MAX, i64::MAX))
    };
    let Some((c, e)) = cursor.filter(|(c, e)| *c > 0 && *e > 0) else {
        return Ok(error(400, "分页位置无效"));
    };
    if (single && (cid < 1 || eid < 1))
        || (!single && (needle.is_empty() || needle.len() > 800))
        || !matches!(status, "" | "active" | "waiting" | "completed")
        || !matches!(archived, "" | "true" | "false")
        || !(1..=50).contains(&limit)
        || after < 0
        || after >= before
    {
        return Ok(error(400, "搜索条件无效"));
    }
    let mut stmt = db.prepare(
        "SELECT c.id,c.title,c.status,c.created_at,c.archived_at,e.id,e.kind,e.text,e.at
        FROM conversations c JOIN entries e ON c.id=e.conversation_id
        WHERE c.removed=0 AND c.channel='web' AND e.kind IN ('assistant','user') AND e.text<>''
        AND ((?1 AND c.id=?2 AND e.id=?3) OR (NOT ?1 AND (c.archived_at IS NOT NULL)=?4
        AND (?5='' OR c.status=?5) AND (c.id,e.id)<(?6,?7) AND e.at>=?8 AND e.at<?9))
        ORDER BY c.id DESC,e.id DESC LIMIT 1000",
    )?;
    let mut rows = stmt.query(params![
        single,
        cid,
        eid,
        archived == "true",
        status,
        c,
        e,
        after,
        before
    ])?;
    let mut items = vec![];
    let mut scanned = 0;
    let mut next = Value::Null;
    while let Some(r) = rows.next()? {
        let c: i64 = r.get(0)?;
        let e: i64 = r.get(5)?;
        let text: String = r.get(7)?;
        let text = safe(&text);
        scanned += 1;
        if let Some(at) = text.to_lowercase().find(&needle) {
            let conv = json!({"id":c,"title":safe(&r.get::<_,String>(1)?),"status":r.get::<_,String>(2)?,"createdAt":r.get::<_,String>(3)?,"archivedAt":r.get::<_,Option<String>>(4)?,"channel":"web"});
            let mut message = json!({"entryId":e,"role":r.get::<_,String>(6)?,"messageId":format!("web:{c}:{e}"),"timestamp":r.get::<_,i64>(8)?});
            if single {
                message["text"] = json!(text.chars().take(2000).collect::<String>());
                message["truncated"] = json!(text.chars().count() > 2000);
                return Ok((200, json!({"conversation":conv,"message":message})));
            }
            let start = text.to_lowercase()[..at]
                .chars()
                .count()
                .saturating_sub(100);
            message["conversation"] = conv;
            message["snippet"] = json!(text.chars().skip(start).take(400).collect::<String>());
            message["href"] = json!(format!("#chat/{c}/{e}"));
            items.push(message);
        }
        if scanned == 1000 || items.len() as i64 == limit {
            next = json!(format!("{c}:{e}"));
            break;
        }
    }
    if single {
        return Ok(error(404, "消息不存在或不可读取"));
    }
    Ok((
        200,
        json!({"items":items,"nextCursor":next,"scanned":scanned,"warning":"搜索只包含可见的用户和助手文本。"}),
    ))
}
