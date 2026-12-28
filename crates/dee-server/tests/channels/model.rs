use super::*;
use axum::{
    Router,
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    routing::post,
};
use std::sync::{Arc, Mutex};
use tokio::time::sleep;

pub(super) struct Call {
    uri: Uri,
    headers: HeaderMap,
    raw: String,
}

impl Call {
    pub(super) fn check(&self, path: &str, key: &str, model: &str) -> Value {
        assert_eq!(self.uri, path);
        assert!(self.headers["authorization"] == format!("Bearer {key}"));
        assert!(!self.raw.contains(key));
        let request: Value = serde_json::from_str(&self.raw).unwrap();
        assert_eq!(request["model"], model);
        request
    }
}

fn events(text: &str) -> String {
    let item = json!({"type":"message","id":"msg_1","role":"assistant","phase":"final_answer",
        "content":[{"type":"output_text","text":text}]});
    [
        json!({"type":"response.created","response":{"id":"resp_1"}}),
        json!({"type":"response.output_item.done","item":item}),
        json!({"type":"response.completed","response":{"id":"resp_1","status":"completed",
            "usage":{"input_tokens":5,"output_tokens":3,"total_tokens":8}}}),
    ]
    .map(|event| format!("data: {event}\n\n"))
    .concat()
}

pub(super) async fn responses(answers: Vec<String>) -> (String, Arc<Mutex<Vec<Call>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = calls.clone();
    // Check requests in the test task so a handler panic can't masquerade as a model failure.
    let router = Router::new().fallback(post(
        move |uri: Uri, headers: HeaderMap, raw: String| async move {
            let mut calls = log.lock().unwrap();
            calls.push(Call { uri, headers, raw });
            match answers.get(calls.len() - 1) {
                Some(answer) => {
                    ([("content-type", "text/event-stream")], events(answer)).into_response()
                }
                None => StatusCode::BAD_REQUEST.into_response(),
            }
        },
    ));
    (listen(router).await, calls)
}

async fn direct(app: &Server) -> i64 {
    body(app.post("/api/conversations/direct", &json!({})), 200).await["id"]
        .as_i64()
        .unwrap()
}

async fn message(app: &Server, id: i64, text: &str) {
    let path = format!("/api/conversations/{id}/messages");
    body(app.post(&path, &json!({"text":text})), 202).await;
}

fn assistants(entries: &[Value]) -> impl Iterator<Item = &Value> {
    entries.iter().filter(|entry| entry["kind"] == "assistant")
}

async fn idle_entries(app: &Server, id: i64, ready: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let path = format!("/api/conversations/{id}/events");
    let mut stream = response(app.get(&path), 200).await;
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.chunk().await.unwrap() {
        bytes.extend_from_slice(&chunk);
        while let Some(end) = bytes.iter().position(|&byte| byte == b'\n') {
            let line: Vec<_> = bytes.drain(..=end).collect();
            if let Some(data) = line.strip_prefix(b"data: ") {
                let mut view: Value = serde_json::from_slice(data).unwrap();
                if view["busy"] == false && ready(view["entries"].as_array().unwrap()) {
                    return serde_json::from_value(view["entries"].take()).unwrap();
                }
            }
        }
    }
    panic!("SSE closed before conversation {id} reached the expected state");
}

#[tokio::test]
async fn codex_returns_daily_report_to_next_turn_and_redacts_invalid_tool_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let key = Uuid::new_v4().to_string();
    let (endpoint, calls) = responses(vec![
        json!({"text":"","tool":"get_daily_report","arguments":json!({"date":"2026-11-02"}).to_string()}).to_string(),
        json!({"text":"尚无日报记录","tool":"","arguments":""}).to_string(),
        json!({"text":"","tool":"undeclared_tool","arguments":"{}"}).to_string(),
    ]).await;
    let url = format!("{endpoint}/v1");
    let vars = [
        ("LLM_BASE_URL", url.as_str()),
        ("LLM_MODEL", "gpt-5.4"),
        ("LLM_API_KEY", &key),
    ];
    let app = Server::start(dir.path(), "", &vars).await;
    let id = direct(&app).await;
    message(&app, id, "读取 2026-11-02 的日报").await;
    let entries = idle_entries(&app, id, |entries| assistants(entries).next().is_some()).await;
    assert_eq!(calls.lock().unwrap().len(), 2);
    let transcript = |call: &Call| {
        let request = call.check("/v1/responses", &key, "gpt-5.4");
        let names = &request["text"]["format"]["schema"]["properties"]["tool"]["enum"];
        assert!(
            names
                .as_array()
                .unwrap()
                .contains(&json!("get_daily_report"))
        );
        assert!(
            request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .all(|tool| tool["name"] == "message_user")
        );
        let last = request["input"].as_array().unwrap().last().unwrap();
        last["content"][0]["text"].as_str().unwrap().to_owned()
    };
    {
        let calls = calls.lock().unwrap();
        assert!(transcript(&calls[0]).contains("读取 2026-11-02"));
        let history: Vec<Value> = serde_json::from_str(&transcript(&calls[1])).unwrap();
        let result = history.last().unwrap();
        assert_eq!(result["role"], "toolResult");
        assert_eq!(result["name"], "get_daily_report");
        assert_eq!(result["isError"], false);
        assert_eq!(result["content"], json!(["null"]));
    }
    assert!(assistants(&entries).any(|e| e["text"].as_str().unwrap().contains("尚无日报记录")));
    app.stop().await;

    let app = Server::start(dir.path(), "", &vars).await;
    message(&app, id, "继续核对").await;
    let failed = idle_entries(&app, id, |entries| {
        entries.iter().any(|e| e["text"] == "继续核对")
    })
    .await;
    app.stop().await;
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert!(transcript(&calls[2]).contains("尚无日报记录"));
    let failed = serde_json::to_string(&failed).unwrap();
    assert!(failed.contains("Codex 执行失败"));
    assert!(!failed.contains("undeclared_tool"));
}

