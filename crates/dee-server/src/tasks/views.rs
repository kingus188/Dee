use super::*;
use dee_core::runs::{
    Cancellation, Execution, Goal, Review, RoundOutcome, Run, Runtime, Source, Status,
};
use sha2::{Digest, Sha256};

pub(super) fn goals(db: &Connection) -> Sql<Value> {
    let items=db.prepare("SELECT data FROM task_items i JOIN conversations c ON c.id=i.owner WHERE kind='goals' AND removed=0 ORDER BY i.rowid")?
        .query_map([],|r|decode(r,0))?.collect::<Sql<Vec<_>>>()?;
    Ok(json!({"items":items}))
}

pub(super) fn executions(db: &Connection, cid: i64, task: Option<&str>) -> Sql<Vec<Value>> {
    db.prepare("SELECT r.data FROM task_runs r JOIN task_items i ON i.id=r.task WHERE owner=?1 AND kind IN ('schedules','background') AND (?2 IS NULL OR task=?2) ORDER BY r.rowid")?
        .query_map(params![cid,task],|r|{
            let mut run=decode(r,0)?;
            // Keep the public ExecutionRun protocol while excluding local checks from outbound triggers.
            if run["kind"]=="investigation" { run["kind"]=json!("background"); }
            Ok(run)
        })?.collect()
}

fn project(mut v: Value, state: Run, delivery: Value) -> Value {
    v["status"] = json!(match state.status {
        Status::Queued => "queued",
        Status::Running => "running",
        Status::Succeeded => "succeeded",
        Status::Failed => "failed",
        Status::Cancelled => "cancelled",
        Status::Waiting => "waiting",
        Status::Review => "review",
        Status::Interrupted => "interrupted",
    });
    v["cancellation"] = json!(match state.cancellation {
        Cancellation::NotRequested => "not_requested",
        Cancellation::Requested => "requested",
        Cancellation::Confirmed => "confirmed",
        Cancellation::Unknown => "unknown",
    });
    v["revision"] = json!(format!("{:x}", Sha256::digest(v.to_string().as_bytes())));
    v["review"] = json!({"status":match state.review{
        Review::Pending=>"pending",Review::Accepted=>"accepted",Review::Rejected=>"rejected",Review::NotApplicable=>"not_applicable"
    }});
    v["delivery"] = delivery;
    if v["source"] == "schedule" {
        v["resultDelivery"] = json!({"status":"unknown"})
    }
    v
}

fn execution(e: &Value) -> Value {
    let state = match string(&e["status"]) {
        "queued" => Execution::Queued,
        "running" => Execution::Running,
        "done" => Execution::Done,
        "cancelled" => Execution::Cancelled,
        _ => Execution::Failed,
    };
    let source = if e["kind"] == "schedule" {
        Source::Schedule
    } else {
        Source::Background {
            job_cancelled: false,
        }
    };
    let runtime = if state == Execution::Cancelled && e["startedAt"].is_null() {
        Runtime::Terminal
    } else {
        Runtime::Unconfirmed
    };
    let run = Run::execution(source, state, runtime, e["result"].as_str());
    let delivery = if let Some(task) = e["daylightTaskId"].as_str() {
        let status = match string(&e["deliveryStatus"]) {
            _ if !string(&e["deliveryError"]).is_empty() => "failed",
            s @ ("pending" | "delivered" | "failed" | "not_applicable") => s,
            _ => "unknown",
        };
        json!({"status":status,"detail":format!("关联待办 {task} 的结果同步状态，不代表外部消息送达")})
    } else {
        json!({"status":"not_applicable"})
    };
    project(
        json!({"id":e["id"],"taskId":e["taskId"],"conversationId":e["conversationId"],"source":e["kind"],
        "text":e["text"],"startedAt":e["startedAt"],"finishedAt":e["finishedAt"],"result":e["result"],"error":e["error"],"evidence":[]}),
        run,
        delivery,
    )
}

