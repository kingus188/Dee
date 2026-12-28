use super::*;

fn fixture(run: impl FnOnce(&Store<'_>)) {
    let local = std::sync::Mutex::new(Connection::open_in_memory().unwrap());
    let store = Store {
        local: &local,
        legacy: Path::new(""),
    };
    cache::init(&store).unwrap();
    run(&store)
}

fn incoming() -> Value {
    json!({"id":"m","from":{"user":{"id":"peer","displayName":"Peer"}},"messageType":"message",
        "body":{"content":"请核对方案并回复"},"importance":"high","webUrl":"https://teams.microsoft.com.evil.invalid/x",
        "createdDateTime": (Utc::now()-chrono::Duration::minutes(5)).to_rfc3339()})
}

fn dm() -> Value {
    json!({"id":"19:c","kind":"oneOnOne"})
}

fn replace(db: &Connection, messages: &[Value]) {
    cache::replace(
        db,
        None,
        "scope",
        "me",
        &dm(),
        &Rules::parse(&json!({})).unwrap(),
        messages,
    )
    .unwrap()
}

fn items(db: &Connection) -> Vec<Value> {
    cache::list(db, None, "scope").unwrap().0
}

#[test]
fn settings_require_full_replacement_and_overnight_starts_previous_day() {
    fixture(|store| {
        let db = store.lock().unwrap();
        let mut v = json!(settings::load(&db, None).unwrap());
        for (key, bad) in [
            ("enabled", json!(1)),
            ("workStart", json!("9:00")),
            ("workDays", json!([1, 1])),
            ("timeZone", json!("Mars/Olympus")),
            ("other", json!(1)),
            ("normalDigestMinutes", json!(721)),
            ("workIntervalMinutes", json!(16)),
        ] {
            let mut copy = v.clone();
            copy[key] = bad;
            assert_eq!(settings::save(&db, &copy).unwrap_err().0, 400);
        }
        assert!(settings::save(&db, &json!({"enabled":false})).is_err());
        v["enabled"] = json!(false);
        v["workDays"] = json!([7]);
        v["workStart"] = json!("22:00");
        v["workEnd"] = json!("04:00");
        settings::save(&db, &v).unwrap();
        let s = settings::load(&db, None).unwrap();
        assert!(!s.enabled);
        let at = "2026-12-20T19:59:00Z"
            .parse::<chrono::DateTime<Utc>>()
            .unwrap();
        assert_eq!(s.delay(at, 0).as_secs(), 120);
        assert_eq!(s.delay(at, 16).as_secs(), 3600);
        assert_eq!(s.delay(at + chrono::Duration::minutes(1), 0).as_secs(), 900);
    });
}

#[test]
fn group_keywords_never_infer_responsibility_and_fyi_disables_creation() {
    let chat = json!({"id":"c","kind":"group","topic":"Topic"});
    let rules = Rules::parse(&json!({"important":{"keywords":["方案"],"mention":true}})).unwrap();
    let item = |v: &Value| {
        classify::suggestion(&rules, &chat, "me", v, [0; 4])
            .unwrap()
            .unwrap()
    };
    let mut v = incoming();
    assert_eq!(item(&v)["suggestTodo"], false);
    v["mentions"] = json!([{"mentioned":{"user":{"id":"me"}}}]);
    assert_eq!(item(&v)["attention"], "now");
    v["importance"] = json!("normal");
    assert_eq!(item(&v)["attention"], "later");
    v["body"]["content"] = json!("Could you check today?");
    assert_eq!(item(&v)["attention"], "unclear");
    assert_eq!(item(&v)["suggestTodo"], true);
    for body in ["请不要处理", "FYI please check", "无需回复", "谢谢"] {
        v["body"]["content"] = json!(body);
        assert_eq!(item(&v)["suggestTodo"], false)
    }
}

#[test]
fn edits_replies_expiry_and_both_ledgers_fence_cached_actions() {
    fixture(|store| {
        let db = store.lock().unwrap();
        let mut v = incoming();
        replace(&db, std::slice::from_ref(&v));
        let first = items(&db).remove(0);
        assert_eq!(first["id"], "19:c:m");
        assert!(first.get("sourceUrl").is_none());
        assert!(cache::list(&db, None, "another").unwrap().0.is_empty());
        let revision = first["revision"].as_i64().unwrap();
        v["body"]["content"] = json!("请确认新方案");
        replace(&db, std::slice::from_ref(&v));
        assert_eq!(
            current(&db, None, "scope", "19:c:m", revision)
                .unwrap_err()
                .0,
            409
        );
        let old = Connection::open_in_memory().unwrap();
        old.execute_batch(
            "CREATE TABLE source_lifecycle(source TEXT,revision INTEGER,revoked_at TEXT);
        INSERT INTO source_lifecycle VALUES('teams:19:c',1,NULL)",
        )
        .unwrap();
        assert!(cache::list(&db, Some(&old), "scope").unwrap().0.is_empty());
        access::deny(&db, "19:c").unwrap();
        assert!(items(&db).is_empty());
        access::restore(&db, "19:c", 1).unwrap();
        assert!(items(&db).is_empty());
        let out = json!({"messageType":"message","id":"out","from":{"user":{"id":"me"}},"createdDateTime":now()});
        replace(&db, &[out, v.clone()]);
        assert!(items(&db).is_empty());
        let mut old = v.clone();
        old["createdDateTime"] = json!((Utc::now() - chrono::Duration::hours(25)).to_rfc3339());
        replace(&db, &[old]);
        assert!(items(&db).is_empty());
        replace(&db, &[v]);
        assert_eq!(items(&db).len(), 1);
        access::withdraw(&db, "19:c", "m").unwrap();
        assert!(items(&db).is_empty());
    });
}

#[test]
fn snooze_expires_but_receipts_and_dismissals_survive_refresh() {
    fixture(|store| {
        let db = store.lock().unwrap();
        let v = incoming();
        replace(&db, std::slice::from_ref(&v));
        let item = items(&db).remove(0);
        cache::decide(&db, &item, "snoozed", None).unwrap();
        assert!(items(&db).is_empty());
        db.execute("UPDATE teams_triage_actions SET until_at=0", [])
            .unwrap();
        assert_eq!(items(&db).len(), 1);
        cache::decide(&db, &item, "dismissed", None).unwrap();
        let mut next = v.clone();
        next["id"] = json!("next");
        replace(&db, &[v, next]);
        let left = items(&db);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0]["id"], "19:c:next");
        cache::decide(&db, &left[0], "created", Some("saved-task")).unwrap();
        assert!(cache::decide(&db, &left[0], "dismissed", None).is_err());
        assert_eq!(
            cache::created(&db, None, "19:c:next").unwrap().as_deref(),
            Some("saved-task")
        );
        assert!(items(&db).is_empty());
    })
}

