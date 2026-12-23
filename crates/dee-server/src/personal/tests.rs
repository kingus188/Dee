use super::*;

fn db() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    init(&db).unwrap();
    db
}

#[test]
fn approval_revision_and_retraction_are_enforced_at_read_time() {
    let db = db();
    assert_eq!(tools().len(), 7);
    let call = |name, args| tool(&db, name, &args, 17).unwrap();
    assert!(call("propose_memory", json!({"text":"越权","approved":true})).is_err());
    let pending = call("propose_memory", json!({"text":"先结论"})).unwrap();
    let id = field(&pending, "id");
    let post = |action: &str, body| {
        dispatch(
            &db,
            "POST",
            &format!("/api/personal/memory/{id}/{action}"),
            &body,
        )
        .unwrap()
    };
    let read = |rev| call("read_memory", json!({"id":id,"revision":rev}));
    assert!(read(1).is_err());
    assert_eq!(instructions(&db).unwrap(), "");
    assert_eq!(
        call("list_memories", json!({})).unwrap()["items"],
        json!([])
    );
    let approved = post("approve", json!({})).1["item"].clone();
    assert_eq!(approved["revision"], 2);
    assert!(instructions(&db).unwrap().contains("先结论"));
    let current = read(2).unwrap();
    assert!(current.get("history").is_none());
    assert!(current["provenance"].get("quote").is_none());
    assert_eq!(current["delivery"]["evidence"]["status"], "not_recorded");
    let edit = json!({"base":approved,"text":"先数据"});
    assert_eq!(
        post("edit", edit.clone()).1["item"]["history"][1]["text"],
        "先结论"
    );
    assert_eq!(post("edit", edit).0, 409);
    assert!(read(2).is_err());
    assert_eq!(read(3).unwrap()["text"], "先数据");
    assert_eq!(post("reject", json!({})).0, 200);
    assert!(read(3).is_err() && read(4).is_err());
    assert!(instructions(&db).unwrap().is_empty());
}

#[test]
fn skill_body_requires_explicit_read_and_user_approval() {
    let db = db();
    let skill = json!({"name":"发布","description":"部署时","body":"先验证测试包"});
    let pending = tool(&db, "propose_skill", &skill, 1).unwrap().unwrap();
    let read = || tool(&db, "read_skill", &json!({"name":"发布"}), 1).unwrap();
    assert!(read().is_err());
    let path = format!("/api/personal/skills/{}/approve", field(&pending, "id"));
    assert_eq!(dispatch(&db, "POST", &path, &json!({})).unwrap().0, 200);
    assert_eq!(read().unwrap(), skill);
    let prompt = instructions(&db).unwrap();
    assert!(prompt.contains("部署时") && !prompt.contains("先验证测试包"));
    assert_eq!(
        dispatch(&db, "POST", "/api/personal/skills", &skill)
            .unwrap()
            .0,
        400
    );
}

#[test]
fn user_write_is_idempotent_and_prompt_limit_is_independent() {
    let db = db();
    let save = |body| dispatch(&db, "POST", "/api/personal/memory", &body).unwrap();
    for input in [
        json!({"text":"token=abcdefg"}),
        json!({"text":"😀".repeat(141)}),
        json!({"text":"x","requestId":"constructor"}),
    ] {
        assert_eq!(save(input).0, 400);
    }
    let first =
        save(json!({"text":"开头\r\n换行","requestId":"one","provenance":{"quote":"伪造"}}));
    assert_eq!(first.0, 201);
    assert!(first.1["item"]["provenance"]["quote"].is_null());
    assert_eq!(first, save(json!({"text":"二","requestId":"one"})));
    for i in 1..30 {
        assert_eq!(
            save(json!({"text":format!("{i}{}","字".repeat(270))})).0,
            201
        );
    }
    assert_eq!(save(json!({"text":"额外"})).0, 400);
    let prompt = instructions(&db).unwrap();
    assert!(length(&prompt) <= 1800 && prompt.contains("29字"));
    assert_eq!(
        tool(&db, "list_memories", &json!({}), 2).unwrap().unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        30
    );
}
