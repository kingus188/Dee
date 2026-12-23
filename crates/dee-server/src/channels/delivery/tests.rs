use super::*;
use std::sync::Mutex as Db;

fn key(n: usize) -> String {
    format!("teams-digest:{n:064x}")
}

struct Fixture {
    dir: tempfile::TempDir,
    old: Connection,
    local: Db<Connection>,
    path: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sqlite");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(r#"
            CREATE TABLE teams_notification_batches(id TEXT PRIMARY KEY,status TEXT,created_at INTEGER,
                message_ids TEXT,source_revisions TEXT,prompt TEXT,text TEXT);
            CREATE TABLE teams_messages(id TEXT PRIMARY KEY,chat_id TEXT,text TEXT,source_stale INTEGER);
            INSERT INTO teams_messages VALUES ('19:c:m','19:c','private [截图] [附件：a]',0);
            CREATE TABLE source_lifecycle(source TEXT PRIMARY KEY,revision INTEGER,revoked_at TEXT);
            INSERT INTO source_lifecycle VALUES('teams:19:c',3,NULL);
            CREATE TABLE teams_archive_meta(key TEXT PRIMARY KEY,value TEXT);
        "#).unwrap();
        old.execute(
            "INSERT INTO teams_archive_meta VALUES('owner',?)",
            [format!("{:x}", Sha256::digest("me"))],
        )
        .unwrap();
        old.execute(
            r#"INSERT INTO teams_notification_batches VALUES(?,'unknown',1,'["19:c:m"]',
            '[{"source":"teams:19:c","revision":3}]','private prompt','private digest')"#,
            [key(1)],
        )
        .unwrap();
        let f = Self {
            dir,
            old,
            local: Db::new(Connection::open_in_memory().unwrap()),
            path,
        };
        f.store().init().unwrap();
        f
    }
    fn store(&self) -> Store<'_> {
        Store {
            local: &self.local,
            legacy: &self.path,
        }
    }

    async fn run(&self, mut get: impl FnMut(Url) -> Read<Value>) -> Read<Value> {
        let store = self.store();
        let before = evidence::issue(&store, &key(1), None)?;
        recheck(&store, &key(1), before, &mut get).await
    }
}

impl<F: FnMut(Url) -> Read<Value>> Reader for F {
    async fn get(&mut self, url: Url) -> Read<Value> {
        self(url)
    }
}

