use super::*;
use rusqlite::{Result as Sql, Transaction, TransactionBehavior};
use uuid::Uuid;

const ACTIVE: &str = "FROM outlook_notices n JOIN outlook_messages m ON m.id=n.message_id
    WHERE n.cancelled_at IS NULL AND json_extract(m.value,'$.isRead')=0 AND ";
const NEW: &str = "n.sequence > ? AND NOT EXISTS(SELECT 1 FROM outlook_delivery_members d WHERE d.sequence=n.sequence)";
const QUEUED: &str =
    "n.sequence IN (SELECT sequence FROM outlook_delivery_members WHERE delivery_id=?)";

fn quiet(db: &Connection, at: i64) -> Sql<bool> {
    if !db.table_exists(None, "notification_preferences")? {
        return Ok(false);
    }
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM notification_preferences WHERE key='quiet-hours'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else { return Ok(false) };
    let invalid = || rusqlite::Error::InvalidQuery;
    let q: Value = serde_json::from_str(&raw).map_err(|_| invalid())?;
    if !q["enabled"].as_bool().ok_or_else(invalid)? {
        return Ok(false);
    }
    let tz = text(&q["timeZone"])
        .parse::<chrono_tz::Tz>()
        .map_err(|_| invalid())?;
    let time = chrono::DateTime::from_timestamp_millis(at)
        .ok_or_else(invalid)?
        .with_timezone(&tz)
        .time();
    let parse =
        |k: &str| chrono::NaiveTime::parse_from_str(text(&q[k]), "%H:%M").map_err(|_| invalid());
    let (start, end) = (parse("start")?, parse("end")?);
    Ok(if start < end {
        time >= start && time < end
    } else {
        time >= start || time < end
    })
}

fn latest(db: &Connection) -> Sql<i64> {
    db.query_row(
        "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name='outlook_notices'),0)",
        [],
        |r| r.get(0),
    )
}

fn empty(latest: i64) -> Value {
    json!({"latest":latest,"items":[],"total":0,"urgent":false})
}

// None means keep the cursor and lease pending until the digest is due.
fn digest(
    db: &Connection,
    filter: &str,
    key: &dyn rusqlite::ToSql,
    at: i64,
    latest: i64,
) -> Sql<Option<Value>> {
    let (total, first, urgent, unknown): (i64, Option<String>, bool, bool) = db.query_row(
        &format!(
            "SELECT COUNT(*),MIN(n.created_at),
        COALESCE(MAX(json_extract(m.value,'$.importance')='high'),0),
        COALESCE(MAX(json_extract(m.value,'$.importance') IS NULL),0) {ACTIVE}{filter}"
        ),
        [key],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if total == 0 {
        return Ok(Some(empty(latest)));
    }
    if !urgent && !unknown {
        let first =
            chrono::DateTime::parse_from_rfc3339(&first.ok_or(rusqlite::Error::InvalidQuery)?)
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
        if (filter != QUEUED && first.timestamp_millis() + 60_000 > at) || quiet(db, at)? {
            return Ok(None);
        }
    }
    let sql = format!(
        "SELECT value,sequence FROM (SELECT m.value,n.sequence {ACTIVE}{filter}
         ORDER BY CASE WHEN json_extract(m.value,'$.importance')='high' THEN 1 ELSE 0 END DESC,
         n.sequence DESC LIMIT 50) ORDER BY sequence"
    );
    let items = db
        .prepare(&sql)?
        .query_map([key], |r| {
            Ok(json!({"sequence":r.get::<_,i64>(1)?,"message":store::message(r)?}))
        })?
        .collect::<Sql<Vec<_>>>()?;
    Ok(Some(
        json!({"latest":latest,"items":items,"total":total,"urgent":urgent}),
    ))
}

fn notices(db: &Connection, after: Option<i64>, at: i64) -> Sql<Value> {
    let latest = latest(db)?;
    let Some(after) = after else {
        return Ok(json!({"latest":latest,"items":[]}));
    };
    let batch = digest(db, "n.sequence > ?", &after, at, latest)?;
    let cursor = if batch.is_none() {
        after
    } else {
        after.max(latest)
    };
    let mut v = batch.unwrap_or_else(|| empty(latest));
    v["cursor"] = json!(cursor);
    Ok(v)
}