fn goal_runs(g: &Value, runs: &mut Vec<Value>) -> Sql<()> {
    let goal = match string(&g["status"]) {
        "running" => Goal::Running,
        "waiting_time" => Goal::WaitingTime,
        "waiting_user" => Goal::WaitingUser,
        "review" => Goal::Review,
        "completed" => Goal::Completed,
        "cancelled" => Goal::Cancelled,
        _ => Goal::Blocked,
    };
    let history = g["history"]
        .as_array()
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let live = history.last().is_none_or(|h| h["round"] != g["round"]);
    for h in history.iter().chain(live.then_some(g)) {
        let current = h["round"] == g["round"];
        let round = number(&h["round"]);
        let runtime = if round == 0 {
            Runtime::Terminal
        } else {
            Runtime::Unconfirmed
        };
        let outcome = match string(&h["executionStatus"]) {
            "failed" => RoundOutcome::Failed,
            "interrupted" => RoundOutcome::Interrupted,
            "cancelled" => RoundOutcome::Cancelled,
            _ => RoundOutcome::Succeeded,
        };
        let mut state = Run::history(goal, current, h["action"] == "complete", outcome, runtime);
        if current
            && (live || matches!(goal, Goal::WaitingTime | Goal::WaitingUser | Goal::Blocked))
        {
            state = Run::goal(
                goal,
                round as u32,
                if round == 0 && goal == Goal::Running {
                    Runtime::NoTaskId
                } else {
                    runtime
                },
                string(&g["summary"]),
            );
        }
        let mut v = project(
            json!({"id":format!("goal:{}:{round}",key(g)),"taskId":g["id"],"source":"goal","conversationId":g["conversationId"],
            "text":format!("{} · 第 {round} 轮",string(&g["text"])),"startedAt":if live && current{&g["roundStartedAt"]}else{&h["startedAt"]},
            "finishedAt":if matches!(state.status,Status::Cancelled|Status::Interrupted){&Value::Null}else{&h["at"]},
            "result":if current && live{&Value::Null}else{&h["summary"]},
            "error":if state.status==Status::Failed && current{&g["summary"]}else{&h["error"]},
            "evidence":h.get("evidence").cloned().unwrap_or(json!([]))}),
            state,
            json!({"status":"not_applicable"}),
        );
        if state.review == Review::Accepted {
            v["review"]["reviewedAt"] = g["updatedAt"].clone()
        }
        runs.push(v);
    }
    Ok(())
}

fn time(v: &Value) -> i64 {
    v["startedAt"]
        .as_i64()
        .unwrap_or_else(|| number(&v["finishedAt"]))
}

pub(super) fn management(db: &Connection, cid: i64) -> Sql<Value> {
    let mut out = json!({"reminders":[],"schedules":[],"background":[],"goals":[]});
    let executions = executions(db, cid, None)?;
    let mut runs = Vec::new();
    let mut reviews = db.prepare("SELECT data FROM task_reviews WHERE run=? AND revision=?")?;
    for e in &executions {
        let mut v = execution(e);
        if let Some(review) = reviews
            .query_row([string(&v["id"]), string(&v["revision"])], |r| decode(r, 0))
            .optional()?
        {
            v["review"] = review;
        }
        runs.push(v);
    }
    let mut q = db.prepare("SELECT kind,data FROM task_items WHERE owner=? ORDER BY rowid")?;
    let mut rows = q.query([cid])?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let mut item = decode(row, 1)?;
        if let Some(fields) = item.as_object_mut() {
            fields.remove("investigation");
        }
        if kind == "goals" {
            goal_runs(&item, &mut runs)?
        }
        out[&kind]
            .as_array_mut()
            .ok_or(rusqlite::Error::InvalidQuery)?
            .push(item);
    }
    runs.sort_by(|a, b| {
        time(b)
            .cmp(&time(a))
            .then_with(|| string(&a["id"]).cmp(string(&b["id"])))
    });
    out["runs"] = Value::Array(runs);
    out["executions"] = Value::Array(executions);
    Ok(out)
}

pub(super) fn review(db: &Connection, cid: i64, b: &Value) -> Api<Value> {
    let id = required(&b["runId"], 300)?;
    let rev = string(&b["revision"]);
    let decision = string(&b["decision"]);
    let note = match b.get("note") {
        None => "",
        Some(Value::String(s)) if s.encode_utf16().count() <= 4000 => s.trim(),
        _ => return Err(INVALID),
    };
    if rev.len() != 64
        || !rev
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        || !matches!(decision, "accepted" | "rejected")
    {
        return Err(INVALID);
    }
    let mut data = management(db, cid)?;
    let v = data["runs"]
        .as_array_mut()
        .ok_or(INVALID)?
        .iter_mut()
        .find(|v| v["id"] == id)
        .ok_or(MISSING)?;
    if v["source"] == "goal"
        || v["revision"] != rev
        || v["status"] != "succeeded"
        || string(&v["result"]).is_empty()
    {
        return Err(CONFLICT);
    }
    if v["review"]["status"] == "pending" {
        let mut receipt = json!({"status":decision,"reviewedAt":Utc::now().timestamp_millis()});
        if !note.is_empty() {
            receipt["note"] = json!(note)
        }
        db.execute(
            "INSERT INTO task_reviews(run,revision,data) VALUES(?,?,?)",
            params![id, rev, receipt.to_string()],
        )?;
        v["review"] = receipt;
    } else if v["review"]["status"] != decision || string(&v["review"]["note"]) != note {
        return Err(CONFLICT);
    }
    Ok(v.take())
}

