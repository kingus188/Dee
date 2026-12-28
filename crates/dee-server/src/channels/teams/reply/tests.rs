use super::*;
use std::sync::{
    Mutex as Db,
    atomic::{AtomicUsize, Ordering},
};

fn body() -> Value {
    json!({"chatId":"19:chat@thread.v2","requestId":uuid::Uuid::new_v4().to_string(),
        "text":"收到。\n<script>literal</script>"})
}

fn setup(local: &Db<Connection>) -> Store<'_> {
    let store = Store {
        local,
        legacy: Path::new(""),
    };
    store.init().unwrap();
    store
}

async fn token() -> Option<String> {
    Some("synthetic".into())
}
async fn forbidden(_: String) -> Option<u16> {
    panic!("unexpected POST")
}

#[tokio::test]
async fn cancellation_during_post_survives_restart_as_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.sqlite");
    let input = body();
    {
        let local = Db::new(Connection::open(&path).unwrap());
        let store = setup(&local);
        let req = ReplyRequest::parse(&input).unwrap();
        let (started, wait) = tokio::sync::oneshot::channel();
        let attempt = req.once(&store, token(), |_| async move {
            started.send(()).unwrap();
            std::future::pending().await
        });
        tokio::select! {
            result = wait => result.unwrap(),
            _ = attempt => panic!("mock POST unexpectedly completed"),
        }
    }
    let local = Db::new(Connection::open(path).unwrap());
    let store = setup(&local);
    assert_eq!(
        submit(&store, &input, true, None).await.unwrap()["state"],
        "unknown"
    );
}

#[tokio::test]
async fn invalid_offline_and_unconfirmed_inputs_never_enter_graph() {
    let local = Db::new(Connection::open_in_memory().unwrap());
    let store = setup(&local);
    for (key, value) in [
        ("text", json!(" \n")),
        ("text", json!("中".repeat(5334))),
        ("chatId", json!("..")),
        ("chatId", json!("a/b")),
        ("requestId", json!("bad")),
        ("confirmed", json!(false)),
    ] {
        let mut input = body();
        input[key] = value;
        assert_eq!(submit(&store, &input, true, None).await.unwrap_err().0, 400);
    }
    assert_eq!(
        submit(&store, &body(), true, None).await.unwrap_err().0,
        503
    );
    assert_eq!(
        submit(&store, &body(), false, None).await.unwrap_err().0,
        503
    );
}

#[tokio::test]
async fn concurrent_claims_and_reopening_keep_one_plain_text_submission() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.sqlite");
    let input = body();
    let req = ReplyRequest::parse(&input).unwrap();
    let attempts = AtomicUsize::new(0);
    {
        let local = Db::new(Connection::open(&path).unwrap());
        let store = setup(&local);
        let send = |_| async {
            attempts.fetch_add(1, Ordering::SeqCst);
            assert_eq!(
                req.message(),
                json!({"body":{"contentType":"text","content":input["text"]}})
            );
            assert_eq!(
                req.url.as_str(),
                "https://graph.microsoft.com/v1.0/chats/19:chat@thread.v2/messages"
            );
            tokio::task::yield_now().await;
            Some(201)
        };
        let (a, b) = tokio::join!(
            req.once(&store, token(), send),
            req.once(&store, token(), send)
        );
        assert!(a.unwrap()["state"] == "sent" || b.unwrap()["state"] == "sent");
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }
    let local = Db::new(Connection::open(path).unwrap());
    let store = setup(&local);
    assert_eq!(
        submit(&store, &input, true, None).await.unwrap()["state"],
        "sent"
    );
    for field in ["chatId", "text"] {
        let mut changed = input.clone();
        changed[field] = json!("other");
        assert_eq!(
            submit(&store, &changed, true, None).await.unwrap_err().0,
            409
        );
    }
}

