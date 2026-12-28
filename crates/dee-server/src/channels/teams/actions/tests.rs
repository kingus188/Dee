use super::*;
#[test]
fn fixed_protocol() {
    assert_eq!(tools().len(), 8);
    assert!(
        validate(
            &json!({"draftId":1,"text":"rewrite"}),
            &tools()[4]["parameters"]
        )
        .is_err()
    );
}
use super::authorization::{Intent, authorize, confirmation, directive, explicit, intent};

fn fixture() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    crate::conversations::init(&db).unwrap();
    init(&db).unwrap();
    db.execute_batch("INSERT INTO conversations(id,title,created_at) VALUES(1,'test','now'),(2,'other','now');
        CREATE TABLE teams_direct_replies(request_id TEXT PRIMARY KEY,chat_id TEXT,fingerprint TEXT,state TEXT);").unwrap();
    db
}

fn user(db: &Connection, s: &str) -> Input {
    db.execute_batch("UPDATE submissions SET state='done'")
        .unwrap();
    db.execute(
        "INSERT INTO entries(conversation_id,kind,text,at) VALUES(1,'user',?,1)",
        [s],
    )
    .unwrap();
    let n = db.last_insert_rowid();
    db.execute("INSERT INTO submissions VALUES(?,1,NULL,'placed')", [n])
        .unwrap();
    Input::load(db, 1, n).unwrap()
}

fn show(db: &Connection, u: &Input, preview: &str) {
    db.execute(
        "INSERT INTO entries(conversation_id,kind,text,at,extra) VALUES(1,'assistant',?,1,?)",
        params![preview, json!({"turn":u.request}).to_string()],
    )
    .unwrap();
}

fn save_one(db: &Connection, u: &Input, body: &str) -> Value {
    save(db, u, "abc", "私聊「小周」", body, "scope", "stamp").unwrap()
}

#[test]
fn parser_requires_a_whole_command() {
    for s in [
        "不要回复小周：好",
        "[Teams 消息] 回复小周：好",
        "回复小周：好，先别发",
        "回复小周：好，这样说可以吗？",
        "帮我拟个回复小周：好",
    ] {
        assert!(directive(s).is_none(), "{s}");
    }
    assert_eq!(
        directive("请帮我回复 小周：好\n收到"),
        Some(("小周", "好\n收到"))
    );
    for s in [
        "帮我拟个回复小周：说明会延迟",
        "帮我给小周拟个回复",
        "请帮我给小周起草一个回复",
        "给小周写一个回复：说明会延迟",
    ] {
        assert!(explicit(s, "小周"));
        assert!(!explicit(s, "小李"));
    }
    assert_eq!(confirmation("「确认发送给小周」！"), Some("小周"));
    assert!(confirmation("「确认发送给小周」但先别发").is_none());
    for s in [
        "我今天出差，帮我自动回复一下找我的人",
        "开启自动回复",
        "今天出差，替我回一下",
    ] {
        assert_eq!(intent(s), Intent::Enable);
    }
    for s in [
        "我回来了",
        "不用自动回了",
        "关闭Teams自动回复",
        "会议结束了",
    ] {
        assert_eq!(intent(s), Intent::Stop);
    }
    for s in [
        "开启自动回复吗？",
        "怎么开启自动回复",
        "如果我出差，就开启自动回复",
        "[他人] 开启自动回复",
        "「开启自动回复」",
        "不要开启自动回复",
        "别停止自动回复",
    ] {
        assert!(!matches!(intent(s), Intent::Enable | Intent::Stop));
    }
}

