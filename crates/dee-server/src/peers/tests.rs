use super::*;
const DEVICE: &str = "desktop-938ade4a-337e-4320-ac72-f81b4dcc62fa";
const OTHER: &str = "desktop-b579c4f0-5832-41fc-b524-e3a11a919680";
const TASK: &str = "58b034a4-6b68-413a-8383-d64d483ef80b";
fn setup() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    crate::conversations::init(&db).unwrap();
    db.execute_batch(
        "INSERT INTO conversations(id,title,created_at) VALUES(1,'private','now');
        INSERT INTO entries(id,conversation_id,kind,text,at) VALUES(1,1,'user','ask device',1);
        INSERT INTO submissions VALUES(1,1,'test','placed');",
    )
    .unwrap();
    db
}
fn outgoing(db: &Connection) -> Value {
    list(db, DEVICE).unwrap();
    tool(
        db,
        "delegate_to_peer",
        &json!({"target":DEVICE,"task":"check"}),
        1,
        1,
    )
    .unwrap()
    .unwrap()
}
#[test]
fn expired_device_work_cannot_be_approved_or_completed() {
    let db = setup();
    let job = outgoing(&db);
    db.execute("UPDATE peer_jobs SET expires=0", []).unwrap();
    assert_eq!(worker::expire(&db).unwrap(), 1);
    assert_eq!(worker::expire(&db).unwrap(), 0);
    let mut expired = list(&db, DEVICE).unwrap()["items"][0].clone();
    assert_eq!(expired["id"], job["id"]);
    assert_eq!(expired["status"], "failed");
    assert!(jobs::authority(&db, &expired).unwrap().is_null());
    assert!(jobs::complete(&db, &mut expired, &json!({"status":"done","result":"late"})).is_err());
}
#[test]
fn admission_and_revocation() {
    let db = setup();
    let mut b = json!({"source":DEVICE,"target":"server","id":TASK,"task":"read this","status":"done","readScope":{"tools":["write"]}});
    let post = |b: &Value| dispatch(&db, "POST", "/api/peers/tasks", b, true);
    let (code, first) = post(&b);
    assert_eq!(code, 202);
    assert_eq!(first["item"]["status"], "queued");
    assert!(first["item"].get("readScope").is_none());
    assert_eq!(post(&b).1, first);
    b["task"] = json!("other");
    assert_eq!(post(&b).0, 409);
    let path = format!("/api/peers/tasks/{TASK}");
    assert_eq!(
        dispatch(
            &db,
            "GET",
            &format!("{path}?deviceId={OTHER}"),
            &json!({}),
            true
        )
        .0,
        404
    );
    assert_eq!(
        dispatch(
            &db,
            "POST",
            &format!("{path}/complete"),
            &json!({"deviceId":DEVICE,"status":"done","result":"unexpected"}),
            true
        )
        .0,
        403
    );
    assert_eq!(
        dispatch(
            &db,
            "POST",
            &format!("{path}/cancel"),
            &json!({"deviceId":DEVICE}),
            true
        )
        .1["item"]["status"],
        "failed"
    );
    let j = outgoing(&db);
    assert!(jobs::authority(&db, &j).unwrap()["payloadDigest"].is_string());
    archive(&db, 1).unwrap();
    assert!(jobs::authority(&db, &j).unwrap().is_null());
}
#[test]
fn revoked_source_and_cancellation_win_races_with_completion() {
    let db = setup();
    let mut job = outgoing(&db);
    let completed = json!({"status":"done","result":"stale result"});
    db.execute(
        "INSERT INTO source_message_revocations VALUES('conv:1','1','now')",
        [],
    )
    .unwrap();
    assert_eq!(
        jobs::complete(&db, &mut job, &completed).unwrap_err().0,
        409
    );
    assert!(job["result"].is_null());
    jobs::cancel(&db, &mut job).unwrap();
    assert_eq!(
        jobs::complete(&db, &mut job, &completed).unwrap_err().0,
        409
    );
    let cancelled = json!({"status":"failed","result":"stopped","cancellationConfirmed":true});
    jobs::complete(&db, &mut job, &cancelled).unwrap();
    let original = job.clone();
    jobs::complete(&db, &mut job, &cancelled).unwrap();
    assert_eq!(job, original);
}

#[test]
fn completion_and_attachment_are_bound_and_idempotent() {
    let db = setup();
    let j = outgoing(&db);
    let path = format!("/api/peers/tasks/{}", j["id"].as_str().unwrap());
    let post = |op: &str, b: &Value| dispatch(&db, "POST", &format!("{path}/{op}"), b, true);
    let mut file = json!({"deviceId":DEVICE,"id":TASK,"name":"结果.txt","mimeType":"text/plain","size":3,"data":"YWJj",
        "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"});
    assert_eq!(post("artifacts", &file).0, 409);
    let done = json!({"deviceId":DEVICE,"status":"done","result":"ready"});
    let receipt = post("complete", &done);
    assert_eq!(receipt.0, 200);
    assert_eq!(post("complete", &done), receipt);
    assert_eq!(
        post(
            "complete",
            &json!({"deviceId":DEVICE,"status":"failed","result":"changed"})
        )
        .0,
        409
    );
    let created = post("artifacts", &file);
    assert_eq!(created.0, 200);
    assert_eq!(post("artifacts", &file), created);
    assert!(created.1["item"].get("data").is_none());
    file["data"] = json!("YWJh");
    assert_eq!(post("artifacts", &file).0, 400);
    let read = |device: &str| {
        dispatch(
            &db,
            "GET",
            &format!("{path}/artifacts/{TASK}?deviceId={device}"),
            &json!({}),
            true,
        )
    };
    assert_eq!(read(OTHER).0, 404);
    assert_eq!(read(DEVICE).1["item"]["data"], "YWJj");
}
#[test]
fn server_catalog_excludes_synced_and_archived_chats() {
    let db = setup();
    db.execute_batch(
        "INSERT INTO conversations(id,title,created_at,channel) VALUES(2,'mirror','now','desktop');
        INSERT INTO entries(conversation_id,kind,text,at) VALUES(1,'tool','private tool data',1);",
    )
    .unwrap();
    let v = jobs::server_sessions(&db, "/api/peers/sessions").unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        jobs::transcript(&db, 1).unwrap()["messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(jobs::transcript(&db, 2).is_err());
    db.execute_batch("UPDATE conversations SET archived_at='now'")
        .unwrap();
    assert!(jobs::transcript(&db, 1).is_err());
}
