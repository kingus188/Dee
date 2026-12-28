use super::*;
use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Mutex};
use tempfile::TempDir;

struct Call {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Value,
}

struct Mock {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    replies: Arc<Mutex<VecDeque<(u16, String)>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Mock {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(VecDeque::new()));
        let seen = calls.clone();
        let queue = replies.clone();
        let mock = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let body = if body.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(&body).unwrap()
                };
                seen.lock().unwrap().push(Call {
                    method,
                    uri,
                    headers,
                    body,
                });
                let (status, body) = queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected HTTP request");
                async move { (StatusCode::from_u16(status).unwrap(), body) }
            },
        );
        let task = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        Self {
            base,
            calls,
            replies,
            task,
        }
    }
    fn reply(&self, code: u16, data: Value) {
        self.replies
            .lock()
            .unwrap()
            .push_back((code, data.to_string()));
    }
    fn config(&self, dir: &TempDir) -> Config {
        let mut cfg = config();
        cfg.state_dir = dir.path().into();
        cfg.bindings[0].webhook.url = format!("{}/channels/wechat/incoming", self.base);
        cfg
    }
    fn initialize(&self, dir: &TempDir) {
        let path = dir.path().join("primary");
        let store = state::Store::open(path.clone()).unwrap();
        fs::write(
            path.join("session.json"),
            json!({"base_url":self.base,"bot_token":"test-bot",
          "ilink_bot_id":"bot-primary","ilink_user_id":"owner","created_at":"2026-01-01T00:00:00Z"})
            .to_string(),
        )
        .unwrap();
        fs::write(path.join("cursor"), "legacy").unwrap();
        store.context("owner", Some("old-context")).unwrap();
    }
    fn app(&self, dir: &TempDir) -> Arc<api::App> {
        Arc::new(
            api::App::open(
                self.config(dir),
                client().unwrap(),
                "send-test".into(),
                "hook-test".into(),
            )
            .unwrap(),
        )
    }
    async fn run(&self, dir: &TempDir) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = api::router(self.app(dir));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Server { url, task }
    }
}

fn config() -> Config {
    Config::parse(include_bytes!("../../../deploy/wechat/config.json")).unwrap()
}

struct Server {
    url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Server {
    fn send(&self, id: &str, text: &str) -> reqwest::RequestBuilder {
        client()
            .unwrap()
            .post(format!("{}/v1/send", self.url))
            .bearer_auth("send-test")
            .header("X-Pi-Event-ID", id)
            .json(&json!({"binding":"primary","to":"owner","text":text}))
    }
    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
        tokio::task::yield_now().await;
    }
}

#[test]
fn config_and_state_fail_closed() {
    let raw = include_str!("../../../deploy/wechat/config.json");
    for bad in [
        raw.replace("primary", "../outside"),
        raw.replace("127.0.0.1", "0.0.0.0"),
        raw.replace("http://127.0.0.1", "https://example.invalid"),
        raw.replace("env:WECHAT_SEND_TOKEN", "plaintext"),
    ] {
        assert!(Config::parse(bad.as_bytes()).is_err());
    }
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("one");
    let store = state::Store::open(path.clone()).unwrap();
    assert!(state::Store::open(path.clone()).is_err());
    fs::write(path.join("context_tokens.json"), "{").unwrap();
    assert!(store.context("user", Some("next")).is_err());
    assert_eq!(fs::read(path.join("context_tokens.json")).unwrap(), b"{");
    for host in [
        "https://ilinkai.weixin.qq.com.evil.invalid",
        "http://ilinkai.weixin.qq.com",
        "https://fake.invalid@ilinkai.weixin.qq.com",
        "https://127.0.0.1",
    ] {
        fs::write(path.join("session.json"),json!({"base_url":host,"bot_token":"mock","ilink_bot_id":"bot","ilink_user_id":"owner"}).to_string()).unwrap();
        assert!(state::session(&path).is_err());
    }
}

#[tokio::test]
async fn expired_qr_is_bounded_and_redirects_are_checked() {
    let mock = Mock::start().await;
    let qr = json!({"qrcode":"test-id","qrcode_img_content":"test-link"});
    for _ in 0..3 {
        mock.reply(200, qr.clone());
        mock.reply(200, json!({"status":"expired"}));
    }
    let http = client().unwrap();
    assert!(matches!(
        ilink::login(&http, &mock.base, |_| Ok(())).await,
        Err("QR login expired")
    ));
    mock.reply(200, qr);
    mock.reply(
        200,
        json!({"status":"scaned_but_redirect","redirect_host":"attacker.invalid"}),
    );
    assert!(matches!(
        ilink::login(&http, &mock.base, |_| Ok(())).await,
        Err("untrusted iLink host")
    ));
    assert_eq!(mock.calls.lock().unwrap().len(), 8);
}

