use super::*;

fn fixture() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    crate::conversations::init_schema(&db).unwrap();
    init(&db).unwrap();
    db.execute_batch(r#"
        INSERT INTO conversations(id,title,created_at,channel) VALUES
          (1,'caller','now','web'),(2,'合成项目','now','web'),(3,'fixture_hidden desktop','now','desktop'),
          (4,'fixture_hidden archive','now','web'),(5,'fixture_hidden deleted','now','web'),(6,'fixture_hidden revoked','now','web'),
          (7,'fixture_hidden fork','now','web');
        UPDATE conversations SET archived_at='today' WHERE id=4;
        UPDATE conversations SET removed=1 WHERE id=5;
        UPDATE conversations SET fork_of=2 WHERE id=7;
        INSERT INTO source_lifecycle VALUES('conv:6',1,'today'),('conv:2',3,NULL);
        INSERT INTO entries(id,conversation_id,kind,text,at,extra) VALUES
          (10,2,'user','合成例子',1000,'{}'),(11,2,'assistant','合成完成',2000,'{"turn":10}'),
          (12,2,'assistant','fixture_hidden receipt',3000,'{"peer":"demo"}'),
          (13,2,'tool','fixture_hidden tool',4000,'{}'),
          (14,2,'assistant','fixture_hidden args',5000,'{"toolCalls":[{}]}'),
          (15,2,'user','fixture_hidden attachment',6000,'{"parts":[],"attachments":[]}'),
          (16,2,'assistant','fixture_hidden thinking',7000,'{"thinking":"example"}'),
          (17,2,'user','fixture_hidden credential 验证码是123456',8000,'{}'),
          (18,2,'user','fixture_hidden pending',9000,'{}'),
          (19,2,'assistant','fixture_hidden malformed',10000,'{'),
          (20,3,'assistant','fixture_hidden desktop',1000,'{}'),
          (21,4,'user','fixture_hidden archive',1000,'{}'),(22,5,'user','fixture_hidden deleted',1000,'{}'),
          (23,6,'user','fixture_hidden revoked',1000,'{}'),(24,7,'user','fixture_hidden fork',1000,'{}');
        INSERT INTO submissions VALUES(18,2,'test','queued');
    "#).unwrap();
    for (id, summary, at) in [(10, "合成例子", 1000), (11, "合成完成", 2000)] {
        let ts = episodes::iso(at).unwrap();
        store::Episode {
            id: format!("episode-{id}"),
            cid: 2,
            revision: 3,
            label: "合成项目".into(),
            level: 0,
            start: ts.clone(),
            end: ts,
            recorded: None,
            verified: true,
            summary: summary.into(),
            items: vec![],
            ids: vec![format!("web:2:{id}")],
        }
        .insert(&db)
        .unwrap();
    }
    db
}
fn call(db: &Connection, name: &str, a: Value) -> Result<Value, String> {
    tool(db, name, &a, 1).unwrap()
}

#[test]
fn only_web_callers_and_visible_plain_web_messages() {
    let db = fixture();
    assert_eq!(tools().len(), 5);
    let cases = [
        ("list_conversations", json!({})),
        ("search_conversations", json!({"query":"fixture_hidden"})),
        ("read_conversation", json!({"conversationId":2})),
        ("recall", json!({"query":"fixture_hidden"})),
        ("read_episode", json!({"id":"episode-10"})),
    ];
    for (name, args) in cases {
        for id in [-1, 0, 3, 4, 5, 6, 99] {
            assert!(tool(&db, name, &args, id).unwrap().is_err(), "{name} {id}");
        }
        let out = call(&db, name, args).unwrap();
        assert!(!out.to_string().contains("fixture_hidden "), "{name}");
        match name {
            "list_conversations" => assert_eq!(out["items"].as_array().unwrap().len(), 2),
            "read_conversation" => assert_eq!(out["messages"].as_array().unwrap().len(), 2),
            "search_conversations" => assert_eq!(out["items"], json!([])),
            "recall" => assert_eq!(out["candidates"], json!([])),
            _ => assert_eq!(out["summary"], "合成例子"),
        }
    }
    for id in 3..=7 {
        assert!(call(&db, "read_conversation", json!({"conversationId":id})).is_err())
    }
    for id in [
        "web:2:12:3",
        "web:3:20:0",
        "web:4:21:0",
        "web:5:22:0",
        "web:6:23:1",
    ] {
        assert!(call(&db, "read_episode", json!({"id":id})).is_err());
    }
}

