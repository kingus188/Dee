use super::*;

const ID: &str = "abc012345678";

fn fixture() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    crate::conversations::init(&db).unwrap();
    db.execute_batch("INSERT INTO conversations(id,title,created_at) VALUES (1,'private','now'),(2,'other','now');
        INSERT INTO entries(id,conversation_id,kind,text,at) VALUES(1,1,'user','请修复 demo 中的计算错误',1);
        INSERT INTO submissions VALUES(1,1,'req','placed');").unwrap();
    db
}

fn args() -> Value {
    json!({"repo":"demo","agent":"codex","kind":"fix","mode":"develop","problem":"计算错误"})
}

#[test]
fn confirmation_is_not_a_quoted_or_embedded_instruction() {
    let cmd = format!("确认合并 {ID}");
    for text in [&cmd, &format!("  确认合并  {ID}。！\n")] {
        assert_eq!(parse(text), Some(ID))
    }
    for text in [
        format!("[Teams] {cmd}"),
        format!("请不要{cmd}"),
        format!("{cmd}\n还有一件事"),
        cmd.to_uppercase(),
        format!("{cmd}a"),
    ] {
        assert!(parse(&text).is_none())
    }
}

#[test]
fn no_duplicate_launch_or_authority_from_revoked_text() {
    let db = fixture();
    let roots = super::super::parse("demo=/tmp/demo").ok().unwrap();
    let start = || super::super::start(&db, 1, &args(), &roots, "codex");
    let job = start().ok().unwrap();
    assert!(start().is_err());
    let (run, _) = claim(&db).unwrap().unwrap();
    let item = load(&db, 1, "background", string(&job["id"])).ok().unwrap();
    assert!(current(&db, &item).is_ok());
    db.execute("UPDATE entries SET text='other' WHERE id=1", [])
        .unwrap();
    assert!(current(&db, &item).is_err());
    db.execute(
        "UPDATE entries SET text='请修复 demo 中的计算错误' WHERE id=1",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO source_message_revocations VALUES('conv:1','web:1:1','now')",
        [],
    )
    .unwrap();
    assert!(current(&db, &item).is_err());
    finish(&db, &run, Err("cancelled".into())).unwrap();
}

#[test]
fn admission_requires_report_latest_owner_and_unconsumed_confirmation() {
    let db = fixture();
    let roots = super::super::parse("demo=/tmp/demo").ok().unwrap();
    let job = super::super::start(&db, 1, &args(), &roots, "codex")
        .ok()
        .unwrap();
    let id = string(&job["id"]);
    let (run, _) = claim(&db).unwrap().unwrap();
    let mut item = load(&db, 1, "background", id).ok().unwrap();
    item["investigation"]["change"] = json!({"base":"old","head":"new"});
    save(&db, &item).unwrap();
    db.execute_batch("UPDATE submissions SET state='done'")
        .unwrap();
    let send = |cid: i64| {
        db.execute(
            "INSERT INTO entries(conversation_id,kind,text,at) VALUES(?,'user',?,2)",
            params![cid, format!("确认合并 {id}")],
        )
        .unwrap();
        let req = db.last_insert_rowid();
        db.execute(
            "INSERT INTO submissions VALUES(?,?,?,'placed')",
            params![req, cid, req.to_string()],
        )
        .unwrap();
        req
    };
    let early = send(1);
    finish(&db, &run, Ok("reviewed".into())).unwrap();
    assert!(reserve(&db, 1, early, id, &roots).is_err());
    db.execute_batch("UPDATE submissions SET state='done'")
        .unwrap();
    let other = send(2);
    assert!(reserve(&db, 2, other, id, &roots).is_err());
    let request = send(1);
    let wrong = super::super::parse("demo=/tmp/other").ok().unwrap();
    assert!(reserve(&db, 1, request, id, &wrong).is_err());
    assert!(reserve(&db, 1, request, id, &roots).is_ok());
    assert!(reserve(&db, 1, request, id, &roots).is_err());
}

#[test]
fn new_message_or_indirect_origin_cannot_grant_a_branch() {
    let db = fixture();
    let roots = super::super::parse("demo=/tmp/demo").ok().unwrap();
    let start = || super::super::start(&db, 1, &args(), &roots, "codex");
    db.execute("UPDATE entries SET extra='{\"peer\":\"a\"}'", [])
        .unwrap();
    assert!(start().is_err());
    db.execute_batch(
        "UPDATE entries SET extra='{}';
        INSERT INTO entries(id,conversation_id,kind,text,at) VALUES(2,1,'user','停',2)",
    )
    .unwrap();
    assert!(start().is_err());
}

#[test]
fn development_requires_explicit_write_intent() {
    let db = fixture();
    let roots = super::super::parse("demo=/tmp/demo").ok().unwrap();
    for text in ["请查看 demo 的计算错误", "不要修改 demo", "只读检查 demo"] {
        db.execute("UPDATE entries SET text=?, extra='{}'", params![text])
            .unwrap();
        assert!(super::super::start(&db, 1, &args(), &roots, "codex").is_err());
    }
    db.execute(
        "UPDATE entries SET text='请修复 demo 中的计算错误', extra='{}'",
        [],
    )
    .unwrap();
    assert!(super::explicit_edit("请修复 demo 中的计算错误"));
}
