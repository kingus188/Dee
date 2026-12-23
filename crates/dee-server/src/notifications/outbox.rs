use super::*;

pub(super) struct Job {
    pub id: String,
    pub body: String,
    pub epoch: i64,
    pub attempt: i64,
}

fn sync(db: &Connection, c: &Config, id: &str) -> Sql<()> {
    db.execute("UPDATE notification_outbox SET (status,attempts,next_at,finished_at,last_error)=
        (SELECT status,attempts,next_at,finished_at,last_error FROM notification_outbox WHERE target=?1 AND id=?2)
        WHERE target=?1 AND digest_id=?2",[&c.target,id])?;
    Ok(())
}

fn allowed(db: &Connection, raw: &str) -> Sql<bool> {
    let Ok(Value::Array(refs)) = serde_json::from_str(raw) else {
        return Ok(false);
    };
    for r in refs {
        let Some(source) = r["source"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(false);
        };
        let state = db
            .query_row(
                "SELECT revision,revoked_at IS NOT NULL FROM source_lifecycle WHERE source=?",
                [source],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?
            .unwrap_or((0, false));
        if state.1
            || r.get("revision")
                .is_some_and(|v| v.as_i64() != Some(state.0))
        {
            return Ok(false);
        }
        if let Some(cid) = source.strip_prefix("conv:") {
            let Ok(id) = cid.parse::<i64>() else {
                return Ok(false);
            };
            if !db.table_exists(None,"conversations")? || !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversations WHERE id=? AND removed=0 AND archived_at IS NULL)",[id],|r|r.get::<_,bool>(0))?{return Ok(false)}
        }
        if let Some(ids) = r.get("messageIds") {
            let Some(ids) = ids.as_array() else {
                return Ok(false);
            };
            for id in ids {
                let Some(id) = id.as_str() else {
                    return Ok(false);
                };
                if db.query_row("SELECT EXISTS(SELECT 1 FROM source_message_revocations WHERE source=? AND message_id=?)",[source,id],|r|r.get::<_,bool>(0))?{return Ok(false)}
            }
        }
    }
    Ok(true)
}

fn revoke(db: &Connection, c: &Config, now: i64) -> Sql<()> {
    let mut q=db.prepare("SELECT id,sources_json,member_ids FROM notification_outbox WHERE target=? AND status IN ('pending','failed') AND digest_id IS NULL")?;
    let mut rows = q.query([&c.target])?;
    let mut cancel = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let sources: Option<String> = row.get(1)?;
        let members: Option<String> = row.get(2)?;
        let valid = if let Some(raw) = members.as_deref() {
            let ids = serde_json::from_str::<Vec<String>>(raw).unwrap_or_default();
            let mut valid = !ids.is_empty() && ids.len() <= 100;
            for member in ids {
                let raw=db.query_row("SELECT sources_json FROM notification_outbox WHERE target=? AND id=? AND digest_id=? AND member_ids IS NULL",
                    params![c.target,member,id],|r|r.get::<_,Option<String>>(0)).optional()?.flatten();
                if !allowed(db, raw.as_deref().unwrap_or(""))? {
                    valid = false;
                    break;
                }
            }
            valid
        } else {
            allowed(db, sources.as_deref().unwrap_or(""))?
        };
        if !valid {
            cancel.push((
                id,
                if sources.is_none() && members.is_none() {
                    "Source provenance unavailable"
                } else {
                    "Source revoked or changed"
                },
            ))
        }
    }
    for (id, reason) in cancel {
        db.execute("UPDATE notification_outbox SET status='cancelled',finished_at=?,last_error=?||iif(attempts>0,'; in-flight delivery may already have occurred','') WHERE target=? AND id=?",params![now,reason,c.target,id])?;
        sync(db, c, &id)?;
    }
    Ok(())
}

