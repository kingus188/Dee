use super::*;
use axum::{
    Json, Router,
    routing::{get, post},
};
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn never_send_a_peer_token_to_a_normalized_non_peer_route() {
    let dir = tempfile::tempdir().unwrap();
    let root = Url::parse("https://example.test").unwrap();
    let peer = Peer::open(dir.path(), root, Uuid::new_v4().to_string()).unwrap();
    for path in ["../info", "%2e%2e/mail/delivery", "../../"] {
        assert_eq!(peer.request(path, None).await, Err(INVALID));
    }
}

#[tokio::test]
async fn server_reply_waits_for_source_and_resumes_once() {
    let dir = tempfile::tempdir().unwrap();
    let agent = super::super::tests::fixture(dir.path());
    let root = dir
        .path()
        .canonicalize()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let open = || Peer::open(dir.path(), endpoint.clone(), Uuid::new_v4().to_string()).unwrap();
    let peer = open();
    let router = Router::new()
        .route(
            "/api/peers/sessions",
            get(|| async { Json(json!({"items":[{"agent":"pi","sessionId":"pi-1"}]})) }),
        )
        .route(
            "/api/peers/messages",
            post(|Json(mut v): Json<Value>| async move {
                v["status"] = json!("queued");
                Json(json!({"item":v}))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    assert_eq!(
        peer.sessions("server", None).await.unwrap()[0]["sessionId"],
        "pi-1"
    );
    {
        let mut a = agent.lock().unwrap();
        a.store.select("codex".into(), root.clone(), true).unwrap();
        a.store.begin("origin", "query").unwrap();
        a.store
            .finish(
                "done",
                Some((
                    "01234567-1234-4234-9234-0123456789ab".into(),
                    "initial".into(),
                )),
            )
            .unwrap();
    }
    let source = peer.current(&agent).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = json!({"id":id,"target":"server","targetSession":{"agent":"pi","sessionId":"pi-1"},"task":"one"});
    let mut item = peer.submit(&source, &args).await.unwrap();
    args["task"] = json!("different");
    assert!(peer.submit(&source, &args).await.is_err());
    assert!(peer.status(&Value::Null, &id, true).await.is_err());
    item["status"] = json!("done");
    item["result"] = json!("external reply");
    agent
        .lock()
        .unwrap()
        .store
        .select("claude".into(), root.clone(), true)
        .unwrap();
    peer.deliver(&agent, &mut item).unwrap();
    assert!(item["deliveryError"].is_string());
    {
        let mut a = agent.lock().unwrap();
        assert_eq!(a.store.active().agent, "claude");
        assert!(a.store.active().messages.is_empty());
        a.store.select("codex".into(), root, false).unwrap();
    }
    peer.deliver(&agent, &mut item).unwrap();
    timeout(Duration::from_secs(5), async {
        while agent.lock().unwrap().run.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(peer);
    open().deliver(&agent, &mut item).unwrap();
    assert_eq!(item["resultDelivered"], true);
    let a = agent.lock().unwrap();
    let s = a.store.active();
    assert_eq!(s.status, "done");
    assert_eq!(s.messages.len(), 4);
    assert_eq!(s.messages[2].0, format!("user:peer-result-{id}"));
    assert_eq!(s.messages[3].1, "答复\n第2行");
}

#[tokio::test]
async fn only_approved_work_runs_once_and_lost_receipt_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let agent = super::super::tests::fixture(dir.path());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let open =
        || Arc::new(Peer::open(dir.path(), root.clone(), Uuid::new_v4().to_string()).unwrap());
    let peer = open();
    let id = Uuid::new_v4().to_string();
    let job = json!({"id":id,"task":"approved request","source":"server","target":peer.node,"status":"queued"});
    let digest = peer_digest(&job);
    let auth = json!({"authority":{"id":id,"revision":1,"payloadDigest":digest,"expiresAt":9000000000000i64}});
    let jobs = json!({"items":[job]});
    let count = Arc::new(AtomicUsize::new(0));
    let submitted = count.clone();
    let router = Router::new()
        .route("/api/peers/tasks", get(move || async move { Json(jobs) }))
        .route(
            "/api/peers/tasks/{id}/authority",
            get(move || async move { Json(auth) }),
        )
        .route(
            "/api/peers/tasks/{id}/complete",
            post(move |Json(body): Json<Value>| async move {
                assert_eq!(body["status"], "done");
                assert_eq!(body["result"], "答复\n第2行");
                let n = submitted.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE);
                }
                Ok(Json(json!({"item":body})))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    peer.poll(&agent).await.unwrap();
    let approve = format!("peerApprove\n{id}\n{digest}");
    assert_eq!(
        peer.action(&agent, &format!("{approve}x"))
            .await
            .unwrap_err(),
        EXPIRED
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    peer.action(&agent, &approve).await.unwrap();
    assert!(peer.action(&agent, &approve).await.is_err());
    timeout(Duration::from_secs(10), async {
        loop {
            if peer.poll(&agent).await == Err(NETWORK) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    drop(peer);
    let peer = open();
    peer.poll(&agent).await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert_eq!(peer.snapshot.lock().unwrap()["jobs"][0]["status"], "done");
    assert!(peer.action(&agent, &approve).await.is_err());
}

#[test]
fn interruption_does_not_replay_and_receipts_are_bound_to_server() {
    let dir = tempfile::tempdir().unwrap();
    let open = |port| {
        Peer::open(
            dir.path(),
            Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(),
            String::new(),
        )
        .unwrap()
    };
    let j = json!({"id":Uuid::new_v4().to_string(),"task":"check"});
    let peer = open(9000);
    peer.record(&j, "running", "").unwrap();
    drop(peer);
    let peer = open(9000);
    assert!(peer.record(&j, "running", "").is_err());
    assert_eq!(
        peer.db
            .lock()
            .unwrap()
            .query_row("SELECT result FROM receipts", [], |r| r.get::<_, String>(0))
            .unwrap(),
        FAILED
    );
    assert_ne!(peer.node, open(9001).node);
}