#[test]
fn candidate_to_original_rechecks_source_and_both_tombstone_formats() {
    for mid in ["10", "web:2:10"] {
        let db = fixture();
        let r = call(&db, "recall", json!({"query":"合成，例子 例子"})).unwrap();
        let hit = &r["candidates"][0];
        assert_eq!(hit["preview"], "合成例子");
        assert!(hit.get("summary").is_none());
        let a = json!({"id":hit["id"]});
        let detail = call(&db, "read_episode", a.clone()).unwrap();
        let args = &detail["original"]["references"][0]["arguments"];
        let read = || call(&db, "read_conversation", args.clone());
        let exact = read().unwrap();
        assert_eq!(exact["exactMatch"]["status"], "matched");
        assert_eq!(exact["messages"][0]["messageId"], "web:2:10");
        assert!(exact["warning"].as_str().unwrap().contains("授权"));
        db.execute(
            "INSERT INTO source_message_revocations VALUES('conv:2',?,'now')",
            [mid],
        )
        .unwrap();
        assert_eq!(
            read().unwrap()["exactMatch"]["status"],
            "missing_or_unavailable"
        );
        assert!(call(&db, "read_episode", a.clone()).is_err());
        assert_eq!(
            call(&db, "search_conversations", json!({"query":"例子"})).unwrap()["items"],
            json!([])
        );
        assert_eq!(
            call(&db, "recall", json!({"query":"例子"})).unwrap()["candidates"],
            json!([])
        );
        db.execute(
            "UPDATE source_lifecycle SET revision=4 WHERE source='conv:2'",
            [],
        )
        .unwrap();
        assert!(read().is_err());
        assert!(call(&db, "read_episode", json!({"id":"episode-11"})).is_err());
    }
}