#[test]
fn conversation_attaches_only_exact_source_and_offline_hides_candidates() {
    fixture(|store| {
        let account = json!({"username":"synthetic"});
        let mut v = incoming();
        let scope = scope(&account);
        {
            let db = store.lock().unwrap();
            cache::replace(
                &db,
                None,
                &scope,
                "me",
                &dm(),
                &Rules::parse(&json!({})).unwrap(),
                std::slice::from_ref(&v),
            )
            .unwrap();
            let mut items = [(
                timestamp(&v["createdDateTime"]).unwrap(),
                "m",
                messages::message(&v, "19:c", "me", false),
            )];
            observe(
                &db,
                None,
                "19:c",
                "me",
                &account,
                std::slice::from_ref(&v),
                &mut items,
            )
            .unwrap();
            assert_eq!(items[0].2["suggestion"]["id"], "19:c:m");
        }
        assert_eq!(overview(store, None).unwrap()["items"], json!([]));
        assert_eq!(
            overview(store, Some(&scope)).unwrap()["items"][0]["id"],
            "19:c:m"
        );
        v["body"]["content"] = json!("edited");
        observe(
            &store.lock().unwrap(),
            None,
            "19:c",
            "me",
            &account,
            &[v],
            &mut [],
        )
        .unwrap();
        assert_eq!(overview(store, Some(&scope)).unwrap()["items"], json!([]));
    })
}

