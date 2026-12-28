use super::*;
use rusqlite::params;

const REL: &str = "待确认/流程/报销流程.md";

#[test]
#[ignore = "run with MATERIALS_ROOT unset so tool calls use only the temporary database directory"]
fn public_tool_uses_database_directory() {
    assert!(std::env::var_os("MATERIALS_ROOT").is_none());
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let id = user(&db, 1, &format!("记入资料 报销流程：{BODY}"));
    let call = |name, args: &Value| tool(&db, name, args, 1, id).unwrap();
    assert!(tool(&db, "unknown", &json!({}), 1, id).is_none());
    assert!(call("read_materials", &json!({"path":REL,"line":-1})).is_err());
    assert!(call("save_material", &json!({"path":REL})).is_err());
    assert_eq!(call("save_material", &input()).unwrap()["direct"], true);
    assert!(dir.path().join("materials").join(REL).is_file());
    let done = call("approve_material", &json!({"path":REL})).unwrap();
    let read = call("read_materials", &json!({"path":done["path"]})).unwrap();
    assert!(read["text"].as_str().unwrap().contains(BODY));
    let result = call("search_materials", &json!({"query":"费用申请"})).unwrap();
    assert_eq!(result["hits"][0]["status"], "current");
    assert!(call("discard_material", &json!({"path":done["path"]})).is_err());
}
const BODY: &str = "单笔 500 元以下由部门负责人审批。";
fn input() -> Value {
    json!({"category":"流程","title":"报销流程","source":"用户口述","content":BODY})
}
fn open(root: &Path) -> Connection {
    let db = Connection::open(root.join("dee.sqlite")).unwrap();
    crate::conversations::init_schema(&db).unwrap();
    init(&db).unwrap();
    db.execute_batch("INSERT OR IGNORE INTO conversations(id,title,created_at) VALUES(1,'a','now'),(2,'b','now');").unwrap();
    db
}
fn user(db: &Connection, cid: i64, text: &str) -> i64 {
    db.execute(
        "UPDATE submissions SET state='done' WHERE conversation_id=?",
        [cid],
    )
    .unwrap();
    db.execute(
        "INSERT INTO entries(conversation_id,kind,text,at) VALUES(?,'user',?,1)",
        (cid, text),
    )
    .unwrap();
    let id = db.last_insert_rowid();
    db.execute(
        "INSERT INTO submissions VALUES(?,?,NULL,'placed')",
        (id, cid),
    )
    .unwrap();
    id
}
fn show(db: &Connection, id: i64, text: &str) {
    db.execute(
        "INSERT INTO entries(conversation_id,kind,text,at,extra) VALUES(1,'assistant',?,1,?)",
        params![text, json!({"turn":id}).to_string()],
    )
    .unwrap();
}
fn approve(root: &Path, db: &Connection, id: i64) -> Outcome<Value> {
    run(root, db, "approve_material", &json!({"path":REL}), 1, id)
}

