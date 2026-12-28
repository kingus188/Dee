use super::{command, launch, provider, response_events};
use axum::{Json, Router, routing::post};
use reqwest::{Client, RequestBuilder, Response};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

mod conversations;
mod personal;
mod tasks;

const DONE: &str = "演示任务完成。";
const TODOS: [&str; 3] = ["第一步：查资料", "第二步：等待 10 秒", "第三步：整理结论"];

fn transcript(body: &Value) -> Vec<Value> {
    let last = body["input"].as_array().unwrap().last().unwrap();
    let text = last["content"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .filter_map(|part| part["text"].as_str())
        .find(|text| text.starts_with('['))
        .expect("missing model transcript");
    serde_json::from_str(text).unwrap()
}

fn call(name: &str, args: Value) -> Value {
    json!({"text":"","tool":name,"arguments":args.to_string()})
}

fn answer(text: &str) -> Value {
    json!({"text":text,"tool":"","arguments":""})
}

async fn demo(Json(body): Json<Value>) -> impl axum::response::IntoResponse {
    let history = transcript(&body);
    let user = history.iter().rfind(|m| m["role"] == "user").unwrap();
    let results = history.iter().filter(|m| m["role"] == "toolResult").count();
    let reply = match user["content"][0].as_str() {
        Some("聊天回归") if results < TODOS.len() * 2 => {
            let action = if results < TODOS.len() { "add" } else { "done" };
            call(
                "todo",
                json!({"action":action,"text":TODOS[results % TODOS.len()]}),
            )
        }
        Some("停止检查") if results == 0 => call("wait_seconds", json!({"seconds":10})),
        _ => answer(DONE),
    };
    response_events(reply.to_string())
}

struct Http {
    cmd: Command,
    child: Child,
    root: String,
    client: Client,
}

impl Http {
    async fn start(dir: &Path) -> Self {
        let model = provider(Router::new().route("/v1/responses", post(demo))).await;
        Self::configured(command(dir, Some(&model))).await
    }

    async fn configured(mut cmd: Command) -> Self {
        cmd.env("DATABASE_URL", "sqlite").env("NOTIFY_MODE", "off");
        let (child, root) = launch(&mut cmd).await;
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap();
        Self {
            cmd,
            child,
            root,
            client,
        }
    }

    async fn restart(&mut self) {
        self.child.kill().await.unwrap();
        (self.child, self.root) = launch(&mut self.cmd).await;
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.root)
    }

    async fn fetch(&self, path: &str) -> Response {
        let response = self.client.get(self.url(path)).send().await.unwrap();
        assert_eq!(response.status(), 200, "GET {path}");
        response
    }

    async fn get(&self, path: &str) -> Value {
        self.fetch(path).await.json().await.unwrap()
    }

    fn request(&self, path: &str, body: Value) -> RequestBuilder {
        self.client.post(self.url(path)).json(&body)
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let response = self.request(path, body).send().await.unwrap();
        let status = response.status();
        let value: Value = response.json().await.unwrap();
        assert!(status.is_success(), "POST {path}: {status} {value}");
        value
    }

    async fn reject(&self, path: &str, body: Value, status: u16) {
        let response = self.request(path, body).send().await.unwrap();
        assert_eq!(response.status(), status, "POST {path}");
    }

    async fn open(&self, suffix: &str) -> String {
        let created = self
            .post(&format!("/api/conversations{suffix}"), json!({}))
            .await;
        conversation(&created)
    }

    async fn view(&self, prefix: &str) -> Value {
        self.wait_view(prefix, |_| true).await
    }

    async fn wait_view(&self, prefix: &str, ready: impl Fn(&Value) -> bool) -> Value {
        let mut stream = self.fetch(&format!("{prefix}/events")).await;
        assert!(
            stream.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/event-stream")
        );
        // HTTP chunks can split a UTF-8 code point or contain multiple SSE frames.
        let mut buffer = Vec::new();
        let mut last = Value::Null;
        loop {
            let chunk = stream
                .chunk()
                .await
                .unwrap_or_else(|e| panic!("{prefix}: {e}, last view: {last}"))
                .expect("SSE closed before the expected view");
            buffer.extend_from_slice(&chunk);
            while let Some(end) = buffer.windows(2).position(|bytes| bytes == b"\n\n") {
                let frame = std::str::from_utf8(&buffer[..end]).unwrap();
                if let Some(data) = frame.lines().find_map(|line| line.strip_prefix("data: ")) {
                    last = serde_json::from_str(data).unwrap();
                    if ready(&last) {
                        return last;
                    }
                }
                buffer.drain(..end + 2);
            }
        }
    }
}

fn conversation(created: &Value) -> String {
    format!("/api/conversations/{}", created["id"].as_i64().unwrap())
}

fn entries(view: &Value) -> &[Value] {
    view["entries"].as_array().unwrap()
}

fn by_id<'a>(items: &'a Value, id: &Value) -> &'a Value {
    items
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == *id)
        .unwrap_or_else(|| panic!("missing {id} in {items}"))
}