#[tokio::test]
async fn login_post_refresh_redirect_and_legacy_state() {
    let mock = Mock::start().await;
    let dir = TempDir::new().unwrap();
    mock.initialize(&dir);
    let path = dir.path().join("primary");
    let store = state::Store::open(path.clone()).unwrap();
    store.expire().unwrap();
    mock.reply(200, json!({"qrcode":"q1","qrcode_img_content":"link-1"}));
    mock.reply(200, json!({"status":"expired"}));
    mock.reply(200, json!({"qrcode":"q+2&","qrcode_img_content":"link-2"}));
    mock.reply(
        200,
        json!({"status":"scaned_but_redirect","redirect_host":mock.base}),
    );
    mock.reply(
        200,
        json!({"status":"confirmed","baseurl":mock.base,"bot_token":"fresh",
        "ilink_bot_id":"bot-primary","ilink_user_id":"owner"}),
    );
    let mut shown = Vec::new();
    let mut logged = ilink::login(&client().unwrap(), &mock.base, |s| {
        shown.push(s.to_owned());
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(shown, ["link-1", "link-2"]);
    store.login(&logged).unwrap();
    logged.ilink_user_id = "other".into();
    assert!(store.login(&logged).is_err());
    assert_eq!(
        state::session(&path).unwrap().unwrap().ilink_user_id,
        "owner"
    );
    assert_eq!(store.cursor().unwrap(), "legacy");
    assert!(!path.join("expired").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for f in ["session.json", "context_tokens.json"] {
            assert_eq!(
                fs::metadata(path.join(f)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    let calls = mock.calls.lock().unwrap();
    assert_eq!(calls[0].method, Method::POST);
    assert_eq!(calls[0].uri, "/ilink/bot/get_bot_qrcode?bot_type=3");
    assert_eq!(calls[0].headers["authorizationtype"], "ilink_bot_token");
    assert_eq!(calls[0].body, json!({"local_token_list":[]}));
    assert_eq!(calls[4].method, Method::GET);
    assert_eq!(calls[4].uri, "/ilink/bot/get_qrcode_status?qrcode=q%2B2%26");
    assert!(
        calls
            .iter()
            .all(|c| !c.headers.contains_key("authorization"))
    );
}

#[tokio::test]
async fn partial_batch_replay_after_restart_without_quote_or_token_leak() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mock = Mock::start().await;
    let dir = TempDir::new().unwrap();
    mock.initialize(&dir);
    let batch = json!({"ret":0,"longpolling_timeout_ms":42000,"get_updates_buf":"next","msgs":[
        {"message_id":1,"from_user_id":"stranger","context_token":"blocked"},
        {"message_id":9223372036854775807u64,"from_user_id":"owner","context_token":"fresh-context","item_list":[
            {"type":1,"text_item":{"text":"好的"},"ref_msg":{"title":"草稿","message_item":{"type":1,"text_item":{"text":"确认发送"}}}},
            {"type":1,"text_item":{"text":"下一行"},"ref_msg":{"title":"不要覆盖前一条引用"}},{"type":3,"voice_item":{"text":"转写"}},
            {"type":2,"image_item":{"media":{"aes_key":"private"}}},{"type":4},{"type":5},{"type":3}]},
        {"message_id":"2","from_user_id":"owner","item_list":[{"type":1,"text_item":{"text":"重试"},"ref_msg":{"title":"长".repeat(700)}}]}
    ]});
    let mut timeout = Duration::from_secs(35);
    {
        let app = mock.app(&dir);
        let bot = &app.bots["primary"];
        mock.reply(200, batch.clone());
        mock.reply(202, json!({}));
        mock.reply(503, json!({}));
        assert!(incoming::batch(bot, &mut timeout).await.is_err());
        assert_eq!(bot.store.cursor().unwrap(), "legacy");
        assert_eq!(bot.store.context("stranger", None).unwrap(), None);
    }
    let app = mock.app(&dir);
    let bot = &app.bots["primary"];
    assert_eq!(
        bot.store.context("owner", None).unwrap().as_deref(),
        Some("fresh-context")
    );
    mock.reply(200, batch);
    mock.reply(204, json!(null));
    incoming::batch(bot, &mut timeout).await.unwrap();
    assert_eq!(timeout, Duration::from_secs(42));
    assert_eq!(bot.store.cursor().unwrap(), "next");
    for err in [
        json!({"errcode":1,"get_updates_buf":"bad"}),
        json!({"ret":-14,"get_updates_buf":"bad"}),
    ] {
        mock.reply(200, err);
        assert!(incoming::batch(bot, &mut timeout).await.is_err());
        assert_eq!(bot.store.cursor().unwrap(), "next");
    }
    assert!(bot.store.path.join("expired").exists());
    let calls = mock.calls.lock().unwrap();
    assert_eq!(calls.len(), 7);
    for c in [&calls[0], &calls[3]] {
        assert_eq!(c.uri, "/ilink/bot/getupdates");
        assert_eq!(
            c.body,
            json!({"base_info":{"channel_version":"2.1.7"},"get_updates_buf":"legacy"})
        );
        assert_eq!(c.headers["authorization"], "Bearer test-bot");
        assert_eq!(c.headers["ilink-app-clientversion"], "131335");
        assert_eq!(c.headers["ilink-app-id"], "bot");
        String::from_utf8(STANDARD.decode(&c.headers["x-wechat-uin"]).unwrap())
            .unwrap()
            .parse::<u32>()
            .unwrap();
    }
    let hook = &calls[1];
    assert_eq!(hook.uri, "/channels/wechat/incoming");
    assert_eq!(hook.headers["authorization"], "Bearer hook-test");
    assert_eq!(
        hook.body,
        json!({"binding":"primary","message_id":"9223372036854775807","from_wxid":"owner",
        "to_bot_id":"bot-primary","create_time":0,"text":"好的\n下一行","quote":"草稿 | 确认发送","voice_text":"转写",
        "media":[{"type":"image"},{"type":"file"},{"type":"video"},{"type":"voice"}],"has_context_token":true})
    );
    assert_eq!(calls[2].body, calls[4].body);
    assert_eq!(
        calls[4].body["quote"].as_str().unwrap().chars().count(),
        501
    );
    assert_eq!(calls[5].body["get_updates_buf"], "next");
}

#[tokio::test]
async fn local_auth_status_and_errors() {
    let mock = Mock::start().await;
    let dir = TempDir::new().unwrap();
    mock.initialize(&dir);
    let server = mock.run(&dir).await;
    let http = client().unwrap();
    let url = format!("{}/v1/status", server.url);
    assert_eq!(
        http.get(format!("{}/healthz", server.url))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "ok\n"
    );
    assert_eq!(http.get(&url).send().await.unwrap().status(), 401);
    let status = http
        .get(url)
        .bearer_auth("send-test")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(status["bindings"][0]["logged_in"], true);
    assert_eq!(status["bindings"][0]["bot_id"], "bot-…");
    assert!(!status.to_string().contains("test-bot"));
    let send = format!("{}/v1/send", server.url);
    assert_eq!(
        http.post(&send)
            .bearer_auth("wrong")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        server
            .send("test", "x")
            .header("Authorization", "Bearer send-test")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    for (body, code) in [
        (json!({"binding":"primary","to":"stranger","text":"x"}), 403),
        (json!({"binding":"unknown","to":"owner","text":"x"}), 404),
        (
            json!({"binding":"primary","to":"owner","text":"x","file":"/x"}),
            400,
        ),
        (json!({"binding":"primary","to":"owner","text":""}), 400),
    ] {
        assert_eq!(
            http.post(&send)
                .bearer_auth("send-test")
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            code
        );
    }
    let path = dir.path().join("primary");
    fs::remove_file(path.join("context_tokens.json")).unwrap();
    assert_eq!(server.send("a", "x").send().await.unwrap().status(), 409);
    assert!(mock.calls.lock().unwrap().is_empty());
    fs::write(path.join("context_tokens.json"), r#"{"owner":"refreshed"}"#).unwrap();
    let payload = json!({"binding":"primary","to":"owner","text":"same"});
    for code in [0, 0, -14] {
        mock.reply(200, json!({"errcode":code}));
        let response = http
            .post(&send)
            .bearer_auth("send-test")
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), if code == 0 { 200 } else { 401 });
    }
    assert!(path.join("expired").exists());
    assert_eq!(server.send("b", "x").send().await.unwrap().status(), 401);
    assert_eq!(mock.calls.lock().unwrap().len(), 3);
    server.stop().await;
}

#[tokio::test]
async fn unicode_resume_restart_concurrency_and_ambiguous_ack() {
    let mock = Mock::start().await;
    let dir = TempDir::new().unwrap();
    mock.initialize(&dir);
    let server = mock.run(&dir).await;
    let first = "🦀".repeat(2000);
    let text = format!("{first}中");
    mock.reply(200, json!({"ret":0}));
    mock.reply(200, json!({"errcode":42}));
    assert_eq!(
        server.send("event", &text).send().await.unwrap().status(),
        502
    );
    server.stop().await;
    let server = mock.run(&dir).await;
    mock.reply(200, json!({}));
    let (a, b) = tokio::join!(
        server.send("event", &text).send(),
        server.send("event", &text).send()
    );
    assert_eq!(a.unwrap().status(), 200);
    assert_eq!(b.unwrap().status(), 200);
    assert_eq!(
        server
            .send("event", "different")
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    mock.replies
        .lock()
        .unwrap()
        .push_back((200, "not json".into()));
    assert_eq!(
        server.send("lost", "body").send().await.unwrap().status(),
        409
    );
    server.stop().await;
    let server = mock.run(&dir).await;
    assert_eq!(
        server.send("lost", "body").send().await.unwrap().status(),
        409
    );
    assert_eq!(
        server.send("event", &text).send().await.unwrap().status(),
        200
    );
    server.stop().await;
    let calls = mock.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    for c in calls.iter() {
        assert_eq!(c.uri, "/ilink/bot/sendmessage");
        assert_eq!(c.headers["authorization"], "Bearer test-bot");
        assert_eq!(c.body["msg"]["from_user_id"], "bot-primary");
        assert_eq!(c.body["msg"]["to_user_id"], "owner");
        assert_eq!(c.body["msg"]["context_token"], "old-context");
        assert_eq!(c.body["msg"]["message_type"], 2);
        assert_eq!(c.body["msg"]["message_state"], 2);
        assert_eq!(c.body["base_info"]["channel_version"], "2.1.7");
    }
    assert_eq!(
        calls[0].body["msg"]["item_list"],
        json!([{"type":1,"text_item":{"text":first}}])
    );
    assert_eq!(
        calls[1].body["msg"]["item_list"][0]["text_item"]["text"],
        "中"
    );
    assert_ne!(
        calls[0].body["msg"]["client_id"],
        calls[1].body["msg"]["client_id"]
    );
    assert_eq!(calls[1].body, calls[2].body);
}

#[tokio::test]
async fn binding_scope_and_allowlist() {
    let mock = Mock::start().await;
    let dir = TempDir::new().unwrap();
    mock.initialize(&dir);
    let mut cfg = mock.config(&dir);
    let mut second = config().bindings.remove(0);
    second.name = "second".into();
    second.webhook.url = cfg.bindings[0].webhook.url.clone();
    second.allow_wxids = vec!["allowed".into()];
    cfg.bindings.push(second);
    let path = dir.path().join("second");
    {
        let _lock = state::Store::open(path.clone()).unwrap();
        fs::write(
            path.join("session.json"),
            json!({"base_url":mock.base,"bot_token":"mock-2",
            "ilink_user_id":"owner","ilink_bot_id":"bot-2"})
            .to_string(),
        )
        .unwrap();
    }
    let app = api::App::open(
        cfg,
        client().unwrap(),
        "send-test".into(),
        "hook-test".into(),
    )
    .unwrap();
    let second = &app.bots["second"];
    let mut timeout = Duration::from_secs(35);
    mock.reply(200,json!({"msgs":[{"message_id":7,"from_user_id":"owner","context_token":"wrong"},
        {"message_id":7,"from_user_id":"allowed","context_token":"correct","item_list":[{"type":1,"text_item":{"text":"ok"}}]}],
        "get_updates_buf":"second-position"}));
    mock.reply(200, json!({}));
    incoming::batch(second, &mut timeout).await.unwrap();
    assert!(second.store.context("owner", None).unwrap().is_none());
    assert_eq!(
        second.store.context("allowed", None).unwrap().as_deref(),
        Some("correct")
    );
    assert_eq!(app.bots["primary"].store.cursor().unwrap(), "legacy");
    assert!(
        app.bots["primary"]
            .store
            .context("allowed", None)
            .unwrap()
            .is_none()
    );
    let calls = mock.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].headers["authorization"], "Bearer mock-2");
    assert_eq!(calls[1].body["binding"], "second");
}