fn claim(db: &Connection, owner: &str, at: i64) -> Sql<Value> {
    let latest = latest(db)?;
    db.execute(
        "INSERT OR IGNORE INTO outlook_delivery_activation(id,baseline)
        SELECT 1,COALESCE(MIN(baseline),?) FROM outlook_delivery_clients",
        [latest],
    )?;
    let queued = db
        .prepare(
            "SELECT id,owner,token,lease_until FROM outlook_deliveries WHERE done=0 ORDER BY rowid",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<Sql<Vec<_>>>()?;
    for (id, old, mut token, mut until) in queued {
        if old != owner && until > at {
            continue;
        }
        let Some(v) = digest(db, QUEUED, &id, at, latest)? else {
            continue;
        };
        if v["total"] == 0 {
            db.execute("UPDATE outlook_deliveries SET done=1 WHERE id=?", [id])?;
            continue;
        }
        if until <= at {
            token = Uuid::new_v4().to_string();
            until = at + 45_000;
            db.execute(
                "UPDATE outlook_deliveries SET owner=?,token=?,lease_until=? WHERE id=?",
                params![owner, token, until, id],
            )?;
        }
        return leased(db, v, &id, &token, until);
    }
    let baseline: i64 = db.query_row(
        "SELECT baseline FROM outlook_delivery_activation WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    let Some(v) = digest(db, NEW, &baseline, at, latest)? else {
        return Ok(empty(latest));
    };
    if v["total"] == 0 {
        return Ok(v);
    }
    let id = Uuid::new_v4().to_string();
    let token = Uuid::new_v4().to_string();
    let until = at + 45_000;
    db.execute(
        "INSERT INTO outlook_deliveries(id,owner,token,lease_until) VALUES(?,?,?,?)",
        params![id, owner, token, until],
    )?;
    let sql = format!(
        "INSERT INTO outlook_delivery_members(sequence,delivery_id) SELECT n.sequence,? {ACTIVE}{NEW}"
    );
    db.execute(&sql, params![id, baseline])?;
    leased(db, v, &id, &token, until)
}

fn leased(db: &Connection, mut v: Value, id: &str, token: &str, until: i64) -> Sql<Value> {
    let cursor: i64 = db.query_row(
        "SELECT MAX(sequence) FROM outlook_delivery_members WHERE delivery_id=?",
        [id],
        |r| r.get(0),
    )?;
    v["cursor"] = json!(cursor);
    v["delivery"] = json!({"id":id,"token":token,"leaseUntil":until});
    Ok(v)
}

pub(super) fn handle(db: &Connection, path: &str, query: &str, b: &Value, at: i64) -> Read<Value> {
    store::init(db)?;
    if path == "/api/mail/notices" {
        let after = url::form_urlencoded::parse(query.as_bytes())
            .find(|(k, _)| k == "after")
            .map(|(_, s)| {
                s.parse::<i64>()
                    .ok()
                    .filter(|n| (0..=9_007_199_254_740_991).contains(n))
                    .ok_or_else(|| error(400, "邮件通知游标无效"))
            })
            .transpose()?;
        return notices(db, after, at).map_err(failure);
    }
    let valid = |s: &str| {
        (1..=128).contains(&s.len())
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    };
    let owner = text(&b["clientId"]);
    if !valid(owner) {
        return Err(error(400, "邮件通知客户端标识无效"));
    }
    if path.ends_with("/ack") {
        let (id, token) = (text(&b["id"]), text(&b["token"]));
        if !valid(id) || !valid(token) {
            return Err(error(400, "邮件通知确认无效"));
        }
        let n = db
            .execute(
                "UPDATE outlook_deliveries SET done=1 WHERE id=? AND owner=? AND token=?",
                params![id, owner, token],
            )
            .map_err(failure)?;
        return Ok(json!({"acknowledged":n==1}));
    }
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(failure)?;
    let result = claim(&tx, owner, at).map_err(failure)?;
    tx.commit().map_err(failure)?;
    Ok(result)
}
