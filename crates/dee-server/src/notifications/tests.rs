use super::*;

#[test]
fn errors_mode_filters_new_events_and_keeps_existing_destination() {
    let (db, c) = setup();
    let errors = Config::new(c.url.clone(), "errors", "feishu");
    schema::install(&db, &errors).unwrap();
    for result in [Ok("success".into()), Err("failure".into())] {
        crate::tasks::tool(&db, "delegate_background", &json!({"text":"job"}), 1)
            .unwrap()
            .unwrap();
        let (run, _) = crate::tasks::claim(&db).unwrap().unwrap();
        crate::tasks::finish(&db, &run, result).unwrap();
    }
    let items = api(&db, &errors, "", Value::Null).1["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["delivery"]["priority"], "urgent");
    assert!(
        claim(&db, &c, Utc::now().timestamp_millis())
            .unwrap()
            .is_none()
    );
    let job = claim(&db, &errors, Utc::now().timestamp_millis())
        .unwrap()
        .unwrap();
    let body: Value = serde_json::from_str(&job.body).unwrap();
    assert_eq!(body["msg_type"], "text");
    assert_eq!(body["content"]["text"], "后台任务失败：job\nfailure");
}

#[test]
fn quiet_dst_and_attention() {
    let (db, c) = setup();
    let mut prefs = api(&db, &c, "/preferences", Value::Null).1;
    prefs["quietHours"] =
        json!({"enabled":true,"start":"22:00","end":"02:30","timeZone":"America/New_York"});
    prefs["webhookAttention"] = json!({"enabled":true,"maxPerHour":1,"cooldownSeconds":300});
    assert_eq!(api(&db, &c, "/preferences", prefs.clone()).0, 200);
    let stamp = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().timestamp_millis();
    let q = Preferences::load(&db).unwrap().quiet_hours;
    let t = stamp("2027-03-14T06:00:00Z");
    assert_eq!(q.release(t).unwrap(), stamp("2027-03-14T07:00:00Z"));
    event(&db, &c, "a", "normal", "normal", false);
    event(&db, &c, "b", "normal", "normal", false);
    event(&db, &c, "urgent", "approval", "normal", false);
    let first = claim(&db, &c, t).unwrap().unwrap();
    assert_eq!(first.id, "urgent");
    finish(&db, &c, &first, Outcome::Sent, t).unwrap();
    assert!(claim(&db, &c, t).unwrap().is_none());
    prefs["quietHours"]["enabled"] = json!(false);
    api(&db, &c, "/preferences", prefs);
    let normal = claim(&db, &c, t).unwrap().unwrap();
    finish(&db, &c, &normal, Outcome::Retry("HTTP 500".into(), 0), t).unwrap();
    assert!(claim(&db, &c, t + 14999).unwrap().is_none());
    let retry = claim(&db, &c, t + 15000).unwrap().unwrap();
    assert_eq!(retry.id, normal.id);
    finish(&db, &c, &retry, Outcome::Sent, t + 15000).unwrap();
    assert!(claim(&db, &c, t + 15001).unwrap().is_none());
    event(&db, &c, "requested", "normal", "requested", false);
    assert_eq!(claim(&db, &c, t + 15002).unwrap().unwrap().id, "requested");
    let pending = handle(
        &db,
        &c,
        "GET",
        "",
        "status=pending",
        &Value::Null,
        t + 15002,
    )
    .unwrap()
    .1;
    assert_eq!(pending["items"][0]["delivery"]["reason"], "hourly_budget");
}

#[test]
fn offline_retries_and_stale_receipt() {
    let (db, c) = setup();
    let off = Config::new(c.url.clone(), "off", "generic");
    let other = Config::new(c.url.clone(), "all", "feishu");
    event(&db, &c, "e", "normal", "normal", false);
    assert!(claim(&db, &off, T).unwrap().is_none());
    assert!(claim(&db, &other, T).unwrap().is_none());
    assert_eq!(api(&db, &off, "/retry", json!({"id":"e"})).0, 409);
    let mut t = T;
    for delay in [15000, 60000, 300000, 900000] {
        let job = claim(&db, &c, t).unwrap().unwrap();
        finish(
            &db,
            &c,
            &job,
            Outcome::Retry("Network error or timeout".into(), 0),
            t,
        )
        .unwrap();
        t += delay;
        schema::install(&db, &c).unwrap();
        assert!(claim(&db, &c, t - 1).unwrap().is_none());
    }
    let expired = claim(&db, &c, t).unwrap().unwrap();
    assert_eq!(expired.attempt, 5);
    assert!(claim(&db, &c, t + 30000).unwrap().is_none());
    assert_eq!(
        api(&db, &c, "", Value::Null).1["items"][0]["status"],
        "failed"
    );
    assert_eq!(api(&db, &c, "/retry", json!({"id":"e"})).0, 202);
    finish(&db, &c, &expired, Outcome::Sent, t + 30001).unwrap();
    let next = claim(&db, &c, t + 30002).unwrap().unwrap();
    assert_eq!(next.attempt, 1);
    assert_eq!(expired.body, next.body);
    finish(&db, &c, &next, Outcome::Sent, t + 30003).unwrap();
    assert_eq!(api(&db, &c, "/retry", json!({"id":"e"})).0, 409);
}

#[test]
fn digest_member_retry_and_oversize() {
    let (db, c) = setup();
    let mut p = api(&db, &c, "/preferences", Value::Null).1;
    p["webhookDigest"]["enabled"] = json!(true);
    api(&db, &c, "/preferences", p);
    for id in ["a", "b"] {
        event(&db, &c, id, "normal", "normal", true)
    }
    let j = claim(&db, &c, T).unwrap().unwrap();
    assert!(j.id.starts_with("digest:"));
    finish(&db, &c, &j, Outcome::Failed("HTTP 400".into()), T).unwrap();
    let overview = api(&db, &c, "", Value::Null).1;
    assert_eq!(overview["items"][0]["memberIds"], json!(["a", "b"]));
    assert_eq!(api(&db, &c, "/retry", json!({"id":"b"})).0, 202);
    let retried = claim(&db, &c, T).unwrap().unwrap();
    assert_eq!(j.id, retried.id);
    assert_eq!(j.body, retried.body);
    finish(&db, &c, &retried, Outcome::Sent, T).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM notification_outbox WHERE status='sent'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        3
    );
    event(&db, &c, "oversize", "normal", "normal", true);
    db.execute(
        "UPDATE notification_outbox SET body=? WHERE id='oversize'",
        [json!({"text":"大".repeat(12000)}).to_string()],
    )
    .unwrap();
    assert_eq!(claim(&db, &c, T).unwrap().unwrap().id, "oversize");
}