fn priority(v: &Value) -> (u8, i64, i64, &str, &str) {
    let rank = match string(&v["status"]) {
        "running" => 0,
        "failed" => 1,
        "scheduled" | "active" => 2,
        "paused" => 3,
        "cancelled" => 5,
        _ => 4,
    };
    let at = v["at"].as_i64().unwrap_or_else(|| number(&v["createdAt"]));
    (
        rank,
        if rank == 2 { at } else { -at },
        number(&v["conversationId"]),
        string(&v["kind"]),
        string(&v["id"]),
    )
}

fn safe(s: &str, len: usize) -> String {
    static SENSITIVE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
        r"(?i)password|passwd|secret|passphrase|token|api[_ -]?key|cookie|authorization|bearer\s|basic\s|sk-|github_pat_|gh[pousr]_|xox[baprs]-|(?:AKIA|ASIA)[0-9A-Z]{16}|private key|验证码|动态码|密码|密钥|令牌|口令|身份证|护照|银行|信用卡|passport|ssn|credit card|bank account|social security|verification code|\botp\b|://\S+:\S+@|\d{3}-\d{2}-\d{4}|\d{17}|eyJ[\w-]+\.[\w-]+\."
    ).expect("valid privacy pattern")
    });
    if SENSITIVE.is_match(s) {
        "[已省略可能含敏感数据的内容]".into()
    } else {
        s.chars().take(len).collect()
    }
}

pub(super) fn workspace(db: &Connection, kind: &str) -> Sql<Value> {
    let mut items = Vec::new();
    let mut q = db.prepare(
        "SELECT id,title,status FROM conversations WHERE removed=0 AND archived_at IS NULL",
    )?;
    let mut rows = q.query([])?;
    while let Some(row) = rows.next()? {
        let cid: i64 = row.get(0)?;
        let title: String = row.get(1)?;
        let data = management(db, cid)?;
        if kind == "activities" {
            for (group, source, field) in [
                ("reminders", "reminder", "at"),
                ("schedules", "schedule", "nextAt"),
                ("background", "background", "finishedAt"),
            ] {
                for t in data[group]
                    .as_array()
                    .ok_or(rusqlite::Error::InvalidQuery)?
                {
                    items.push(json!({"conversationId":cid,"conversationTitle":title,"kind":source,"id":key(t),"text":t["text"],
                        "createdAt":t["createdAt"],"status":t["status"],"at":t.get(field).unwrap_or(&t["createdAt"]),"result":t["result"]}));
                }
            }
        } else {
            let title = safe(&title, 200);
            if row.get::<_, Option<String>>(2)?.as_deref() == Some("waiting") {
                items.push(json!({"id":format!("conversation:{cid}"),"conversationId":cid,"conversationTitle":title,
                    "text":"对话被标记为等待，请查看下一步。","reasons":["Waiting"],"target":"conversation","at":null}));
            }
            for r in data["runs"]
                .as_array()
                .ok_or(rusqlite::Error::InvalidQuery)?
            {
                if r["source"] == "goal"
                    && !data["goals"]
                        .as_array()
                        .ok_or(rusqlite::Error::InvalidQuery)?
                        .iter()
                        .any(|g| {
                            !matches!(string(&g["status"]), "completed" | "cancelled")
                                && r["id"] == format!("goal:{}:{}", key(g), g["round"])
                        })
                {
                    continue;
                }
                let mut reasons = vec![];
                match string(&r["status"]) {
                    "failed" => reasons.push("Failed"),
                    "interrupted" => reasons.push("Interrupted"),
                    _ => {}
                }
                if r["review"]["status"] == "pending" {
                    reasons.push("Review pending")
                }
                match string(&r["delivery"]["status"]) {
                    "unknown" => reasons.push("Delivery unknown"),
                    "failed" => reasons.push("Delivery failed"),
                    _ => {}
                }
                if matches!(string(&r["cancellation"]), "requested" | "unknown") {
                    reasons.push("Stop pending")
                }
                if r["status"] == "waiting" {
                    reasons.push("Waiting")
                }
                if reasons.is_empty() {
                    continue;
                }
                let at = r["finishedAt"].as_i64().or_else(|| r["startedAt"].as_i64());
                items.push(json!({"id":format!("run:{cid}:{}",key(r)),"conversationId":cid,"conversationTitle":title,"runId":r["id"],
                    "text":safe(string(&r["text"]),300),"reasons":reasons,"target":"tasks","at":at}));
            }
        }
    }
    if kind == "activities" {
        items.sort_by(|a, b| priority(a).cmp(&priority(b)))
    } else {
        items.sort_by(|a, b| {
            number(&b["at"])
                .cmp(&number(&a["at"]))
                .then_with(|| string(&a["id"]).cmp(string(&b["id"])))
        })
    }
    let total = items.len();
    items.truncate(200);
    Ok(json!({"items":items,"total":total,"truncated":total>200}))
}
