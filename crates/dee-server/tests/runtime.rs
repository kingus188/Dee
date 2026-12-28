use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::{Child, Command},
    time::timeout,
};

#[cfg(unix)]
#[path = "runtime/development.rs"]
mod development;
#[path = "runtime/http/mod.rs"]
mod http;

async fn start(dir: &Path, model: Option<&str>) -> (Child, String) {
    server(dir, model, None).await
}
async fn server(dir: &Path, model: Option<&str>, peer: Option<&str>) -> (Child, String) {
    configured(dir, model, peer, None).await
}
async fn configured(
    dir: &Path,
    model: Option<&str>,
    peer: Option<&str>,
    repos: Option<&str>,
) -> (Child, String) {
    let mut cmd = command(dir, model);
    if let Some(value) = repos {
        cmd.env("INVESTIGATE_REPOS", value);
    }
    if let Some(token) = peer {
        cmd.env("PEER_TOKEN", token);
    }
    launch(&mut cmd).await
}

mod support;

fn command(dir: &Path, model: Option<&str>) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dee-server"));
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("PORT", "0")
        .env("DATA_DIR", dir)
        .env("PI_OFFLINE", "1")
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    if let Some(url) = model {
        cmd.env("LLM_BASE_URL", url)
            .env("LLM_MODEL", "gpt-5.4")
            .env("LLM_API_KEY", uuid::Uuid::new_v4().to_string());
        if let Some(bin) = support::codex_bin() {
            cmd.env("DEE_CODEX_BIN", bin);
        }
    }
    cmd
}

