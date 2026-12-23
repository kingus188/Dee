use super::*;

pub(super) fn init(db: &Connection) -> Action<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS teams_actions(
        id INTEGER PRIMARY KEY AUTOINCREMENT,kind TEXT NOT NULL,cid INTEGER NOT NULL,origin INTEGER NOT NULL,
        rev INTEGER NOT NULL,scope TEXT NOT NULL,created INTEGER NOT NULL,chat TEXT NOT NULL DEFAULT '',
        label TEXT NOT NULL DEFAULT '',body TEXT NOT NULL DEFAULT '',explicit INTEGER NOT NULL DEFAULT 0,
        floor INTEGER NOT NULL DEFAULT 0,state TEXT NOT NULL DEFAULT 'pending',until_ms INTEGER NOT NULL DEFAULT 0,
        approved INTEGER,stamp TEXT NOT NULL DEFAULT '',ticket TEXT,source TEXT,receipt TEXT);
        CREATE INDEX IF NOT EXISTS teams_actions_owner ON teams_actions(cid,kind,chat);
        CREATE UNIQUE INDEX IF NOT EXISTS teams_actions_once ON teams_actions(chat,origin) WHERE kind='auto';
        CREATE UNIQUE INDEX IF NOT EXISTS teams_actions_mid ON teams_actions(source) WHERE kind='auto';
        CREATE UNIQUE INDEX IF NOT EXISTS teams_actions_busy ON teams_actions(chat) WHERE state='unknown';
        CREATE TABLE IF NOT EXISTS teams_action_uses(request INTEGER PRIMARY KEY);")?;
    Ok(())
}

#[derive(PartialEq)]
pub(super) struct Draft {
    pub id: i64,
    pub cid: i64,
    pub origin: i64,
    pub rev: i64,
    pub created: i64,
    pub floor: i64,
    pub until: i64,
    pub kind: String,
    pub scope: String,
    pub chat: String,
    pub label: String,
    pub body: String,
    pub explicit: bool,
    pub state: String,
    pub stamp: String,
}

pub(super) fn name(label: &str) -> &str {
    label
        .split_once('「')
        .and_then(|(_, s)| s.strip_suffix('」'))
        .unwrap_or(label)
}
pub(super) fn fresh(d: &Draft) -> bool {
    (0..TTL).contains(&(ms().saturating_sub(d.created)))
}

pub(super) fn get(db: &Connection, id: i64) -> Action<Draft> {
    db.query_row("SELECT * FROM teams_actions WHERE id=?", [id], |r| {
        Ok(Draft {
            id,
            cid: r.get("cid")?,
            origin: r.get("origin")?,
            rev: r.get("rev")?,
            created: r.get("created")?,
            floor: r.get("floor")?,
            until: r.get("until_ms")?,
            kind: r.get("kind")?,
            scope: r.get("scope")?,
            chat: r.get("chat")?,
            label: r.get("label")?,
            body: r.get("body")?,
            explicit: r.get("explicit")?,
            state: r.get("state")?,
            stamp: r.get("stamp")?,
        })
    })
    .optional()?
    .ok_or(Fault("找不到草稿"))
}

pub(super) fn blocked(db: &Connection, chat: &str) -> Action<()> {
    ensure(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM teams_actions WHERE chat=? AND state='unknown')",
            [chat],
            |r| r.get::<_, bool>(0),
        )?,
        BLOCKED,
    )
}