#[test]
fn legacy_without_provenance_is_not_sent() {
    let db = Connection::open_in_memory().unwrap();
    let c = Config::new("https://example.invalid".into(), "all", "generic");
    db.execute_batch("CREATE TABLE notification_outbox(target TEXT NOT NULL,id TEXT NOT NULL,body TEXT NOT NULL,status TEXT NOT NULL DEFAULT 'pending',
        attempts INTEGER NOT NULL DEFAULT 0,next_at INTEGER NOT NULL,created_at INTEGER NOT NULL,finished_at INTEGER,last_error TEXT,PRIMARY KEY(target,id));").unwrap();
    db.execute(
        "INSERT INTO notification_outbox(target,id,body,next_at,created_at) VALUES(?,'x',?,0,0)",
        params![c.target, json!({"failed":true}).to_string()],
    )
    .unwrap();
    schema::install(&db, &c).unwrap();
    assert!(claim(&db, &c, T).unwrap().is_none());
    let v = api(&db, &c, "", Value::Null).1;
    assert_eq!(v["items"][0]["status"], "cancelled");
    assert_eq!(v["items"][0]["attempts"], 0);
}

use delivery::Outcome;
use outbox::{claim, finish};

const T: i64 = 1_800_000_000_000;
fn setup() -> (Connection, Config) {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE conversations(id INTEGER PRIMARY KEY,title TEXT,archived_at TEXT,status TEXT,removed INTEGER);
        INSERT INTO conversations VALUES(1,'test',NULL,'active',0);").unwrap();
    crate::tasks::init(&db).unwrap();
    let c = Config::new("https://example.invalid/path".into(), "all", "generic");
    schema::install(&db, &c).unwrap();
    (db, c)
}