async fn launch(cmd: &mut Command) -> (Child, String) {
    let mut child = cmd.spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let line = timeout(Duration::from_secs(8), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let port = line
        .strip_prefix("Dee listening on http://127.0.0.1:")
        .or_else(|| line.strip_prefix("Dee listening on http://0.0.0.0:"))
        .unwrap();
    (child, format!("http://127.0.0.1:{port}"))
}

#[tokio::test]
async fn devices_require_pairing_and_synced_history_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        &uuid::Uuid::new_v4().simple().to_string()[..11]
    );
    let node = format!("desktop-{}", uuid::Uuid::new_v4());
    let sid = uuid::Uuid::new_v4().to_string();
    let (mut child, root) = server(dir.path(), None, Some(&token)).await;
    let client = reqwest::Client::new();
    let tasks = format!("{root}/api/peers/tasks?deviceId={node}");
    assert_eq!(client.get(&tasks).send().await.unwrap().status(), 401);
    assert_eq!(
        client
            .get(&tasks)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{root}/api/conversations"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    for (path, body) in [
        (
            "sessions",
            json!({"deviceId":node,"items":[{"agent":"codex","sessionId":sid,"status":"idle"}]}),
        ),
        (
            "conversations",
            json!({"deviceId":node,"agent":"codex","sessionId":sid,"revision":1,"conversationId":1,"messages":[{"role":"user","text":"only desktop","id":"1"}]}),
        ),
    ] {
        let r = client
            .post(format!("{root}/api/peers/{path}"))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{path}");
    }
    let ws = root.replacen("http", "ws", 1);
    tokio::task::spawn_blocking(move||{
        for peer in [false,true] {
            let path=if peer{"peers/socket"}else{"socket"};
            let (mut socket,_)=tungstenite::connect(format!("{ws}/api/{path}")).unwrap();
            if let tungstenite::stream::MaybeTlsStream::Plain(stream)=socket.get_mut(){
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            }
            let mut call=|v:Value|{
                socket.send(tungstenite::Message::text(v.to_string())).unwrap();
                serde_json::from_str::<Value>(socket.read().unwrap().to_text().unwrap()).unwrap()
            };
            if peer {
                assert_eq!(call(json!({"type":"peer-auth","authorization":format!("Bearer {token}")}))["type"],"peer-authenticated");
                assert_eq!(call(json!({"type":"request","id":"1","method":"GET","path":"/api/conversations"}))["status"],403);
            }
            assert_eq!(call(json!({"type":"request","id":"2","method":"GET","path":format!("/api/peers/tasks?deviceId={node}")}))["status"],if peer{200}else{401});
        }
    }).await.unwrap();
    child.kill().await.unwrap();
    let (_child, root) = start(dir.path(), None).await;
    let url = format!("{root}/api/conversations");
    let items = client
        .get(&url)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(items[0]["channel"], "desktop");
    assert_eq!(
        client
            .post(format!("{url}/1/messages"))
            .json(&json!({"text":"test"}))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        client
            .post(format!("{url}/direct"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["id"],
        2
    );
}

#[tokio::test]
async fn api_persists_and_rejects_cross_origin_writes() {
    let dir = tempfile::tempdir().unwrap();
    let client = reqwest::Client::new();
    let (mut child, root) = start(dir.path(), None).await;
    let mail = client
        .get(format!("{root}/api/workspace/mail"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(mail["status"]["offline"], true);
    assert_eq!(mail["status"]["connected"], false);
    assert_eq!(mail["messages"], json!([]));
    assert_eq!(
        client
            .post(format!("{root}/api/mail/refresh"))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    let url = format!("{root}/api/conversations");
    let response = client
        .post(&url)
        .header("origin", "https://example.org")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    let response = client.post(&url).send().await.unwrap();
    assert_eq!(response.status(), 201);
    assert_eq!(response.json::<Value>().await.unwrap()["id"], 1);
    let response = client
        .post(format!("{url}/1/messages"))
        .json(&json!({"text":"test"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    let ws = root.replacen("http", "ws", 1);
    tokio::task::spawn_blocking(move||{
        let (mut socket,_)=tungstenite::connect(format!("{ws}/api/socket")).unwrap();
        if let tungstenite::stream::MaybeTlsStream::Plain(stream)=socket.get_mut(){
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        }
        socket.send(tungstenite::Message::text(json!({"type":"request","id":"1","method":"GET","path":"/api/conversations/1/events"}).to_string())).unwrap();
        let mut read=||serde_json::from_str::<Value>(socket.read().unwrap().to_text().unwrap()).unwrap();
        let view=read();
        assert_eq!(view["event"],"view");
        assert_eq!(view["data"]["conversationId"],1);
        assert_eq!(read(),json!({"type":"response","status":200,"id":"1","data":{"ok":true}}));
    }).await.unwrap();
    child.kill().await.unwrap();
    let (_child, root) = start(dir.path(), None).await;
    let data = client
        .get(format!("{root}/api/conversations"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(data[0]["id"], 1);
}

async fn provider(mock: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    url
}

fn response_events(text: String) -> ([(&'static str, &'static str); 1], String) {
    let item = json!({"type":"message","id":"msg_a","role":"assistant","phase":"final_answer",
        "content":[{"type":"output_text","text":text}]});
    let events = [
        json!({"type":"response.created","response":{"id":"resp_a"}}),
        json!({"type":"response.output_item.done","item":item}),
        json!({"type":"response.completed","response":{"id":"resp_a","status":"completed",
            "usage":{"input_tokens":5,"output_tokens":3,"total_tokens":8}}}),
    ]
    .map(|event| format!("data: {event}\n\n"))
    .concat();
    ([("content-type", "text/event-stream")], events)
}

#[tokio::test]
#[ignore = "requires native Codex CLI; uses only a loopback Responses endpoint"]
async fn chat_with_native_codex_and_dee_tool() {
    let dir = tempfile::tempdir().unwrap();
    let mock=Router::new().route("/v1/responses",post(|Json(body):Json<Value>|async move{
        let input=body["input"].as_array().unwrap().last().unwrap().to_string();
        let peer=input.contains("peer-fixture");
        let goal=input.contains("goal-fixture");
        let delegated=input.contains("independent-fixture") && !input.contains("fixture-content");
        assert!(peer || goal || delegated || input.contains("fixture-content"));
        let answer=if delegated{
            let schema=&body["text"]["format"]["schema"];
            assert!(!schema.to_string().contains("delegate"));
            assert!(!schema.to_string().contains("remind_me"));
            json!({"text":"child-evidence","tool":"","arguments":""})
        }else if goal && !input.contains("toolResult"){
            let names=&body["text"]["format"]["schema"]["properties"]["tool"]["enum"];
            assert!(names.to_string().contains("read_memory"));
            assert!(!names.to_string().contains("remind_me"));
            json!({"text":"","tool":"current_time","arguments":"{}"})
        }else if goal{
            assert!(body.to_string().contains("goal_checkpoint"));
            json!({"text":"","tool":"goal_checkpoint","arguments":json!({"action":"complete","summary":"已核对","evidence":["fixture:1"]}).to_string()})
        }else if input.contains("child-evidence"){
            json!({"text":"已安排测试提醒","tool":"","arguments":""})
        }else if input.contains("toolResult"){
            json!({"text":"","tool":"delegate","arguments":json!({"task":"independent-fixture"}).to_string()})
        }else{
            json!({"text":"","tool":"remind_me","arguments":json!({"text":"提醒测试","minutes":15}).to_string()})
        };
        response_events(if peer { "peer answer".to_owned() } else { answer.to_string() })
    }));
    let url = provider(mock).await;
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        &uuid::Uuid::new_v4().simple().to_string()[..11]
    );
    let (mut child, root) = server(dir.path(), Some(&url), Some(&token)).await;
    let client = reqwest::Client::new();
    let url = format!("{root}/api/conversations");
    let created = client.post(format!("{url}/direct")).send().await.unwrap();
    assert_eq!(created.status(), 200);
    let mut body = json!({"text":"提醒我","requestId":"test-request","attachments":[{"name":"note.txt","mimeType":"text/plain","data":"Zml4dHVyZS1jb250ZW50"}]});
    for _ in 0..2 {
        let r = client
            .post(format!("{url}/1/messages"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 202);
        assert_eq!(r.json::<Value>().await.unwrap()["submissionId"], 1);
    }
    body["text"] = json!("different");
    assert_eq!(
        client
            .post(format!("{url}/1/messages"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    timeout(Duration::from_secs(30), async {
        loop {
            let receipt = client
                .get(format!("{url}/1/messages?requestId=test-request"))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            match receipt["status"].as_str() {
                Some("done") => break,
                Some("queued" | "placed") => tokio::time::sleep(Duration::from_millis(50)).await,
                _ => panic!("unexpected receipt: {receipt}"),
            }
        }
    })
    .await
    .unwrap();
    let hits = client
        .get(format!("{url}/search?q=已安排"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(hits["items"][0]["snippet"], "已安排测试提醒");
    let panel = client
        .get(format!("{url}/1/management"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(panel["reminders"].as_array().unwrap().len(), 1);
    let goal = client
        .post(format!("{url}/1/goals"))
        .json(&json!({"text":"goal-fixture","criteria":"fixture:1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(goal.status(), 201);
    timeout(Duration::from_secs(30), async {
        loop {
            let goals = client
                .get(format!("{root}/api/goals"))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            let item = &goals["items"][0];
            if item["status"] == "review" {
                assert_eq!(item["usedTokens"], 16);
                assert_eq!(item["history"].as_array().unwrap().len(), 1);
                break;
            }
            assert_ne!(item["status"], "blocked", "{item}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let node = format!("desktop-{}", uuid::Uuid::new_v4());
    let id = uuid::Uuid::new_v4().to_string();
    let body = json!({"id":id,"source":node,"target":"server","task":"peer-fixture"});
    let path = format!("/api/peers/tasks/{id}?deviceId={node}");
    let submit = |root: &str| {
        client
            .post(format!("{root}/api/peers/tasks"))
            .bearer_auth(&token)
            .json(&body)
    };
    assert_eq!(submit(&root).send().await.unwrap().status(), 202);
    let result = timeout(Duration::from_secs(30), async {
        loop {
            let v = client
                .get(format!("{root}{path}"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            match v["item"]["status"].as_str() {
                Some("queued" | "running") => tokio::time::sleep(Duration::from_millis(100)).await,
                Some("done") => break v,
                _ => panic!("unexpected task state: {v}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(result["item"]["result"], "peer answer");
    child.kill().await.unwrap();
    let (_child, root) = server(dir.path(), None, Some(&token)).await;
    assert_eq!(
        submit(&root)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        result
    );
}
