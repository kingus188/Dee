use super::*;

const DELTA: &str =
    "https://graph.microsoft.com/v1.0/me/mailFolders('inbox')/messages/delta?$deltatoken=1";
const CLAIM: &str = "/api/mail/delivery";
const NOTICES: &str = "/api/mail/notices";

fn page(s: &mut State, db: &Connection, rows: Value) {
    assert!(
        s.page(db, &json!({"value":rows,"@odata.deltaLink":DELTA}))
            .unwrap()
    );
}

fn mail(key: &str, importance: &str) -> Value {
    json!({"id":key,"receivedDateTime":now(),"subject":key,"bodyPreview":"preview","importance":importance,
        "body":{"content":"private"},"isRead":false})
}

fn claim(db: &Connection, client: &str, at: i64) -> Value {
    delivery::handle(db, CLAIM, "", &json!({"clientId":client}), at).unwrap()
}

fn ack(db: &Connection, client: &str, v: &Value) -> Value {
    let mut b = v["delivery"].clone();
    b["clientId"] = json!(client);
    delivery::handle(db, "/api/mail/delivery/ack", "", &b, ms()).unwrap()["acknowledged"].clone()
}

fn settings() -> Value {
    json!({"enabled":true,"clientId":"00000000-0000-0000-0000-000000000001","tenantId":"00000000-0000-0000-0000-000000000002"})
}

#[test]
fn page_is_atomic_and_partial_sync_recovers() {
    let db = Connection::open_in_memory().unwrap();
    let mut s = State::load(&db).unwrap();
    assert!(
        !s.page(
            &db,
            &json!({"value":[mail("baseline","normal")],"@odata.nextLink":DELTA})
        )
        .unwrap()
    );
    let mut s = State::load(&db).unwrap();
    assert_eq!(s.cursor.as_deref(), Some(DELTA));
    assert!(!s.initial_complete);
    for page in [
        json!({"value":[mail("bad","low"),{"id":"no-date"}],"@odata.deltaLink":DELTA}),
        json!({"value":[mail("bad","low")],"@odata.deltaLink":"https://graph.microsoft.com/v1.0/me/contacts"}),
        json!({"value":[],"@odata.deltaLink":"https://graph.microsoft.com.evil.invalid/v1.0/me/mailFolders/inbox/messages/delta"}),
        json!({"value":[]}),
    ] {
        assert_eq!(s.page(&db, &page).unwrap_err().0, 502)
    }
    page(&mut s, &db, json!([mail("history", "high")]));
    assert_eq!(store::recent(&db).unwrap().len(), 2);
    assert_eq!(
        delivery::handle(&db, NOTICES, "", &Value::Null, ms()).unwrap(),
        json!({"latest":0,"items":[]})
    );
    page(
        &mut s,
        &db,
        json!([mail("new","high"),{"id":"baseline","@removed":{}},{"id":"history","isRead":true}]),
    );
    let messages = store::recent(&db).unwrap();
    assert!(!json!(messages).to_string().contains("private"));
    assert!(
        messages
            .iter()
            .any(|m| m["subject"] == "history" && m["isRead"] == true)
    );
    assert_eq!(
        delivery::handle(&db, NOTICES, "after=0", &Value::Null, ms()).unwrap()["total"],
        1
    );
}

#[test]
fn durable_lease_recovers_without_replaying_read_or_acked_mail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite");
    let db = Connection::open(&path).unwrap();
    let mut s = State::load(&db).unwrap();
    page(&mut s, &db, json!([]));
    page(&mut s, &db, json!([mail("pre-activation", "high")]));
    assert_eq!(claim(&db, "a", ms())["total"], 0);
    page(
        &mut s,
        &db,
        json!([
            mail("new", "high"),
            mail("read", "high"),
            mail("removed", "high")
        ]),
    );
    let at = ms();
    let first = claim(&db, "a", at);
    assert_eq!(first["total"], 3);
    assert_eq!(claim(&db, "a", at + 44000), first);
    assert_eq!(claim(&db, "b", at + 44000)["total"], 0);
    drop(db);
    let db = Connection::open(path).unwrap();
    let mut s = State::load(&db).unwrap();
    page(
        &mut s,
        &db,
        json!([{"id":"read","isRead":true},{"id":"removed","@removed":{}}]),
    );
    page(&mut s, &db, json!([{"id":"read","isRead":false}]));
    let replay = claim(&db, "b", at + 45000);
    assert_eq!(replay["total"], 1);
    assert_eq!(replay["items"][0]["message"]["id"], "new");
    assert_eq!(replay["delivery"]["id"], first["delivery"]["id"]);
    assert_ne!(replay["delivery"]["token"], first["delivery"]["token"]);
    assert_eq!(ack(&db, "a", &first), false);
    assert_eq!(ack(&db, "a", &replay), false);
    assert_eq!(ack(&db, "b", &replay), true);
    assert_eq!(ack(&db, "b", &replay), true);
    assert_eq!(claim(&db, "c", at + 90000)["total"], 0);
    assert!(
        store::recent(&db)
            .unwrap()
            .iter()
            .all(|m| m["isRead"] == false)
    );
    s.reset(&db, false).unwrap();
    assert_eq!(ack(&db, "b", &replay), false);
    assert_eq!(claim(&db, "c", at + 90000)["latest"], first["latest"]);
}

