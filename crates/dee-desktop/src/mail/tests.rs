use super::*;
use axum::{
    Json, Router,
    http::HeaderMap,
    response::{IntoResponse, Redirect},
    routing::post,
};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

fn batch(token: &str) -> Value {
    json!({
        "latest": 2,
        "items":[
            {"sequence":1, "message":{"importance":"high","address":"sender@example.com","subject":"重要"}},
            {"sequence":2, "message":{"sender":"ordinary"}}
        ],
        "delivery":{"id":"digest","token":token,"leaseUntil":9_000_000_000_000_u64},
        "total":100,"urgent":true,"cursor":2
    })
}

#[test]
fn previews_prefer_last_urgent_and_fall_back_to_last_message() {
    let mut data = batch("one");
    let preview = |v: &Value| Notice::parse(v).unwrap().unwrap().preview.unwrap();
    assert_eq!(
        preview(&data),
        (
            "Outlook · 100 封新邮件（含重要邮件）".into(),
            "sender@example.com：重要".into()
        )
    );
    data["items"][1]["message"]["importance"] = json!("high");
    data["total"] = json!(1);
    assert_eq!(
        preview(&data),
        ("Outlook 重要邮件".into(), "ordinary：（无主题）".into())
    );
    data["urgent"] = json!(false);
    data["items"] = json!([{"sequence":2,"message":{}}]);
    assert_eq!(
        preview(&data),
        ("Outlook 新邮件".into(), "未知发件人：（无主题）".into())
    );
    assert!(
        Notice::parse(&json!({"latest":0,"items":[]}))
            .unwrap()
            .is_none()
    );
}

#[test]
fn invalid_batches_are_never_deliveries() {
    for (field, invalid) in [
        ("latest", json!(-1)),
        ("latest", json!(9_007_199_254_740_992_u64)),
        ("cursor", json!(1.5)),
        ("urgent", json!("true")),
        ("total", Value::Null),
        ("items", json!([{"sequence":1,"message":false}])),
        ("items", json!([{"sequence":-1,"message":{}}])),
        ("delivery", json!({"id":"x","token":"","leaseUntil":10})),
        ("delivery", json!({"id":"x","token":"t","leaseUntil":"10"})),
    ] {
        let mut data = batch("one");
        data[field] = invalid;
        assert!(Notice::parse(&data).is_err(), "{field}");
    }
    let mut data = batch("one");
    data.as_object_mut().unwrap().remove("delivery");
    assert!(Notice::parse(&data).is_err());
}

fn cookie() -> Cookie<'static> {
    Cookie::build(("__Host-pi-durable-session", "123.abc-_"))
        .http_only(true)
        .secure(true)
        .domain("example.test")
        .path("/")
        .build()
}

#[test]
fn session_is_host_only_secure_and_private() {
    let root = Url::parse("https://example.test").unwrap();
    let value = session_cookie(&root, vec![cookie()]).unwrap().unwrap();
    assert!(value.is_sensitive());
    assert_eq!(value, "__Host-pi-durable-session=123.abc-_");
    assert_eq!(
        session_cookie(&root, vec![cookie(), cookie()]),
        Err(Authorization)
    );
    let mut item = cookie();
    item.set_value("a; extra=b");
    assert_eq!(session_cookie(&root, vec![item]), Err(Authorization));
    for url in ["https://other.example.test", "http://example.test"] {
        assert!(
            session_cookie(&Url::parse(url).unwrap(), vec![cookie()])
                .unwrap()
                .is_none()
        );
    }
    let mut insecure = cookie();
    insecure.set_secure(false);
    let mut public = cookie();
    public.set_http_only(false);
    let mut unrelated = cookie();
    unrelated.set_name("analytics");
    assert!(
        session_cookie(&root, vec![public, insecure, unrelated])
            .unwrap()
            .is_none()
    );
}

async fn server(router: Router) -> Inbox {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Inbox::new(url).unwrap()
}

