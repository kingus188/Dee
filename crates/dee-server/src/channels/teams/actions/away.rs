use super::*;
use authorization::{Intent, intent};
use chrono::{Local, SecondsFormat};

const SCOPE: &str = "命中重要性规则的 Teams 私聊待处理消息（最近 24 小时内、尚未推送且未回复）；群聊不回；每个聊天在本次状态期间只回一次";

fn preview(d: &Draft) -> Action<String> {
    let until = chrono::DateTime::<Utc>::from_timestamp_millis(d.until)
        .ok_or(Fault(STALE))?
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    Ok(format!(
        "自动回复草稿 {}\n状态：{}\n范围：{SCOPE}\n截止时间：{until}（UTC；确认后不会顺延）\n全文：\n{}",
        d.id, d.label, d.body
    ))
}

pub(super) fn prepare(db: &Connection, u: &Input, a: &Value, scope: &str) -> Action<Value> {
    ensure(
        intent(&u.text) == Intent::Enable,
        "用户没有明确要求开启自动回复",
    )?;
    let status = text(&a["status"]).trim();
    let body = text(&a["reply"]).trim();
    ensure(!status.contains(['\n', '\r']), INVALID_INPUT)?;
    let at = ms();
    let until = if let Some(h) = a["hours"].as_f64() {
        ensure(h > 0. && h <= 720., INVALID_INPUT)?;
        at + (h * 3_600_000.) as i64
    } else {
        Local::now()
            .date_naive()
            .and_hms_milli_opt(23, 59, 59, 999)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .ok_or(Fault("无法确定当天截止时间"))?
            .timestamp_millis()
    };
    ensure(until > at, INVALID_INPUT)?;
    let duration = a["hours"].to_string();
    let previous=db.query_row("SELECT id FROM teams_actions WHERE kind='away' AND state='pending'
        AND cid=? AND origin=? AND rev=? AND scope=? AND label=? AND body=? AND stamp=? AND created>?",
        params![u.cid,u.request,u.rev,scope,status,body,duration,at-TTL],|r|r.get::<_,i64>(0)).optional()?;
    let id = if let Some(id) = previous {
        id
    } else {
        db.execute(
            "UPDATE teams_actions SET state='cancelled' WHERE kind='away' AND state='pending'",
            [],
        )?;
        db.execute(
            "INSERT INTO teams_actions(kind,cid,origin,rev,scope,label,body,created,until_ms,stamp)
            VALUES('away',?,?,?,?,?,?,?,?,?)",
            params![
                u.cid, u.request, u.rev, scope, status, body, at, until, duration
            ],
        )?;
        db.last_insert_rowid()
    };
    Ok(
        json!({"draftId":id,"preview":preview(&get(db,id)?)?,"state":"pending",
        "notice":format!("尚未开启。原样完整展示预览，用户须在 30 分钟内单独回复「确认开启自动回复 草稿 {id}」。")}),
    )
}

pub(super) fn confirm(db: &Connection, u: &Input, id: i64, scope: &str) -> Action<Value> {
    ensure(
        authorization::away_confirm(&u.text, id),
        "用户须单独确认开启自动回复并指定草稿编号",
    )?;
    let d = get(db, id)?;
    ensure(
        d.kind == "away"
            && d.cid == u.cid
            && d.origin < u.request
            && d.rev == u.rev
            && d.state == "pending"
            && fresh(&d)
            && d.until > ms()
            && d.scope == scope
            && visible(db, u.cid, u.rev, d.origin)?,
        STALE,
    )?;
    let mut q=db.prepare("SELECT text FROM entries WHERE conversation_id=? AND kind='user' AND id>? AND id<? LIMIT 101")?;
    for (i, row) in q
        .query_map(params![u.cid, d.origin, u.request], |r| {
            r.get::<_, String>(0)
        })?
        .enumerate()
    {
        ensure(
            i < 100 && intent(&row?) == Intent::None,
            "用户已改变开启请求，请重新展示确认",
        )?;
    }
    let shown = preview(&d)?;
    ensure(
        u.shown(db, d.origin, |s| {
            s.match_indices(&shown).any(|(i, _)| {
                let end = &s[i + shown.len()..];
                (i == 0 || s[..i].ends_with('\n'))
                    && (end.is_empty() || end.starts_with(['\n', '\r']))
            })
        })?,
        "确认前须完整展示自动回复草稿、范围、截止时间和全文",
    )?;
    db.execute(
        "UPDATE teams_actions SET state='cancelled' WHERE kind='away' AND state='active'",
        [],
    )?;
    ensure(
        db.execute(
            "UPDATE teams_actions SET state='active',approved=? WHERE id=? AND state='pending'",
            params![u.request, id],
        )? == 1,
        STALE,
    )?;
    Ok(
        json!({"state":"active","preview":shown,"notice":"已开启自动代回，代回不代表用户已处理。可说「停止自动回复」。"}),
    )
}

pub(super) fn stop(db: &Connection, u: &Input) -> Action<Value> {
    ensure(
        intent(&u.text) == Intent::Stop,
        "没有明确的停止自动回复指令",
    )?;
    consume(db, u.request)?;
    db.execute("UPDATE teams_actions SET state='cancelled' WHERE kind='away' AND state IN ('pending','active')
        AND origin<?1 AND coalesce(approved,0)<?1",[u.request])?;
    Ok(json!({"notice":"已处理停止指令，不影响之后新开启的版本。"}))
}

pub(super) fn active(db: &Connection) -> Action<Option<Draft>> {
    let Some((id,approved))=db.query_row("SELECT id,approved FROM teams_actions WHERE kind='away' AND state='active' AND until_ms>?",
        [ms()],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))).optional()? else{return Ok(None)};
    let d = get(db, id)?;
    // Restart marks interrupted turns unanswered. Never activate an unfinished approval.
    if !db.query_row("SELECT count(*)=2 FROM submissions WHERE conversation_id=? AND id IN (?,?) AND state='done'",
        params![d.cid,d.origin,approved],|r|r.get::<_,bool>(0))?
        || !visible(db, d.cid, d.rev, approved)? || !visible(db, d.cid, d.rev, d.origin)? {
        return Ok(None);
    }
    Ok(Some(d))
}