#[test]
fn quiet_hours_and_preview_limit_preserve_all_members() {
    let db = Connection::open_in_memory().unwrap();
    let mut s = State::load(&db).unwrap();
    page(&mut s, &db, json!([]));
    claim(&db, "a", ms());
    let rows = (0..55)
        .map(|n| mail(&format!("mail{n}"), "normal"))
        .collect::<Vec<_>>();
    page(&mut s, &db, json!(rows));
    assert_eq!(claim(&db, "a", ms())["total"], 0);
    let at = chrono::DateTime::parse_from_rfc3339("2099-01-02T16:30:00Z")
        .unwrap()
        .timestamp_millis();
    db.execute_batch(r#"CREATE TABLE notification_preferences(key TEXT PRIMARY KEY,value TEXT);
        INSERT INTO notification_preferences VALUES('quiet-hours','{"enabled":true,"start":"22:00","end":"08:00","timeZone":"Asia/Shanghai"}');"#).unwrap();
    assert_eq!(claim(&db, "a", at)["total"], 0);
    assert_eq!(
        delivery::handle(&db, NOTICES, "after=0", &Value::Null, at).unwrap()["cursor"],
        0
    );
    page(
        &mut s,
        &db,
        json!([mail("important", "high"), mail("last", "low")]),
    );
    let batch = claim(&db, "b", at);
    assert_eq!(batch["total"], 57);
    assert_eq!(batch["items"].as_array().unwrap().len(), 50);
    assert_eq!(batch["urgent"], true);
    assert_eq!(batch["cursor"], 57);
    assert_eq!(ack(&db, "b", &batch), true);
    assert_eq!(claim(&db, "c", at + 12 * 3600000)["total"], 0);
}

#[test]
fn stale_page_and_error_cannot_restore_disconnected_state() {
    let db = Connection::open_in_memory().unwrap();
    let mut s = State::load(&db).unwrap();
    s.configure(&db, &settings()).unwrap();
    page(&mut s, &db, json!([]));
    let mut stale = State::load(&db).unwrap();
    s.settings.enabled = false;
    s.reset(&db, false).unwrap();
    assert_eq!(
        stale
            .page(
                &db,
                &json!({"value":[mail("late","high")],"@odata.deltaLink":DELTA})
            )
            .unwrap_err()
            .0,
        409
    );
    stale.error = "late".into();
    assert_eq!(stale.persist(&db).unwrap_err().0, 409);
    assert!(store::recent(&db).unwrap().is_empty());
    assert!(!State::load(&db).unwrap().settings.enabled);
}

#[test]
fn device_polling_refresh_and_revocation_redact_secrets() {
    let db = Connection::open_in_memory().unwrap();
    let mut s = State::load(&db).unwrap();
    let mut data = json!({"verification_uri":"https://login.microsoft.com/device","device_code":"private",
        "user_code":"public","expires_in":900,"interval":1});
    s.login = Some(auth::device(&data).unwrap());
    for url in [
        "http://microsoft.com",
        "https://login.microsoft.com.invalid",
        "https://user@microsoft.com",
        "https://microsoft.com:8080",
    ] {
        data["verification_uri"] = json!(url);
        assert!(auth::device(&data).is_err());
    }
    s.polled(false, &json!({"error":"authorization_pending"}))
        .unwrap();
    s.polled(false, &json!({"error":"slow_down"})).unwrap();
    assert_eq!(s.login.as_ref().unwrap().interval, 10_000);
    let v = s.status(false, false, false);
    assert_eq!(v["login"]["userCode"], "public");
    assert!(!v.to_string().contains("private"));
    s.polled(
        true,
        &json!({"access_token":"private-a","refresh_token":"private-r","expires_in":3600}),
    )
    .unwrap();
    s.refreshed(true, &json!({"access_token":"private-b","expires_in":3600}))
        .unwrap();
    assert_eq!(s.tokens.as_ref().unwrap().refresh_token, "private-r");
    s.persist(&db).unwrap();
    let mut s = State::load(&db).unwrap();
    assert!(!s.status(false, true, false).to_string().contains("private"));
    s.settings.auth_mode = "account".into();
    let e = s
        .refreshed(
            false,
            &json!({"error":"invalid_grant","error_description":"private"}),
        )
        .unwrap_err();
    assert!(!e.1.to_string().contains("private"));
    assert!(s.tokens.is_none() && s.account_login_blocked);
}

#[test]
fn retry_and_expired_cursor_keep_authorization_but_rebuild_silently() {
    let db = Connection::open_in_memory().unwrap();
    let mut s = State::load(&db).unwrap();
    s.refreshed(
        true,
        &json!({"access_token":"private-a","refresh_token":"private-r","expires_in":3600}),
    )
    .unwrap();
    page(&mut s, &db, json!([mail("old", "high")]));
    let at = ms();
    assert_eq!(s.failed(&db, 429, "180").unwrap_err().0, 502);
    assert!(s.retry_until >= at + 180_000);
    assert_eq!(s.failed(&db, 401, "").unwrap_err().0, 502);
    assert_eq!(s.tokens.as_ref().unwrap().expires_at, 0);
    assert_eq!(s.failed(&db, 410, "").unwrap_err().0, 409);
    let mut s = State::load(&db).unwrap();
    assert!(s.tokens.is_some() && s.cursor.is_none() && !s.initial_complete);
    assert!(store::recent(&db).unwrap().is_empty());
    page(&mut s, &db, json!([mail("rebuild", "high")]));
    assert_eq!(claim(&db, "a", ms())["latest"], 0);
}

#[test]
fn invalid_inputs_do_not_change_configuration_or_consume_mail() {
    let db = Connection::open_in_memory().unwrap();
    let mut s = State::load(&db).unwrap();
    let mut bad = settings();
    bad["tenantId"] = json!("../common");
    assert_eq!(s.configure(&db, &bad).unwrap_err().0, 400);
    assert_eq!(
        delivery::handle(&db, CLAIM, "", &json!({"clientId":"../x"}), ms())
            .unwrap_err()
            .0,
        400
    );
    assert_eq!(
        delivery::handle(
            &db,
            "/api/mail/delivery/ack",
            "",
            &json!({"clientId":"web","id":"x"}),
            ms()
        )
        .unwrap_err()
        .0,
        400
    );
    for q in ["after=-1", "after=NaN", "after=9007199254740992"] {
        assert_eq!(
            delivery::handle(&db, NOTICES, q, &Value::Null, ms())
                .unwrap_err()
                .0,
            400
        );
    }
    assert_eq!(State::load(&db).unwrap().revision, 0);
}

#[test]
fn simultaneous_clients_compete_for_one_unassigned_digest_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mail.sqlite");
    let db = Connection::open(&file).unwrap();
    let mut s = State::load(&db).unwrap();
    page(&mut s, &db, json!([]));
    claim(&db, "first", ms());
    page(&mut s, &db, json!([mail("normal", "normal")]));
    assert_eq!(claim(&db, "first", ms())["total"], 0);
    drop(db);
    let at = ms() + 60_000;
    let barrier = std::sync::Barrier::new(2);
    let total = std::thread::scope(|scope| {
        let run = |name| {
            barrier.wait();
            let db = Connection::open(&file).unwrap();
            claim(&db, name, at)["total"].as_u64().unwrap()
        };
        let a = scope.spawn(move || run("web"));
        let b = scope.spawn(move || run("desktop"));
        a.join().unwrap() + b.join().unwrap()
    });
    assert_eq!(total, 1);
}