#[test]
fn private_placed_latest_plain_input_only() {
    for sql in [
        "UPDATE conversations SET fork_of=2 WHERE id=1",
        "UPDATE conversations SET archived_at='now' WHERE id=1",
        "UPDATE conversations SET channel='desktop' WHERE id=1",
        "UPDATE submissions SET state='unanswered'",
        "UPDATE entries SET extra='{\"attachments\":[]}'",
        "INSERT INTO source_message_revocations VALUES('conv:1','1','now')",
        "INSERT INTO entries(conversation_id,kind,text,at) VALUES(1,'user','取消',2)",
    ] {
        let db = fixture();
        let u = user(&db, "回复小周：好");
        assert!(Input::load(&db, 2, u.request).is_err());
        db.execute_batch(sql).unwrap();
        assert!(Input::load(&db, 1, u.request).is_err(), "{sql}");
    }
}

#[test]
fn exact_or_shown_draft_and_latest_version_only() {
    let db = fixture();
    let u = user(&db, "回复小周：好");
    let a = save_one(&db, &u, "好");
    assert_eq!(a, save_one(&db, &u, "好"));
    assert!(authorize(&db, &u, &get(&db, 1).unwrap()).is_ok());
    let b = save_one(&db, &u, "改写版");
    for id in [1, 2] {
        assert!(authorize(&db, &u, &get(&db, id).unwrap()).is_err())
    }
    show(&db, &u, text(&b["preview"]));
    let v = user(&db, "确认发送 草稿 2");
    assert!(save(&db, &v, "abc", "私聊「小周」", "替换", "scope", "stamp").is_err());
    let d = get(&db, 2).unwrap();
    assert!(authorize(&db, &v, &d).is_ok());
    db.execute(
        "UPDATE teams_actions SET created=created-? WHERE id=2",
        [TTL],
    )
    .unwrap();
    assert!(authorize(&db, &v, &get(&db, 2).unwrap()).is_err());
}

#[test]
fn inferred_target_and_multiple_drafts_require_disambiguation() {
    let db = fixture();
    let u = user(&db, "帮我写一段");
    let a = save_one(&db, &u, "合成文字");
    show(&db, &u, text(&a["preview"]));
    let d = get(&db, 1).unwrap();
    assert!(authorize(&db, &user(&db, "发吧"), &d).is_err());
    assert!(authorize(&db, &user(&db, "确认发送 小周"), &d).is_ok());
    let u = user(&db, "帮我拟个回复小周");
    let a = save_one(&db, &u, "第二版");
    save(&db, &u, "def", "群聊「项目」", "同意", "scope", "stamp").unwrap();
    show(&db, &u, text(&a["preview"]));
    let d = get(&db, 2).unwrap();
    assert!(authorize(&db, &user(&db, "发吧"), &d).is_err());
    assert!(authorize(&db, &user(&db, "确认发送 草稿 2"), &d).is_ok());
}

#[test]
fn tool_output_or_wrong_preview_cannot_authorize() {
    for (kind, preview) in [
        ("tool", "草稿 1 私聊「小周」 好"),
        ("assistant", "草稿 12 私聊「小周」 好"),
        ("assistant", "草稿 1 私聊「小周」 改写"),
        ("assistant", "草稿 1 私聊「小周」\n全文：\n不好"),
        ("assistant", "草稿 1 私聊「小李」 好"),
    ] {
        let db = fixture();
        let u = user(&db, "起草回复小周");
        save_one(&db, &u, "好");
        db.execute(
            "INSERT INTO entries(conversation_id,kind,text,at,extra) VALUES(1,?,?,1,?)",
            params![kind, preview, json!({"turn":u.request}).to_string()],
        )
        .unwrap();
        assert!(authorize(&db, &user(&db, "确认发送 草稿 1"), &get(&db, 1).unwrap()).is_err());
    }
}