fn api(db: &Connection, c: &Config, path: &str, body: Value) -> Reply {
    handle(
        db,
        c,
        if body.is_null() { "GET" } else { "POST" },
        path,
        "",
        &body,
        T,
    )
    .unwrap()
}

fn event(db: &Connection, c: &Config, id: &str, priority: &str, category: &str, digest: bool) {
    db.execute("INSERT INTO notification_outbox(target,id,body,priority,attention_class,digest_eligible,next_at,created_at,sources_json)
        VALUES(?,?,?,?,?,?,?,?,'[]')",params![c.target,id,json!({"text":format!("text-{id}")}).to_string(),priority,category,digest,T,T]).unwrap();
}

#[test]
fn completion_and_archive() {
    let (db, c) = setup();
    let job = crate::tasks::tool(&db, "delegate_background", &json!({"text":"private"}), 1)
        .unwrap()
        .unwrap();
    let (id, _) = crate::tasks::claim(&db).unwrap().unwrap();
    assert_eq!(format!("background:{}", job["id"].as_str().unwrap()), id);
    crate::tasks::finish(&db, &id, Ok("result".into())).unwrap();
    let overview = api(&db, &c, "", Value::Null).1;
    assert_eq!(overview["items"][0]["id"], id);
    assert!(!overview.to_string().contains("private"));
    let j = claim(&db, &c, Utc::now().timestamp_millis())
        .unwrap()
        .unwrap();
    assert!(j.body.contains("private"));
    db.execute("UPDATE conversations SET archived_at='archived'", [])
        .unwrap();
    db.execute("UPDATE conversations SET archived_at=NULL", [])
        .unwrap();
    assert_eq!(
        api(&db, &c, "", Value::Null).1["items"][0]["status"],
        "cancelled"
    );
    finish(&db, &c, &j, Outcome::Sent, T).unwrap();
    let sent = api(&db, &c, "", Value::Null).1;
    assert_eq!(sent["items"][0]["status"], "sent");
    assert!(
        sent["items"][0]["lastError"]
            .as_str()
            .unwrap()
            .contains("after cancellation")
    );
}

#[test]
fn read_marks_and_preferences() {
    let (db, c) = setup();
    let keys: Vec<_> = (0..500).map(|i| i.to_string()).collect();
    assert_eq!(
        api(&db, &c, "/reads", json!({"keys":keys,"read":true})).0,
        200
    );
    assert_eq!(
        api(&db, &c, "/reads", json!({"keys":["new","\n"],"read":true})).0,
        400
    );
    assert_eq!(api(&db, &c, "/reads", Value::Null).1["keys"], json!(keys));
    let marks = api(&db, &c, "/reads", json!({"keys":["new","new"],"read":true})).1;
    assert_eq!(marks["keys"][0], "1");
    assert_eq!(marks["keys"][499], "new");
    assert_eq!(
        api(&db, &c, "/reads", json!({"keys":["new"],"read":false})).1["keys"]
            .as_array()
            .unwrap()
            .len(),
        499
    );
    let mut prefs = api(&db, &c, "/preferences", Value::Null).1;
    prefs["webhookDigest"]["enabled"] = json!(true);
    assert_eq!(api(&db, &c, "/preferences", prefs.clone()).0, 200);
    assert_eq!(
        api(
            &db,
            &c,
            "/preferences",
            json!({"quietHours":prefs["quietHours"]})
        )
        .1,
        prefs
    );
    let mut invalid = prefs.clone();
    invalid["quietHours"]["timeZone"] = json!("Invalid/Zone");
    invalid["webhookDigest"]["enabled"] = json!(false);
    assert_eq!(api(&db, &c, "/preferences", invalid).0, 400);
    schema::install(&db, &c).unwrap();
    assert_eq!(api(&db, &c, "/preferences", Value::Null).1, prefs);
}