#[tokio::test]
async fn model_selection_requires_catalog_and_takes_effect_on_restart_for_original_and_fork() {
    let dir = tempfile::tempdir().unwrap();
    let answer = json!({"text":"已使用服务器连接","tool":"","arguments":""}).to_string();
    let (endpoint, calls) = responses(vec![answer; 3]).await;
    let file = dir.path().join("server-models.json");
    let old_key = format!("old-test-key-{}", Uuid::new_v4());
    let new_key = format!("new-test-key-{}", Uuid::new_v4());
    let catalog = json!([
        {"id":"primary","name":"主模型","provider":"codex","baseUrl":format!("{endpoint}/old/v1"),
            "model":"model-a","apiKey":old_key},
        {"id":"backup","name":"备用模型","provider":"codex","baseUrl":format!("{endpoint}/new/v1"),
            "model":"model-b","apiKey":new_key}
    ]);
    std::fs::write(&file, catalog.to_string()).unwrap();
    let vars = [("LLM_MODELS_FILE", file.to_str().unwrap())];
    let app = Server::start(dir.path(), &Uuid::new_v4().to_string(), &vars).await;
    let path = "/api/settings/model";
    response(app.client.get(app.url(path)), 401).await;
    response(app.client.post(app.url(path)).json(&json!({})), 401).await;
    let before = response(app.get(path), 200).await;
    assert_eq!(before.headers()["cache-control"], "no-store");
    assert_eq!(
        before.json::<Value>().await.unwrap(),
        json!({
            "models":[{"id":"primary","name":"主模型"},{"id":"backup","name":"备用模型"}],
            "selectedModel":"primary","activeModel":"primary","restartRequired":false
        })
    );
    let id = direct(&app).await;
    message(&app, id, "原连接的对话").await;
    let export = format!("/api/conversations/{id}/export.md");
    timeout(Duration::from_secs(10), async {
        loop {
            let text = response(app.get(&export), 200).await.text().await.unwrap();
            if text.contains("已使用服务器连接") {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("original connection did not reply before switching");

    let backup = json!({"modelId":"backup"});
    response(
        app.post(path, &backup)
            .header("origin", "https://another.example"),
        403,
    )
    .await;
    for invalid in [
        json!({"provider":"codex","baseUrl":format!("{endpoint}/client/v1"),"model":"client-model","apiKey":"client-test-key"}),
        json!({"modelId":"backup","apiKey":"client-test-key"}),
        json!({"modelId":"missing"}),
    ] {
        response(app.post(path, &invalid), 400).await;
    }
    assert_eq!(body(app.get(path), 200).await["selectedModel"], "primary");
    let saved = response(app.post(path, &backup), 200)
        .await
        .text()
        .await
        .unwrap();
    for field in ["test-key", &endpoint, "baseUrl", "apiKey", "provider"] {
        assert!(!saved.contains(field));
    }
    let saved: Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved["restartRequired"], true);
    assert_eq!(saved["selectedModel"], "backup");
    assert_eq!(body(app.get("/api/info"), 200).await["model"], "model-a");
    app.stop().await;

    let app = Server::start(dir.path(), "", &vars).await;
    let restarted = body(app.get(path), 200).await;
    assert_eq!(restarted["restartRequired"], false);
    assert_eq!(restarted["activeModel"], "backup");
    assert_eq!(direct(&app).await, id);
    let old = idle_entries(&app, id, |_| true).await;
    let entry = assistants(&old).next().unwrap()["id"].as_i64().unwrap();
    message(&app, id, "检查连接").await;
    idle_entries(&app, id, |entries| assistants(entries).count() == 2).await;
    let fork = format!("/api/conversations/{id}/fork");
    let child = body(app.post(&fork, &json!({"entryId":entry})), 201).await["id"]
        .as_i64()
        .unwrap();
    assert_ne!(child, id);
    message(&app, child, "从旧记录继续").await;
    idle_entries(&app, child, |entries| assistants(entries).count() == 2).await;
    app.stop().await;
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    calls[0].check("/old/v1/responses", &old_key, "model-a");
    for call in &calls[1..] {
        call.check("/new/v1/responses", &new_key, "model-b");
    }
}