#[test]
fn confirmation_survives_reopen_and_archives_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let db = open(root);
    let id = user(&db, 1, "请记录报销流程");
    let saved = run(root, &db, "save_material", &input(), 1, id).unwrap();
    assert_eq!(saved["path"], REL);
    assert_eq!(saved["direct"], false);
    assert!(approve(root, &db, id).is_err());
    show(&db, id, &format!("{REL}\n报销流程\n{BODY}"));
    let other = user(&db, 2, "确认入库");
    assert!(
        run(
            root,
            &db,
            "approve_material",
            &json!({"path":REL}),
            2,
            other
        )
        .is_err()
    );
    let confirm = user(&db, 1, "确认入库。");
    assert!(run(root, &db, "save_material", &input(), 1, confirm).is_err());
    drop(db);
    let db = open(root);
    fs::create_dir(root.join("流程")).unwrap();
    fs::write(root.join("流程/报销流程.md"), "原文").unwrap();
    let done = approve(root, &db, confirm).unwrap();
    assert_eq!(
        fs::read_to_string(root.join(done["archived"].as_str().unwrap())).unwrap(),
        "原文"
    );
    assert!(
        fs::read_to_string(root.join("流程/报销流程.md"))
            .unwrap()
            .contains(BODY)
    );
    assert!(!root.join(REL).exists());
    assert!(approve(root, &db, confirm).is_err());
    assert_eq!(
        db.query_row("SELECT count(*) FROM material_approvals", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn direct_requires_exact_text_and_consumes_before_publish() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let db = open(root);
    for text in [
        "记入资料 报销流程：不同",
        "不要记入资料 报销流程：不同",
        "记入资料 报销流程：这样记可以吗？",
    ] {
        let id = user(&db, 1, text);
        run(root, &db, "save_material", &input(), 1, id).unwrap();
        assert!(approve(root, &db, id).is_err());
    }
    let id = user(&db, 1, &format!("请帮我记入资料 报销流程：{BODY}"));
    let save = || run(root, &db, "save_material", &input(), 1, id).unwrap();
    assert_eq!(save()["direct"], true);
    fs::write(root.join("流程"), "目标被占用").unwrap();
    assert!(approve(root, &db, id).is_err());
    fs::remove_file(root.join("流程")).unwrap();
    save();
    assert!(approve(root, &db, id).is_err());
    let id = user(&db, 1, &format!("记下来 报销流程：{BODY}"));
    run(root, &db, "save_material", &input(), 1, id).unwrap();
    approve(root, &db, id).unwrap();
}

#[test]
fn multiple_pending_and_ineligible_previews() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let db = open(root);
    let id = user(&db, 1, "整理两篇");
    let preview = format!("{REL}\n报销流程\n{BODY}");
    show(&db, id, &preview);
    run(root, &db, "save_material", &input(), 1, id).unwrap();
    let mut other = input();
    other["title"] = json!("出差");
    run(root, &db, "save_material", &other, 1, id).unwrap();
    show(&db, id, &preview);
    db.execute("UPDATE entries SET extra=json_set(extra,'$.toolCalls',json('[]')) WHERE id=last_insert_rowid()",[]).unwrap();
    show(&db, id, REL);
    let confirm = user(&db, 1, &format!("确认入库 {REL}"));
    assert!(approve(root, &db, confirm).is_err());
    show(&db, confirm, &preview);
    assert!(approve(root, &db, confirm).is_err());
    for text in [
        "[Teams] 确认入库",
        "不要确认",
        "确认入库，改为 800 元",
        "确认",
    ] {
        assert!(approve(root, &db, user(&db, 1, text)).is_err());
    }
    let confirm = user(&db, 1, &format!("确认入库 {REL}"));
    db.execute(
        "UPDATE entries SET extra='{\"attachments\":[{}]}' WHERE id=?",
        [confirm],
    )
    .unwrap();
    assert!(approve(root, &db, confirm).is_err());
    approve(root, &db, user(&db, 1, &format!("确认入库 {REL}"))).unwrap();
}

#[test]
fn snapshot_replacement_and_discard() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let db = open(root);
    let id = user(&db, 1, "记录");
    run(root, &db, "save_material", &input(), 1, id).unwrap();
    show(&db, id, &format!("{REL}\n报销流程\n{BODY}"));
    let id = user(&db, 1, "确认");
    let path = root.join(REL);
    let identical = fs::read(&path).unwrap();
    fs::rename(&path, root.join("old.md")).unwrap();
    fs::write(&path, identical).unwrap();
    assert!(approve(root, &db, id).is_err());
    for rel in ["old.md", "待确认/../old.md", "待确认/草稿.txt"] {
        assert!(run(root, &db, "discard_material", &json!({"path":rel}), 1, id).is_err());
    }
    for _ in 0..2 {
        run(root, &db, "discard_material", &json!({"path":REL}), 1, id).unwrap();
    }
    assert!(!path.exists());
}

#[test]
fn retrieval_and_path_guards() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let db = open(root);
    let id = user(&db, 1, "记录");
    fs::create_dir(root.join("归档")).unwrap();
    fs::write(root.join("归档/旧版.md"), "报销").unwrap();
    fs::write(
        root.join("说明.md"),
        "# 报销\r\n\r\n适用范围\r\n费用申请由部门审核，附 invoice。",
    )
    .unwrap();
    run(root, &db, "save_material", &input(), 1, id).unwrap();
    for query in ["报销 审批 发票", "报销审批需要哪些发票？"] {
        let result = search::search(root, query, false).unwrap();
        let hits = result["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0]["startLine"], 4);
        assert_eq!(hits[0]["matched"], 3);
        assert_eq!(hits[1]["status"], "draft");
    }
    assert_eq!(
        search::search(root, "旧版", true).unwrap()["hits"][0]["status"],
        "archived"
    );
    assert_eq!(
        search::read(root, "说明.md", 4).unwrap()["text"],
        "费用申请由部门审核，附 invoice。"
    );
    for rel in ["../说明.md", "/说明.md", "说明.txt", ".hidden.md"] {
        assert!(search::read(root, rel, 1).is_err());
    }
    let mut bad = input();
    bad["category"] = json!("归档");
    assert!(run(root, &db, "save_material", &bad, 1, id).is_err());
    bad = input();
    bad["content"] = json!("密码：测试禁止保存的文本");
    assert!(run(root, &db, "save_material", &bad, 1, id).is_err());
    bad = input();
    bad["title"] = json!("密码:测试禁止保存的文本");
    assert!(run(root, &db, "save_material", &bad, 1, id).is_err());
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("待确认/链接")).unwrap();
        bad = input();
        bad["category"] = json!("链接");
        assert!(run(root, &db, "save_material", &bad, 1, id).is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}
