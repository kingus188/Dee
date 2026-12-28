use super::*;

fn checkpoint(db: &Connection, run: &str, args: Value) {
    let result = json!({"tool":"goal_checkpoint","arguments":args,"usage":{"input_tokens":10,"output_tokens":5}});
    let end = goal_step(db, run, &result).unwrap().unwrap();
    finish(db, run, Ok(end)).unwrap();
}

#[test]
fn goal_tool_is_worker_only_and_round_progress_is_durable() {
    let db = setup();
    let mut offered = tools();
    offered.extend(
        [
            "get_task",
            "read_memory",
            "send_teams_reply",
            "fetch_page",
            "wait_seconds",
        ]
        .map(|name| json!({"name":name})),
    );
    goal_tools(&mut offered);
    assert_eq!(
        offered
            .iter()
            .map(|t| string(&t["name"]))
            .collect::<Vec<_>>(),
        ["get_task", "read_memory", "fetch_page", "goal_checkpoint"]
    );
    assert!(
        tool(&db, "goal_checkpoint", &json!({}), 1)
            .unwrap()
            .is_err()
    );
    let job = post(
        &db,
        "conversations/1/goals",
        json!({"text":"review","criteria":"ref"}),
        201,
    );
    let (run, prompt) = claim(&db).unwrap().unwrap();
    assert!(prompt.contains("goal_checkpoint"));
    let step =
        json!({"usage":{"input_tokens":7,"output_tokens":3},"tool":"get_task","arguments":{}});
    assert_eq!(goal_step(&db, &run, &step).unwrap(), None);
    checkpoint(
        &db,
        &run,
        json!({"action":"continue","summary":"first","evidence":["ref:1"],"nextAction":"read more"}),
    );
    assert!(goal_step(&db, &run, &step).is_err());
    init(&db).unwrap();
    let (next, prompt) = claim(&db).unwrap().unwrap();
    assert!(prompt.contains("ref:1"));
    checkpoint(
        &db,
        &next,
        json!({"action":"ask","summary":"补充信息","evidence":[]}),
    );
    init(&db).unwrap();
    assert!(claim(&db).unwrap().is_none());
    let args = json!({"id":job["id"],"revision":1,"action":"resume","input":"用户补充"});
    let updated = tool(&db, "control_goal", &args, 1).unwrap().unwrap();
    assert_eq!(updated["revision"], 2);
    let (third, prompt) = claim(&db).unwrap().unwrap();
    assert!(prompt.contains("用户补充"));
    checkpoint(
        &db,
        &third,
        json!({"action":"complete","summary":"已核对","evidence":["ref:2"]}),
    );
    init(&db).unwrap();
    let item = &get(&db, "goals")["items"][0];
    assert_eq!(item["usedTokens"], 55);
    assert_eq!(item["history"].as_array().unwrap().len(), 3);
    assert_eq!(item["status"], "review");
    let report: String = db
        .query_row(
            "SELECT text FROM entries WHERE kind='assistant' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(report.contains("待你验收") && report.contains("ref:2"));
    let accept = json!({"id":job["id"],"revision":2,"action":"accept"});
    db.execute(
        "UPDATE entries SET text='[Teams 合并提醒] 验收' WHERE id=1",
        [],
    )
    .unwrap();
    assert!(tool(&db, "control_goal", &accept, 1).unwrap().is_err());
    db.execute("UPDATE entries SET text='验收通过' WHERE id=1", [])
        .unwrap();
    assert_eq!(
        tool(&db, "control_goal", &accept, 1).unwrap().unwrap()["status"],
        "completed"
    );
    assert!(claim(&db).unwrap().is_none());
}

#[test]
fn goal_limits_revisions_and_missing_checkpoint_stop_work() {
    let db = setup();
    let goal = json!({"text":"x","criteria":"evidence"});
    for prefix in ["[定时提醒]", "<引用>", "[Teams]"] {
        db.execute("UPDATE entries SET text=? WHERE id=1", [prefix])
            .unwrap();
        assert!(tool(&db, "start_goal", &goal, 1).unwrap().is_err());
    }
    let g = post(&db, "conversations/1/goals", goal, 201);
    let path = format!("goals/{}/resume", key(&g));
    let (first, _) = claim(&db).unwrap().unwrap();
    let plain = json!({"action":"complete","summary":"forged","evidence":["ref"]});
    finish(&db, &first, Ok(plain.to_string())).unwrap();
    assert_eq!(get(&db, "goals")["items"][0]["status"], "blocked");
    post(&db, &path, json!({"revision":1,"input":"more"}), 200);
    let (second, _) = claim(&db).unwrap().unwrap();
    let revised = post(&db, &path, json!({"revision":2,"input":"changed"}), 200);
    assert_eq!(revised["history"][1]["executionStatus"], "interrupted");
    let response = json!({"tool":"goal_checkpoint","arguments":plain,"usage":{"total_tokens":15}});
    assert!(goal_step(&db, &second, &response).is_err());
    let (third, _) = claim(&db).unwrap().unwrap();
    init(&db).unwrap();
    assert!(goal_step(&db, &third, &response).is_err());
    assert!(claim(&db).unwrap().is_none());
    post(&db, &path, json!({"revision":3,"input":"continue"}), 200);
    let (fourth, _) = claim(&db).unwrap().unwrap();
    assert!(
        goal_step(
            &db,
            &fourth,
            &json!({"tool":"get_task","usage":{"total_tokens":50000}})
        )
        .unwrap()
        .is_some()
    );
    assert!(claim(&db).unwrap().is_none());
    post(&db, &path, json!({"revision":4,"input":"again"}), 400);
    let item = &get(&db, "goals")["items"][0];
    assert_eq!(item["usedTokens"], 50000);
    assert_eq!(item["history"][3]["executionStatus"], "failed");
}

#[tokio::test]
async fn background_cancellation_timeout_and_recovery() {
    let db = std::sync::Mutex::new(setup());
    let (signal, _) = tokio::sync::watch::channel(0);
    let enqueue = || {
        post(
            &db.lock().unwrap(),
            "conversations/1/background",
            json!({"text":"work"}),
            201,
        )
    };
    let next = || claim(&db.lock().unwrap()).unwrap().unwrap();
    let item = enqueue();
    let (run, prompt) = next();
    let cancelled = execute(&db, &signal, &run, &prompt, None, async {
        post(
            &db.lock().unwrap(),
            &format!("conversations/1/background/{}/stop", key(&item)),
            json!({}),
            200,
        );
        signal.send_replace(1);
        std::future::pending().await
    })
    .await;
    assert!(cancelled.unwrap_err().contains("停止"));
    finish(&db.lock().unwrap(), &run, Ok("late".into())).unwrap();
    enqueue();
    let (run, prompt) = next();
    db.lock()
        .unwrap()
        .execute(
            "UPDATE task_runs SET expires=? WHERE id=?",
            params![Utc::now().timestamp_millis() + 20, run],
        )
        .unwrap();
    let timed = execute(&db, &signal, &run, &prompt, None, std::future::pending()).await;
    assert!(timed.as_ref().unwrap_err().contains("超时"));
    finish(&db.lock().unwrap(), &run, timed).unwrap();
    enqueue();
    let (lost, _) = next();
    enqueue();
    init(&db.lock().unwrap()).unwrap();
    finish(&db.lock().unwrap(), &lost, Ok("late".into())).unwrap();
    let (last, _) = next();
    finish(&db.lock().unwrap(), &last, Ok("😀".repeat(6500))).unwrap();
    let m = get(&db.lock().unwrap(), "conversations/1/management");
    assert_eq!(m["background"][0]["status"], "cancelled");
    assert_eq!(m["background"][1]["status"], "failed");
    assert_eq!(m["background"][2]["status"], "failed");
    assert_eq!(
        string(&m["background"][3]["result"]).encode_utf16().count(),
        4000
    );
    assert_eq!(
        string(&m["executions"][3]["result"]).encode_utf16().count(),
        12000
    );
}

#[test]
fn checkpoint_survives_connection_loss_before_outer_finish() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("test.sqlite");
    let open = || {
        let db = Connection::open(&path).unwrap();
        crate::conversations::init(&db).unwrap();
        db
    };
    let db = open();
    db.execute(
        "INSERT INTO conversations(id,title,created_at) VALUES(1,'test','now')",
        [],
    )
    .unwrap();
    post(
        &db,
        "conversations/1/goals",
        json!({"text":"核对","criteria":"依据"}),
        201,
    );
    let (first, _) = claim(&db).unwrap().unwrap();
    let answer = json!({"tool":"goal_checkpoint","arguments":{"action":"continue","summary":"first","evidence":["ref"],"nextAction":"check"},"usage":{"total_tokens":8}});
    assert!(goal_step(&db, &first, &answer).unwrap().is_some());
    drop(db);
    let db = open();
    let (second, prompt) = claim(&db).unwrap().unwrap();
    assert_ne!(first, second);
    assert!(prompt.contains("first"));
    finish(&db, &first, Err("late".into())).unwrap();
    assert!(goal_step(&db, &second, &answer).unwrap().is_some());
    drop(db);
    let db = open();
    assert!(claim(&db).unwrap().is_none());
    let g = &get(&db, "goals")["items"][0];
    assert_eq!(g["status"], "blocked");
    assert_eq!(g["usedTokens"], 16);
    assert_eq!(g["history"].as_array().unwrap().len(), 2);
    assert!(string(&g["summary"]).contains("没有新进展"));
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM entries WHERE kind='assistant'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn timed_wait_and_invalid_tool_input() {
    let db = setup();
    assert_eq!(tools().len(), 9);
    assert!(tools().iter().all(|s| s["name"] != "goal_checkpoint"));
    assert!(tool(&db, "unknown", &json!({}), 1).is_none());
    assert!(tool(&db,"schedule_task",&json!({"text":"x","calendar":{"kind":"weekly","timeZone":"UTC","time":"12:00","weekdays":[1,1]}}),1).unwrap().is_err());
    let g = tool(
        &db,
        "start_goal",
        &json!({"text":"g","criteria":"c","maxRounds":2}),
        1,
    )
    .unwrap()
    .unwrap();
    let (id, _) = claim(&db).unwrap().unwrap();
    let wait = json!({"action":"wait","wakeAt":Utc::now().timestamp_millis()+10000,"summary":"waiting","nextAction":"read","evidence":[]});
    checkpoint(&db, &id, wait);
    init(&db).unwrap();
    assert!(claim(&db).unwrap().is_none());
    assert_eq!(
        get(&db, "workspace/attention")["items"][0]["reasons"],
        json!(["Waiting"])
    );
    db.execute("UPDATE task_items SET due=0 WHERE id=?", [key(&g)])
        .unwrap();
    let (id, _) = claim(&db).unwrap().unwrap();
    assert!(id.ends_with(":2"));
    db.execute("UPDATE task_runs SET expires=1 WHERE id=?", [&id])
        .unwrap();
    assert!(claim(&db).unwrap().is_none());
    finish(&db, &id, Ok("late".into())).unwrap();
    assert_eq!(get(&db, "goals")["items"][0]["status"], "blocked");
}

#[test]
fn calendar_skips_missing_and_repeated_times() {
    let stamp = |s: &str| {
        chrono::DateTime::parse_from_rfc3339(s)
            .unwrap()
            .timestamp_millis()
    };
    let mut rule = json!({"kind":"daily","timeZone":"America/New_York","time":"02:30"});
    assert_eq!(
        calendar::next(&rule, stamp("2026-03-08T00:00:00Z")).ok(),
        Some(stamp("2026-03-09T06:30:00Z"))
    );
    rule["time"] = json!("01:30");
    assert_eq!(
        calendar::next(&rule, stamp("2026-11-01T05:30:00Z")).ok(),
        Some(stamp("2026-11-02T06:30:00Z"))
    );
    let monthly = json!({"kind":"monthly","timeZone":"UTC","time":"12:00","monthDay":31});
    assert_eq!(
        calendar::next(&monthly, stamp("2026-04-01T00:00:00Z")).ok(),
        Some(stamp("2026-05-31T12:00:00Z"))
    );
}

#[test]
fn reminders_and_schedules() {
    let db = setup();
    let old = tool(&db, "remind_me", &json!({"minutes":1,"text":"hi"}), 1)
        .unwrap()
        .unwrap();
    let path = format!("conversations/1/reminders/{}/edit", old["id"]);
    let edit = json!({"at":old["at"],"minutesFromNow":1,"text":"new"});
    let new = post(&db, &path, edit.clone(), 200);
    assert_ne!(old["id"], new["id"]);
    post(&db, &path, edit, 409);
    db.execute("UPDATE task_items SET due=0 WHERE due IS NOT NULL", [])
        .unwrap();
    let (run, prompt) = claim(&db).unwrap().unwrap();
    assert_eq!(prompt, "[定时提醒] new");
    finish(&db, &run, Ok("hi".into())).unwrap();
    let b = json!({"minutesFromNow":0.25,"everyMinutes":1,"text":"schedule"});
    let s = post(&db, "conversations/1/schedules", b.clone(), 201);
    let path = format!("conversations/1/schedules/{}", key(&s));
    post(&db, &format!("{path}/pause"), json!({}), 200);
    let mut edit = b;
    edit["revision"] = json!(1);
    post(&db, &format!("{path}/edit"), edit, 409);
    post(&db, &format!("{path}/resume"), json!({}), 200);
    db.execute(
        "UPDATE task_items SET due=1,data=json_set(data,'$.nextAt',1) WHERE kind='schedules'",
        [],
    )
    .unwrap();
    let (run, _) = claim(&db).unwrap().unwrap();
    assert!(claim(&db).unwrap().is_none());
    finish(&db, &run, Err("failed".into())).unwrap();
    assert_eq!(
        get(&db, &format!("{path}/runs"))["items"][0]["status"],
        "failed"
    );
    assert_eq!(get(&db, "workspace/activities")["total"], 3);
    assert!(claim(&db).unwrap().is_none());
}

#[test]
fn goals_require_evidence_and_human_acceptance() {
    let db = setup();
    let b = json!({"text":"goal","criteria":"evidence"});
    let g = post(&db, "conversations/1/goals", b, 201);
    let path = format!("goals/{}", key(&g));
    let (run, _) = claim(&db).unwrap().unwrap();
    checkpoint(
        &db,
        &run,
        json!({"action":"complete","summary":"done","evidence":[]}),
    );
    assert_eq!(get(&db, "goals")["items"][0]["status"], "blocked");
    post(&db, &format!("{path}/accept"), json!({"revision":1}), 409);
    post(
        &db,
        &format!("{path}/resume"),
        json!({"revision":1,"input":"more"}),
        200,
    );
    let (run, prompt) = claim(&db).unwrap().unwrap();
    assert!(prompt.contains("more"));
    checkpoint(
        &db,
        &run,
        json!({"action":"complete","summary":"done","evidence":["ref"]}),
    );
    assert_eq!(get(&db, "goals")["items"][0]["status"], "review");
    post(&db, &format!("{path}/accept"), json!({"revision":1}), 409);
    post(&db, &format!("{path}/accept"), json!({"revision":2}), 200);
    assert_eq!(get(&db, "workspace/attention")["total"], 0);
    assert_eq!(
        get(&db, "conversations/1/management")["runs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn cancellation_in_outer_transaction_fences_late_results() {
    let db = setup();
    post(
        &db,
        "conversations/1/background",
        json!({"text":"work"}),
        201,
    );
    let (id, _) = claim(&db).unwrap().unwrap();
    post(
        &db,
        "conversations/1/goals",
        json!({"text":"goal","criteria":"proof"}),
        201,
    );
    let (goal, _) = claim(&db).unwrap().unwrap();
    let tx = db.unchecked_transaction().unwrap();
    cancel_all(&tx, 1).unwrap();
    tx.rollback().unwrap();
    assert_eq!(get(&db, "goals")["items"][0]["status"], "running");
    let tx = db.unchecked_transaction().unwrap();
    cancel_all(&tx, 1).unwrap();
    tx.commit().unwrap();
    for run in [id, goal] {
        finish(&db, &run, Ok("late".into())).unwrap();
    }
    let m = get(&db, "conversations/1/management");
    assert_eq!(m["goals"][0]["status"], "cancelled");
    assert_eq!(m["background"][0]["status"], "cancelled");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM entries WHERE kind='assistant'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert!(claim(&db).unwrap().is_none());
}

pub(super) fn setup() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE conversations(id INTEGER PRIMARY KEY,title TEXT,archived_at TEXT,status TEXT,removed INTEGER);
        INSERT INTO conversations VALUES (1,'test',NULL,'active',0),(2,'other',NULL,'active',0),(3,'old','y','active',0);
        ALTER TABLE conversations ADD COLUMN channel TEXT DEFAULT 'web';
        ALTER TABLE conversations ADD COLUMN fork_of INTEGER;
        CREATE TABLE entries(id INTEGER PRIMARY KEY,conversation_id INTEGER,kind TEXT,text TEXT,at INTEGER,extra TEXT DEFAULT '{}');
        CREATE TABLE submissions(id INTEGER PRIMARY KEY,conversation_id INTEGER,state TEXT);
        INSERT INTO entries VALUES(1,1,'user','请执行委托',0,'{}');
        INSERT INTO submissions VALUES(1,1,'placed');").unwrap();
    init(&db).unwrap();
    db
}
fn post(db: &Connection, path: &str, b: Value, status: u16) -> Value {
    let (code, v) = dispatch(db, "POST", &format!("/api/{path}"), &b).unwrap();
    assert_eq!(code, status, "{path} {v}");
    v["item"].clone()
}
fn get(db: &Connection, path: &str) -> Value {
    let (code, v) = dispatch(db, "GET", &format!("/api/{path}"), &Value::Null).unwrap();
    assert_eq!(code, 200, "{v}");
    v
}

#[test]
fn background_delivery_does_not_invalidate_review() {
    let db = setup();
    let args = json!({"text":"read","daylightTaskId":Uuid::new_v4().to_string()});
    tool(&db, "delegate_background", &args, 1).unwrap().unwrap();
    let (run, _) = claim(&db).unwrap().unwrap();
    finish(&db, &run, Ok("result".into())).unwrap();
    let before = &get(&db, "conversations/1/management")["runs"][0];
    assert_eq!(before["delivery"]["status"], "unknown");
    post(
        &db,
        "conversations/1/runs/review",
        json!({"runId":run,"decision":"accepted","revision":before["revision"]}),
        200,
    );
    db.execute(
        "UPDATE task_runs SET data=json_set(data,'$.deliveryStatus','delivered') WHERE id=?",
        [&run],
    )
    .unwrap();
    let after = &get(&db, "conversations/1/management")["runs"][0];
    assert_eq!(after["delivery"]["status"], "delivered");
    assert_eq!(after["review"]["status"], "accepted");
    assert_eq!(get(&db, "workspace/attention")["total"], 0);
    db.execute(
        "UPDATE task_runs SET data=json_set(data,'$.deliveryError','failed') WHERE id=?",
        [&run],
    )
    .unwrap();
    assert_eq!(
        get(&db, "workspace/attention")["items"][0]["reasons"],
        json!(["Delivery failed"])
    );
}

#[test]
fn background_review() {
    let db = setup();
    let b = json!({"text":"run","requestId":"r"});
    post(&db, "conversations/9/background", b.clone(), 404);
    post(&db, "conversations/3/background", b.clone(), 409);
    let job = post(&db, "conversations/1/background", b.clone(), 201);
    assert_eq!(post(&db, "conversations/1/background", b, 201), job);
    let (id, prompt) = claim(&db).unwrap().unwrap();
    assert_eq!(prompt, "run");
    assert!(claim(&db).unwrap().is_none());
    finish(&db, &id, Ok("ok".into())).unwrap();
    finish(&db, &id, Err("late".into())).unwrap();
    let m = get(&db, "conversations/1/management");
    assert_eq!(m["background"][0]["result"], "ok");
    assert_eq!(get(&db, "workspace/attention")["total"], 1);
    let mut r = json!({"runId":id,"decision":"accepted","revision":m["runs"][0]["revision"]});
    post(&db, "conversations/2/runs/review", r.clone(), 404);
    let v = post(&db, "conversations/1/runs/review", r.clone(), 200);
    assert_eq!(post(&db, "conversations/1/runs/review", r.clone(), 200), v);
    r["decision"] = json!("rejected");
    post(&db, "conversations/1/runs/review", r, 409);
    assert_eq!(get(&db, "workspace/attention")["total"], 0);
}
