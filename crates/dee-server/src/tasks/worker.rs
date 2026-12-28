use super::*;
use std::{sync::Mutex, time::Duration};
use tokio::sync::watch;

pub(super) fn recover(db: &Connection) -> Sql<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let now = Utc::now().timestamp_millis();
    // Queued jobs are still eligible. A process restart loses any in-flight model or Git process.
    let interrupted=tx.prepare("SELECT id FROM task_runs WHERE expires IS NOT NULL AND data->>'kind' IN ('background','investigation','goal')")?
        .query_map([], |r|r.get::<_,String>(0))?.collect::<Sql<Vec<_>>>()?;
    for id in interrupted {
        settle(
            &tx,
            &id,
            Err("服务重启，执行已中断，未自动重试".into()),
            now,
        )?;
    }
    tx.commit()
}

pub(super) fn cancel(db: &Connection, id: &str, now: i64) -> Sql<bool> {
    Ok(db.execute("UPDATE task_runs SET data=json_set(data,'$.status','cancelled','$.finishedAt',?), expires=NULL
        WHERE task=? AND data->>'status' IN ('queued','running')",params![now,id])?>0)
}

// The caller holds the same transaction as the conversation lifecycle update.
pub fn cancel_all(db: &Connection, id: i64) -> Sql<()> {
    let now = Utc::now().timestamp_millis();
    let mut q = db.prepare(
        "SELECT kind,data FROM task_items WHERE owner=? AND
        data->>'status' NOT IN ('cancelled','completed','done','failed','fired')",
    )?;
    let items = q
        .query_map([id], |r| Ok((r.get::<_, String>(0)?, decode(r, 1)?)))?
        .collect::<Sql<Vec<_>>>()?;
    for (kind, mut item) in items {
        if kind == "goals" {
            let revision = json!({"revision":item["revision"]});
            goals::control(db, &mut item, "cancel", &revision, now)
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
        } else {
            item["status"] = json!("cancelled");
            if kind == "schedules" {
                item["revision"] = json!(number(&item["revision"]) + 1)
            }
            if kind == "background" {
                item["finishedAt"] = json!(now)
            }
        }
        save(db, &item)?;
    }
    db.execute("UPDATE task_runs SET data=json_set(data,'$.status','cancelled','$.finishedAt',?),expires=NULL
        WHERE task IN (SELECT id FROM task_items WHERE owner=?) AND data->>'status' IN ('queued','running')",params![now,id])?;
    Ok(())
}

pub(super) fn queue(db: &Connection, cid: i64, kind: &str, item: &Value, now: i64) -> Sql<String> {
    let task = key(item);
    let id = match kind {
        "schedule" => format!("schedule:{task}:{}", item["nextAt"]),
        "goal" => format!("goal:{task}:{}", item["round"]),
        _ => format!("{kind}:{task}"),
    };
    let mut run = json!({"id":id,"kind":kind,"taskId":task,"conversationId":cid,"text":item["text"],"status":"queued",
        "queuedAt":now,"startedAt":null,"finishedAt":null,"result":null,"error":null});
    if kind == "goal" {
        run["revision"] = item["revision"].clone();
        run["round"] = item["round"].clone();
    }
    if let Some(link) = item.get("daylightTaskId") {
        run["daylightTaskId"] = link.clone();
        run["deliveryStatus"] = json!("unknown");
    }
    db.execute(
        "INSERT INTO task_runs(id,task,data) VALUES(?,?,?)",
        params![id, task, run.to_string()],
    )?;
    Ok(id)
}

pub fn claim(db: &Connection) -> Sql<Option<(String, String)>> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let now = Utc::now().timestamp_millis();
    // A lost callback is ambiguous. Do not replay an already admitted model request.
    let expired = tx
        .prepare("SELECT id FROM task_runs WHERE expires<=?")?
        .query_map([now], |r| r.get::<_, String>(0))?
        .collect::<Sql<Vec<_>>>()?;
    for id in expired {
        settle(&tx, &id, Err("执行超时，结果未确认".into()), now)?;
    }
    let result = loop {
        let due=tx.query_row("SELECT i.owner,i.kind,i.data FROM task_items i JOIN conversations c ON c.id=i.owner
            WHERE c.removed=0 AND c.archived_at IS NULL AND due<=?
            AND NOT EXISTS(SELECT 1 FROM task_runs WHERE task=i.id AND expires IS NOT NULL)
            ORDER BY due,i.rowid LIMIT 1",[now],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,decode(r,2)?))).optional()?;
        let Some((cid, kind, mut item)) = due else {
            break None;
        };
        let text = string(&item["text"]).to_owned();
        let mut expiry = now + 3600000;
        let (run, prompt) = match kind.as_str() {
            "background" if item.get("investigation").is_some() => {
                expiry = now + investigate::TIMEOUT_MS;
                (format!("investigation:{}", key(&item)), String::new())
            }
            "background" => (format!("background:{}", key(&item)), text),
            "reminders" => {
                item["status"] = json!("fired");
                (
                    queue(&tx, cid, "reminder", &item, now)?,
                    format!("[定时提醒] {text}"),
                )
            }
            "schedules" => {
                let run = queue(&tx, cid, "schedule", &item, now)?;
                item["lastRunAt"] = item["nextAt"].clone();
                item["runs"] = json!(number(&item["runs"]) + 1);
                calendar::advance(&mut item, now)?;
                (run, format!("[计划任务] {text}"))
            }
            "goals" => {
                let Some(prompt) = goals::start(&mut item, now) else {
                    save(&tx, &item)?;
                    notify(&tx, cid, "个人委托", &item, &goals::report(&item), now)?;
                    continue;
                };
                expiry = (now + 300000).min(number(&item["deadlineAt"]));
                (queue(&tx, cid, "goal", &item, now)?, prompt)
            }
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        save(&tx, &item)?;
        if tx.execute("UPDATE task_runs SET data=json_set(data,'$.startedAt',?,'$.status','running'),expires=? WHERE id=? AND data->>'status'='queued'",params![now,expiry,run])?!=1{return Err(rusqlite::Error::QueryReturnedNoRows)}
        break Some((run, prompt));
    };
    tx.commit()?;
    Ok(result)
}

fn active(db: &Mutex<Connection>, run: &str) -> Result<(i64, Value), String> {
    let db = db.lock().map_err(|_| "无法检查任务状态")?;
    db.query_row("SELECT r.expires, i.data FROM task_runs r JOIN task_items i ON i.id=r.task
        JOIN conversations c ON c.id=i.owner WHERE r.id=? AND r.expires IS NOT NULL AND r.data->>'status'='running'
        AND c.removed=0 AND c.archived_at IS NULL", [run], |r|Ok((r.get(0)?,decode(r,1)?)))
        .optional().map_err(|_|"无法检查任务状态")?.ok_or("任务已停止".into())
}

// The supplied model future is lazy. An investigation must never poll it, even on Git errors.
pub async fn execute(
    db: &Mutex<Connection>,
    changed: &watch::Sender<u64>,
    run: &str,
    prompt: &str,
    coding_model: Option<&crate::config::Model>,
    model: impl Future<Output = Result<String, String>>,
) -> Result<String, String> {
    let mut changes = changed.subscribe();
    let (expires, item) = active(db, run)?;
    let remaining = expires.saturating_sub(Utc::now().timestamp_millis());
    if remaining <= 0 {
        return Err("执行超时，结果未确认".into());
    }
    let work = async {
        if run.starts_with("investigation:") {
            investigate::run(&item, db, coding_model).await
        } else if item.get("investigation").is_some() || prompt.is_empty() {
            Err("任务执行策略无效".into())
        } else {
            model.await
        }
    };
    tokio::pin!(work);
    let limit = tokio::time::sleep(Duration::from_millis(remaining as u64));
    tokio::pin!(limit);
    loop {
        tokio::select! {
            biased;
            _=&mut limit=>return Err("执行超时，结果未确认".into()),
            change=changes.changed()=>{
                change.map_err(|_|"任务服务已停止")?;
                active(db,run)?;
            },
            result=&mut work=>return result,
        }
    }
}

pub fn finish(db: &Connection, run_id: &str, result: Result<String, String>) -> Sql<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    // Only goal_step may commit a checkpoint. Plain assistant text cannot attest completion.
    let result = if run_id.starts_with("goal:") && result.is_ok() {
        Err("本轮没有提交有效检查点，已停止自动执行。".to_owned())
    } else {
        result
    };
    settle(&tx, run_id, result, Utc::now().timestamp_millis())?;
    tx.commit()
}

fn truncate(text: &str, mut limit: usize) -> String {
    text.chars()
        .take_while(|ch| {
            if ch.len_utf16() > limit {
                return false;
            }
            limit -= ch.len_utf16();
            true
        })
        .collect()
}

pub(super) fn settle(
    db: &Connection,
    id: &str,
    result: Result<String, String>,
    now: i64,
) -> Sql<()> {
    let row=db.query_row("SELECT i.owner,i.data,r.data,r.expires FROM task_runs r JOIN task_items i ON i.id=r.task
        WHERE r.id=? AND r.expires IS NOT NULL",[id],|r|Ok((r.get::<_,i64>(0)?,decode(r,1)?,decode(r,2)?,r.get::<_,i64>(3)?))).optional()?;
    let Some((cid, mut item, mut run, expires)) = row else {
        return Ok(());
    };
    let result = if now >= expires {
        Err("执行超时，结果未确认".into())
    } else if result.as_ref().is_ok_and(|s| s.trim().is_empty()) {
        Err("任务未返回文字结果".into())
    } else {
        result
    };
    let (status, field, text) = match &result {
        Ok(s) => ("done", "result", truncate(s, 12000)),
        Err(e) => ("failed", "error", truncate(e, 500)),
    };
    run["finishedAt"] = json!(now);
    run["status"] = json!(status);
    run[field] = json!(text);
    let mut report = Some(text.clone());
    let label = match string(&run["kind"]) {
        "goal" => {
            goals::settle(&mut item, result.as_deref().map_err(|_| text.as_str()), now)?;
            report = (!matches!(string(&item["status"]), "running" | "waiting_time"))
                .then(|| goals::report(&item));
            "个人委托"
        }
        "background" | "investigation" => {
            let summary = truncate(&text, 4000);
            item["status"] = json!(status);
            item["result"] = json!(summary);
            item["finishedAt"] = json!(now);
            if run["kind"] == "investigation" && item["investigation"]["policy"] == "develop" {
                report = Some(summary);
                "开发任务"
            } else if run["kind"] == "investigation" {
                report = Some(format!(
                    "任务 {}，请用 investigation_status 查看结果。",
                    key(&item)
                ));
                "只读调查"
            } else {
                report = Some(summary);
                "后台任务"
            }
        }
        "schedule" => {
            if item["status"] == "active" && number(&item["nextAt"]) <= now {
                calendar::advance(&mut item, now)?;
            }
            "计划任务"
        }
        _ => "定时提醒",
    };
    save(db, &item)?;
    db.execute(
        "UPDATE task_runs SET data=?, expires=NULL WHERE id=?",
        params![run.to_string(), id],
    )?;
    if let Some(summary) = report {
        notify(db, cid, label, &run, &summary, now)?;
    }
    Ok(())
}

fn notify(db: &Connection, cid: i64, label: &str, run: &Value, summary: &str, now: i64) -> Sql<()> {
    if db.table_exists(None, "entries")? {
        let message = format!("{label}：{}\n{summary}", string(&run["text"]));
        let extra = if run["kind"] == "investigation" && run["status"] == "done" {
            json!({"investigationReport":run["taskId"]})
        } else {
            json!({})
        };
        db.execute("INSERT INTO entries(conversation_id,kind,text,at,extra) SELECT id,'assistant',?,?,? FROM conversations WHERE id=? AND removed=0 AND archived_at IS NULL",params![message,now,extra.to_string(),cid])?;
    }
    Ok(())
}

impl crate::state::App {
    pub(crate) async fn work_tasks(self: std::sync::Arc<Self>) {
        let mut changes = self.changed.subscribe();
        loop {
            tokio::select! {
                _ = changes.changed() => {},
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
            if let Err(message) = super::execution::reconcile(&self).await {
                eprintln!("待办结果同步未确认：{message}");
            }
            if self.next_task().await.is_err() {
                eprintln!("处理任务时本地存储操作失败");
                tokio::time::sleep(Duration::from_secs(1)).await
            }
        }
    }

    async fn next_task(&self) -> Sql<()> {
        let Some((run, prompt)) = claim(&self.locked())? else {
            return Ok(());
        };
        self.notify();
        let mut messages = vec![json!({"role":"user","content":prompt})];
        let result = execute(
            &self.db,
            &self.changed,
            &run,
            &prompt,
            self.models.model(),
            self.turn(None, Some(&run), &mut messages),
        )
        .await;
        let done = finish(&self.locked(), &run, result);
        self.notify();
        done
    }
}