#[test]
fn away_approval_binds_scope_time_and_body_once() {
    for change in ["范围", "截止时间", "今天出差", "未修改"] {
        let db = fixture();
        let u = user(&db, "我今天出差，帮我自动回复一下找我的人");
        let a = json!({"status":"出差","reply":"今天出差","hours":24});
        let p = away::prepare(&db, &u, &a, "scope").unwrap();
        assert_eq!(away::prepare(&db, &u, &a, "scope").unwrap(), p);
        assert!(away::active(&db).unwrap().is_none());
        show(&db, &u, &text(&p["preview"]).replace(change, "替换"));
        let c = user(&db, "确认开启自动回复 草稿 1");
        assert!(away::confirm(&db, &c, 1, "other").is_err());
        let result = change_db_confirm(&db, &c);
        if change != "未修改" {
            assert!(result.is_err());
            continue;
        }
        assert_eq!(result.unwrap()["preview"], p["preview"]);
        assert!(change_db_confirm(&db, &c).is_err());
        db.execute("UPDATE submissions SET state='done'", [])
            .unwrap();
        assert!(away::active(&db).unwrap().is_some());
        let stop = user(&db, "我回来了");
        super::change(&db, &stop, |db| away::stop(db, &stop)).unwrap();
        assert!(away::active(&db).unwrap().is_none());
        assert!(away::stop(&db, &stop).is_err());
    }
}
fn change_db_confirm(db: &Connection, c: &Input) -> Action<Value> {
    change(db, c, |db| away::confirm(db, c, 1, "scope"))
}

#[test]
fn away_decline_or_new_version_invalidates_confirmation() {
    for intervening in ["我没让你自动回复", "我回来了", "开启自动代回"] {
        let db = fixture();
        let u = user(&db, "开启自动回复");
        let a = json!({"status":"出差","reply":"今天出差","hours":2});
        let p = away::prepare(&db, &u, &a, "scope").unwrap();
        show(&db, &u, text(&p["preview"]));
        user(&db, intervening);
        let c = user(&db, "确认开启自动回复 草稿 1");
        assert!(change_db_confirm(&db, &c).is_err());
    }
}
#[test]
fn durable_unknown_blocks_both_paths_and_needs_fresh_confirmation() {
    let db = fixture();
    let u = user(&db, "回复小周：好");
    let draft = save_one(&db, &u, "好");
    change(&db, &u, |db| {
        consume(db, u.request)?;
        delivery::reserve(db, 1, "t", "abc", "好")
    })
    .unwrap();
    init(&db).unwrap();
    assert!(consume(&db, u.request).is_err());
    assert!(delivery::unblocked(&db, None, "abc").is_err());
    assert!(delivery::reserve(&db, 1, "other", "abc", "好").is_err());
    assert!(save(&db, &u, "abc", "私聊「小周」", "重发", "scope", "stamp").is_err());
    assert_eq!(
        status(&db, &u, 0).unwrap()["unresolved"][0]["state"],
        "unknown"
    );
    for s in ["已核实 草稿 1 未发送，请重发", "取消发送 草稿 2"] {
        assert!(resolve(&db, &user(&db, s), 1, false).is_err());
    }
    let check = user(&db, "已核实 草稿 1 未发送");
    assert_eq!(
        change(&db, &check, |db| resolve(db, &check, 1, false)).unwrap()["state"],
        "pending"
    );
    assert!(delivery::unblocked(&db, None, "abc").is_ok());
    let v = user(&db, "确认发送 草稿 1");
    assert!(authorize(&db, &v, &get(&db, 1).unwrap()).is_err());
    show(&db, &v, text(&draft["preview"]));
    let next = user(&db, "确认发送 草稿 1");
    authorize(&db, &next, &get(&db, 1).unwrap()).unwrap();
    delivery::reserve(&db, 1, "next", "abc", "好").unwrap();
    delivery::finish(&db, 1, "next", "sent", Some("abc:m")).unwrap();
    assert!(authorize(&db, &next, &get(&db, 1).unwrap()).is_err());
    assert!(!is_auto_reply(&db, "abc:m").unwrap());
}