#[tokio::test]
async fn lost_ack_is_retried_before_reclaiming_without_another_toast() {
    let trace = Arc::new(Mutex::new(Vec::new()));
    let log = trace.clone();
    let handler = move |headers: HeaderMap, Json(body): Json<Value>| {
        let mut requests = log.lock().unwrap();
        requests.push((headers, body));
        let result = match requests.len() {
            1 => batch("first"),
            2 => json!({"acknowledged":"invalid"}),
            3 => json!({"acknowledged":false}),
            4 => batch("second"),
            _ => json!({"acknowledged":true}),
        };
        async move { Json(result) }
    };
    let mut inbox = server(
        Router::new()
            .route(CLAIM, post(handler.clone()))
            .route(ACK, post(handler)),
    )
    .await;
    let mut shown = 0;
    let mut show = async |_: String, _: String| {
        shown += 1;
        Ok(())
    };
    let cookie = HeaderValue::from_static("fixture=demo");
    assert_eq!(inbox.poll(Some(&cookie), &mut show).await, Err(Unavailable));
    inbox.poll(Some(&cookie), &mut show).await.unwrap();
    assert_eq!(shown, 1);
    let requests = trace.lock().unwrap();
    assert_eq!(requests.len(), 5);
    for (headers, body) in requests.iter() {
        assert_eq!(headers[COOKIE], cookie);
        assert_eq!(body["clientId"], inbox.client_id);
        assert!(!headers.contains_key("authorization"));
    }
    assert_eq!(requests[1].1["id"], "digest");
    assert_eq!(requests[1].1["token"], "first");
    assert_eq!(requests[2].1, requests[1].1);
    assert_eq!(requests[4].1["token"], "second");
}

#[tokio::test]
async fn expired_failed_or_cancelled_display_never_acknowledges() {
    let mut data = batch("one");
    data["delivery"]["leaseUntil"] = json!(1);
    let mut stale = server(Router::new().route(CLAIM, post(|| async move { Json(data) }))).await;
    stale
        .poll(None, async |_, _| panic!("expired"))
        .await
        .unwrap();
    let mut live = server(Router::new().route(CLAIM, post(|| async { Json(batch("two")) }))).await;
    assert_eq!(
        live.poll(None, async |_, _| Err(Presentation)).await,
        Err(Presentation)
    );
    let (started, ready) = oneshot::channel();
    tokio::select! {
        result = live.poll(None, async |_, _| {
            started.send(()).unwrap();
            std::future::pending().await
        }) => panic!("unexpected completion: {result:?}"),
        _ = ready => {}
    }
    assert!(live.displayed.is_empty() && live.pending.is_none());
}

#[tokio::test]
async fn interrupted_ack_reuses_the_original_lease_and_skips_a_second_display() {
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = attempts.clone();
    let (started, mut waiting) = tokio::sync::mpsc::channel(1);
    let mut inbox = server(
        Router::new()
            .route(CLAIM, post(|| async { Json(batch("original")) }))
            .route(
                ACK,
                post(move |Json(data): Json<Value>| {
                    let index = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let started = started.clone();
                    async move {
                        assert_eq!(data["token"], "original");
                        if index == 0 {
                            started.send(()).await.unwrap();
                            std::future::pending::<()>().await;
                        }
                        Json(json!({"acknowledged":true}))
                    }
                }),
            ),
    )
    .await;
    tokio::select! {
        result = inbox.poll(None, async |_, _| Ok(())) => panic!("unexpected completion: {result:?}"),
        _ = waiting.recv() => {}
    }
    assert!(inbox.pending.is_some());
    inbox
        .poll(None, async |_, _| panic!("duplicate display"))
        .await
        .unwrap();
    assert!(inbox.pending.is_none());
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[tokio::test]
async fn http_failures_and_redirects_are_not_accepted() {
    for (status, error) in [
        (StatusCode::UNAUTHORIZED, Authorization),
        (StatusCode::FORBIDDEN, Authorization),
        (StatusCode::SERVICE_UNAVAILABLE, Unavailable),
        (StatusCode::TEMPORARY_REDIRECT, Unavailable),
        (StatusCode::OK, Unavailable),
    ] {
        let mut inbox = server(
            Router::new()
                .route(
                    CLAIM,
                    post(move || async move {
                        if status.is_redirection() {
                            Redirect::temporary("/other").into_response()
                        } else {
                            (status, "not json").into_response()
                        }
                    }),
                )
                .route(
                    "/other",
                    post(|| async { Json(json!({"latest":0,"items":[]})) }),
                ),
        )
        .await;
        assert_eq!(
            inbox
                .poll(None, async |_, _| panic!("unexpected display"))
                .await,
            Err(error)
        );
    }
}
