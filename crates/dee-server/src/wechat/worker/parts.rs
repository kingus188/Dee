use super::*;

pub(super) fn exists(db: &Connection, message: i64) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM wechat_parts WHERE message=?)",
        [message],
        |r| r.get(0),
    )
}

pub(super) fn append(db: &Connection, message: i64, text: &str) -> Result<()> {
    db.execute(
        "INSERT INTO wechat_parts(message,seq,text)
         SELECT ?1,coalesce(max(seq),0)+1,?2 FROM wechat_parts WHERE message=?1",
        params![message, truncate(text, 20000)],
    )?;
    Ok(())
}

// The same single sender handles early parts and final replies. A failed early
// attempt waits for the normal durable retry path, retaining its event ID.
pub(super) async fn send_early(
    app: &App,
    cfg: &settings::Config,
    client: &reqwest::Client,
) -> Result<bool> {
    let next = app.locked().query_row(
        "SELECT m.id,p.seq,b.binding,b.wxid,p.text FROM wechat_parts p
         JOIN wechat_messages m ON m.id=p.message JOIN wechat_bindings b ON b.id=m.peer
         WHERE m.state='generating' AND p.sent=0
           AND NOT EXISTS(SELECT 1 FROM wechat_parts x WHERE x.message=m.id AND x.seq<p.seq AND x.sent!=1)
           AND NOT EXISTS(SELECT 1 FROM wechat_messages x WHERE x.peer=m.peer AND x.id<m.id AND x.state IN ('pending','sending'))
         ORDER BY m.id,p.seq LIMIT 1",
        [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,json!({
            "binding":r.get::<_,String>(2)?,"to":r.get::<_,String>(3)?,"text":r.get::<_,String>(4)?
        })))
    ).optional()?;
    let Some((message, seq, data)) = next else {
        return Ok(false);
    };
    deliver(app, cfg, client, message, seq, &data).await?;
    Ok(true)
}

async fn deliver(
    app: &App,
    cfg: &settings::Config,
    client: &reqwest::Client,
    message: i64,
    seq: i64,
    data: &Value,
) -> Result<u16> {
    let event = format!("wechat:part:{message}:{seq}");
    let status = post_reply(cfg, client, &event, data).await;
    let sent = if (200..300).contains(&status) { 1 } else { -1 };
    app.locked().execute(
        "UPDATE wechat_parts SET sent=? WHERE message=? AND seq=?",
        params![sent, message, seq],
    )?;
    Ok(status)
}

pub(super) async fn finish(
    app: &App,
    cfg: &settings::Config,
    client: &reqwest::Client,
    message: i64,
    data: &mut Value,
) -> Result<u16> {
    loop {
        let next = app.locked().query_row(
            "SELECT seq,text FROM wechat_parts WHERE message=? AND sent!=1 ORDER BY seq LIMIT 1",
            [message], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))
        ).optional()?;
        let Some((seq, text)) = next else {
            return Ok(200);
        };
        data["text"] = text.into();
        let status = deliver(app, cfg, client, message, seq, data).await?;
        if !(200..300).contains(&status) {
            return Ok(status);
        }
    }
}