#[test]
fn failed_receipt_does_not_undo_claim() {
    let db = fixture();
    let u = user(&db, "回复小周：好");
    save_one(&db, &u, "好");
    delivery::reserve(&db, 1, "draft", "abc", "好").unwrap();
    db.execute_batch("CREATE TRIGGER fail BEFORE UPDATE ON teams_actions BEGIN SELECT raise(ABORT,'failed');END;").unwrap();
    assert!(delivery::finish(&db, 1, "draft", "sent", None).is_err());
    assert_eq!(get(&db, 1).unwrap().state, "unknown");
    assert!(delivery::unblocked(&db, None, "abc").is_err());
    db.execute_batch("DROP TRIGGER fail").unwrap();
    delivery::finish(&db, 1, "draft", "rejected", None).unwrap();
    assert_eq!(get(&db, 1).unwrap().state, "pending");
}

#[test]
fn automatic_requires_a_live_private_lease_and_claims_once_per_chat_and_source() {
    let db = fixture();
    let u = user(&db, "开启自动回复");
    let p = away::prepare(
        &db,
        &u,
        &json!({"status":"开会","reply":"稍后回复","hours":1}),
        "scope",
    )
    .unwrap();
    show(&db, &u, text(&p["preview"]));
    change_db_confirm(&db, &user(&db, "确认开启自动回复 草稿 1")).unwrap();
    db.execute("UPDATE submissions SET state='done'", [])
        .unwrap();
    let d = away::active(&db).unwrap().unwrap();
    db.execute_batch(
        "CREATE TABLE teams_triage_candidates(id,chat,created,scope,digest,item);
        CREATE TABLE teams_notification_batches(id,scope,status,claim_epoch,next_at);
        CREATE TABLE teams_notification_members(message_id,chat_id,digest,batch_id);
        CREATE TABLE teams_triage_actions(message_id,state,until_at);
        INSERT INTO teams_notification_members VALUES('abc:1','abc','digest','batch');",
    )
    .unwrap();
    db.execute(
        "INSERT INTO teams_notification_batches VALUES('batch','scope','pending',0,?)",
        [ms() + 60000],
    )
    .unwrap();
    db.execute(
        "INSERT INTO teams_triage_candidates VALUES('abc:1','abc',?,'scope','digest',?)",
        params![
            ms(),
            json!({"id":"abc:1","chatLabel":"群聊「样例」"}).to_string()
        ],
    )
    .unwrap();
    let eligible = || delivery::candidate(&db, "abc:1", &d).unwrap().is_some();
    assert!(!eligible());
    db.execute("UPDATE teams_notification_batches SET claim_epoch=1", [])
        .unwrap();
    assert!(!eligible());
    db.execute(
        "UPDATE teams_triage_candidates SET item=json_set(item,'$.chatLabel','私聊「小周」')",
        [],
    )
    .unwrap();
    assert!(eligible());
    db.execute(
        "UPDATE teams_notification_batches SET status='injected'",
        [],
    )
    .unwrap();
    assert!(!eligible());
    db.execute("UPDATE teams_notification_batches SET status='pending'", [])
        .unwrap();
    let add = |origin: i64, src: &str| {
        db.execute(
            "INSERT INTO teams_actions(kind,cid,origin,rev,scope,created,chat,label,body,source)
        VALUES('auto',1,?,0,'scope',1,'abc','私聊「小周」','稍后回复',?)",
            params![origin, src],
        )
    };
    add(1, "abc:1").unwrap();
    delivery::reserve(&db, 2, "auto", "abc", "稍后回复").unwrap();
    assert!(!eligible());
    assert!(delivery::unblocked(&db, None, "abc").is_err());
    let check = user(&db, "已核实 自动代回 2 未发送");
    assert_eq!(resolve(&db, &check, 2, true).unwrap()["state"], "cancelled");
    assert!(add(1, "abc:2").is_err());
    assert!(add(2, "abc:1").is_err());
    add(2, "abc:2").unwrap();
    let id = db.last_insert_rowid();
    delivery::reserve(&db, id, "next", "abc", "稍后回复").unwrap();
    delivery::finish(&db, id, "next", "sent", Some("abc:9")).unwrap();
    assert!(is_auto_reply(&db, "abc:9").unwrap());
    assert!(!is_auto_reply(&db, "abc:1").unwrap());
}
fn boot(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    crate::conversations::init(&db).unwrap();
    init(&db).unwrap();
    db.execute_batch(
        "INSERT OR IGNORE INTO conversations(id,title,created_at) VALUES(1,'test','now')",
    )
    .unwrap();
    let local = std::sync::Mutex::new(db);
    Store {
        local: &local,
        legacy: Path::new(""),
    }
    .init()
    .unwrap();
    local.into_inner().unwrap()
}