#[test]
fn checks_time_and_identity_before_disclosing() {
    let db = fixture();
    let bound = "1970-01-01T08:00:01+08:00";
    let r = call(&db, "recall", json!({"query":"合成","sourceBefore":bound})).unwrap();
    assert_eq!(r["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(r["candidates"][0]["preview"], "合成例子");
    assert!(
        call(
            &db,
            "read_episode",
            json!({"id":"episode-11","sourceBefore":bound})
        )
        .is_err()
    );
    let r = call(
        &db,
        "recall",
        json!({"query":"合成","summaryRecordedBefore":bound}),
    )
    .unwrap();
    assert_eq!(r["candidates"], json!([]));
    for t in [
        "2025-02-29T12:00:00Z",
        "2025-01-01T12:00:00",
        "2025-01-01T12:00:00.0000Z",
        "2025-01-01T12:00:00+14:01",
    ] {
        assert!(call(&db, "recall", json!({"query":"合成","sourceBefore":t})).is_err())
    }
    for args in [
        json!({"conversationId":2,"messageId":"10"}),
        json!({"conversationId":2,"expectedSourceRevision":3}),
        json!({"conversationId":2,"messageId":"10","limit":1,"expectedSourceRevision":3}),
        json!({"conversationId":2,"messageId":"web:3:10","expectedSourceRevision":3}),
        json!({"conversationId":2,"messageId":"010","expectedSourceRevision":3}),
        json!({"conversationId":2,"messageId":"10","expectedSourceRevision":2}),
        json!({"conversationId":2,"limit":51}),
        json!({"conversationId":2,"caller":1}),
    ] {
        assert!(call(&db, "read_conversation", args).is_err())
    }
    assert!(call(&db, "list_conversations", json!({"archived":true})).is_err());
    assert!(tool(&db, "unrelated", &json!({}), 1).is_none());
}

#[test]
fn privacy_precedes_clipping_and_keyword_matching() {
    let db = fixture();
    let unsafe_text = format!("leaked {} 令牌是示例", "x".repeat(3000));
    db.execute("UPDATE entries SET text=? WHERE id=10", [&unsafe_text])
        .unwrap();
    db.execute(
        "UPDATE conversations SET title=? WHERE id=2",
        [&unsafe_text],
    )
    .unwrap();
    for (name, args) in [
        ("read_conversation", json!({"conversationId":2})),
        ("list_conversations", json!({})),
        ("search_conversations", json!({"query":"leaked"})),
        ("recall", json!({"query":"leaked"})),
    ] {
        assert!(
            !call(&db, name, args)
                .unwrap()
                .to_string()
                .contains("leaked")
        );
    }
    assert!(privacy::sensitive(r#"{"t\u006fken":"sample"}"#));
    assert!(privacy::sensitive(
        r#"{"example":"\u9a8c\u8bc1\u7801 123456"}"#
    ));
}

#[test]
fn pagination_continues_past_scan_limit_and_filtered_rows() {
    let db = fixture();
    db.execute_batch(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<1000)
        INSERT INTO entries(conversation_id,kind,text,at) SELECT 2,'tool','合成',x FROM n;",
    )
    .unwrap();
    let r = call(&db, "search_conversations", json!({"query":"合成"})).unwrap();
    assert_eq!(r["scanned"], 1000);
    assert_eq!(r["items"], json!([]));
    let r = call(
        &db,
        "search_conversations",
        json!({"query":"合成","cursor":r["nextCursor"],"after":1000,"before":2000}),
    )
    .unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
    assert_eq!(r["items"][0]["messageId"], "web:2:10");
    let r = call(
        &db,
        "read_conversation",
        json!({"conversationId":2,"beforeEntryId":12,"limit":1}),
    )
    .unwrap();
    assert_eq!(r["messages"][0]["text"], "合成完成");
    assert_eq!(r["nextBeforeEntryId"], 11);
    let r = call(
        &db,
        "read_conversation",
        json!({"conversationId":2,"beforeEntryId":11}),
    )
    .unwrap();
    assert_eq!(r["messages"][0]["text"], "合成例子");
    assert_eq!(r["nextBeforeEntryId"], Value::Null);
}

#[test]
fn short_auto_title_does_not_bypass_full_message_privacy() {
    let db = fixture();
    db.execute_batch(
        "UPDATE conversations SET title='auto_title' WHERE id=2;
        UPDATE entries SET text='auto_title' || char(10) || '令牌是示例' WHERE id=10;",
    )
    .unwrap();
    let out = call(&db, "list_conversations", json!({"query":"auto_title"})).unwrap();
    assert_eq!(out["items"], json!([]));
    let out = call(&db, "recall", json!({"query":"auto_title"})).unwrap();
    assert_eq!(out["candidates"], json!([]));
}

#[test]
fn recall_clamps_limits_and_old_locators_do_not_bypass_channel_changes() {
    let db = fixture();
    let out = call(&db, "recall", json!({"query":"合成","limit":0})).unwrap();
    assert_eq!(out["candidates"].as_array().unwrap().len(), 1);
    let key = &out["candidates"][0]["id"];
    db.execute("UPDATE conversations SET channel='desktop' WHERE id=2", [])
        .unwrap();
    assert!(call(&db, "read_episode", json!({"id":key})).is_err());
    assert!(
        call(
            &db,
            "read_conversation",
            json!({"conversationId":2,"messageId":"web:2:11","expectedSourceRevision":3})
        )
        .is_err()
    );
}

#[test]
fn search_reaches_beyond_display_clip_and_cursor_resumes_without_duplicates() {
    let db = fixture();
    let long = format!("{}合成结尾", "长".repeat(2500));
    db.execute("UPDATE entries SET text=? WHERE id=10", [long])
        .unwrap();
    let first = call(
        &db,
        "search_conversations",
        json!({"query":"合成","limit":1}),
    )
    .unwrap();
    assert_eq!(first["items"][0]["messageId"], "web:2:11");
    let next = call(
        &db,
        "search_conversations",
        json!({"query":"合成","cursor":first["nextCursor"]}),
    )
    .unwrap();
    let hit = &next["items"][0];
    assert_eq!(hit["href"], "#chat/2/10");
    assert!(hit["snippet"].as_str().unwrap().ends_with("合成结尾"));
    let read = call(
        &db,
        "read_conversation",
        json!({"conversationId":2,"messageId":"10","expectedSourceRevision":hit["sourceRevision"]}),
    )
    .unwrap();
    assert_eq!(read["messages"][0]["messageId"], "10");
    assert_eq!(read["messages"][0]["truncated"], true);
    assert_eq!(
        read["messages"][0]["text"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        2000
    );
}
