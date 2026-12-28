use super::*;

fn board(dir: &Path, v: i32) {
    let db = Connection::open(dir.join("daylight.sqlite")).unwrap();
    let (deleted, null) = if v == 1 {
        ("", "")
    } else {
        (",deleted_at INTEGER", ",NULL")
    };
    let (pos, val) = if v == 0 || v == 3 {
        (",position REAL", ",3.5")
    } else {
        ("", "")
    };
    db.execute_batch(&format!(r#"PRAGMA user_version={v};
        CREATE TABLE projects(id,name,description,color{deleted});
        CREATE TABLE tasks(id,project_id,title,description,status,priority,color,due_date,tags,checklist,created_at{deleted}{pos});
        INSERT INTO projects VALUES ('11111111-1111-4111-8111-111111111111','P','','sky'{null});
        INSERT INTO tasks VALUES ('22222222-2222-4222-8222-222222222222','11111111-1111-4111-8111-111111111111',
           '旧任务','  保留  ','doing','high','mint','2028-02-29','["标签"]','[{{"id":"1","done":true,"title":"子"}}]',100{null}{val});
        CREATE TABLE daylight_imports(source,imported_at);
        INSERT INTO daylight_imports VALUES ('legacy:8',123);
        CREATE TABLE daylight_actions(key,result);
        INSERT INTO daylight_actions VALUES ('tool:x','{{"value":"旧回执"}}');"#)).unwrap();
    if v != 1 {
        db.execute_batch("INSERT INTO tasks SELECT * FROM tasks; UPDATE tasks SET id='33333333-3333-4333-8333-333333333333',deleted_at=42 WHERE rowid=2;").unwrap();
    }
}

#[test]
fn daylight_versions_and_offline_guard() {
    for v in 0..=3 {
        let dir = tempfile::tempdir().unwrap();
        board(dir.path(), v);
        let source = dir.path().join("daylight.sqlite");
        let read = || business::board(source.to_str().unwrap());
        let data = read().unwrap();
        assert_eq!(
            data.tasks[0]["position"],
            if v == 1 || v == 2 { -100.0 } else { 3.5 }
        );
        assert_eq!(data.tasks[0]["deleted_at"], Value::Null);
        if v != 1 {
            assert_eq!(data.tasks[1]["deleted_at"], 42);
        }
        fs::write(dir.path().join("daylight.sqlite-wal"), []).unwrap();
        assert!(read().is_err());
    }
}

#[cfg(unix)]
fn agent(dir: &Path) {
    let db = Connection::open(dir.join("agent.sqlite")).unwrap();
    db.execute_batch(r#"CREATE TABLE daily_reports(date,markdown,revision,updatedAt);
        INSERT INTO daily_reports VALUES('2026-09-30',' # 原文  ',7,'2026-09-30T22:13:14.123+08:00');
        CREATE TABLE durable_schema(singleton,version); INSERT INTO durable_schema VALUES(1,1);
        CREATE TABLE conversations(id); INSERT INTO conversations VALUES(7),(8),(9);
        CREATE TABLE documents(id,kind,family,key_value,scope_kind,owner_id,created_at,retired_at,record);
        CREATE TABLE document_revisions(document_id,seq,kind,version,content);
        INSERT INTO documents VALUES(10,'"app.index"',0,'""','session',0,1,NULL,'{"id":10,"kind":"app.index","createdAt":1,"scope":{"kind":"session"}}');
        INSERT INTO document_revisions VALUES(10,1,'base',1,'{"items":[{"id":8,"createdAt":"2026-01-01T00:00:00Z","archivedAt":"2026-02-01T00:00:00Z"},{"id":7,"createdAt":"2026-01-02T00:00:00Z"}]}');"#).unwrap();
    for cid in 7..=9 {
        let doc = cid + 10;
        let header = json!({"id":doc,"kind":"app.notes","scope":{"kind":"conversation","conversationId":cid},
            "createdAt":1,"history":"rewindable","fork":"asOf"});
        db.execute(
            r#"INSERT INTO documents VALUES(?,'"app.notes"',0,'""','conversation',?,1,NULL,?)"#,
            (doc, cid, header.to_string()),
        )
        .unwrap();
        let notes = json!({"todos":[{"text":"  旧事项  ","done":true}],"memos":[cid.to_string()],
            "applied":{"a":"已完成：事项","x":"已添加：事项","m":"已记下：笔记"}});
        db.execute(
            "INSERT INTO document_revisions VALUES(?,1,'base',1,'{}'),(?,2,'base',1,?)",
            (doc, doc, notes.to_string()),
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO document_revisions VALUES(17,3,'delta',1,?)",
        [json!([["a", ["memos", 0], "长".repeat(16001)]]).to_string()],
    )
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires local initdb and pg_ctl on PATH"]
async fn postgres_import() {
    use crate::business::Business;
    let (_cluster, url) = Business::test_postgres();
    let a = Business::open(&url).await.unwrap();
    let b = Business::open(&url).await.unwrap();
    let (pg, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert!(a.import_legacy(root).await.is_err());
    board(root, 3);
    agent(root);
    let src = root.join("agent.sqlite");
    let board = root.join("daylight.sqlite");
    let before = fs::read(&board).unwrap();
    pg.batch_execute(
        r#"SET search_path=assistant;
        UPDATE personal_notes SET memos='["原有"]',revision=1;
        INSERT INTO daily_reports VALUES('2026-09-30','冲突',1,'old');"#,
    )
    .await
    .unwrap();
    assert!(
        a.import_legacy(root)
            .await
            .unwrap_err()
            .contains("日报导入冲突")
    );
    pg.query_one("SELECT 1 WHERE NOT EXISTS(SELECT FROM daylight_projects) AND NOT EXISTS(SELECT FROM daylight_imports) AND NOT EXISTS(SELECT FROM daily_report_imports)",&[]).await.unwrap();
    pg.batch_execute("DELETE FROM daily_reports").await.unwrap();
    Connection::open(&src)
        .unwrap()
        .execute(
            "INSERT INTO document_revisions VALUES(17,4,'delta',1,?)",
            [json!([["s", ["memos", 0], 123]]).to_string()],
        )
        .unwrap();
    assert!(a.import_legacy(root).await.is_err());
    pg.query_one("SELECT 1 FROM personal_notes WHERE revision=1 AND NOT EXISTS(SELECT FROM personal_note_imports) AND NOT EXISTS(SELECT FROM daily_reports)",&[]).await.unwrap();
    Connection::open(&src)
        .unwrap()
        .execute("DELETE FROM document_revisions WHERE seq=4", [])
        .unwrap();
    let original = fs::read(&src).unwrap();
    let (x, y) = tokio::join!(a.import_legacy(root), b.import_legacy(root));
    let results = [x.unwrap(), y.unwrap()];
    let zero = json!({"projects":0,"tasks":0,"memos":0,"reports":0,"actions":0});
    assert!(results.contains(&zero));
    assert!(results.contains(&json!({"projects":3,"tasks":4,"memos":2,"reports":1,"actions":2})));
    assert!(before == fs::read(&board).unwrap() && original == fs::read(&src).unwrap());
    let get = |path| b.dispatch("GET", path, &Value::Null);
    let notes = get("/api/notes").await.unwrap().1;
    assert_eq!(notes["revision"], 3);
    assert_eq!(
        notes["memos"],
        json!(["原有", "8", format!("7{}", "长".repeat(16001))])
    );
    assert_eq!(
        get("/api/daily-reports/2026-09-30").await.unwrap().1,
        json!({"date":"2026-09-30","markdown":" # 原文  ","revision":7,"updatedAt":"2026-09-30T22:13:14.123+08:00"})
    );
    let tasks = get("/api/daylight").await.unwrap().1;
    assert_eq!(tasks["tasks"].as_array().unwrap().len(), 3);
    assert_eq!(tasks["tasks"][2]["checklist"][0]["done"], true);
    pg.query_one(r#"SELECT 1 FROM daylight_tasks WHERE id='046a7412-5e59-5be5-8439-42e0a58f77f6'
        AND project_id='c474d531-3cc9-5ad4-841b-e90628a0f7ae' AND status='done' AND title='旧事项' AND description='  旧事项  '
        AND EXISTS(SELECT FROM daylight_tasks WHERE deleted_at=42)
        AND EXISTS(SELECT FROM personal_note_imports WHERE source='[8,"2026-01-01T00:00:00Z"]')
        AND EXISTS(SELECT FROM daylight_actions WHERE key='tool:x' AND result::jsonb->>'value'='旧回执')"#,&[]).await.unwrap();
    let copy = tempfile::tempdir().unwrap();
    fs::copy(&src, copy.path().join("agent.sqlite")).unwrap();
    fs::copy(&board, copy.path().join("daylight.sqlite")).unwrap();
    assert_eq!(
        a.import_legacy(copy.path()).await.unwrap(),
        json!({"reports":1,"projects":0,"tasks":0,"memos":0,"actions":0})
    );
    pg.batch_execute(
        "UPDATE daylight_tasks SET title='本地编辑'; UPDATE daily_reports SET markdown='编辑后'",
    )
    .await
    .unwrap();
    Connection::open(&board)
        .unwrap()
        .execute_batch("PRAGMA user_version=99; DROP TABLE tasks")
        .unwrap();
    assert_eq!(a.import_legacy(root).await.unwrap(), zero);
    pg.query_one("SELECT 1 FROM daily_reports WHERE markdown='编辑后' AND NOT EXISTS(SELECT FROM daylight_tasks WHERE title<>'本地编辑')",&[]).await.unwrap();
    let conflict = tempfile::tempdir().unwrap();
    fs::copy(
        copy.path().join("daylight.sqlite"),
        conflict.path().join("daylight.sqlite"),
    )
    .unwrap();
    assert!(
        a.import_legacy(conflict.path())
            .await
            .unwrap_err()
            .contains("冲突")
    );
}

#[test]
fn reads_original_durable_document_definitions_from_the_frozen_snapshot() {
    let snapshot: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/durable-definitions.json"
    ))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    tests::fixture(dir.path());
    let path = dir.path().join("agent.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("DELETE FROM documents; DELETE FROM document_revisions;")
        .unwrap();
    for (n, spec) in snapshot["documents"].as_array().unwrap().iter().enumerate() {
        let id = n as i64 + 1;
        let kind = spec["kind"].as_str().unwrap();
        let scope = spec["scope"].as_str().unwrap();
        let mut header = json!({"id":id,"kind":kind,"createdAt":1,"scope":{"kind":scope}});
        let owner = if scope == "conversation" {
            header["scope"]["conversationId"] = json!(2);
            2
        } else {
            0
        };
        for key in ["fork", "history"] {
            if let Some(value) = spec.get(key) {
                header[key] = value.clone();
            }
        }
        db.execute(
            r#"INSERT INTO documents VALUES(?,?,0,'""',?,?,1,NULL,?)"#,
            params![
                id,
                spec["kind"].to_string(),
                scope,
                owner,
                header.to_string()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO document_revisions VALUES(?,1,'base',?,?)",
            params![
                id,
                spec["version"].as_i64().unwrap(),
                spec["initial"].to_string()
            ],
        )
        .unwrap();
        if kind != "app.notes" {
            let value = scoped_document(&db, kind, (owner != 0).then_some(owner)).unwrap();
            assert_eq!(value.as_ref(), Some(&spec["initial"]), "{kind}");
        }
    }
    let index = document(&db, "app.index").unwrap().unwrap();
    assert_eq!(excluded(&db, &index).unwrap(), HashSet::from([1]));
    task_history::History::read(&db, 2).unwrap();
    drop(db);
    let data = business::agent(path.to_str().unwrap(), false).unwrap();
    let notes = snapshot["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|spec| spec["kind"] == "app.notes")
        .unwrap();
    assert_eq!(data.notes[&2], notes["initial"]);
}