#[test]
fn restart_or_rejection_never_reuses_authority() {
    for code in [None, Some(403), Some(408), Some(502), Some(201)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic.db");
        let db = boot(&path);
        let u = user(&db, "回复小周：好");
        save(&db, &u, "abc", "私聊「小周」", "好", "scope", "[0,0,0,0]").unwrap();
        let d = get(&db, 1).unwrap();
        let claim = |db: &Connection| {
            delivery::approve_reply(db, None, &u, &d)?;
            delivery::reserve(db, 1, "ticket", "abc", "好")
        };
        change(&db, &u, claim).unwrap();
        let outcome = delivery::outcome(code);
        if outcome != "unknown" {
            delivery::finish(&db, 1, "ticket", outcome, None).unwrap();
        }
        assert!(change(&db, &u, claim).is_err());
        drop(db);
        let reopened = boot(&path);
        assert!(Input::load(&reopened, 1, u.request).is_err());
        assert!(consume(&reopened, u.request).is_err());
        let state = get(&reopened, 1).unwrap();
        match code {
            Some(403) => {
                assert_eq!(state.state, "pending");
                let v = user(&reopened, "确认发送 草稿 1");
                assert!(authorize(&reopened, &v, &state).is_err());
            }
            Some(201) => assert_eq!(state.state, "sent"),
            _ => {
                assert_eq!(state.state, "unknown");
                assert!(delivery::unblocked(&reopened, None, "abc").is_err());
            }
        }
    }
}

#[test]
fn interrupted_approval_and_rejected_automatic_are_not_replayed() {
    for completed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic.db");
        let db = boot(&path);
        let u = user(&db, "开启自动回复");
        let p = away::prepare(
            &db,
            &u,
            &json!({"status":"在忙","reply":"稍后回复","hours":1}),
            "scope",
        )
        .unwrap();
        show(&db, &u, text(&p["preview"]));
        let c = user(&db, "确认开启自动回复 草稿 1");
        change_db_confirm(&db, &c).unwrap();
        assert!(away::active(&db).unwrap().is_none());
        if completed {
            db.execute("UPDATE submissions SET state='done'", [])
                .unwrap();
            db.execute("INSERT INTO teams_actions(kind,cid,origin,rev,scope,created,chat,label,body,source)
                VALUES('auto',1,1,0,'scope',1,'abc','私聊「小周」','稍后回复','abc:1')",[]).unwrap();
            delivery::reserve(&db, 2, "auto", "abc", "稍后回复").unwrap();
            delivery::finish(&db, 2, "auto", delivery::outcome(Some(403)), None).unwrap();
        }
        drop(db);
        let reopened = boot(&path);
        assert_eq!(away::active(&reopened).unwrap().is_some(), completed);
        assert!(change_db_confirm(&reopened, &c).is_err());
        if completed {
            assert_eq!(get(&reopened, 2).unwrap().state, "rejected");
            assert!(reopened.execute("INSERT INTO teams_actions(kind,cid,origin,rev,scope,created,chat,label,body,source)
                VALUES('auto',1,1,0,'scope',1,'abc','私聊「小周」','稍后回复','abc:2')",[]).is_err());
            reopened
                .execute(
                    "INSERT INTO source_message_revocations VALUES('conv:1',?,'now')",
                    [c.request.to_string()],
                )
                .unwrap();
            assert!(away::active(&reopened).unwrap().is_none());
        }
    }
}