#[test]
fn invalid_actions_are_rejected_before_io() {
    for rev in [
        json!(-1),
        json!(1.1),
        json!("0"),
        json!(9007199254740992u64),
    ] {
        assert_eq!(
            action(&json!({"id":"a","action":"create","revision":rev}))
                .unwrap_err()
                .0,
            400
        );
    }
    assert!(action(&json!({"id":"a","action":"send","revision":1})).is_err());
}

#[test]
fn legacy_settings_decisions_and_account_isolation() {
    fixture(|store| {
        let db = store.lock().unwrap();
        let old = Connection::open_in_memory().unwrap();
        old.execute_batch("CREATE TABLE teams_triage_settings(id INTEGER PRIMARY KEY,value TEXT);
        CREATE TABLE teams_triage_actions(message_id TEXT,revision INTEGER,state TEXT,until_at INTEGER,task_id TEXT);
        INSERT INTO teams_triage_actions VALUES('19:c:m',0,'dismissed',NULL,NULL),('19:c:other',0,'created',NULL,'receipt');").unwrap();
        let mut settings = json!(Settings::default());
        settings["enabled"] = json!(false);
        settings::save(&old, &settings).unwrap();
        old.execute_batch("PRAGMA query_only=ON").unwrap();
        assert!(!settings::load(&db, Some(&old)).unwrap().enabled);
        settings::save(&db, &json!(Settings::default())).unwrap();
        assert!(settings::load(&db, Some(&old)).unwrap().enabled);
        replace(&db, &[incoming()]);
        assert!(cache::list(&db, Some(&old), "scope").unwrap().0.is_empty());
        assert_eq!(
            cache::created(&db, Some(&old), "19:c:other")
                .unwrap()
                .as_deref(),
            Some("receipt")
        );
        old.execute_batch(
            "PRAGMA query_only=OFF;
          CREATE TABLE teams_archive_meta(key TEXT,value TEXT);
          INSERT INTO teams_archive_meta VALUES('owner','other-owner');",
        )
        .unwrap();
        assert_eq!(cache::list(&db, Some(&old), "scope").unwrap_err().0, 403);
        assert_eq!(
            cache::created(&db, Some(&old), "19:c:other").unwrap_err().0,
            403
        );
        clear(&db).unwrap();
        assert!(items(&db).is_empty());
        assert!(cache::list(&db, Some(&old), "scope").unwrap().0.is_empty());
    })
}

#[test]
fn confirmed_automatic_receipt_does_not_resolve_the_users_pending_source() {
    fixture(|store| {
        let db = store.lock().unwrap();
        db.execute_batch(
            "CREATE TABLE teams_actions(kind TEXT,receipt TEXT,state TEXT);
            INSERT INTO teams_actions VALUES('auto','19:c:auto','sent');",
        )
        .unwrap();
        let outgoing = json!({"id":"auto","from":{"user":{"id":"me"}},"messageType":"message","createdDateTime":now()});
        replace(&db, &[incoming(), outgoing.clone()]);
        assert_eq!(items(&db).len(), 1);
        observe(&db, None, "19:c", "me", &json!({}), &[outgoing], &mut []).unwrap();
        assert_eq!(items(&db).len(), 1);
        let personal = json!({"id":"human","from":{"user":{"id":"me"}},"messageType":"message","createdDateTime":now()});
        observe(&db, None, "19:c", "me", &json!({}), &[personal], &mut []).unwrap();
        assert!(items(&db).is_empty());
    })
}