fn attention(
    db: &Connection,
    c: &Config,
    p: &Attention,
    id: &str,
    now: i64,
) -> Sql<(i64, &'static str)> {
    if !p.enabled || db.query_row("SELECT EXISTS(SELECT 1 FROM notification_attention_claims WHERE target=? AND event_id=?)",[&c.target,id],|r|r.get::<_,bool>(0))?{
        return Ok((now,"ready"))
    }
    let latest: Option<i64> = db.query_row(
        "SELECT max(attempted_at) FROM notification_attention_claims WHERE target=?",
        [&c.target],
        |r| r.get(0),
    )?;
    let cooldown = latest.map_or(now, |t| t + 1000 * p.cooldown_seconds);
    let budget=db.query_row("SELECT attempted_at+3600000 FROM notification_attention_claims WHERE target=? AND attempted_at>? ORDER BY attempted_at DESC LIMIT 1 OFFSET ?",
        params![c.target,now-3600000,p.max_per_hour-1],|r|r.get::<_,i64>(0)).optional()?.unwrap_or(now);
    Ok(if budget > now && budget >= cooldown {
        (budget, "hourly_budget")
    } else if cooldown > now {
        (cooldown, "cooldown")
    } else {
        (now, "ready")
    })
}

pub(super) fn list(db: &Connection, c: &Config, status: Option<&str>, now: i64) -> Sql<Vec<Value>> {
    revoke(db, c, now)?;
    let p = Preferences::load(db)?;
    let mut q=db.prepare("SELECT id,status,attempts,next_at,created_at,finished_at,last_error,priority,attention_class,digest_eligible,member_ids
        FROM notification_outbox WHERE target=?1 AND digest_id IS NULL AND (?2 IS NULL OR status=?2) ORDER BY created_at DESC,id LIMIT 100")?;
    let mut rows = q.query(params![c.target, status])?;
    let mut items = Vec::new();
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        let state: String = r.get(1)?;
        let attempts: i64 = r.get(2)?;
        let mut next: i64 = r.get(3)?;
        let mut v = json!({"id":id,"status":state,"attempts":attempts,"createdAt":r.get::<_,i64>(4)?,
            "finishedAt":r.get::<_,Option<i64>>(5)?,"lastError":r.get::<_,Option<String>>(6)?});
        if let Some(raw) = r.get::<_, Option<String>>(10)?
            && let Ok(ids) = serde_json::from_str::<Vec<String>>(&raw)
        {
            v["memberIds"] = json!(ids)
        }
        if state == "pending" {
            let priority: String = r.get(7)?;
            let category: String = r.get(8)?;
            let mut reason = if next <= now {
                "ready"
            } else if attempts > 0 {
                "retry_backoff"
            } else if r.get::<_, bool>(9)? {
                "digest_window"
            } else {
                "ready"
            };
            next = next.max(now);
            if priority == "normal" {
                if category == "normal" && attempts == 0 {
                    let decision = attention(db, c, &p.webhook_attention, &id, now)?;
                    if decision.0 > next {
                        (next, reason) = decision
                    }
                }
                let quiet = p.quiet_hours.release(next)?;
                if quiet > next {
                    next = quiet;
                    reason = "quiet_hours"
                }
            }
            v["delivery"] = json!({"priority":priority,"category":category,"reason":reason});
        }
        v["nextAt"] = json!(next);
        items.push(v);
    }
    Ok(items)
}