pub(super) fn save(
    db: &Connection,
    u: &Input,
    chat: &str,
    label: &str,
    body: &str,
    scope: &str,
    stamp: &str,
) -> Action<Value> {
    blocked(db, chat)?;
    ensure(
        authorization::directive(&u.text).is_some()
            || authorization::confirmation(&u.text).is_none(),
        "正在确认原草稿，不能改写或新建",
    )?;
    let existing=db.query_row("SELECT id FROM teams_actions WHERE kind='reply' AND cid=? AND origin=? AND chat=? AND label=? AND body=?",
        params![u.cid,u.request,chat,label,body],|r|r.get::<_,i64>(0)).optional()?;
    let targeted = authorization::explicit(&u.text, name(label));
    let id = if let Some(id) = existing {
        ensure(
            get(db, id)?.state == "pending",
            "这份草稿已经处理，不会重发",
        )?;
        id
    } else {
        db.execute("INSERT INTO teams_actions(kind,cid,origin,rev,scope,created,chat,label,body,explicit,floor,stamp)
            VALUES('reply',?1,?2,?3,?4,?5,?6,?7,?8,?9,?2,?10)",params![u.cid,u.request,u.rev,scope,ms(),chat,label,body,
            targeted,stamp])?;
        db.last_insert_rowid()
    };
    let direct = authorization::directive(&u.text)
        .is_some_and(|(n, s)| n.to_lowercase() == name(label).to_lowercase() && s == body);
    Ok(json!({"draftId":id,"state":"pending","direct":direct,
        "preview":format!("草稿 {id}\n目标：{label}\n全文：\n{body}"),
        "next":if direct{"请调用 send_teams_reply 发送原稿"}else{"原样展示预览，请用户单独回复「确认发送 草稿 N」，N 为编号。"}}))
}

fn describe(db: &Connection, u: &Input, id: i64) -> Action<Value> {
    let d = get(db, id)?;
    ensure(
        (d.kind == "reply"
            && d.cid == u.cid
            && d.rev == u.rev
            && visible(db, u.cid, d.rev, d.origin)?)
            || (d.kind == "auto" && d.state == "unknown"),
        STALE,
    )?;
    let what = if d.kind == "auto" {
        "自动代回"
    } else {
        "草稿"
    };
    let mut out = json!({"id":id,"kind":what,"label":d.label,"text":d.body,"state":d.state});
    if d.state == "unknown" {
        out["notice"] = json!(format!(
            "{UNKNOWN}。请单独回复「已核实 {what} {id} 已发送」或「已核实 {what} {id} 未发送」。核实不会重发。"
        ));
    }
    Ok(out)
}

pub(super) fn status(db: &Connection, u: &Input, id: i64) -> Action<Value> {
    if id > 0 {
        return describe(db, u, id);
    }
    let mut q=db.prepare("SELECT id FROM teams_actions WHERE state='unknown' AND (kind='auto' OR (cid=? AND rev=?)) ORDER BY id")?;
    let mut out = Vec::new();
    for row in q.query_map(params![u.cid, u.rev], |r| r.get::<_, i64>(0))? {
        out.push(describe(db, u, row?)?);
    }
    Ok(json!({"unresolved":out}))
}

pub(super) fn resolve(db: &Connection, u: &Input, id: i64, auto: bool) -> Action<Value> {
    let d = get(db, id)?;
    ensure(
        d.state == "unknown"
            && if auto {
                d.kind == "auto"
            } else {
                d.kind == "reply" && d.cid == u.cid && d.rev == u.rev && d.origin < u.request
            },
        STALE,
    )?;
    let what = if auto { "自动代回" } else { "草稿" };
    let state = if u.text == format!("已核实 {what} {id} 已发送") {
        "sent"
    } else if u.text == format!("已核实 {what} {id} 未发送") {
        if auto { "cancelled" } else { "pending" }
    } else if !auto && u.text == format!("取消发送 草稿 {id}") {
        "cancelled"
    } else {
        return Err(Fault("需要完整核实指令，未更改状态"));
    };
    if state == "pending" || state == "sent" || auto {
        db.execute("UPDATE teams_direct_replies SET state=? WHERE request_id=(SELECT ticket FROM teams_actions WHERE id=?) AND state='unknown'",
            params![if state=="sent"{"sent"}else{"rejected"},id])?;
    }
    ensure(
        db.execute(
            "UPDATE teams_actions SET state=?,floor=? WHERE id=? AND state='unknown'",
            params![state, u.request, id],
        )? == 1,
        STALE,
    )?;
    Ok(
        json!({"state":state,"notice":"已记录用户核实结果，未重发。恢复待发须重新完整展示并取得新的确认。"}),
    )
}
pub(super) fn consume(db: &Connection, request: i64) -> Action<()> {
    ensure(
        db.execute(
            "INSERT OR IGNORE INTO teams_action_uses VALUES(?)",
            [request],
        )? == 1,
        "该指令已处理，不会重复执行",
    )
}