#[tokio::test]
async fn explicit_rejection_is_terminal_for_that_request_only() {
    let local = Db::new(Connection::open_in_memory().unwrap());
    let store = setup(&local);
    let input = body();
    let req = ReplyRequest::parse(&input).unwrap();
    assert_eq!(
        req.once(&store, async { None }, forbidden).await.unwrap()["state"],
        "rejected"
    );
    assert_eq!(
        req.once(&store, token(), forbidden).await.unwrap()["state"],
        "rejected"
    );
    let other = body();
    let req = ReplyRequest::parse(&other).unwrap();
    assert_eq!(
        req.once(&store, token(), |_| async { Some(201) })
            .await
            .unwrap()["state"],
        "sent"
    );
}

#[tokio::test]
async fn denied_and_restored_while_waiting_for_permission_cannot_send() {
    let local = Db::new(Connection::open_in_memory().unwrap());
    let store = setup(&local);
    let input = body();
    let req = ReplyRequest::parse(&input).unwrap();
    let result = req
        .once(
            &store,
            async {
                let db = store.lock().unwrap();
                access::deny(&db, req.chat).unwrap();
                assert_eq!(access::restore(&db, req.chat, 0).unwrap_err().0, 409);
                access::restore(&db, req.chat, 1).unwrap();
                Some("synthetic".into())
            },
            forbidden,
        )
        .await
        .unwrap();
    assert_eq!(result["state"], "rejected");
}

#[tokio::test]
async fn uncertain_results_and_interrupted_receipts_are_not_retried() {
    assert_eq!(outcome(Some(403)), "rejected");
    for status in [None, Some(408), Some(500), Some(302)] {
        let local = Db::new(Connection::open_in_memory().unwrap());
        let store = setup(&local);
        let input = body();
        let req = ReplyRequest::parse(&input).unwrap();
        let result = req
            .once(&store, token(), |_| async { status })
            .await
            .unwrap();
        assert_eq!(result["state"], "unknown");
        assert_eq!(req.once(&store, token(), forbidden).await.unwrap(), result);
        assert_eq!(
            submit(&store, &body(), true, None).await.unwrap()["state"],
            "unknown"
        );
    }
    let local = Db::new(Connection::open_in_memory().unwrap());
    let store = setup(&local);
    let input = body();
    let req = ReplyRequest::parse(&input).unwrap();
    store.lock().unwrap().execute_batch("CREATE TRIGGER fail_receipt BEFORE UPDATE ON teams_direct_replies BEGIN SELECT RAISE(ABORT,'test'); END").unwrap();
    assert!(
        req.once(&store, token(), |_| async { Some(201) })
            .await
            .is_err()
    );
    assert_eq!(
        submit(&store, &input, true, None).await.unwrap()["state"],
        "unknown"
    );
}

#[tokio::test]
async fn legacy_inflight_receipts_are_read_only_and_never_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.sqlite");
    let local = Db::new(Connection::open_in_memory().unwrap());
    let input = body();
    let req = ReplyRequest::parse(&input).unwrap();
    {
        let old = Db::new(Connection::open(&path).unwrap());
        let store = setup(&old);
        store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO teams_direct_replies VALUES(?,?,?,'sending','private')",
                [req.request, req.chat, &req.fingerprint],
            )
            .unwrap();
    }
    let store = Store {
        local: &local,
        legacy: &path,
    };
    let reply = submit(&store, &input, true, None).await.unwrap();
    assert_eq!(reply["state"], "unknown");
    assert!(!reply.to_string().contains("private"));
}

#[test]
fn access_and_message_revocations_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.sqlite");
    {
        let local = Db::new(Connection::open(&path).unwrap());
        let store = setup(&local);
        let db = store.lock().unwrap();
        access::deny(&db, "c").unwrap();
        access::withdraw(&db, "c", "m").unwrap();
    }
    let local = Db::new(Connection::open(path).unwrap());
    let store = setup(&local);
    let db = store.lock().unwrap();
    assert!(!messages::permitted(Some(&db), "c", None).unwrap());
    access::restore(&db, "c", 1).unwrap();
    assert!(messages::permitted(Some(&db), "c", None).unwrap());
    assert!(!messages::permitted(Some(&db), "c", Some("m")).unwrap());
}