pub(super) fn retry(db: &Connection, c: &Config, id: &str, now: i64) -> Sql<Reply> {
    revoke(db, c, now)?;
    let Some(unit) = db
        .query_row(
            "SELECT coalesce(digest_id,id) FROM notification_outbox WHERE target=? AND id=?",
            [&c.target, id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(error(404, "当前通知目标中不存在此事件"));
    };
    if db.execute("UPDATE notification_outbox SET status='pending',attempts=0,claim_epoch=claim_epoch+1,digest_eligible=0,next_at=?,finished_at=NULL,last_error=NULL
        WHERE target=? AND id=? AND status='failed'",params![now,c.target,unit])?==0{return Ok(error(409,"仅失败的通知可以重新投递"))}
    sync(db, c, &unit)?;
    Ok((202, json!({"ok":true})))
}

fn reserve(db: &Connection, c: &Config, now: i64) -> Sql<Option<Job>> {
    revoke(db, c, now)?;
    let p = Preferences::load(db)?;
    let digest = p.webhook_digest.enabled;
    let urgent=db.query_row("SELECT EXISTS(SELECT 1 FROM notification_outbox WHERE target=? AND status='pending' AND next_at<=? AND digest_id IS NULL AND priority IN ('urgent','approval'))",
        params![c.target,now],|r|r.get::<_,bool>(0))?;
    if !urgent {
        if p.quiet_hours.release(now)? > now {
            return Ok(None);
        }
        if digest {
            super::digest::assemble(db, c, now)?
        }
    }
    let row=db.query_row("SELECT id,body,attempts,claim_epoch,priority='normal' AND attention_class='normal' FROM notification_outbox
        WHERE target=? AND status='pending' AND digest_id IS NULL AND next_at<=?
        AND (?=0 OR priority IN ('urgent','approval'))
        AND (?=0 OR priority!='normal' OR digest_eligible=0 OR attempts>0 OR member_ids IS NOT NULL)
        ORDER BY CASE WHEN priority IN ('urgent','approval') THEN 0
          WHEN attention_class!='normal' OR attempts>0 OR EXISTS (SELECT 1 FROM notification_attention_claims c WHERE c.target=notification_outbox.target AND c.event_id=notification_outbox.id) THEN 1
          ELSE 2 END,next_at,id LIMIT 1",params![c.target,now,urgent,digest],|r|Ok((Job{id:r.get(0)?,body:r.get(1)?,attempt:r.get::<_,i64>(2)?+1,epoch:r.get::<_,i64>(3)?+1},r.get::<_,bool>(4)?))).optional()?;
    let Some((job, normal)) = row else {
        return Ok(None);
    };
    if job.attempt > 5 {
        db.execute("UPDATE notification_outbox SET status='failed',claim_epoch=claim_epoch+1,finished_at=?,last_error='Delivery interrupted at attempt limit' WHERE target=? AND id=?",params![now,c.target,job.id])?;
        sync(db, c, &job.id)?;
        return Ok(None);
    }
    if normal {
        if job.attempt == 1 && attention(db, c, &p.webhook_attention, &job.id, now)?.0 > now {
            return Ok(None);
        }
        db.execute("INSERT OR IGNORE INTO notification_attention_claims(target,event_id,attempted_at) VALUES(?,?,?)",params![c.target,job.id,now])?;
    }
    db.execute(
        "UPDATE notification_outbox SET attempts=?,claim_epoch=?,next_at=? WHERE target=? AND id=?",
        params![job.attempt, job.epoch, now + 30000, c.target, job.id],
    )?;
    sync(db, c, &job.id)?;
    Ok(Some(job))
}

pub(super) fn claim(db: &Connection, c: &Config, now: i64) -> Sql<Option<Job>> {
    if !c.enabled() || !db.query_row("SELECT EXISTS(SELECT 1 FROM notification_outbox WHERE target=? AND status='pending' AND digest_id IS NULL AND next_at<=?)",params![c.target,now],|r|r.get::<_,bool>(0))?{return Ok(None)}
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let job = reserve(&tx, c, now)?;
    tx.commit()?;
    Ok(job)
}

pub(super) fn finish(
    db: &Connection,
    c: &Config,
    job: &Job,
    result: delivery::Outcome,
    now: i64,
) -> Sql<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    revoke(&tx, c, now)?;
    let (status, next, err) = match result {
        delivery::Outcome::Sent => ("sent", now, None),
        delivery::Outcome::Failed(message) => ("failed", now, Some(message)),
        delivery::Outcome::Retry(message, after) => {
            let delay = [15000, 60000, 300000, 900000]
                .get((job.attempt - 1) as usize)
                .copied();
            (
                if delay.is_some() { "pending" } else { "failed" },
                after.max(now + delay.unwrap_or(0)),
                Some(message),
            )
        }
    };
    tx.execute("UPDATE notification_outbox SET
        last_error=CASE WHEN status!='cancelled' THEN ?1 WHEN ?1 IS NULL THEN 'Source revoked or changed; delivery succeeded after cancellation'
        ELSE 'Source revoked or changed; '||?1||'; delivery not confirmed and may already have occurred' END,
        status=iif(status='cancelled' AND ?1 IS NOT NULL,'cancelled',?2),
        next_at=?3,finished_at=iif(status='pending' AND ?2='pending',NULL,?4)
        WHERE target=?5 AND id=?6 AND claim_epoch=?7 AND status IN ('pending','cancelled')",
        params![err,status,next,now,c.target,job.id,job.epoch])?;
    sync(&tx, c, &job.id)?;
    tx.commit()
}