#[test]
fn list_filters_orders_limits_and_does_not_expose_content() {
    let f = Fixture::new();
    let store = f.store();
    assert_eq!(
        evidence::list(&store, false).unwrap(),
        json!({"available":false,"truncated":false,"items":[
            {"id":key(1),"createdAt":1,"state":"unknown","sourceCount":1,"sourceStatus":"current","receipt":"unavailable"}
        ]})
    );
    f.old
        .execute(
            "INSERT INTO teams_notification_batches VALUES('hidden','sent',0,NULL,NULL,NULL,NULL)",
            [],
        )
        .unwrap();
    for n in (2..=101).rev() {
        f.old.execute("INSERT INTO teams_notification_batches SELECT ?,'sending',2,message_ids,NULL,prompt,text
                    FROM teams_notification_batches WHERE id=?", [key(n),key(1)]).unwrap();
    }
    let view = evidence::list(&store, true).unwrap();
    assert_eq!(view["truncated"], true);
    assert_eq!(view["items"].as_array().unwrap().len(), 100);
    assert_eq!(view["items"][99]["id"], key(100));
    assert_eq!(view["items"][1]["state"], "sending");
    assert_eq!(view["items"][1]["sourceStatus"], "invalidated");
    assert!(!view.to_string().contains("private"));
    assert!(matches!(
        evidence::issue(&store, &key(101), None),
        Err((409, _))
    ));
}

#[tokio::test]
async fn bad_input_offline_missing_and_old_schema_do_not_require_an_account() {
    let f = Fixture::new();
    let store = f.store();
    for id in [
        json!(null),
        json!(key(1).to_uppercase()),
        json!(key(1) + "/"),
        json!("../bad"),
    ] {
        assert_eq!(
            check(&store, &json!({"id":id}), None).await.unwrap_err().0,
            400
        );
    }
    let input = json!({"id":key(1)});
    let offline = check(&store, &input, None).await.unwrap_err();
    assert_eq!(offline.0, 503);
    assert!(offline.1["error"].as_str().unwrap().contains("未重新发送"));
    let missing = f.dir.path().join("missing");
    let empty = Store {
        legacy: &missing,
        ..store
    };
    assert_eq!(evidence::list(&empty, false).unwrap()["items"], json!([]));
    assert!(!missing.exists());
    assert_eq!(
        check(&empty, &input, Some(&missing)).await.unwrap_err().0,
        409
    );
    f.old
        .execute_batch("ALTER TABLE teams_notification_batches DROP COLUMN source_revisions")
        .unwrap();
    let result = check(&store, &input, Some(&missing)).await.unwrap();
    assert_eq!(result["sourceCheck"], "invalidated");
    assert_eq!(result["deliveryCheck"], "unconfirmed");
}

fn original() -> Value {
    json!({"id":"m","chatId":"19:c","body":{"contentType":"html","content":"<p>private</p><img src='never'>"},
        "attachments":[{"name":"a"}]})
}

#[tokio::test]
async fn only_exact_source_is_checked_and_delivery_stays_unknown() {
    let f = Fixture::new();
    for (msg, expected) in [
        (original(), "verified"),
        (json!({"id":"m","body":{"content":"edited"}}), "invalidated"),
        (json!({"id":"m","deletedDateTime":"today"}), "invalidated"),
        (
            json!({"id":"m","chatId":"other","body":{"content":"private"}}),
            "invalidated",
        ),
    ] {
        let mut reads = vec![];
        let result = f
            .run(|url| {
                reads.push(url.to_string());
                if reads.len() == 1 {
                    Ok(json!({"id":"me"}))
                } else {
                    Ok(msg.clone())
                }
            })
            .await
            .unwrap();
        assert_eq!(
            reads,
            [
                format!("{GRAPH}/me?$select=id"),
                format!("{GRAPH}/chats/19:c/messages/m")
            ]
        );
        assert_eq!(result["sourceCheck"], expected);
        assert_eq!(result["deliveryCheck"], "unconfirmed");
        assert_eq!(result["item"]["state"], "unknown");
        assert_eq!(result["item"]["receipt"], "unavailable");
        assert!(!result.to_string().contains("private"));
    }
    assert_eq!(
        f.old
            .query_row("SELECT status FROM teams_notification_batches", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
        "unknown"
    );
}

#[tokio::test]
async fn wrong_owner_malformed_data_and_provider_failure_never_verify_or_leak() {
    let f = Fixture::new();
    for response in [
        Ok(json!({"id":"other"})),
        Ok(json!({"id":"m"})),
        Err(error(403, "private")),
    ] {
        let result = f
            .run(|url| {
                if url.path() == "/v1.0/me" {
                    Ok(json!({"id":"me"}))
                } else {
                    response.clone()
                }
            })
            .await;
        assert_eq!(result.unwrap_err(), incomplete());
    }
    let result = f
        .run(|url| {
            assert_eq!(url.path(), "/v1.0/me");
            Ok(json!({"id":"other"}))
        })
        .await;
    assert_eq!(result.unwrap_err(), incomplete());
}

#[tokio::test]
async fn revocation_or_resolution_during_read_prevents_verification() {
    let f = Fixture::new();
    let result = f
        .run(|url| {
            if url.path() == "/v1.0/me" {
                return Ok(json!({"id":"me"}));
            }
            access::withdraw(&f.local.lock().unwrap(), "19:c", "m").unwrap();
            Ok(original())
        })
        .await
        .unwrap();
    assert_eq!(result["sourceCheck"], "invalidated");
    assert_eq!(result["item"]["sourceStatus"], "invalidated");
    let result = check(&f.store(), &json!({"id":key(1)}), Some(Path::new("")))
        .await
        .unwrap();
    assert_eq!(result["sourceCheck"], "invalidated");

    let f = Fixture::new();
    let result = f
        .run(|url| {
            if url.path() == "/v1.0/me" {
                return Ok(json!({"id":"me"}));
            }
            f.old
                .execute("UPDATE teams_notification_batches SET status='sent'", [])
                .unwrap();
            Ok(original())
        })
        .await;
    assert_eq!(result.unwrap_err().0, 409);
}

#[tokio::test]
async fn every_source_must_match_and_stale_batches_skip_remote_reads() {
    let f = Fixture::new();
    f.old.execute_batch(r#"
        INSERT INTO teams_messages VALUES('d:n','d','old',0);
        UPDATE teams_notification_batches SET message_ids='["19:c:m","d:n"]',
            source_revisions='[{"source":"teams:19:c","revision":3},{"source":"teams:d","revision":0}]';
    "#).unwrap();
    let mut count = 0;
    let result = f
        .run(|url| {
            count += 1;
            match url.path() {
                "/v1.0/me" => Ok(json!({"id":"me"})),
                "/v1.0/chats/19:c/messages/m" => Ok(original()),
                "/v1.0/chats/d/messages/n" => Ok(json!({"id":"n","body":{"content":"changed"}})),
                _ => panic!("unexpected lookup"),
            }
        })
        .await
        .unwrap();
    assert_eq!(count, 3);
    assert_eq!(result["sourceCheck"], "invalidated");
    assert_eq!(result["deliveryCheck"], "unconfirmed");
    for mutation in [
        "UPDATE teams_messages SET source_stale=1 WHERE id='d:n'",
        "UPDATE teams_messages SET source_stale=0; UPDATE source_lifecycle SET revision=4",
        "UPDATE source_lifecycle SET revision=3, revoked_at='today'",
        "UPDATE source_lifecycle SET revoked_at=NULL; DELETE FROM teams_messages WHERE id='d:n'",
    ] {
        f.old.execute_batch(mutation).unwrap();
        let result = check(&f.store(), &json!({"id":key(1)}), Some(Path::new("")))
            .await
            .unwrap();
        assert_eq!(result["sourceCheck"], "invalidated");
    }
}

#[tokio::test]
async fn rust_and_legacy_issues_share_a_redacted_list_and_recheck_without_retry() {
    let f = Fixture::new();
    let store = f.store();
    let batch = key(2);
    {
        let db = store.lock().unwrap();
        db.execute_batch(r#"
            CREATE TABLE teams_notification_batches(id,status,created_at,message_ids,source_revisions);
            CREATE TABLE teams_notification_members(message_id,chat_id,text);
            INSERT INTO teams_notification_members VALUES('19:c:m','19:c','private [截图] [附件：a]');
            INSERT INTO source_lifecycle VALUES('teams:19:c',2,NULL);
        "#).unwrap();
        db.execute(r#"INSERT INTO teams_notification_batches VALUES(?,'unknown',0,'["19:c:m"]','[{"source":"teams:19:c","revision":2,"legacy":3}]')"#,[&batch]).unwrap();
    }
    let list = evidence::list(&store, true).unwrap();
    assert_eq!(list["items"][0]["id"], batch);
    assert_eq!(list["items"][0]["sourceStatus"], "current");
    assert_eq!(list["items"][1]["sourceStatus"], "invalidated");
    assert!(!list.to_string().contains("private"));
    let before = evidence::issue(&store, &batch, None).unwrap();
    let out = recheck(&store, &batch, before, &mut |url: Url| {
        if url.path().ends_with("/me") {
            Ok(json!({"id":"me"}))
        } else {
            Ok(original())
        }
    })
    .await
    .unwrap();
    assert_eq!(out["sourceCheck"], "verified");
    assert_eq!(out["deliveryCheck"], "unconfirmed");
    access::withdraw(&store.lock().unwrap(), "19:c", "m").unwrap();
    assert_eq!(
        evidence::list(&store, false).unwrap()["items"][0]["sourceStatus"],
        "invalidated"
    );
}