#[test]
fn pause_keeps_tokens_but_new_tenant_forgets_them_and_invalidates_leases() {
    let db = Connection::open_in_memory().unwrap();
    let mut s = State::load(&db).unwrap();
    s.configure(&db, &settings()).unwrap();
    s.refreshed(
        true,
        &json!({"access_token":"private-a","refresh_token":"private-r","expires_in":3600}),
    )
    .unwrap();
    page(&mut s, &db, json!([]));
    claim(&db, "a", ms());
    page(&mut s, &db, json!([mail("old", "high")]));
    let lease = claim(&db, "a", ms());
    let mut b = settings();
    b["enabled"] = json!(false);
    s.configure(&db, &b).unwrap();
    let mut s = State::load(&db).unwrap();
    assert!(!s.settings.enabled && s.tokens.is_some() && s.initial_complete);
    b["tenantId"] = json!("00000000-0000-0000-0000-000000000003");
    s.configure(&db, &b).unwrap();
    let s = State::load(&db).unwrap();
    assert!(s.tokens.is_none() && !s.initial_complete && s.cursor.is_none());
    assert!(store::recent(&db).unwrap().is_empty());
    assert_eq!(ack(&db, "a", &lease), false);
}

#[test]
fn existing_device_settings_and_earliest_client_baseline_survive_schema_upgrade() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(r#"CREATE TABLE outlook_state(id INTEGER PRIMARY KEY,value TEXT NOT NULL);
        INSERT INTO outlook_state VALUES(1,'{"settings":{"enabled":false,"tenantId":"","clientId":""}}');
        CREATE TABLE outlook_notices(sequence INTEGER PRIMARY KEY AUTOINCREMENT,message_id TEXT NOT NULL UNIQUE,created_at TEXT NOT NULL);
        CREATE TABLE outlook_delivery_clients(id TEXT PRIMARY KEY,baseline INTEGER NOT NULL);
        INSERT INTO outlook_delivery_clients VALUES('old',0),('late',1);"#).unwrap();
    let mut s = State::load(&db).unwrap();
    assert!(s.revision > 0 && !s.settings.enabled);
    assert_eq!(s.settings.auth_mode, "device");
    page(&mut s, &db, json!([]));
    page(&mut s, &db, json!([mail("waiting", "high")]));
    assert_eq!(claim(&db, "new", ms())["total"], 1);
}
#[test]
fn status_contains_only_public_account_fields() {
    let db = Connection::open_in_memory().unwrap();
    let mut s = State::load(&db).unwrap();
    s.settings.client_id = "client".into();
    s.account_key = Some("private".into());
    let status = s.status(false, true, false);
    assert_eq!(status["connected"], false);
    assert_eq!(status["clientId"], "client");
    assert!(!status.to_string().contains("private"));
}

