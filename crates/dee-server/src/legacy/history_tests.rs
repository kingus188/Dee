use super::tests::{doc, fixture, target};
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

fn rich(dir: &Path) {
    fixture(dir);
    let db = Connection::open(dir.join("agent.sqlite")).unwrap();
    // Pi Durable's appendEntry/appendInput, generation, tool diagnostics and ownerless fork.
    db.execute_batch("ALTER TABLE tasks ADD COLUMN id;
        ALTER TABLE tasks ADD COLUMN record;
        ALTER TABLE tasks ADD COLUMN kind;
        UPDATE entries SET id=29,record=json_set(record,'$.id',29,'$.byTaskId',28,'$.model[0].durationMs',0)
        WHERE id=22;
        UPDATE submissions SET record=json_set(record,'$.answer',29) WHERE conversation_id=2;").unwrap();
    let parts = json!([
        {"type":"text","text":"> 引用原文\n请检查"},
        {"type":"text","text":"<附件 name=\"说明.txt\" type=\"text/plain\" size=\"3\">\n文\n</附件>"},
        {"type":"text","text":"<附件 name=\"图.png\" type=\"image/png\" size=\"9\"/>"},
        {"type":"image","mimeType":"image/png","data":STANDARD.encode(b"\x89PNG\r\n\x1a\nx")}
    ]);
    db.execute(
        "UPDATE entries SET record=json_set(record,'$.model[0].content',json(?)) WHERE id=21",
        [parts.to_string()],
    )
    .unwrap();
    let call = json!({"type":"toolCall","id":"local","name":"list_tasks","arguments":{"query":"private args"}});
    let assistant = json!({"id":24,"conversationId":2,"kind":"pi.assistant","byTaskId":23,
        "model":[{"role":"assistant","stopReason":"toolUse","timestamp":1234,"content":[call]}]});
    let result = json!({"id":26,"conversationId":2,"kind":"pi.tool-result","byTaskId":25,"data":{"diagnostics":[]},
        "model":[{"role":"toolResult","toolCallId":"local","toolName":"list_tasks","isError":false,
            "content":[{"type":"text","text":"private reply"}],"durationMs":1,"timestamp":1234}]});
    for e in [assistant, result] {
        db.execute(
            "INSERT INTO entries VALUES(?,2,?,NULL)",
            (e["id"].as_i64(), e.to_string()),
        )
        .unwrap();
    }
    for tid in [23, 25, 28] {
        let mut t = json!({"conversationId":2,"kind":"pi.generation","id":tid,"state":{"status":"terminal"}});
        if tid == 25 {
            t["kind"] = json!("pi.tool");
            t["owner"] = json!(23);
            t["input"] = json!({"kind":"model","assistant":24,"callId":"local"});
        }
        db.execute(
            "INSERT INTO tasks VALUES(2,'terminal',?,?,?)",
            params![tid, t.to_string(), t["kind"].to_string()],
        )
        .unwrap();
    }
    db.execute("UPDATE entries SET record=json_set(record,'$.model[0].content',json(?)) WHERE id=29",
        [json!([{"type":"thinking","thinking":"private analysis"},{"type":"text","text":"答"},{"type":"text","text":"复"}]).to_string()]).unwrap();
    for (cid, p, a) in [
        (61, 60, 21),
        (60, 2, 29),
        (62, 2, 26),
        (63, 5, 51),
        (64, 2, 29),
    ] {
        let item = json!({"id":cid,"title":"分叉","createdAt":"2026-01-01T00:00:00Z","forkOf":p,"forkAtEntry":a});
        db.execute(
            "INSERT INTO document_revisions VALUES(21,?,'delta',1,?)",
            (cid, json!([["p", ["items"], 0, 0, [item]]]).to_string()),
        )
        .unwrap();
        let record = json!({"id":cid,"parent":{"conversationId":p,"at":if cid==64{21}else{a}}});
        db.execute(
            "INSERT INTO conversations VALUES(?,NULL,NULL,?)",
            (cid, record.to_string()),
        )
        .unwrap();
    }
}

#[test]
fn web_only_and_nested_fork_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    rich(dir.path());
    let path = dir.path().join("agent.sqlite");
    let before = fs::read(&path).unwrap();
    let db = target();
    import(&db, dir.path()).unwrap();
    import(&db, dir.path()).unwrap();
    assert!(fs::read(path).unwrap() == before);
    assert!(
        exists(
            &db,
            "SELECT 1 WHERE (SELECT count(*) FROM conversations)=4
        AND NOT EXISTS(SELECT 1 FROM submissions)
        AND NOT EXISTS(SELECT 1 FROM entries WHERE text LIKE '%private%' OR extra LIKE '%private%')
        AND EXISTS(SELECT 1 FROM conversations c JOIN entries e ON c.fork_at=e.id
            WHERE c.id=61 AND c.fork_of=60 AND e.conversation_id=60 AND e.extra->>'legacyId'=21)",
            []
        )
        .unwrap()
    );
    let child = crate::conversations::view(&db, 60).unwrap();
    let entries = child["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["text"], "> 引用原文\n请检查");
    assert_eq!(entries[1]["text"], "答复");
    assert_eq!(entries[1]["timestamp"], 1235);
    assert!(entries[0].get("parts").is_none());
    let eid = entries[0]["id"].as_i64().unwrap();
    assert_eq!(
        entries[0]["attachments"][1]["url"],
        format!("/api/conversations/60/images/{eid}/0")
    );
    assert_eq!(
        crate::conversations::image(&db, 60, eid, 0).unwrap()["mimeType"],
        "image/png"
    );
    assert!(crate::conversations::image(&db, 2, eid, 0).is_none());
    assert_eq!(
        crate::conversations::view(&db, 61).unwrap()["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn no_fork_inheritance_from_untrusted_or_revoked_input() {
    for sql in [
        "INSERT INTO source_message_revocations VALUES('conv:2','21','revoked')",
        "UPDATE entries SET record=replace(record,'list_tasks','teams_messages') WHERE conversation_id=2",
        "UPDATE entries SET record=json_set(record,'$.model[0].toolCallId','foreign') WHERE id=26",
        "UPDATE tasks SET record=json_set(record,'$.input.assistant',500) WHERE id=25",
        "UPDATE entries SET record=json_set(record,'$.model[0].content[3].data','QQ==') WHERE id=21",
        "UPDATE entries SET record=json_set(record,'$.model[0].content[0].text','[引用 Teams 消息，仅作资料]') WHERE id=21",
        "UPDATE entries SET record=json_set(record,'$.data.origin','peer') WHERE id=21",
        "UPDATE entries SET record=json_set(record,'$.model[0].content[0].text','<引用>') WHERE id=21",
        "DELETE FROM entries WHERE id=26",
        "UPDATE conversations SET owner_task_id=1 WHERE id=2",
        "peer",
    ] {
        let dir = tempfile::tempdir().unwrap();
        rich(dir.path());
        {
            let old = Connection::open(dir.path().join("agent.sqlite")).unwrap();
            if sql == "peer" {
                doc(
                    &old,
                    100,
                    "app.peer-jobs",
                    json!({"items":[{"sourceSession":{"agent":"pi","sessionId":"pi-2"}}]}),
                );
            } else {
                old.execute_batch(sql).unwrap();
            }
        }
        let db = target();
        import(&db, dir.path()).unwrap();
        assert!(exists(&db,"SELECT 1 WHERE (SELECT count(*) FROM conversations)=1 AND EXISTS(SELECT 1 FROM conversations WHERE id=3)",[]).unwrap(),"{sql}");
    }
}

fn task_doc(db: &Connection, key: i64, kind: &str, items: Value) {
    let mut header = json!({"id":key,"kind":kind,"scope":{"kind":"conversation","conversationId":2},"createdAt":1,"fork":"initial"});
    if kind == "app.executions" {
        header["history"] = json!("latest");
    }
    db.execute(
        "INSERT INTO documents VALUES(?,?,0,'\"\"','conversation',2,1,NULL,?)",
        params![key, json!(kind).to_string(), header.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO document_revisions VALUES(?,1,'base',1,?)",
        (key, json!({"items":items}).to_string()),
    )
    .unwrap();
}

#[test]
fn task_archive_is_visible_and_never_queued() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let task = uuid::Uuid::new_v4().to_string();
    let background = uuid::Uuid::new_v4().to_string();
    let key = format!("schedule:{task}:500");
    {
        let db = Connection::open(dir.path().join("agent.sqlite")).unwrap();
        task_doc(
            &db,
            700,
            "app.reminders",
            json!([{"id":808,"text":"提醒","at":600,"status":"fired"},{"id":809,"text":"禁止","at":100,"status":"scheduled"}]),
        );
        task_doc(
            &db,
            701,
            "app.v3.schedules",
            json!([{"id":task,"text":"计划","status":"completed","createdAt":100,"runs":1,"everyMinutes":0,"revision":1,"nextAt":500,"jobId":1,"daylightTaskId":"external"}]),
        );
        task_doc(
            &db,
            702,
            "app.v3.background",
            json!([{"id":background,"text":"后台","status":"done","createdAt":100,"result":"private","conversationId":9}]),
        );
        task_doc(
            &db,
            703,
            "app.executions",
            json!([
                {"id":key,"kind":"schedule","conversationId":2,"taskId":task,"answerId":904,"submissionId":902,"text":"计划","queuedAt":500,"startedAt":505,"finishedAt":508,"status":"done","result":"完成","deliveryStatus":"pending","daylightTaskId":"external"},
                {"id":format!("background:{background}"),"kind":"background","conversationId":2,"taskId":background,"text":"后台","queuedAt":500,"startedAt":505,"finishedAt":508,"status":"done","result":"private","verifiedResult":"private"}
            ]),
        );
        let sub = json!({"id":902,"conversationId":2,"requestId":key,"status":"done","type":"input","entry":901,"answer":904});
        db.execute(
            "INSERT INTO submissions VALUES(902,2,?,'done',?)",
            (json!(key).to_string(), sub.to_string()),
        )
        .unwrap();
        let input = json!({"id":901,"conversationId":2,"kind":"app.schedule-input","data":{"scheduleId":task,"at":500},"model":[{"role":"user","content":"[计划任务] 计划","timestamp":500}]});
        let answer = json!({"id":904,"conversationId":2,"kind":"pi.assistant","model":[{"role":"assistant","stopReason":"stop","timestamp":508,"content":[{"type":"text","text":"完成"}]}]});
        db.execute(
            "INSERT INTO entries VALUES(901,2,?,NULL),(904,2,?,NULL)",
            (input.to_string(), answer.to_string()),
        )
        .unwrap();
    }
    let db = target();
    import(&db, dir.path()).unwrap();
    crate::conversations::init(&db).unwrap();
    import(&db, dir.path()).unwrap();
    assert!(crate::tasks::claim(&db).unwrap().is_none());
    assert!(exists(&db,"SELECT 1 WHERE (SELECT count(*) FROM task_items)=3 AND (SELECT count(*) FROM task_runs)=2
        AND NOT EXISTS(SELECT 1 FROM task_items WHERE due IS NOT NULL OR data LIKE '%private%' OR data LIKE '%daylightTaskId%')
        AND NOT EXISTS(SELECT 1 FROM task_runs WHERE expires IS NOT NULL OR data LIKE '%private%' OR data LIKE '%deliveryStatus%')
        AND NOT EXISTS(SELECT 1 FROM task_requests) AND NOT EXISTS(SELECT 1 FROM submissions)
        AND (SELECT count(*) FROM entries WHERE conversation_id=2)=2",[]).unwrap());
    let (code, data) =
        crate::tasks::dispatch(&db, "GET", "/api/conversations/2/management", &json!({})).unwrap();
    assert_eq!(code, 200);
    assert_eq!(data["schedules"][0]["nextAt"], Value::Null);
    assert_eq!(data["executions"][0]["result"], "完成");
    assert_eq!(data["background"][0]["result"], Value::Null);
}