#[test]
fn saved_account_bootstraps_once_and_disconnect_requires_manual_login() {
    let db = Connection::open_in_memory().unwrap();
    let account = tempfile::NamedTempFile::new().unwrap();
    let file = Some(account.path());
    let mut state = State::load(&db).unwrap();
    assert!(!should_run(&state, "", None, ms()).unwrap());
    assert!(should_run(&state, "/api/mail/refresh", file, ms()).unwrap());
    state.settings.enabled = true;
    state.settings.auth_mode = "account".into();
    state
        .refreshed(
            true,
            &json!({"access_token":"test","refresh_token":"test","expires_in":3600}),
        )
        .unwrap();
    state.persist(&db).unwrap();
    let mut state = State::load(&db).unwrap();
    assert!(should_run(&state, "", file, ms()).unwrap());
    page(&mut state, &db, json!([mail("message", "normal")]));
    assert_eq!(store::recent(&db).unwrap().len(), 1);
    state.settings.enabled = false;
    state.settings.auth_mode = "device".into();
    state.reset(&db, false).unwrap();
    let state = State::load(&db).unwrap();
    assert!(store::recent(&db).unwrap().is_empty());
    assert!(!should_run(&state, "", file, ms()).unwrap());
    assert!(!should_run(&state, "/api/mail/refresh", file, ms()).unwrap());
    assert!(should_run(&state, "/api/mail/login-account", file, ms()).unwrap());
}

#[test]
fn disconnected_mailbox_cannot_be_reactivated_by_account_file() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        r#"CREATE TABLE outlook_state(id INTEGER,value TEXT);
        INSERT INTO outlook_state VALUES(1,'{"settings":{"enabled":false}}');"#,
    )
    .unwrap();
    assert_eq!(allowed(Some(&db), &json!({})).unwrap_err().0, 403);
}
